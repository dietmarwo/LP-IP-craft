//! Checked local search for one vector of binary decisions.
//!
//! A [`SelectionModel`] holds a linear or quadratic objective, sparse linear
//! rows with arbitrary finite coefficients, pairwise conflicts and fixed
//! variables. In clique mode the model instead holds a graph whose selected
//! vertices must be pairwise adjacent; [`solve_selection`] then also runs an
//! exact branch and bound that can prove optimality. Every returned selection
//! is checked against the original data and its objective is recomputed in
//! variable order, exactly in 128-bit integers when all data are integral.
mod clique;
mod search;
mod sparse_clique;

use std::fmt;
use std::time::Instant;

use lp_ip_craft::CancellationToken;

/// Largest integral magnitude that the exact checker accepts as integral.
const EXACT_LIMIT: f64 = 9_007_199_254_740_992.0;
/// Clique mode stores the graph as a bitset below this vertex count.
pub const MAX_CLIQUE_VERTICES: usize = 32_768;
/// Host caps on model size.
pub const MAX_VARIABLES: usize = 2_000_000;
pub const MAX_ENTRIES: usize = 50_000_000;

#[derive(Clone, Debug)]
pub enum SelectionError {
    InvalidInput(String),
}

impl fmt::Display for SelectionError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidInput(reason) => write!(f, "{reason}"),
        }
    }
}

impl std::error::Error for SelectionError {}

fn invalid(reason: impl Into<String>) -> SelectionError {
    SelectionError::InvalidInput(reason.into())
}

/// Input data in the caller's indices. Rows are given in CSR form.
#[derive(Clone, Debug, Default)]
pub struct SelectionData {
    pub model_id: String,
    pub maximize: bool,
    pub ids: Vec<u64>,
    pub costs: Vec<f64>,
    pub row_ptr: Vec<usize>,
    pub row_index: Vec<usize>,
    pub row_value: Vec<f64>,
    pub row_lower: Vec<f64>,
    pub row_upper: Vec<f64>,
    /// Pairs that must not both be selected. In clique mode: the graph's edges.
    pub conflicts: Vec<(usize, usize)>,
    pub clique: bool,
    /// Objective terms `q * x_i * x_j`; a diagonal term adds to the linear cost.
    pub quadratic: Vec<(usize, usize, f64)>,
    /// `None` for a free variable, otherwise its fixed value.
    pub fixed: Vec<Option<bool>>,
}

/// Graph storage for maximum clique. The sparse mode also accepts
/// quadratic edge objectives, for which it runs a heuristic search.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum CliqueMode {
    #[default]
    Bitset,
    Sparse,
}

/// A validated, immutable model with derived search structures.
#[derive(Debug)]
pub struct SelectionModel {
    pub(crate) data: SelectionData,
    /// Internal minimization costs (`-costs` when maximizing).
    pub(crate) cost: Vec<f64>,
    pub(crate) col_ptr: Vec<usize>,
    pub(crate) col_row: Vec<usize>,
    pub(crate) col_value: Vec<f64>,
    pub(crate) conf_ptr: Vec<usize>,
    pub(crate) conf_adj: Vec<usize>,
    pub(crate) q_ptr: Vec<usize>,
    pub(crate) q_adj: Vec<usize>,
    /// Internal minimization coefficients of the symmetric quadratic.
    pub(crate) q_value: Vec<f64>,
    pub(crate) integral: bool,
    pub(crate) graph: Option<clique::Graph>,
}

fn csr_symmetric(n: usize, pairs: &[(usize, usize, f64)]) -> (Vec<usize>, Vec<usize>, Vec<f64>) {
    let mut entries: Vec<(usize, usize, f64)> = Vec::with_capacity(2 * pairs.len());
    for &(i, j, q) in pairs {
        entries.push((i, j, q));
        entries.push((j, i, q));
    }
    entries.sort_unstable_by_key(|a| (a.0, a.1));
    let mut ptr = vec![0; n + 1];
    let mut adj = Vec::with_capacity(entries.len());
    let mut val = Vec::with_capacity(entries.len());
    let mut last: Option<(usize, usize)> = None;
    for (i, j, q) in entries {
        if last == Some((i, j)) {
            *val.last_mut().expect("merged entry") += q;
            continue;
        }
        last = Some((i, j));
        adj.push(j);
        val.push(q);
        ptr[i + 1] = adj.len();
    }
    for i in 0..n {
        ptr[i + 1] = ptr[i + 1].max(ptr[i]);
    }
    (ptr, adj, val)
}

fn integral(value: f64) -> bool {
    !value.is_finite() || (value.fract() == 0.0 && value.abs() <= EXACT_LIMIT)
}

impl SelectionModel {
    pub fn new(data: SelectionData) -> Result<Self, SelectionError> {
        Self::new_with_clique_mode(data, CliqueMode::Bitset)
    }

    pub fn new_with_clique_mode(
        data: SelectionData,
        mode: CliqueMode,
    ) -> Result<Self, SelectionError> {
        let n = data.costs.len();
        if data.model_id.is_empty() || data.model_id.len() > 4096 {
            return Err(invalid("model_id must contain 1 to 4096 bytes"));
        }
        if n == 0 || n > MAX_VARIABLES {
            return Err(invalid(format!(
                "a selection model needs 1 to {MAX_VARIABLES} variables"
            )));
        }
        if data.ids.len() != n {
            return Err(invalid("ids and costs must have the same length"));
        }
        let mut seen = std::collections::HashSet::with_capacity(n);
        if !data.ids.iter().all(|id| seen.insert(*id)) {
            return Err(invalid("variable IDs must be unique"));
        }
        if data.costs.iter().any(|c| !c.is_finite()) {
            return Err(invalid("costs must be finite"));
        }
        if !data.fixed.is_empty() && data.fixed.len() != n {
            return Err(invalid(
                "fixed must be empty or have one entry per variable",
            ));
        }
        let m = data.row_lower.len();
        if data.row_upper.len() != m
            || data.row_ptr.len() != m + 1
            || data.row_ptr.first() != Some(&0)
            || data.row_ptr.last() != Some(&data.row_index.len())
            || data.row_index.len() != data.row_value.len()
            || data.row_ptr.windows(2).any(|w| w[0] > w[1])
        {
            return Err(invalid("rows must be a consistent CSR matrix"));
        }
        if data.row_index.len() + 2 * data.conflicts.len() + 2 * data.quadratic.len() > MAX_ENTRIES
        {
            return Err(invalid("selection model exceeds the host entry cap"));
        }
        for r in 0..m {
            let (lo, up) = (data.row_lower[r], data.row_upper[r]);
            if lo.is_nan()
                || up.is_nan()
                || lo == f64::INFINITY
                || up == f64::NEG_INFINITY
                || lo > up
            {
                return Err(invalid(format!("row {r} has invalid bounds")));
            }
            let cols = &data.row_index[data.row_ptr[r]..data.row_ptr[r + 1]];
            if cols.iter().any(|&j| j >= n) || cols.windows(2).any(|w| w[0] >= w[1]) {
                return Err(invalid(format!(
                    "row {r} must have sorted, unique, in-range variables"
                )));
            }
        }
        if data.row_value.iter().any(|v| !v.is_finite()) {
            return Err(invalid("row coefficients must be finite"));
        }
        if data
            .conflicts
            .iter()
            .any(|&(i, j)| i >= n || j >= n || i == j)
        {
            return Err(invalid("conflict pairs must join two different variables"));
        }
        if data
            .quadratic
            .iter()
            .any(|&(i, j, q)| i >= n || j >= n || !q.is_finite())
        {
            return Err(invalid("quadratic terms must be finite and in range"));
        }
        if mode == CliqueMode::Sparse && !data.clique {
            return Err(invalid("sparse clique mode requires clique edges"));
        }
        if data.clique {
            if !data.maximize || data.costs.iter().any(|&c| c < 0.0) {
                return Err(invalid("clique mode maximizes nonnegative vertex weights"));
            }
            if m > 0 {
                return Err(invalid("clique mode accepts no rows"));
            }
            if mode == CliqueMode::Bitset && !data.quadratic.is_empty() {
                return Err(invalid("quadratic clique objectives require sparse mode"));
            }
            if mode == CliqueMode::Bitset && n > MAX_CLIQUE_VERTICES {
                return Err(invalid(format!(
                    "clique mode accepts at most {MAX_CLIQUE_VERTICES} vertices"
                )));
            }
        }
        let sign = if data.maximize { -1.0 } else { 1.0 };
        let mut cost: Vec<f64> = data.costs.iter().map(|c| sign * c).collect();
        let mut off_diagonal = Vec::with_capacity(data.quadratic.len());
        for &(i, j, q) in &data.quadratic {
            if i == j {
                cost[i] += sign * q;
            } else {
                off_diagonal.push((i.min(j), i.max(j), sign * q));
            }
        }
        // Column-wise copy of the rows.
        let mut col_ptr = vec![0; n + 1];
        for &j in &data.row_index {
            col_ptr[j + 1] += 1;
        }
        for j in 0..n {
            col_ptr[j + 1] += col_ptr[j];
        }
        let mut next = col_ptr.clone();
        let mut col_row = vec![0; data.row_index.len()];
        let mut col_value = vec![0.0; data.row_index.len()];
        for r in 0..m {
            for e in data.row_ptr[r]..data.row_ptr[r + 1] {
                let j = data.row_index[e];
                col_row[next[j]] = r;
                col_value[next[j]] = data.row_value[e];
                next[j] += 1;
            }
        }
        let (conf_ptr, conf_adj) = crate::graph::undirected_csr(n, &data.conflicts);
        let (q_ptr, q_adj, q_value) = csr_symmetric(n, &off_diagonal);
        let integral = data.costs.iter().copied().all(integral)
            && data.row_value.iter().copied().all(integral)
            && data.row_lower.iter().copied().all(integral)
            && data.row_upper.iter().copied().all(integral)
            && data.quadratic.iter().all(|&(_, _, q)| integral(q));
        let graph = if data.clique && mode == CliqueMode::Bitset {
            Some(clique::Graph::new(n, &conf_ptr, &conf_adj))
        } else {
            None
        };
        Ok(Self {
            data,
            cost,
            col_ptr,
            col_row,
            col_value,
            conf_ptr,
            conf_adj,
            q_ptr,
            q_adj,
            q_value,
            integral,
            graph,
        })
    }

    pub fn n(&self) -> usize {
        self.cost.len()
    }

    pub fn m(&self) -> usize {
        self.data.row_lower.len()
    }

    pub fn ids(&self) -> &[u64] {
        &self.data.ids
    }

    pub fn is_integral(&self) -> bool {
        self.integral
    }

    pub fn is_clique(&self) -> bool {
        self.data.clique
    }

    pub(crate) fn fixed(&self, j: usize) -> Option<bool> {
        self.data.fixed.get(j).copied().flatten()
    }

    pub(crate) fn conflicts(&self, j: usize) -> &[usize] {
        &self.conf_adj[self.conf_ptr[j]..self.conf_ptr[j + 1]]
    }

    pub(crate) fn column(&self, j: usize) -> (&[usize], &[f64]) {
        let range = self.col_ptr[j]..self.col_ptr[j + 1];
        (&self.col_row[range.clone()], &self.col_value[range])
    }

    pub(crate) fn quadratic(&self, j: usize) -> (&[usize], &[f64]) {
        let range = self.q_ptr[j]..self.q_ptr[j + 1];
        (&self.q_adj[range.clone()], &self.q_value[range])
    }

    pub(crate) fn q(&self, i: usize, j: usize) -> f64 {
        let (adj, val) = self.quadratic(i);
        adj.binary_search(&j).map_or(0.0, |k| val[k])
    }

    pub(crate) fn adjacent_conflict(&self, i: usize, j: usize) -> bool {
        self.conflicts(i).binary_search(&j).is_ok()
    }

    /// Independent check of a 0/1 vector. Returns the objective in the
    /// original sense, or the first violated condition.
    pub fn check(&self, x: &[bool]) -> Result<f64, String> {
        let n = self.n();
        if x.len() != n {
            return Err("selection has the wrong length".into());
        }
        for (j, &value) in x.iter().enumerate() {
            if let Some(fixed) = self.fixed(j) {
                if fixed != value {
                    return Err(format!(
                        "variable {} differs from its fixed value",
                        self.data.ids[j]
                    ));
                }
            }
        }
        if self.data.clique {
            let chosen: Vec<usize> = (0..n).filter(|&j| x[j]).collect();
            for (a, &i) in chosen.iter().enumerate() {
                for &j in &chosen[a + 1..] {
                    let adjacent = self.graph.as_ref().map_or_else(
                        || self.adjacent_conflict(i, j),
                        |graph| graph.adjacent(i, j),
                    );
                    if !adjacent {
                        return Err(format!(
                            "vertices {} and {} are not adjacent",
                            self.data.ids[i], self.data.ids[j]
                        ));
                    }
                }
            }
        } else {
            for &(i, j) in &self.data.conflicts {
                if x[i] && x[j] {
                    return Err(format!(
                        "conflicting variables {} and {} are both selected",
                        self.data.ids[i], self.data.ids[j]
                    ));
                }
            }
        }
        let d = &self.data;
        for r in 0..self.m() {
            let range = d.row_ptr[r]..d.row_ptr[r + 1];
            let (lo, up) = (d.row_lower[r], d.row_upper[r]);
            if self.integral {
                let mut act: i128 = 0;
                for e in range {
                    if x[d.row_index[e]] {
                        act += d.row_value[e] as i128;
                    }
                }
                if (lo.is_finite() && act < lo as i128) || (up.is_finite() && act > up as i128) {
                    return Err(format!("row {r} activity {act} outside [{lo}, {up}]"));
                }
            } else {
                let mut sum = Neumaier::default();
                for e in range {
                    if x[d.row_index[e]] {
                        sum.add(d.row_value[e]);
                    }
                }
                let act = sum.value();
                let tol = |b: f64| 1e-9 * b.abs().max(1.0);
                if (lo.is_finite() && act < lo - tol(lo)) || (up.is_finite() && act > up + tol(up))
                {
                    return Err(format!("row {r} activity {act} outside [{lo}, {up}]"));
                }
            }
        }
        Ok(self.objective(x))
    }

    /// Objective of a 0/1 vector in the original sense, exact on integral data.
    pub fn objective(&self, x: &[bool]) -> f64 {
        let d = &self.data;
        if self.integral {
            let mut total: i128 = 0;
            for (j, &value) in x.iter().enumerate() {
                if value {
                    total += d.costs[j] as i128;
                }
            }
            for &(i, j, q) in &d.quadratic {
                if x[i] && x[j] {
                    total += q as i128;
                }
            }
            total as f64
        } else {
            let mut sum = Neumaier::default();
            for (j, &value) in x.iter().enumerate() {
                if value {
                    sum.add(d.costs[j]);
                }
            }
            for &(i, j, q) in &d.quadratic {
                if x[i] && x[j] {
                    sum.add(q);
                }
            }
            sum.value()
        }
    }
}

/// Compensated summation, independent of the search's incremental values.
#[derive(Default)]
pub(crate) struct Neumaier {
    sum: f64,
    correction: f64,
}

impl Neumaier {
    pub(crate) fn add(&mut self, value: f64) {
        let next = self.sum + value;
        self.correction += if self.sum.abs() >= value.abs() {
            (self.sum - next) + value
        } else {
            (value - next) + self.sum
        };
        self.sum = next;
    }

    pub(crate) fn value(&self) -> f64 {
        self.sum + self.correction
    }
}

#[derive(Clone, Debug)]
pub struct SelectionLimits {
    pub time_limit_seconds: Option<f64>,
    /// Deterministic effort cap: move evaluations and branch-and-bound nodes.
    pub max_work: u64,
    pub trace_limit: usize,
    /// Variables freed by one exact repair, at most 20.
    pub exact_repair_size: usize,
    /// Run the exact clique branch and bound after the heuristic.
    pub clique_exact: bool,
    pub cancellation: CancellationToken,
}

impl Default for SelectionLimits {
    fn default() -> Self {
        Self {
            time_limit_seconds: Some(1.0),
            max_work: 2_000_000_000,
            trace_limit: 128,
            exact_repair_size: 14,
            clique_exact: true,
            cancellation: CancellationToken::default(),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SelectionStopReason {
    Proved,
    /// The finite search ended without a proof or an exhausted limit.
    Completed,
    TimeLimit,
    WorkLimit,
    Cancelled,
}

impl SelectionStopReason {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Proved => "proved",
            Self::Completed => "completed",
            Self::TimeLimit => "time_limit",
            Self::WorkLimit => "work_limit",
            Self::Cancelled => "cancelled",
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct SelectionDiagnostics {
    pub work: u64,
    pub iterations: u64,
    pub feasibility_steps: u64,
    pub weight_increases: u64,
    pub perturbations: u64,
    pub exact_repairs: u64,
    pub exact_repair_improvements: u64,
    pub clique_nodes: u64,
    pub resyncs: u64,
    pub drift_corrections: u64,
    pub checked_candidates: u64,
    pub rejected_candidates: u64,
    pub start_evaluated: bool,
    pub start_feasible: bool,
    pub start_violation: Option<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct SelectionImprovement {
    pub source: &'static str,
    pub objective: f64,
    pub work: u64,
    pub elapsed_seconds: f64,
}

#[derive(Clone, Debug, PartialEq)]
pub struct SelectionResult {
    pub model_id: String,
    pub selected_ids: Option<Vec<u64>>,
    pub objective: Option<f64>,
    /// A proven bound in the original sense (clique mode), if any.
    pub bound: Option<f64>,
    pub first_solution_seconds: Option<f64>,
    pub elapsed_seconds: f64,
    pub stop_reason: SelectionStopReason,
    pub trace: Vec<SelectionImprovement>,
    pub diagnostics: SelectionDiagnostics,
}

impl SelectionResult {
    pub fn feasible(&self) -> bool {
        self.selected_ids.is_some()
    }
}

/// Time, work and cancellation shared by the searches.
pub(crate) struct Budget<'a> {
    pub(crate) limits: &'a SelectionLimits,
    pub(crate) start: Instant,
    pub(crate) work: u64,
    polls: u32,
    stopped: Option<SelectionStopReason>,
}

impl<'a> Budget<'a> {
    pub(crate) fn new(limits: &'a SelectionLimits) -> Self {
        Self {
            limits,
            start: Instant::now(),
            work: 0,
            polls: 0,
            stopped: None,
        }
    }

    pub(crate) fn elapsed(&self) -> f64 {
        self.start.elapsed().as_secs_f64()
    }

    /// Charge work; returns false once any limit is reached.
    pub(crate) fn tick(&mut self, work: u64) -> bool {
        if self.stopped.is_some() {
            return false;
        }
        self.work = self.work.saturating_add(work);
        if self.work >= self.limits.max_work {
            self.stopped = Some(SelectionStopReason::WorkLimit);
            return false;
        }
        self.polls = self.polls.wrapping_add(1);
        if self.polls % 16 == 0 {
            if self.limits.cancellation.is_cancelled() {
                self.stopped = Some(SelectionStopReason::Cancelled);
                return false;
            }
            if self
                .limits
                .time_limit_seconds
                .is_some_and(|limit| self.elapsed() >= limit)
            {
                self.stopped = Some(SelectionStopReason::TimeLimit);
                return false;
            }
        }
        true
    }

    pub(crate) fn stopped(&self) -> Option<SelectionStopReason> {
        self.stopped
    }

    pub(crate) fn stop(&mut self, reason: SelectionStopReason) {
        self.stopped.get_or_insert(reason);
    }
}

/// The incumbent, admitted only after the independent check.
pub(crate) struct Incumbent<'m> {
    model: &'m SelectionModel,
    pub(crate) x: Option<Vec<bool>>,
    /// Internal minimization value of the incumbent.
    pub(crate) value: f64,
    pub(crate) objective: f64,
    pub(crate) first: Option<f64>,
    pub(crate) trace: Vec<SelectionImprovement>,
}

impl<'m> Incumbent<'m> {
    pub(crate) fn new(model: &'m SelectionModel) -> Self {
        Self {
            model,
            x: None,
            value: f64::INFINITY,
            objective: f64::NAN,
            first: None,
            trace: Vec::new(),
        }
    }

    /// Admit `x` if it checks and strictly improves. Returns true if admitted.
    pub(crate) fn offer(
        &mut self,
        x: &[bool],
        source: &'static str,
        budget: &Budget<'_>,
        diagnostics: &mut SelectionDiagnostics,
    ) -> bool {
        diagnostics.checked_candidates += 1;
        let objective = match self.model.check(x) {
            Ok(objective) => objective,
            Err(_) => {
                diagnostics.rejected_candidates += 1;
                return false;
            }
        };
        let value = if self.model.data.maximize {
            -objective
        } else {
            objective
        };
        if self.x.is_some() && value >= self.value {
            return false;
        }
        let elapsed = budget.elapsed();
        self.first.get_or_insert(elapsed);
        if self.trace.len() < budget.limits.trace_limit {
            self.trace.push(SelectionImprovement {
                source,
                objective,
                work: budget.work,
                elapsed_seconds: elapsed,
            });
        }
        self.x = Some(x.to_vec());
        self.value = value;
        self.objective = objective;
        true
    }
}

/// SplitMix64 stream, local to one solve.
pub(crate) struct Random(u64);

impl Random {
    pub(crate) fn new(seed: u64) -> Self {
        Self(seed ^ 0x5851_f42d_4c95_7f2d)
    }

    pub(crate) fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ (z >> 31)
    }

    pub(crate) fn below(&mut self, n: usize) -> usize {
        if n <= 1 {
            return 0;
        }
        let n = n as u64;
        let threshold = n.wrapping_neg() % n;
        loop {
            let value = self.next();
            if value >= threshold {
                return (value % n) as usize;
            }
        }
    }
}

/// Search for a checked selection. `start` lists selected IDs; a feasible
/// start is never lost, an infeasible one only seeds the search.
pub fn solve_selection(
    model: &SelectionModel,
    start: Option<&[u64]>,
    limits: &SelectionLimits,
    seed: u64,
) -> Result<SelectionResult, SelectionError> {
    if limits
        .time_limit_seconds
        .is_some_and(|t| !t.is_finite() || t < 0.0)
    {
        return Err(invalid("time_limit_seconds must be finite and nonnegative"));
    }
    if limits.exact_repair_size > 20 || limits.trace_limit > 4096 {
        return Err(invalid(
            "exact_repair_size is at most 20 and trace_limit at most 4096",
        ));
    }
    let n = model.n();
    let mut budget = Budget::new(limits);
    let mut diagnostics = SelectionDiagnostics::default();
    let mut incumbent = Incumbent::new(model);
    let mut initial = vec![false; n];
    for (j, value) in initial.iter_mut().enumerate() {
        if let Some(fixed) = model.fixed(j) {
            *value = fixed;
        }
    }
    let mut seeded = false;
    if let Some(start) = start {
        diagnostics.start_evaluated = true;
        let position: std::collections::HashMap<u64, usize> = model
            .data
            .ids
            .iter()
            .enumerate()
            .map(|(j, &id)| (id, j))
            .collect();
        let mut x = vec![false; n];
        let mut unknown = None;
        for id in start {
            match position.get(id) {
                Some(&j) if !x[j] => x[j] = true,
                Some(_) => unknown = Some(format!("start repeats ID {id}")),
                None => unknown = Some(format!("start has unknown ID {id}")),
            }
        }
        match unknown {
            Some(reason) => diagnostics.start_violation = Some(reason),
            None => {
                match model.check(&x) {
                    Ok(_) => {
                        diagnostics.start_feasible = true;
                        incumbent.offer(&x, "start", &budget, &mut diagnostics);
                    }
                    Err(reason) => diagnostics.start_violation = Some(reason),
                }
                for (j, value) in x.iter_mut().enumerate() {
                    if let Some(fixed) = model.fixed(j) {
                        *value = fixed;
                    }
                }
                initial = x;
                seeded = true;
            }
        }
    }
    let mut random = Random::new(seed);
    let mut bound = None;
    let mut proved = false;
    if model.graph.is_some() {
        (proved, bound) = clique::solve(
            model,
            &initial,
            seeded,
            &mut budget,
            &mut random,
            &mut incumbent,
            &mut diagnostics,
        );
    } else if model.data.clique {
        (proved, bound) = sparse_clique::solve(
            model,
            &initial,
            seeded,
            &mut budget,
            &mut random,
            &mut incumbent,
            &mut diagnostics,
        );
    } else {
        search::run(
            model,
            initial,
            seeded,
            &mut budget,
            &mut random,
            &mut incumbent,
            &mut diagnostics,
        );
    }
    let stop_reason = if proved {
        SelectionStopReason::Proved
    } else {
        budget.stopped().unwrap_or(SelectionStopReason::Completed)
    };
    diagnostics.work = budget.work;
    let selected_ids = incumbent.x.as_ref().map(|x| {
        (0..n)
            .filter(|&j| x[j])
            .map(|j| model.data.ids[j])
            .collect::<Vec<_>>()
    });
    Ok(SelectionResult {
        model_id: model.data.model_id.clone(),
        objective: selected_ids.as_ref().map(|_| incumbent.objective),
        selected_ids,
        bound,
        first_solution_seconds: incumbent.first,
        elapsed_seconds: budget.elapsed(),
        stop_reason,
        trace: incumbent.trace,
        diagnostics,
    })
}

#[cfg(test)]
mod tests;
