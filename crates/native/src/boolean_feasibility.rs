//! Bounded Boolean feasibility trials for short integral binary rows.
use crate::Budget;
use lp_ip_craft::Model;
use std::time::{Duration, Instant};
use std::{cmp::Ordering, collections::BinaryHeap};

const MAX_COLUMNS: usize = 4096;
const MAX_ROW_WIDTH: usize = 8;
const MAX_CLAUSES: usize = 65_536;
const MAX_LEARNED_LITERALS: usize = 262_144;
const MAX_WORK: usize = 24_000_000;
const MAX_SECONDS: f64 = 2.;

type Lit = usize;
const NO_REASON: usize = usize::MAX;

struct Work<'a, 'b> {
    parent: &'a Budget<'b>,
    start: Instant,
    seconds: Duration,
    used: usize,
    checked: usize,
    limit: usize,
    #[cfg(feature = "work-budget")]
    metered: bool,
}

impl Work<'_, '_> {
    fn spend(&mut self, amount: usize) -> Option<()> {
        self.used += amount;
        if self.used > self.limit {
            return None;
        }
        #[cfg(feature = "work-budget")]
        if self.metered && !crate::work_budget::charge(crate::WorkKind::Propagation, amount as u64)
        {
            return None;
        }
        if self.used - self.checked >= 256 {
            self.checked = self.used;
            self.check()?;
        }
        Some(())
    }

    fn check(&self) -> Option<()> {
        if self.parent.stop().is_some() {
            return None;
        }
        #[cfg(feature = "work-budget")]
        if self.metered {
            return Some(());
        }
        (self.start.elapsed() < self.seconds).then_some(())
    }
}

#[derive(Default)]
pub(crate) struct Trial {
    pub point: Option<Vec<f64>>,
    pub outcome: &'static str,
    pub clauses: usize,
    pub decisions: usize,
    pub conflicts: usize,
    pub work: usize,
    pub seconds: f64,
}

fn integer(value: f64) -> Option<i64> {
    const LIMIT: f64 = (1_u64 << 45) as f64;
    (value.abs() <= LIMIT && value.fract() == 0.).then_some(value as i64)
}

fn covers(
    terms: &[(i64, Lit)],
    remaining: i64,
    prefix: &mut Vec<Lit>,
    clauses: &mut Vec<Vec<Lit>>,
    work: &mut Work<'_, '_>,
) -> Option<()> {
    for (i, &(weight, lit)) in terms.iter().enumerate() {
        work.spend(1)?;
        prefix.push(lit ^ 1);
        if weight > remaining {
            if clauses.len() == MAX_CLAUSES {
                return None;
            }
            clauses.push(prefix.clone());
        } else {
            covers(&terms[i + 1..], remaining - weight, prefix, clauses, work)?;
        }
        prefix.pop();
    }
    Some(())
}

fn encode(model: &Model, work: &mut Work<'_, '_>) -> Option<Option<Vec<Vec<Lit>>>> {
    if model.n() > MAX_COLUMNS {
        return Some(None);
    }
    let mut clauses = Vec::new();
    for j in 0..model.n() {
        work.spend(1)?;
        let l = model.variables().lower[j];
        let u = model.variables().upper[j];
        if !model.kinds()[j].is_integral() || !matches!((l, u), (0., 0.) | (0., 1.) | (1., 1.)) {
            return Some(None);
        }
        if l == u {
            clauses.push(vec![2 * j + usize::from(l == 0.)]);
        }
    }
    let matrix = model.matrix();
    let mut terms = Vec::with_capacity(MAX_ROW_WIDTH);
    let mut prefix = Vec::with_capacity(MAX_ROW_WIDTH);
    for i in 0..model.m() {
        work.spend(1)?;
        let range = matrix.pattern.indptr[i]..matrix.pattern.indptr[i + 1];
        let lower = model.rows().lower[i];
        let upper = model.rows().upper[i];
        for (sign, side) in [(1, upper), (-1, -lower)] {
            if !side.is_finite() {
                continue;
            }
            let Some(mut remaining) = integer(side.floor()) else {
                return Some(None);
            };
            terms.clear();
            for entry in range.clone() {
                work.spend(1)?;
                let Some(coefficient) = integer(matrix.values[entry]) else {
                    return Some(None);
                };
                let coefficient = coefficient * sign;
                if coefficient == 0 {
                    continue;
                }
                if terms.len() == MAX_ROW_WIDTH {
                    return Some(None);
                }
                remaining -= coefficient.min(0);
                terms.push((
                    coefficient.abs(),
                    2 * matrix.pattern.indices[entry] + usize::from(coefficient < 0),
                ));
            }
            if remaining < 0 {
                return Some(Some(vec![Vec::new()]));
            }
            if terms.iter().map(|(weight, _)| weight).sum::<i64>() > remaining {
                // Every prefix that first exceeds the side is a minimal cover
                // because its last selected term has the smallest weight.
                terms.sort_unstable_by(|a, b| b.0.cmp(&a.0).then(a.1.cmp(&b.1)));
                covers(&terms, remaining, &mut prefix, &mut clauses, work)?;
            }
        }
    }
    for clause in &mut clauses {
        clause.sort_unstable();
    }
    clauses.sort_unstable();
    clauses.dedup();
    Some(Some(clauses))
}

struct Search {
    clauses: Vec<Vec<Lit>>,
    watches: Vec<Vec<usize>>,
    values: Vec<Option<Lit>>,
    phase: Vec<Lit>,
    phase_hint_columns: usize,
    reason: Vec<usize>,
    level: Vec<usize>,
    activity: Vec<f64>,
    priority: Option<Priority>,
    learned_limit: usize,
    increment: f64,
    trail: Vec<Lit>,
    frames: Vec<usize>,
    pending: usize,
}

#[derive(Clone, Copy, PartialEq)]
struct Ranked {
    column: usize,
    score: f64,
}
impl Eq for Ranked {}
impl Ord for Ranked {
    fn cmp(&self, other: &Self) -> Ordering {
        self.score
            .total_cmp(&other.score)
            .then_with(|| other.column.cmp(&self.column))
    }
}
impl PartialOrd for Ranked {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

struct Priority {
    heap: BinaryHeap<Ranked>,
    queued: Vec<Option<f64>>,
}

impl Priority {
    fn new(n: usize) -> Self {
        Self {
            heap: BinaryHeap::new(),
            queued: vec![None; n],
        }
    }
    fn update(&mut self, column: usize, score: f64) {
        if self.queued[column] != Some(score) {
            self.queued[column] = Some(score);
            self.heap.push(Ranked { column, score });
        }
    }
    fn reset(&mut self, scores: &[f64], values: &[Option<Lit>]) {
        self.heap.clear();
        self.queued.fill(None);
        for (j, (&score, value)) in scores.iter().zip(values).enumerate() {
            if value.is_none() {
                self.update(j, score);
            }
        }
    }
    fn pick(&mut self, values: &[Option<Lit>], work: &mut Work<'_, '_>) -> Option<Option<usize>> {
        while let Some(Ranked { column, score }) = self.heap.pop() {
            work.spend(1)?;
            if self.queued[column] == Some(score) {
                self.queued[column] = None;
                if values[column].is_none() {
                    return Some(Some(column));
                }
            }
        }
        Some(None)
    }
}

impl Search {
    fn new(n: usize) -> Self {
        Self {
            clauses: Vec::new(),
            watches: vec![Vec::new(); 2 * n],
            values: vec![None; n],
            phase: (0..n).map(|j| 2 * j + 1).collect(),
            phase_hint_columns: 0,
            reason: vec![NO_REASON; n],
            level: vec![0; n],
            activity: vec![0.; n],
            priority: None,
            learned_limit: MAX_LEARNED_LITERALS,
            increment: 1.,
            trail: Vec::new(),
            frames: Vec::new(),
            pending: 0,
        }
    }

    fn add(&mut self, clause: Vec<Lit>) -> usize {
        let id = self.clauses.len();
        if clause.len() > 1 {
            self.watches[clause[0]].push(id);
            self.watches[clause[1]].push(id);
        }
        self.clauses.push(clause);
        id
    }

    fn assign(&mut self, lit: Lit, reason: usize) -> bool {
        let j = lit / 2;
        if let Some(value) = self.values[j] {
            return value == lit;
        }
        self.values[j] = Some(lit);
        self.phase[j] = lit;
        self.reason[j] = reason;
        self.level[j] = self.frames.len();
        self.trail.push(lit);
        true
    }

    fn propagate(&mut self, work: &mut Work<'_, '_>) -> Option<Option<usize>> {
        while let Some(&next) = self.trail.get(self.pending) {
            self.pending += 1;
            let lit = next ^ 1;
            let mut i = 0;
            while i < self.watches[lit].len() {
                work.spend(1)?;
                let id = self.watches[lit][i];
                let clause = &mut self.clauses[id];
                if clause[0] == lit {
                    clause.swap(0, 1);
                }
                let other = clause[0];
                debug_assert_eq!(clause[1], lit);
                if self.values[other / 2] != Some(other) {
                    let mut replacement = None;
                    for (k, &candidate) in clause.iter().enumerate().skip(2) {
                        work.spend(1)?;
                        if self.values[candidate / 2] != Some(candidate ^ 1) {
                            replacement = Some((k, candidate));
                            break;
                        }
                    }
                    if let Some((k, candidate)) = replacement {
                        clause.swap(1, k);
                        self.watches[lit].swap_remove(i);
                        self.watches[candidate].push(id);
                        continue;
                    }
                    if !self.assign(other, id) {
                        return Some(Some(id));
                    }
                }
                i += 1;
            }
        }
        Some(None)
    }

    fn backtrack(&mut self, level: usize) {
        if self.frames.len() <= level {
            return;
        }
        let first = self.frames[level];
        for lit in self.trail.drain(first..) {
            let j = lit / 2;
            self.values[j] = None;
            if let Some(priority) = &mut self.priority {
                priority.update(j, self.activity[j]);
            }
        }
        self.frames.truncate(level);
        self.pending = self.pending.min(first);
    }

    fn learn(&mut self, mut id: usize, work: &mut Work<'_, '_>) -> Option<(Vec<Lit>, usize)> {
        let mut learned = vec![0];
        let mut seen = vec![false; self.values.len()];
        let mut remaining = 0;
        let mut position = self.trail.len();
        let mut resolved = None;
        loop {
            for &lit in &self.clauses[id] {
                work.spend(1)?;
                let j = lit / 2;
                if resolved == Some(j) || seen[j] || self.level[j] == 0 {
                    continue;
                }
                seen[j] = true;
                self.activity[j] += self.increment;
                if let Some(priority) = &mut self.priority {
                    priority.update(j, self.activity[j]);
                }
                if self.level[j] == self.frames.len() {
                    remaining += 1;
                } else {
                    learned.push(lit);
                }
            }
            let pivot = loop {
                work.spend(1)?;
                position -= 1;
                let lit = self.trail[position];
                if seen[lit / 2] {
                    break lit;
                }
            };
            remaining -= 1;
            if remaining == 0 {
                learned[0] = pivot ^ 1;
                break;
            }
            resolved = Some(pivot / 2);
            id = self.reason[pivot / 2];
            debug_assert_ne!(id, NO_REASON);
        }
        self.increment /= 0.95;
        if self.increment > 1e100 {
            self.increment *= 1e-100;
            for value in &mut self.activity {
                *value *= 1e-100;
            }
            if let Some(priority) = &mut self.priority {
                priority.reset(&self.activity, &self.values);
            }
        }
        let target = if let Some((i, &lit)) = learned
            .iter()
            .enumerate()
            .skip(1)
            .max_by_key(|(_, lit)| self.level[**lit / 2])
        {
            learned.swap(1, i);
            self.level[lit / 2]
        } else {
            0
        };
        Some((learned, target))
    }

    fn run(
        &mut self,
        clauses: Vec<Vec<Lit>>,
        work: &mut Work<'_, '_>,
        trial: &mut Trial,
    ) -> Option<Option<Vec<f64>>> {
        let mut positive = vec![0_u32; self.values.len()];
        let mut negative = positive.clone();
        for clause in clauses {
            work.spend(clause.len() + 1)?;
            for &lit in &clause {
                let weights = if lit & 1 == 0 {
                    &mut positive
                } else {
                    &mut negative
                };
                weights[lit / 2] += 1;
            }
            let unit = clause.first().copied().filter(|_| clause.len() == 1);
            if clause.is_empty() {
                return Some(None);
            }
            let id = self.add(clause);
            if unit.is_some_and(|lit| !self.assign(lit, id)) {
                return Some(None);
            }
        }
        for (j, (&up, &down)) in positive.iter().zip(&negative).enumerate() {
            self.activity[j] = f64::from(up + down).ln_1p();
            if self.values[j].is_none() && j >= self.phase_hint_columns {
                self.phase[j] = 2 * j + usize::from(down >= up);
            }
        }
        if let Some(priority) = &mut self.priority {
            priority.reset(&self.activity, &self.values);
        }
        let mut restart_interval = 64;
        let mut next_restart = restart_interval;
        let mut learned_literals = 0;
        loop {
            if let Some(conflict) = self.propagate(work)? {
                trial.conflicts += 1;
                if self.frames.is_empty() {
                    return Some(None);
                }
                let (learned, target) = self.learn(conflict, work)?;
                learned_literals += learned.len();
                if learned_literals > self.learned_limit {
                    return None;
                }
                self.backtrack(target);
                let lit = learned[0];
                let id = self.add(learned);
                if !self.assign(lit, id) {
                    return None;
                }
                continue;
            }
            if trial.conflicts >= next_restart {
                self.backtrack(0);
                restart_interval = (restart_interval * 3 / 2).min(1024);
                next_restart += restart_interval;
            }
            let best = if let Some(priority) = &mut self.priority {
                priority.pick(&self.values, work)?
            } else {
                work.spend(self.values.len())?;
                let mut best = None;
                for (j, value) in self.values.iter().enumerate() {
                    if value.is_none() && best.is_none_or(|i| self.activity[j] > self.activity[i]) {
                        best = Some(j);
                    }
                }
                best
            };
            let Some(j) = best else {
                return Some(Some(
                    self.phase
                        .iter()
                        .map(|lit| f64::from((lit & 1) == 0))
                        .collect(),
                ));
            };
            trial.decisions += 1;
            self.frames.push(self.trail.len());
            self.assign(self.phase[j], NO_REASON);
        }
    }
}

pub(crate) fn find(model: &Model, parent: &Budget<'_>) -> Trial {
    let seconds = parent
        .settings
        .time_limit_seconds
        .map_or(MAX_SECONDS, |cap| {
            ((cap - parent.start.elapsed().as_secs_f64()).max(0.) / 5.).min(MAX_SECONDS)
        });
    let mut work = Work {
        parent,
        start: Instant::now(),
        seconds: Duration::from_secs_f64(seconds),
        used: 0,
        checked: 0,
        limit: MAX_WORK,
        #[cfg(feature = "work-budget")]
        metered: crate::work_budget::active(),
    };
    let mut trial = Trial {
        outcome: "budget",
        ..Trial::default()
    };
    if work.check().is_some() {
        match encode(model, &mut work) {
            Some(None) => trial.outcome = "ineligible",
            Some(Some(clauses)) => {
                trial.clauses = clauses.len();
                if let Some(result) = Search::new(model.n()).run(clauses, &mut work, &mut trial) {
                    trial.outcome = if result.is_some() {
                        "candidate"
                    } else {
                        "no_assignment"
                    };
                    trial.point = result;
                }
            }
            None => (),
        }
    }
    trial.work = work.used;
    trial.seconds = work.start.elapsed().as_secs_f64();
    trial
}

const MAX_REPAIR_COLUMNS: usize = 32_768;
const MAX_REPAIR_CLAUSES: usize = 131_072;
const REPAIR_WORK: usize = 320_000_000;
const NEVER: Lit = usize::MAX;
const ALWAYS: Lit = NEVER ^ 1;

fn append_clause(clauses: &mut Vec<Vec<Lit>>, lits: &[Lit], work: &mut Work<'_, '_>) -> Option<()> {
    work.spend(lits.len() + 1)?;
    if lits.contains(&ALWAYS) {
        return Some(());
    }
    if clauses.len() == MAX_REPAIR_CLAUSES {
        return None;
    }
    clauses.push(lits.iter().copied().filter(|&lit| lit != NEVER).collect());
    Some(())
}

/// A unary prefix counter. Only the smaller of the two equivalent threshold
/// counts is represented. Each counter bit means at least k preceding inputs
/// are true, so the final bit can be constrained in either direction.
fn cardinality(
    terms: &mut [Lit],
    cap: usize,
    columns: &mut usize,
    clauses: &mut Vec<Vec<Lit>>,
    work: &mut Work<'_, '_>,
) -> Option<()> {
    if cap == 0 {
        for &lit in terms.iter() {
            append_clause(clauses, &[lit ^ 1], work)?;
        }
        return Some(());
    }
    if cap + 1 == terms.len() {
        let clause = terms.iter().map(|lit| lit ^ 1).collect::<Vec<_>>();
        return append_clause(clauses, &clause, work);
    }
    if cap == 1 && terms.len() <= 12 {
        for (i, &lit) in terms.iter().enumerate() {
            for &other in &terms[i + 1..] {
                append_clause(clauses, &[lit ^ 1, other ^ 1], work)?;
            }
        }
        return Some(());
    }
    let threshold = (cap + 1).min(terms.len() - cap);
    let complement = cap + 1 > terms.len() - cap;
    if complement {
        for lit in terms.iter_mut() {
            *lit ^= 1;
        }
    }
    let prefix = counter(terms, threshold, columns, clauses, work)?;
    let terminal = prefix[threshold - 1] ^ usize::from(!complement);
    append_clause(clauses, &[terminal], work)
}

fn counter(
    terms: &[Lit],
    threshold: usize,
    columns: &mut usize,
    clauses: &mut Vec<Vec<Lit>>,
    work: &mut Work<'_, '_>,
) -> Option<Vec<Lit>> {
    let mut prefix = vec![NEVER; threshold];
    for (i, &lit) in terms.iter().enumerate() {
        for k in (0..threshold.min(i + 1)).rev() {
            if *columns == MAX_REPAIR_COLUMNS {
                return None;
            }
            let q = 2 * *columns;
            *columns += 1;
            let prior = prefix[k];
            let smaller = if k == 0 { ALWAYS } else { prefix[k - 1] };
            append_clause(clauses, &[prior ^ 1, q], work)?;
            append_clause(clauses, &[smaller ^ 1, lit ^ 1, q], work)?;
            append_clause(clauses, &[q ^ 1, prior, smaller], work)?;
            append_clause(clauses, &[q ^ 1, prior, lit], work)?;
            prefix[k] = q;
        }
    }
    Some(prefix)
}

fn unit_rows(model: &Model, work: &mut Work<'_, '_>) -> Option<(Vec<Vec<Lit>>, usize)> {
    if model.n() > MAX_COLUMNS {
        return None;
    }
    let mut clauses = Vec::new();
    let mut columns = model.n();
    for j in 0..model.n() {
        let bounds = (model.variables().lower[j], model.variables().upper[j]);
        if !model.kinds()[j].is_integral() || !matches!(bounds, (0., 0.) | (0., 1.) | (1., 1.)) {
            return None;
        }
        if bounds.0 == bounds.1 {
            append_clause(&mut clauses, &[2 * j + usize::from(bounds.0 == 0.)], work)?;
        }
    }
    let matrix = model.matrix();
    let mut terms = Vec::new();
    for i in 0..model.m() {
        let range = matrix.pattern.indptr[i]..matrix.pattern.indptr[i + 1];
        let lower = model.rows().lower[i];
        let upper = model.rows().upper[i];
        let equal = lower.is_finite() && lower == upper;
        for (sign, side) in [(1., upper), (-1., -lower)] {
            if !side.is_finite() {
                continue;
            }
            let mut cap = integer(side.floor())?;
            terms.clear();
            for k in range.clone() {
                work.spend(1)?;
                let coefficient = sign * matrix.values[k];
                let j = matrix.pattern.indices[k];
                if coefficient == 0. {
                    continue;
                }
                if coefficient.abs() != 1. {
                    return None;
                }
                let bound = model.variables().lower[j];
                if bound == model.variables().upper[j] {
                    cap -= (coefficient * bound) as i64;
                } else {
                    let negative = coefficient < 0.;
                    cap += i64::from(negative);
                    terms.push(2 * j + usize::from(negative));
                }
            }
            if cap < 0 {
                return Some((vec![Vec::new()], columns));
            }
            if equal {
                let count = cap as usize;
                if count > terms.len() {
                    return Some((vec![Vec::new()], columns));
                }
                if count > terms.len() / 2 {
                    for lit in &mut terms {
                        *lit ^= 1;
                    }
                }
                let count = count.min(terms.len() - count);
                if count <= 1 {
                    cardinality(&mut terms, count, &mut columns, &mut clauses, work)?;
                    if count == 1 {
                        append_clause(&mut clauses, &terms, work)?;
                    }
                } else {
                    let result = counter(&terms, count + 1, &mut columns, &mut clauses, work)?;
                    append_clause(&mut clauses, &[result[count - 1]], work)?;
                    append_clause(&mut clauses, &[result[count] ^ 1], work)?;
                }
                break;
            }
            if (cap as usize) < terms.len() {
                cardinality(&mut terms, cap as usize, &mut columns, &mut clauses, work)?;
            }
        }
    }
    Some((clauses, columns))
}

/// Repair a rounded pump point using unit-coefficient cardinality rows.
/// The returned assignment contains only original columns. The caller must
/// check the point before publishing it, and no search bound is returned.
pub(crate) fn repair_cardinality(model: &Model, seed: &[f64], budget: &Budget<'_>) -> Trial {
    let seconds = budget.settings.time_limit_seconds.map_or(4., |cap| {
        (cap - budget.start.elapsed().as_secs_f64()).clamp(0., 4.)
    });
    let mut work = Work {
        parent: budget,
        start: Instant::now(),
        seconds: Duration::from_secs_f64(seconds),
        used: 0,
        checked: 0,
        limit: REPAIR_WORK,
        #[cfg(feature = "work-budget")]
        metered: crate::work_budget::active(),
    };
    let mut trial = Trial {
        outcome: "budget_or_ineligible",
        ..Trial::default()
    };
    if let Some((clauses, columns)) = work.check().and_then(|_| unit_rows(model, &mut work)) {
        trial.clauses = clauses.len();
        trial.outcome = "budget";
        let mut search = Search::new(columns);
        search.priority = Some(Priority::new(columns));
        search.learned_limit = 4_194_304;
        search.phase_hint_columns = seed.len().min(model.n());
        for (j, &x) in seed.iter().take(model.n()).enumerate() {
            search.phase[j] = 2 * j + usize::from(x < 0.5);
        }
        if let Some(result) = search.run(clauses, &mut work, &mut trial) {
            trial.outcome = if result.is_some() {
                "candidate"
            } else {
                "no_assignment"
            };
            trial.point = result.map(|mut point| {
                point.truncate(model.n());
                point
            });
        }
    }
    trial.work = work.used;
    trial.seconds = work.start.elapsed().as_secs_f64();
    trial
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{NativeOptions, NativeSolver};
    use lp_ip_craft::{
        Bounds, CancellationToken, CsrMatrix, LpIpSolver, ModelData, Options, Sense, StartStatus,
        Status, VariableKind, evaluate,
    };

    fn model(matrix: CsrMatrix, rows: Bounds) -> Model {
        let n = matrix.pattern.cols;
        Model::new(ModelData {
            sense: Sense::Minimize,
            objective: vec![0.; n],
            objective_offset: 7.,
            variables: Bounds::new(vec![0.; n], vec![1.; n]),
            kinds: vec![VariableKind::Binary; n],
            matrix,
            rows,
        })
        .unwrap()
    }

    #[test]
    fn cardinality_repair_respects_both_sides_and_fixed_columns() {
        let coefficients = [1., -1., 1., 1., -1., 1., -1., 1., 1.];
        let mut data = model(
            CsrMatrix::from_dense(1, coefficients.len(), &coefficients).unwrap(),
            Bounds::fixed(vec![3.]),
        )
        .data()
        .clone();
        data.variables.upper[0] = 0.;
        data.variables.lower[1] = 1.;
        let fixed = Model::new(data).unwrap();
        let cancel = CancellationToken::default();
        let options = NativeOptions::default();
        let budget = Budget {
            start: Instant::now(),
            settings: &options,
            cancel: &cancel,
            pivots: 0,
        };
        let seed = vec![0.; fixed.n()];
        let point = repair_cardinality(&fixed, &seed, &budget).point.unwrap();
        assert!(
            evaluate(&fixed, &point, &Options::default().tolerances)
                .unwrap()
                .feasible_candidate
        );
        assert_eq!(point.len(), fixed.n());
    }

    #[test]
    fn clause_encoding_matches_exact_weighted_row_sides() {
        let model = model(
            CsrMatrix::from_dense(2, 5, &[2., -3., 1., 0., 4., -1., 2., 4., -3., 1.]).unwrap(),
            Bounds::new(vec![-0.75, 0.5], vec![3.25, 4.5]),
        );
        let parent = Budget {
            start: Instant::now(),
            settings: &NativeOptions::default(),
            cancel: &CancellationToken::default(),
            pivots: 0,
        };
        let mut work = Work {
            parent: &parent,
            start: Instant::now(),
            seconds: Duration::from_secs(2),
            used: 0,
            checked: 0,
            limit: MAX_WORK,
            #[cfg(feature = "work-budget")]
            metered: false,
        };
        let clauses = encode(&model, &mut work).unwrap().unwrap();
        for assignment in 0..32 {
            let point = (0..5)
                .map(|j| f64::from((assignment >> j) & 1 != 0))
                .collect::<Vec<_>>();
            let satisfied = clauses.iter().all(|clause| {
                clause
                    .iter()
                    .any(|&lit| (((assignment >> (lit / 2)) ^ lit) & 1) != 0)
            });
            assert_eq!(
                satisfied,
                evaluate(&model, &point, &Options::default().tolerances)
                    .unwrap()
                    .feasible_candidate
            );
        }
    }

    #[test]
    fn conflict_learning_matches_exhaustive_boolean_search() {
        let parent = Budget {
            start: Instant::now(),
            settings: &NativeOptions::default(),
            cancel: &CancellationToken::default(),
            pivots: 0,
        };
        let mut random = 17_u64;
        let mut next = || {
            random = random.wrapping_mul(6364136223846793005).wrapping_add(1);
            (random >> 32) as usize
        };
        for i in 0..128 {
            let mut clauses = Vec::new();
            for _ in 0..(16 + i % 23) {
                let mut selected = [false; 6];
                let mut clause = Vec::new();
                while clause.len() < 3 {
                    let lit = next() % 12;
                    if !selected[lit / 2] {
                        selected[lit / 2] = true;
                        clause.push(lit);
                    }
                }
                clauses.push(clause);
            }
            let satisfies = |point: &[f64]| {
                clauses.iter().all(|clause| {
                    clause
                        .iter()
                        .any(|&lit| (point[lit / 2] == 1.) == (lit & 1 == 0))
                })
            };
            let exists = (0..64).any(|mask| {
                let point = std::array::from_fn::<_, 6, _>(|j| f64::from((mask >> j) & 1));
                satisfies(&point)
            });
            let mut work = Work {
                parent: &parent,
                start: Instant::now(),
                seconds: Duration::from_secs(2),
                used: 0,
                checked: 0,
                limit: MAX_WORK,
                #[cfg(feature = "work-budget")]
                metered: false,
            };
            let assignment = Search::new(6)
                .run(clauses.clone(), &mut work, &mut Trial::default())
                .unwrap();
            assert_eq!(assignment.is_some(), exists);
            assert!(assignment.as_deref().is_none_or(satisfies));
        }
    }

    #[test]
    fn the_native_solver_owns_optimality_and_infeasibility() {
        let settings = NativeOptions {
            boolean_feasibility: true,
            decompose: false,
            ..NativeOptions::default()
        };
        let options = Options::default();
        let cancel = CancellationToken::default();
        let valid = model(
            CsrMatrix::from_dense(1, 2, &[1., 1.]).unwrap(),
            Bounds::fixed(vec![1.]),
        );
        let invalid = model(
            CsrMatrix::from_dense(2, 1, &[1., 1.]).unwrap(),
            Bounds::fixed(vec![0., 1.]),
        );
        for (model, status, outcome) in [
            (&valid, Status::Optimal, "accepted"),
            (&invalid, Status::Infeasible, "no_assignment"),
        ] {
            let result = NativeSolver::new(settings.clone())
                .solve(model, &options, None, &cancel)
                .unwrap();
            assert_eq!(result.status, status);
            assert_eq!(result.backend.start_status, StartStatus::NotProvided);
            assert!(result.backend.effective_options.iter().any(|(key, value)| {
                key == "diagnostics.boolean_feasibility.outcome" && value == outcome
            }));
        }
        cancel.cancel();
        let result = NativeSolver::new(settings)
            .solve(&valid, &options, None, &cancel)
            .unwrap();
        assert_eq!(result.status, Status::Cancelled);
        assert!(result.candidate.is_none());
    }
}
