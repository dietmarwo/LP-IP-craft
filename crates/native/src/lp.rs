//! Bounded-variable dual revised simplex for LPs and branch-and-bound nodes.
//!
//! Internal form: `Ã x̃ − r̃ = 0` with `l ≤ (x̃, r̃) ≤ u`. Here `Ã = R A S`
//! is the kept submatrix equilibrated by powers of two, `x̃ = S⁻¹ x` are the
//! scaled structural variables and `r̃ = R (A x)` the scaled row activities
//! ("logicals", basis column `−e_i`); root-fixed columns that presolve drops
//! shift the row bounds instead. The objective `σ c`
//! (`σ = −1` for maximization) becomes `σ c S / C`. Powers of two keep bounds
//! and nonbasic values exact, so every nonbasic variable sits exactly on an
//! original bound. Variable bounds are never rows: branching changes bounds
//! in place and keeps the factorized basis.
//!
//! Each dual simplex iteration chooses a primal infeasible basic variable by
//! dual steepest edge, computes its tableau row from `ρ = B⁻ᵀ e_r` with the
//! row-wise matrix, and chooses the entering variable with a bound-flipping
//! ratio test and Harris tolerances. Dual infeasibility on columns without a
//! finite box is removed by an auxiliary phase 1 (bounds replaced by
//! `{0}`, `[0, 1]`, `[−1, 0]` or `[−1, 1]`). Cost perturbation is switched on
//! after a run of degenerate steps, or on an eligible cold start if requested,
//! and removed before optimality is declared.
//! Optima are declared on primal and dual values recomputed from scratch
//! (after a refactorization for cold solves); callers check them again.

#[cfg(feature = "simplex-ab")]
mod simplex_ab;
use crate::Budget;
use crate::lu::{FactorError, Lu};
use lp_ip_craft::{Duals, Error, Model, Result, Sense, Status};

/// Entries of `ρ` at or below this magnitude are skipped in the pivot row.
const DROP: f64 = 1e-14;
const NIL: usize = usize::MAX;
/// Degenerate (zero dual step) iterations before costs are perturbed.
const DEGENERATE_STREAK: usize = 25;
/// Smallest steepest-edge weight kept after an update.
const MIN_WEIGHT: f64 = 1e-6;
const PRICE_BLOCK: usize = 64;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum State {
    Basic,
    Lower,
    Upper,
    /// Nonbasic free variable at zero.
    Zero,
}

/// Kernel controls derived from the solver options.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Controls {
    pub threads: usize,
    pub pivot_tolerance: f64,
    pub refactor_interval: usize,
    pub basis_restore_update_limit: usize,
    pub adaptive_refactor: bool,
    pub basis_update: crate::BasisUpdate,
    pub factor_pivot_search: usize,
    pub factor_ordering: crate::FactorOrdering,
    pub max_factor_entries: usize,
    pub factor_replay: bool,
    pub adaptive_pricing: bool,
    pub seeded_ftran_limit: usize,
    pub seeded_update_solve_limit: usize,
    pub cold_start_perturbation: bool,
    pub devex: bool,
    pub steepest_edge: bool,
    /// Primal tolerance target in original units.
    pub feasibility: f64,
    /// Dual tolerance target in original units (already objective-scaled).
    pub dual: f64,
}

/// Counters accumulated over the lifetime of one LP.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct Stats {
    pub peak_entries: usize,
    pub refactors: u64,
    pub phase_one_pivots: u64,
    pub phase_one_cost_carries: u64,
    pub degenerate_pivots: u64,
    pub weight_resets: u64,
    pub row_pricings: u64,
    pub column_pricings: u64,
    pub replayed_pivots: u64,
    pub updates: u64,
    pub ft_updates: u64,
    pub bound_flips: u64,
    pub repairs: u64,
    pub restores: u64,
    pub warm_restores: u64,
    pub perturbations: u64,
    /// Entering columns whose cost was shifted to make their reduced cost zero.
    pub cost_shifts: u64,
}

/// A basis with nonbasic states and steepest-edge weights.
pub(crate) struct Basis {
    id: u64,
    basic: Vec<usize>,
    state: Vec<State>,
    weight: Vec<f64>,
}

impl Basis {
    pub fn bytes(&self) -> usize {
        self.state.len() * std::mem::size_of::<State>()
            + self.basic.len() * (std::mem::size_of::<usize>() + std::mem::size_of::<f64>())
    }
}

#[derive(Clone, Copy)]
struct Candidate {
    j: usize,
    /// Pivot row entry with the sign of the leaving direction applied.
    a: f64,
    ratio: f64,
    harris: f64,
}

enum Outcome {
    Optimal,
    Infeasible,
    Restart,
    Stopped(Status),
    Failure,
}

/// The LP's prices and approximate objective are only screening hints.
/// The cutoff is verified on the current, original-coordinate box.
struct Cutoff<'a> {
    model: &'a Model,
    bounds: &'a lp_ip_craft::Bounds,
    upper: f64,
    constant: f64,
    interval: u64,
    lattice: bool,
    verified: Option<f64>,
}

pub(crate) struct Lp {
    execution: crate::parallel::Execution,
    n: usize,
    m: usize,
    rows: Vec<usize>,
    /// Model column of each LP column, and LP column (or `NIL`) of each
    /// model column; dropped columns are fixed at `fixed`.
    cols: Vec<usize>,
    col_of: Vec<usize>,
    fixed: Vec<f64>,
    col_start: Vec<usize>,
    col_index: Vec<usize>,
    col_value: Vec<f64>,
    row_start: Vec<usize>,
    row_index: Vec<usize>,
    row_value: Vec<f64>,
    col_scale: Vec<f64>,
    row_scale: Vec<f64>,
    /// Contribution of dropped fixed columns to each LP row.
    shift: Vec<f64>,
    cost_scale: f64,
    sign: f64,
    cost0: Vec<f64>,
    cost: Vec<f64>,
    lower: Vec<f64>,
    upper: Vec<f64>,
    ptol: Vec<f64>,
    dtol: Vec<f64>,
    basic: Vec<usize>,
    state: Vec<State>,
    x: Vec<f64>,
    d: Vec<f64>,
    pi: Vec<f64>,
    weight: Vec<f64>,
    price_dirty: Vec<bool>,
    price_score: Vec<f64>,
    price_row: Vec<Option<usize>>,
    lu: Option<Lu>,
    factor_workspace: crate::active::FactorWorkspace,
    rho: Vec<f64>,
    rho_index: Vec<usize>,
    column: Vec<f64>,
    column_index: Vec<usize>,
    tau: Vec<f64>,
    work: Vec<f64>,
    alpha: Vec<f64>,
    marked: Vec<bool>,
    touched: Vec<usize>,
    candidates: Vec<Candidate>,
    flips: Vec<usize>,
    controls: Controls,
    perturbed: bool,
    primal_stale: bool,
    dual_stale: bool,
    fresh_optimum: bool,
    seed: u64,
    next_id: u64,
    basis_id: Option<u64>,
    ray: Option<Vec<f64>>,
    recession: Option<Vec<f64>>,
    iteration_guard: u64,
    #[cfg(test)]
    cancel_after_pivot: bool,
    #[cfg(feature = "simplex-ab")]
    reference: Option<Box<dyn crate::simplex_ab::Engine>>,
    #[cfg(feature = "simplex-ab")]
    reference_polish: bool,
    #[cfg(feature = "simplex-ab")]
    reference_changes: Option<Vec<usize>>,
    pub stats: Stats,
}

fn pow2(v: f64) -> f64 {
    let e = v.log2().round().clamp(-60.0, 60.0) as i32;
    2f64.powi(e)
}

impl Lp {
    /// Checks the basis ordering before using retained factors. The pricing
    /// scratch arrays can mark the current basic columns without allocating.
    /// Structural columns and rows of this working LP.
    pub(crate) fn dimensions(&self) -> (usize, usize) {
        (self.n, self.m)
    }

    pub(crate) fn session_basis_valid(&mut self) -> bool {
        if self.lu.is_none() || self.basic.len() != self.m {
            return false;
        }
        for j in self.touched.drain(..) {
            self.alpha[j] = 0.0;
            self.marked[j] = false;
        }
        let mut marked = 0;
        for &j in &self.basic {
            if self.state.get(j) != Some(&State::Basic) || self.marked[j] {
                break;
            }
            self.marked[j] = true;
            marked += 1;
        }
        for &j in &self.basic[..marked] {
            self.marked[j] = false;
        }
        marked == self.m && self.state.iter().filter(|&&s| s == State::Basic).count() == self.m
    }

    #[cfg(test)]
    pub(crate) fn corrupt_session_basis(&mut self) {
        self.basic[0] = self.n + self.m;
    }

    #[cfg(test)]
    pub(crate) fn corrupt_session_cost(&mut self) {
        self.cost0[0] = -self.cost0[0];
        self.cost.clone_from(&self.cost0);
        self.dual_stale = true;
    }

    #[cfg(test)]
    pub(crate) fn cancel_after_session_pivot(&mut self) {
        self.cancel_after_pivot = true;
    }

    /// Synchronizes a full-size LP after bound changes or append-only edits.
    /// Existing row and column scales stay fixed so every basis column is
    /// numerically identical across the edit.
    pub(crate) fn sync_session_model(
        &mut self,
        model: &Model,
        dual_tolerance: f64,
        objective_changed: bool,
    ) -> Result<()> {
        debug_assert_eq!(model.m(), self.m);
        debug_assert!(self.n <= model.n());
        debug_assert!(self.cols.iter().copied().eq(0..self.n));
        debug_assert!(self.rows.iter().copied().eq(0..self.m));
        let appended = model.n() - self.n;
        if appended > 0 {
            self.append_session_columns(model)?;
        }
        let bounds = model.variables();
        self.set_bounds(&bounds.lower, &bounds.upper)?;
        for k in 0..self.m {
            self.set_row_bounds(k, model.rows().lower[k], model.rows().upper[k])?;
        }
        if objective_changed || appended > 0 {
            for (j, &cost) in model.objective().iter().enumerate() {
                self.cost0[j] = self.sign * cost * self.col_scale[j];
            }
            let largest = self.cost0.iter().fold(0.0_f64, |s, v| s.max(v.abs()));
            if !largest.is_finite() {
                return Err(Error::Unsupported("objective scaling overflow".into()));
            }
            self.cost_scale = if largest == 0.0 { 1.0 } else { pow2(largest) };
            for cost in &mut self.cost0 {
                *cost /= self.cost_scale;
            }
            self.controls.dual = dual_tolerance;
            let dual = 0.1 * dual_tolerance;
            for (j, &s) in self.col_scale.iter().enumerate() {
                self.dtol[j] = (dual * s / self.cost_scale).clamp(1e-12, 1e-7);
            }
            for (k, &r) in self.row_scale.iter().enumerate() {
                self.dtol[self.n + k] = (dual / (self.cost_scale * r)).clamp(1e-12, 1e-7);
            }
            self.cost.clone_from(&self.cost0);
            self.perturbed = false;
            self.dual_stale = true;
            self.price_dirty.fill(true);
        }
        Ok(())
    }

    /// The dimension of the row-space factorization is unchanged. Structural
    /// columns are inserted before logical variables, which are relabelled
    /// throughout the basis without changing the basis position of any column.
    fn append_session_columns(&mut self, model: &Model) -> Result<()> {
        let old_n = self.n;
        let n = model.n();
        let count = n - old_n;
        let a = model.matrix();
        let mut columns = vec![Vec::new(); count];
        for (k, offset) in a.pattern.indptr.windows(2).enumerate() {
            let first =
                offset[0] + a.pattern.indices[offset[0]..offset[1]].partition_point(|&j| j < old_n);
            for e in first..offset[1] {
                let value = a.values[e];
                if value != 0.0 {
                    columns[a.pattern.indices[e] - old_n].push((k, value));
                }
            }
        }

        let feasibility = 0.1 * self.controls.feasibility;
        let mut ptol = Vec::with_capacity(count);
        for entries in &columns {
            let largest = entries.iter().fold(0.0_f64, |largest, &(k, v)| {
                largest.max(v.abs() * self.row_scale[k])
            });
            let scale = if largest == 0.0 {
                1.0
            } else {
                pow2(1.0 / largest)
            };
            self.col_scale.push(scale);
            ptol.push((feasibility / scale).clamp(1e-12, 1e-7));
            for &(k, v) in entries {
                let value = v * (self.row_scale[k] * scale);
                if !value.is_finite() || value == 0.0 {
                    return Err(Error::Unsupported(
                        "appended matrix scaling out of range".into(),
                    ));
                }
                self.col_index.push(k);
                self.col_value.push(value);
            }
            self.col_start.push(self.col_index.len());
        }
        let (row_start, row_index, row_value) =
            row_storage(self.m, &self.col_start, &self.col_index, &self.col_value);
        self.row_start = row_start;
        self.row_index = row_index;
        self.row_value = row_value;
        if self.col_index.len() >= 65_536 && self.execution.threads() < self.controls.threads {
            self.execution =
                crate::parallel::Execution::new(self.controls.threads).map_err(Error::Backend)?;
        }

        for j in &mut self.basic {
            if *j >= old_n {
                *j += count;
            }
        }
        self.n = n;
        self.cols.extend(old_n..n);
        self.col_of.extend(old_n..n);
        self.fixed.resize(n, 0.0);
        self.state
            .splice(old_n..old_n, std::iter::repeat_n(State::Lower, count));
        self.ptol.splice(old_n..old_n, ptol);
        for values in [
            &mut self.x,
            &mut self.d,
            &mut self.cost0,
            &mut self.cost,
            &mut self.lower,
            &mut self.upper,
            &mut self.dtol,
        ] {
            values.splice(old_n..old_n, std::iter::repeat_n(0.0, count));
        }
        self.alpha.resize(n + self.m, 0.0);
        self.marked.resize(n + self.m, false);
        self.iteration_guard = 50 * (n + self.m) as u64 + 10_000;
        self.basis_id = None;
        Ok(())
    }

    /// Change the signs of the already scaled binary projection costs.
    /// The basis matrix is unchanged, but its dual solution must be recomputed.
    pub(crate) fn retarget_binary_projection(
        &mut self,
        columns: &[usize],
        target: &[f64],
        weights: Option<&[f64]>,
    ) {
        for (i, &j) in columns.iter().enumerate() {
            let k = self.col_of[j];
            debug_assert!(k != NIL && self.cost0[k] != 0. && [0., 1.].contains(&target[j]));
            let magnitude = weights.map_or(self.cost0[k].abs(), |w| {
                w[i] * self.col_scale[k] / self.cost_scale
            });
            self.cost0[k] = magnitude.copysign(0.5 - target[j]);
        }
        #[cfg(feature = "simplex-ab")]
        {
            self.reference_changes = None;
        }
        self.cost.clone_from(&self.cost0);
        self.perturbed = false;
        self.dual_stale = true;
        self.price_dirty.fill(true);
    }

    /// Builds the scaled LP over the rows with `keep_rows[i]` and columns
    /// with `keep_cols[j]` and the model's variable bounds, with a logical
    /// (slack) starting basis. Dropped columns must be fixed (`l = u`); their
    /// contribution shifts the row bounds.
    pub fn new(
        model: &Model,
        keep_rows: &[bool],
        keep_cols: &[bool],
        controls: Controls,
    ) -> Result<Self> {
        let rows: Vec<usize> = (0..model.m()).filter(|&i| keep_rows[i]).collect();
        let cols: Vec<usize> = (0..model.n()).filter(|&j| keep_cols[j]).collect();
        let (n, m) = (cols.len(), rows.len());
        let mut col_of = vec![NIL; model.n()];
        for (j, &c) in cols.iter().enumerate() {
            col_of[c] = j;
        }
        let fixed = model.variables().lower.clone();
        debug_assert!(
            (0..model.n()).all(|j| keep_cols[j] || fixed[j] == model.variables().upper[j])
        );
        let a = model.matrix();
        let mut col_start = vec![0usize; n + 1];
        let mut shift = vec![0.0; m];
        for (k, &i) in rows.iter().enumerate() {
            for e in a.pattern.indptr[i]..a.pattern.indptr[i + 1] {
                let (c, v) = (a.pattern.indices[e], a.values[e]);
                if v == 0.0 {
                    continue;
                }
                match col_of[c] {
                    NIL => shift[k] += v * fixed[c],
                    j => col_start[j + 1] += 1,
                }
            }
        }
        for j in 0..n {
            col_start[j + 1] += col_start[j];
        }
        let nnz = col_start[n];
        let mut fill = col_start.clone();
        let mut col_index = vec![0usize; nnz];
        let mut col_value = vec![0.0; nnz];
        for (k, &i) in rows.iter().enumerate() {
            for e in a.pattern.indptr[i]..a.pattern.indptr[i + 1] {
                let v = a.values[e];
                let j = col_of[a.pattern.indices[e]];
                if v != 0.0 && j != NIL {
                    col_index[fill[j]] = k;
                    col_value[fill[j]] = v;
                    fill[j] += 1;
                }
            }
        }
        let (row_scale, col_scale) = scale_factors(m, &col_start, &col_index, &col_value);
        for j in 0..n {
            for e in col_start[j]..col_start[j + 1] {
                col_value[e] *= row_scale[col_index[e]] * col_scale[j];
            }
        }
        let (row_start, row_index, row_value) = row_storage(m, &col_start, &col_index, &col_value);
        let sign = if model.sense() == Sense::Minimize {
            1.0
        } else {
            -1.0
        };
        let raw: Vec<f64> = (0..n)
            .map(|j| sign * model.objective()[cols[j]] * col_scale[j])
            .collect();
        let largest = raw.iter().fold(0.0_f64, |s, v| s.max(v.abs()));
        let cost_scale = if largest > 0.0 && largest.is_finite() {
            pow2(largest)
        } else {
            1.0
        };
        let mut cost0: Vec<f64> = raw.iter().map(|v| v / cost_scale).collect();
        cost0.resize(n + m, 0.0);
        if cost0.iter().any(|v| !v.is_finite()) {
            return Err(Error::Unsupported("objective scaling overflow".into()));
        }
        let mut lower = vec![0.0; n + m];
        let mut upper = vec![0.0; n + m];
        for (k, &i) in rows.iter().enumerate() {
            lower[n + k] = scaled(model.rows().lower[i] - shift[k], row_scale[k], Side::Lower)?;
            upper[n + k] = scaled(model.rows().upper[i] - shift[k], row_scale[k], Side::Upper)?;
        }
        let feasibility = 0.1 * controls.feasibility;
        let dual = 0.1 * controls.dual;
        let mut ptol = Vec::with_capacity(n + m);
        let mut dtol = Vec::with_capacity(n + m);
        for &s in &col_scale {
            ptol.push((feasibility / s).clamp(1e-12, 1e-7));
            dtol.push((dual * s / cost_scale).clamp(1e-12, 1e-7));
        }
        for &r in &row_scale {
            ptol.push((feasibility * r).clamp(1e-12, 1e-7));
            dtol.push((dual / (cost_scale * r)).clamp(1e-12, 1e-7));
        }
        let mut lp = Self {
            execution: if nnz >= 65_536 {
                crate::parallel::Execution::new(controls.threads).map_err(Error::Backend)?
            } else {
                crate::parallel::Execution::default()
            },
            n,
            m,
            rows,
            cols,
            col_of,
            fixed,
            col_start,
            col_index,
            col_value,
            row_start,
            row_index,
            row_value,
            col_scale,
            row_scale,
            shift,
            cost_scale,
            sign,
            cost: cost0.clone(),
            cost0,
            lower,
            upper,
            ptol,
            dtol,
            basic: Vec::new(),
            state: vec![State::Lower; n + m],
            x: vec![0.0; n + m],
            d: vec![0.0; n + m],
            pi: vec![0.0; m],
            weight: vec![1.0; m],
            price_dirty: vec![true; m.div_ceil(PRICE_BLOCK)],
            price_score: vec![0.; m.div_ceil(PRICE_BLOCK)],
            price_row: vec![None; m.div_ceil(PRICE_BLOCK)],
            lu: None,
            factor_workspace: Default::default(),
            rho: vec![0.0; m],
            rho_index: Vec::new(),
            column: vec![0.0; m],
            column_index: Vec::new(),
            tau: vec![0.0; m],
            work: vec![0.0; m],
            alpha: vec![0.0; n + m],
            marked: vec![false; n + m],
            touched: Vec::new(),
            candidates: Vec::new(),
            flips: Vec::new(),
            controls,
            perturbed: false,
            primal_stale: true,
            dual_stale: true,
            fresh_optimum: true,
            seed: 0x9E37_79B9_7F4A_7C15 ^ ((n as u64) << 20) ^ m as u64,
            next_id: 0,
            basis_id: None,
            ray: None,
            recession: None,
            iteration_guard: 50 * (n + m) as u64 + 10_000,
            #[cfg(test)]
            cancel_after_pivot: false,
            #[cfg(feature = "simplex-ab")]
            reference: None,
            #[cfg(feature = "simplex-ab")]
            reference_polish: false,
            #[cfg(feature = "simplex-ab")]
            reference_changes: None,
            stats: Stats::default(),
        };
        lp.set_bounds(&model.variables().lower, &model.variables().upper)?;
        lp.reset_to_slack();
        Ok(lp)
    }

    /// Shrinks bounds on rows containing continuous columns inward by a margin
    /// above primal tolerance (for incumbent certification). A row whose
    /// interval is too narrow keeps its bounds.
    pub fn shrink_rows(&mut self, model: &Model) {
        let a = model.matrix();
        for k in self.n..self.n + self.m {
            let i = self.rows[k - self.n];
            // Certification fixes integer columns. Shrinking a tight
            // all-integer row would make that fixed point infeasible.
            if (a.pattern.indptr[i]..a.pattern.indptr[i + 1])
                .any(|e| a.values[e] != 0. && !model.kinds()[a.pattern.indices[e]].is_integral())
            {
                self.shrink(k);
            }
        }
        self.primal_stale = true;
    }

    /// Fixes the integral variables at `x` and gives the others their
    /// `bounds` shrunk like [`Lp::shrink_rows`] (original units).
    pub fn fix_for_certification(
        &mut self,
        x: &[f64],
        integral: &[bool],
        bounds: &lp_ip_craft::Bounds,
    ) -> Result<()> {
        for j in 0..self.n {
            let c = self.cols[j];
            if integral[c] {
                self.set_lp_bound(j, x[c], x[c])?;
            } else {
                self.set_lp_bound(j, bounds.lower[c], bounds.upper[c])?;
                self.shrink(j);
            }
        }
        Ok(())
    }

    fn shrink(&mut self, j: usize) {
        let margin = 16.0 * self.ptol[j];
        let (l, u) = (self.lower[j], self.upper[j]);
        let room = if l.is_finite() && u.is_finite() {
            u - l
        } else {
            f64::INFINITY
        };
        if room <= 4.0 * margin {
            return;
        }
        let pad = |v: f64| margin * v.abs().max(1.0);
        if l.is_finite() {
            self.lower[j] = l + pad(l);
        }
        if u.is_finite() {
            self.upper[j] = u - pad(u);
        }
        if self.lower[j] > self.upper[j] {
            (self.lower[j], self.upper[j]) = (l, u);
        }
        #[cfg(feature = "simplex-ab")]
        if let Some(changes) = &mut self.reference_changes {
            changes.push(j);
        }
        if self.state[j] != State::Basic {
            self.state[j] = self.valid_state(j, self.state[j]);
            self.primal_stale = true;
        }
    }

    /// Number of model rows not represented in the LP.
    pub fn removed_rows(&self, model: &Model) -> usize {
        model.m() - self.m
    }

    /// Number of model columns fixed outside the LP.
    pub fn removed_columns(&self) -> usize {
        self.col_of.len() - self.n
    }

    /// Replaces the structural bounds (original units, model columns). The
    /// basis is kept.
    pub fn set_bounds(&mut self, lower: &[f64], upper: &[f64]) -> Result<()> {
        for c in 0..self.col_of.len() {
            self.set_bound(c, lower[c], upper[c])?;
        }
        Ok(())
    }

    /// Replaces the bounds of model column `c` (original units). Columns
    /// dropped as fixed keep their value.
    pub fn set_bound(&mut self, c: usize, lower: f64, upper: f64) -> Result<()> {
        let j = self.col_of[c];
        if j == NIL {
            debug_assert!(lower == self.fixed[c] && upper == self.fixed[c]);
            return Ok(());
        }
        self.set_lp_bound(j, lower, upper)
    }

    /// Replaces the bounds of LP row `k` (original units). The basis is kept.
    pub fn set_row_bounds(&mut self, k: usize, lower: f64, upper: f64) -> Result<()> {
        let l = scaled(lower - self.shift[k], self.row_scale[k], Side::Lower)?;
        let u = scaled(upper - self.shift[k], self.row_scale[k], Side::Upper)?;
        self.assign_bounds(self.n + k, l, u);
        Ok(())
    }

    fn set_lp_bound(&mut self, j: usize, lower: f64, upper: f64) -> Result<()> {
        let l = scaled(lower, 1.0 / self.col_scale[j], Side::Lower)?;
        let u = scaled(upper, 1.0 / self.col_scale[j], Side::Upper)?;
        self.assign_bounds(j, l, u);
        Ok(())
    }

    fn assign_bounds(&mut self, j: usize, l: f64, u: f64) {
        if l != self.lower[j] || u != self.upper[j] {
            self.lower[j] = l;
            self.upper[j] = u;
            #[cfg(feature = "simplex-ab")]
            if let Some(changes) = &mut self.reference_changes {
                changes.push(j);
            }
            if self.state[j] == State::Basic {
                self.price_dirty.fill(true);
            } else {
                self.state[j] = self.valid_state(j, self.state[j]);
                // The inactive bound never enters the basis right-hand side.
                // A changed active value invalidates both primal and pricing
                // state during recompute_primal.
                self.primal_stale |= self.value(j) != self.x[j];
            }
        }
    }

    /// A different leaving-row order can escape a cycling MIP node. The retry
    /// starts from the slack basis and uses the parent pivot and time budget.
    pub(crate) fn retry_unweighted(&mut self, budget: &mut Budget<'_>) -> Result<Status> {
        self.unperturb();
        let weighted = std::mem::replace(&mut self.controls.steepest_edge, false);
        self.reset_to_slack();
        let result = self.solve(budget, true);
        self.controls.steepest_edge = weighted;
        self.weight.fill(1.0);
        self.price_dirty.fill(true);
        result
    }

    /// Polish a basis after the original-coordinate residual check failed.
    /// Refactor before recomputing the primal and dual so the rejection cannot
    /// survive merely because a long sequence of updates lost precision.
    pub(crate) fn polish_residuals(&mut self, budget: &mut Budget<'_>) -> Result<Status> {
        let primal = self.ptol.clone();
        let dual = self.dtol.clone();
        for tolerance in self.ptol.iter_mut().chain(&mut self.dtol) {
            *tolerance = (*tolerance * 0.01).max(1e-13).min(*tolerance);
        }
        self.lu = None;
        #[cfg(feature = "simplex-ab")]
        {
            self.reference_polish = true;
        }
        let result = self.solve(budget, true);
        #[cfg(feature = "simplex-ab")]
        {
            self.reference_polish = false;
        }
        self.ptol = primal;
        self.dtol = dual;
        result
    }

    /// Returns to the logical basis `−I` with unit steepest-edge weights.
    pub fn reset_to_slack(&mut self) {
        let (n, m) = (self.n, self.m);
        self.basic = (n..n + m).collect();
        for k in 0..m {
            self.state[n + k] = State::Basic;
        }
        for j in 0..n {
            let preferred = if self.cost[j] >= 0.0 {
                State::Lower
            } else {
                State::Upper
            };
            self.state[j] = self.valid_state(j, preferred);
        }
        self.weight.fill(1.0);
        self.price_dirty.fill(true);
        self.lu = None;
        self.primal_stale = true;
        self.basis_id = None;
    }

    #[cfg(feature = "decision-capture")]
    pub(crate) fn decision_basis_json(&self) -> String {
        let states: Vec<_> = self
            .state
            .iter()
            .map(|state| match state {
                State::Basic => "basic",
                State::Lower => "lower",
                State::Upper => "upper",
                State::Zero => "zero",
            })
            .collect();
        format!("{{\"basic\":{:?},\"states\":{:?}}}", self.basic, states)
    }

    /// Load compatible external row and column statuses for a matched replay.
    #[cfg(feature = "decision-capture")]
    pub(crate) fn decision_import_basis(
        &mut self,
        statuses: &[usize],
        pricing: Option<(&[usize], &[f64])>,
    ) -> Result<()> {
        if statuses.len() != self.n + self.m {
            return Err(crate::Error::InvalidInput(
                "basis dimension mismatch".into(),
            ));
        }
        let mut basic = Vec::new();
        let mut state = Vec::with_capacity(statuses.len());
        for (j, &status) in statuses.iter().enumerate() {
            let preferred = match status {
                0 => State::Lower,
                1 => State::Basic,
                2 => State::Upper,
                3 => State::Zero,
                _ => {
                    return Err(crate::Error::InvalidInput(
                        "ambiguous external basis side".into(),
                    ));
                }
            };
            if preferred == State::Basic {
                basic.push(j);
                state.push(preferred);
            } else {
                let actual = self.valid_state(j, preferred);
                if actual != preferred && self.lower[j] != self.upper[j] {
                    return Err(crate::Error::InvalidInput(
                        "basis selects unavailable side".into(),
                    ));
                }
                state.push(actual);
            }
        }
        if basic.len() != self.m {
            return Err(crate::Error::InvalidInput(
                "external basis rank dimension mismatch".into(),
            ));
        }
        let weight = if let Some((order, weights)) = pricing {
            let mut unordered = order.to_vec();
            unordered.sort_unstable();
            if unordered != basic
                || weights.len() != self.m
                || weights.iter().any(|&w| !w.is_finite() || w <= 0.)
            {
                return Err(crate::Error::InvalidInput(
                    "invalid external pricing state".into(),
                ));
            }
            basic = order.to_vec();
            weights.to_vec()
        } else {
            vec![1.; self.m]
        };
        self.next_id += 1;
        self.restore(&Basis {
            id: self.next_id,
            basic,
            state,
            weight,
        });
        Ok(())
    }

    /// Captures the current basis; [`Lp::matches`] holds until the next solve.
    pub fn snapshot(&mut self) -> Basis {
        self.next_id += 1;
        self.basis_id = Some(self.next_id);
        Basis {
            id: self.next_id,
            basic: self.basic.clone(),
            state: self.state.clone(),
            weight: self.weight.clone(),
        }
    }

    pub fn snapshot_for_branch(&mut self) -> Basis {
        #[cfg(feature = "simplex-ab")]
        if let Some(engine) = self.reference.as_mut() {
            engine.keep_parent_basis();
        }
        self.snapshot()
    }

    /// Approximate heap bytes of one snapshot.
    pub fn snapshot_bytes(&self) -> usize {
        (self.n + self.m) * std::mem::size_of::<State>()
            + self.m * (std::mem::size_of::<usize>() + std::mem::size_of::<f64>())
    }

    pub fn matches(&self, basis: &Basis) -> bool {
        self.basis_id == Some(basis.id)
    }

    /// Reinstates a snapshot by stable updates or a fresh factorization.
    pub fn restore(&mut self, basis: &Basis) {
        if basis.basic.len() < self.m {
            let mut extended = Basis {
                id: basis.id,
                basic: basis.basic.clone(),
                state: basis.state.clone(),
                weight: basis.weight.clone(),
            };
            extended
                .basic
                .extend((self.n + basis.basic.len())..(self.n + self.m));
            extended.state.resize(self.n + self.m, State::Basic);
            extended.weight.resize(self.m, 1.);
            self.restore(&extended);
            return;
        }
        if self.matches(basis) {
            return;
        }
        self.stats.restores += 1;
        self.basis_id = Some(basis.id);
        if self.lu.is_some() && self.restore_by_updates(basis) {
            self.stats.warm_restores += 1;
            return;
        }
        self.basic.clone_from(&basis.basic);
        self.state.clone_from(&basis.state);
        self.weight.clone_from(&basis.weight);
        self.price_dirty.fill(true);
        for j in 0..self.n + self.m {
            if self.state[j] != State::Basic {
                self.state[j] = self.valid_state(j, self.state[j]);
            }
        }
        self.lu = None;
        self.primal_stale = true;
    }

    /// Reaches a snapshot that differs in a few basis positions by eta
    /// column replacements on the current factorization. Returns false
    /// (leaving the caller to refactorize) when the difference is large or a
    /// replacement pivot is not clearly nonzero.
    fn restore_by_updates(&mut self, basis: &Basis) -> bool {
        let lu = self.lu.as_ref().expect("factorized basis");
        let room = self.controls.refactor_interval.saturating_sub(lu.updates());
        let mut pending: Vec<usize> = (0..self.m)
            .filter(|&p| self.basic[p] != basis.basic[p])
            .collect();
        if pending.len() > room.min(self.controls.basis_restore_update_limit) {
            return false;
        }
        while !pending.is_empty() {
            // Replace only with currently nonbasic columns, so no column is
            // ever basic twice.
            let Some(k) = pending
                .iter()
                .position(|&p| self.state[basis.basic[p]] != State::Basic)
            else {
                return false;
            };
            let p = pending.swap_remove(k);
            let entering = basis.basic[p];
            self.compute_column(entering);
            let largest = self.column.iter().fold(0.0_f64, |a, v| a.max(v.abs()));
            if self.column[p].abs() < 1e-7 * largest.max(1.0) {
                return false;
            }
            let lu = self.lu.as_mut().expect("factorized basis");
            if !lu.update_sparse(p, &self.column, self.column_index.iter().copied()) {
                return false;
            }
            self.stats.ft_updates += u64::from(lu.uses_ft());
            self.stats.updates += 1;
            self.stats.peak_entries = self.stats.peak_entries.max(lu.entries());
            let leaving = self.basic[p];
            self.basic[p] = entering;
            self.state[entering] = State::Basic;
            self.state[leaving] = State::Lower;
        }
        self.state.clone_from(&basis.state);
        self.weight.clone_from(&basis.weight);
        self.price_dirty.fill(true);
        for j in 0..self.n + self.m {
            if self.state[j] != State::Basic {
                self.state[j] = self.valid_state(j, self.state[j]);
            }
        }
        self.primal_stale = true;
        self.dual_stale = true;
        true
    }

    /// Structural values in original units, for every model column.
    pub fn point(&self) -> Vec<f64> {
        let mut x = self.fixed.clone();
        for (j, &c) in self.cols.iter().enumerate() {
            x[c] = self.x[j] * self.col_scale[j];
        }
        x
    }

    /// Row duals and reduced costs in the original sense and units. A row
    /// price whose sign selects an infinite row bound is within the dual
    /// tolerance at an optimum and is reported as zero, so that it cannot
    /// make a conservative dual bound unavailable.
    pub fn duals(&self, model: &Model) -> Duals {
        let mut y = vec![0.0; model.m()];
        for (k, &i) in self.rows.iter().enumerate() {
            let price = self.pi[k];
            let infinite = if price > 0.0 {
                self.lower[self.n + k] == f64::NEG_INFINITY
            } else {
                self.upper[self.n + k] == f64::INFINITY
            };
            if !infinite {
                y[i] = self.sign * self.cost_scale * self.row_scale[k] * price;
            }
        }
        let mut at = vec![0.0; model.n()];
        model.matrix().multiply_transpose(&y, &mut at);
        Duals {
            reduced_costs: model
                .objective()
                .iter()
                .zip(at)
                .map(|(&c, a)| c - a)
                .collect(),
            row_duals: y,
        }
    }

    /// Re-checks the last infeasibility claim with its Farkas row
    /// `ρᵀ(Ã x̃ − r̃) = 0`: the combination must be bounded away from zero
    /// over the current box, independently of the factorization. A numerical
    /// check (tiny coefficients are ignored), not an exact certificate.
    pub fn infeasibility_verified(&self) -> bool {
        let Some(rho) = &self.ray else {
            return false;
        };
        let mut coefficient = Vec::with_capacity(self.n + self.m);
        for j in 0..self.n {
            let mut v = 0.0;
            for e in self.col_start[j]..self.col_start[j + 1] {
                v += self.col_value[e] * rho[self.col_index[e]];
            }
            coefficient.push(v);
        }
        coefficient.extend(rho.iter().map(|v| -v));
        let largest = coefficient.iter().fold(0.0_f64, |s, v| s.max(v.abs()));
        if largest == 0.0 || !largest.is_finite() {
            return false;
        }
        // Range [lo, hi] of the combination over the box, with the sums of
        // magnitudes of each side for a rounding margin.
        let (mut lo, mut hi) = (0.0_f64, 0.0_f64);
        let (mut lo_size, mut hi_size) = (largest, largest);
        for (j, &v) in coefficient.iter().enumerate() {
            if v.abs() <= 1e-12 * largest {
                continue;
            }
            let (l, u) = (self.lower[j], self.upper[j]);
            let (a, b) = if v > 0.0 {
                (v * l, v * u)
            } else {
                (v * u, v * l)
            };
            lo += a;
            hi += b;
            lo_size += a.abs();
            hi_size += b.abs();
        }
        hi < -1e-9 * hi_size || lo > 1e-9 * lo_size
    }

    /// Advisory Farkas row in original coordinates. Its sign and margin
    /// must be checked over the original model and the node box.
    pub fn infeasibility_prices(&self, model: &Model) -> Option<Vec<f64>> {
        let rho = self.ray.as_ref()?;
        let mut prices = vec![0.; model.m()];
        for (k, &i) in self.rows.iter().enumerate() {
            prices[i] = rho[k] * self.row_scale[k];
        }
        prices.iter().all(|p| p.is_finite()).then_some(prices)
    }

    /// Direction from the auxiliary homogeneous LP, requiring independent
    /// verification before it can support an unboundedness claim.
    pub fn recession(&self) -> Option<&[f64]> {
        self.recession.as_deref()
    }

    fn lu(&mut self) -> &mut Lu {
        self.lu.as_mut().expect("factorized basis")
    }

    fn valid_state(&self, j: usize, preferred: State) -> State {
        let (l, u) = (self.lower[j], self.upper[j]);
        match (l.is_finite(), u.is_finite()) {
            (true, true) if l == u => State::Lower,
            (true, true) => match preferred {
                State::Upper => State::Upper,
                State::Lower => State::Lower,
                _ if self.d[j] < 0.0 => State::Upper,
                _ => State::Lower,
            },
            (true, false) => State::Lower,
            (false, true) => State::Upper,
            (false, false) => State::Zero,
        }
    }

    fn state_from_dual(&self, j: usize) -> State {
        let preferred = if self.d[j] >= 0.0 {
            State::Lower
        } else {
            State::Upper
        };
        self.valid_state(j, preferred)
    }

    fn value(&self, j: usize) -> f64 {
        match self.state[j] {
            State::Lower => self.lower[j],
            State::Upper => self.upper[j],
            State::Zero => 0.0,
            State::Basic => self.x[j],
        }
    }

    fn boxed(&self, j: usize) -> bool {
        self.lower[j].is_finite() && self.upper[j].is_finite()
    }

    /// Adds `scale * a_j` (structural or logical column) to a row vector.
    fn add_column(
        col_start: &[usize],
        col_index: &[usize],
        col_value: &[f64],
        n: usize,
        j: usize,
        scale: f64,
        out: &mut [f64],
    ) {
        if j < n {
            for e in col_start[j]..col_start[j + 1] {
                out[col_index[e]] += scale * col_value[e];
            }
        } else {
            out[j - n] -= scale;
        }
    }

    /// Factorizes the basis, replacing dependent columns by logicals.
    /// Returns whether the basis had to be repaired.
    fn refactor(&mut self) -> Result<bool> {
        let _profile = crate::profile::enter("refactor_other");
        let mut repaired = false;
        for attempt in 0..4 {
            if attempt == 3 {
                // Repairs did not converge numerically; the slack basis always does.
                self.reset_to_slack();
            }
            let column = |p: usize, out: &mut Vec<(usize, f64)>| {
                let j = self.basic[p];
                if j < self.n {
                    let range = self.col_start[j]..self.col_start[j + 1];
                    out.extend(
                        self.col_index[range.clone()]
                            .iter()
                            .copied()
                            .zip(self.col_value[range].iter().copied()),
                    );
                } else {
                    out.push((j - self.n, -1.0));
                }
            };
            #[cfg(feature = "basis-replay")]
            crate::replay::capture(self.m, column, &[&self.rho, &self.pi]);
            let ordered = match self.controls.factor_ordering {
                crate::FactorOrdering::Natural => false,
                crate::FactorOrdering::MinDegree => true,
                crate::FactorOrdering::Auto => {
                    self.m >= 2048
                        && self
                            .lu
                            .as_ref()
                            .is_some_and(|old| old.dense_dimension() > self.m / 8)
                }
            };
            match Lu::factor_with_execution(
                self.m,
                column,
                self.controls.max_factor_entries,
                &mut self.factor_workspace,
                crate::lu::FactorOptions {
                    replay: self.controls.factor_replay,
                    search: self.controls.factor_pivot_search,
                    ordered,
                },
                &self.execution,
            ) {
                Ok(mut lu) => {
                    #[cfg(feature = "kernel-profile")]
                    if std::env::var_os("LPIP_TRACE_FACTORS").is_some() {
                        eprintln!(
                            "factor {:?}",
                            (
                                self.m,
                                lu.factor_sizes(),
                                self.lu.as_ref().map_or(0, |old| old.average_update_nnz())
                            )
                        );
                    }
                    // FT avoids dense eta files on sparse factors. Keep the
                    // compact product form when previous updates stayed sparse
                    // or the new factors themselves have substantial fill.
                    if self.controls.basis_update == crate::BasisUpdate::ForrestTomlin
                        || (self.controls.basis_update == crate::BasisUpdate::Auto
                            && lu.ft_suitable()
                            && self.lu.as_ref().is_some_and(|old| {
                                old.average_update_nnz()
                                    .saturating_mul(self.controls.refactor_interval)
                                    > 4 * lu.entries()
                            }))
                    {
                        lu.enable_ft();
                    }
                    self.stats.replayed_pivots += lu.replayed_pivots() as u64;
                    self.stats.refactors += 1;
                    self.stats.peak_entries = self.stats.peak_entries.max(lu.entries());
                    self.lu = Some(lu);
                    self.primal_stale = true;
                    return Ok(repaired || attempt == 3);
                }
                Err(FactorError::TooLarge) => {
                    return Err(Error::Unsupported(format!(
                        "basis factorization exceeds max_factor_entries = {}",
                        self.controls.max_factor_entries
                    )));
                }
                Err(FactorError::Singular { positions, rows }) => {
                    repaired = true;
                    self.stats.repairs += positions.len() as u64;
                    for (p, i) in positions.into_iter().zip(rows) {
                        let j = self.basic[p];
                        let logical = self.n + i;
                        let (l, u) = (self.lower[j], self.upper[j]);
                        let nearer = if (self.x[j] - l).abs() <= (u - self.x[j]).abs() {
                            State::Lower
                        } else {
                            State::Upper
                        };
                        self.state[j] = self.valid_state(j, nearer);
                        self.basic[p] = logical;
                        self.state[logical] = State::Basic;
                        self.weight[p] = 1.0;
                    }
                }
            }
        }
        unreachable!("the slack basis factorizes")
    }

    /// Basic values from the nonbasic values: `x_B = −B⁻¹ N x_N`.
    fn compute_primal(&mut self) {
        let _profile = crate::profile::enter("recompute_primal");
        let (n, m) = (self.n, self.m);
        self.work.fill(0.0);
        for j in 0..n + m {
            if self.state[j] != State::Basic {
                let v = self.value(j);
                self.x[j] = v;
                if v != 0.0 {
                    Self::add_column(
                        &self.col_start,
                        &self.col_index,
                        &self.col_value,
                        n,
                        j,
                        v,
                        &mut self.work,
                    );
                }
            }
        }
        let lu = self.lu.as_mut().expect("factorized basis");
        lu.ftran(&mut self.work);
        for p in 0..m {
            self.x[self.basic[p]] = -self.work[p];
        }
        self.primal_stale = false;
        self.price_dirty.fill(true);
    }

    /// Row prices `π = B⁻ᵀ c_B` and reduced costs `d = c − [Ã −I]ᵀ π`.
    fn compute_dual(&mut self) {
        let _profile = crate::profile::enter("recompute_dual");
        self.dual_stale = false;
        debug_assert!(self.execution.threads() <= self.controls.threads);
        let n = self.n;
        for p in 0..self.m {
            self.pi[p] = self.cost[self.basic[p]];
        }
        let lu = self.lu.as_mut().expect("factorized basis");
        lu.btran(&mut self.pi);
        // A basic logical column −e_i fixes π_i = −c_i exactly; its cost is
        // zero unless perturbed or shifted.
        for k in 0..self.m {
            if self.state[n + k] == State::Basic {
                self.pi[k] = 0.0 - self.cost[n + k];
            }
        }
        let work = if self.execution.threads() > 1 {
            (0..n)
                .filter(|&j| self.state[j] != State::Basic)
                .map(|j| self.col_start[j + 1] - self.col_start[j])
                .sum::<usize>()
        } else {
            0
        };
        if work >= 262_144 {
            let (state, cost, start, index, value, pi) = (
                &self.state,
                &self.cost,
                &self.col_start,
                &self.col_index,
                &self.col_value,
                &self.pi,
            );
            self.execution
                .chunks_mut(&mut self.d[..n], 64, work, |offset, part| {
                    for (local, out) in part.iter_mut().enumerate() {
                        let j = offset + local;
                        *out = if state[j] == State::Basic {
                            0.
                        } else {
                            let mut v = cost[j];
                            for e in start[j]..start[j + 1] {
                                v -= value[e] * pi[index[e]];
                            }
                            v
                        };
                    }
                });
        } else {
            for j in 0..n {
                self.d[j] = if self.state[j] == State::Basic {
                    0.0
                } else {
                    let mut v = self.cost[j];
                    for e in self.col_start[j]..self.col_start[j + 1] {
                        v -= self.col_value[e] * self.pi[self.col_index[e]];
                    }
                    v
                };
            }
        }
        for k in 0..self.m {
            self.d[n + k] = if self.state[n + k] == State::Basic {
                0.0
            } else {
                self.cost[n + k] + self.pi[k]
            };
        }
    }

    /// Moves boxed nonbasic variables with wrong-signed reduced costs to the
    /// other bound. Returns the number of flips.
    fn flip_to_dual_feasible(&mut self) -> usize {
        let mut flips = 0;
        for j in 0..self.n + self.m {
            if self.state[j] == State::Basic || !self.boxed(j) || self.lower[j] == self.upper[j] {
                continue;
            }
            let next = match self.state[j] {
                State::Lower if self.d[j] < -self.dtol[j] => State::Upper,
                State::Upper if self.d[j] > self.dtol[j] => State::Lower,
                _ => continue,
            };
            self.state[j] = next;
            flips += 1;
        }
        if flips > 0 {
            self.primal_stale = true;
            self.stats.bound_flips += flips as u64;
        }
        flips
    }

    fn nonboxed_dual_infeasible(&self) -> bool {
        (0..self.n + self.m).any(|j| {
            if self.state[j] == State::Basic || self.boxed(j) {
                return false;
            }
            let (d, tol) = (self.d[j], self.dtol[j]);
            match self.state[j] {
                State::Lower => d < -tol,
                State::Upper => d > tol,
                _ => d.abs() > tol,
            }
        })
    }

    /// Dual steepest-edge pricing over the primal infeasible basic variables.
    fn row_score(&self, p: usize) -> f64 {
        let j = self.basic[p];
        let v = self.x[j];
        let infeasibility = if v < self.lower[j] - self.ptol[j] {
            self.lower[j] - v
        } else if v > self.upper[j] + self.ptol[j] {
            v - self.upper[j]
        } else {
            return 0.;
        };
        infeasibility * infeasibility / self.weight[p]
    }

    fn choose_row(&mut self) -> Option<usize> {
        let _profile = crate::profile::enter("pricing_choose");
        let mut best = None;
        let mut score = 0.;
        if self.m < 512 {
            for p in 0..self.m {
                let s = self.row_score(p);
                if s > score {
                    score = s;
                    best = Some(p);
                }
            }
            return best;
        }
        for block in 0..self.price_dirty.len() {
            if self.price_dirty[block] {
                let mut winner = None;
                let mut value = 0.;
                for p in block * PRICE_BLOCK..((block + 1) * PRICE_BLOCK).min(self.m) {
                    let s = self.row_score(p);
                    if s > value {
                        value = s;
                        winner = Some(p);
                    }
                }
                self.price_score[block] = value;
                self.price_row[block] = winner;
                self.price_dirty[block] = false;
            }
            if self.price_score[block] > score {
                score = self.price_score[block];
                best = self.price_row[block];
            }
        }
        best
    }

    /// `ρ = B⁻ᵀ e_r` and its pivot row over the nonbasic variables.
    fn compute_row(&mut self, r: usize) {
        let _profile = crate::profile::enter("pricing_row");
        for &j in &self.touched {
            self.alpha[j] = 0.0;
            self.marked[j] = false;
        }
        self.touched.clear();
        for &i in &self.rho_index {
            self.rho[i] = 0.;
        }
        self.rho[r] = 1.0;
        let lu = self.lu.as_mut().expect("factorized basis");
        lu.btran_unit_indexed(
            r,
            &mut self.rho,
            &mut self.rho_index,
            self.controls.seeded_update_solve_limit,
        );
        if self.controls.steepest_edge && !self.controls.devex {
            self.price_dirty[r / PRICE_BLOCK] = true;
            self.weight[r] = self
                .rho_index
                .iter()
                .map(|&i| self.rho[i] * self.rho[i])
                .sum::<f64>()
                .max(MIN_WEIGHT);
        }
        let n = self.n;
        if self.controls.adaptive_pricing
            && n >= 128
            && self.rho_index.len() > self.m / 8
            && self
                .rho_index
                .iter()
                .filter(|&&k| self.rho[k].abs() > DROP)
                .map(|&k| self.row_start[k + 1] - self.row_start[k])
                .sum::<usize>()
                > self.col_value.len() / 2
        {
            let _column = crate::profile::enter("pricing_column");
            self.stats.column_pricings += 1;
            let work = if self.execution.threads() > 1 {
                (0..n)
                    .filter(|&j| self.state[j] != State::Basic)
                    .map(|j| self.col_start[j + 1] - self.col_start[j])
                    .sum::<usize>()
            } else {
                0
            };
            if work >= 262_144 {
                let (state, start, index, values, rho) = (
                    &self.state,
                    &self.col_start,
                    &self.col_index,
                    &self.col_value,
                    &self.rho,
                );
                self.execution
                    .chunks_mut(&mut self.alpha[..n], 64, work, |offset, part| {
                        for (local, out) in part.iter_mut().enumerate() {
                            let j = offset + local;
                            let mut value = 0.;
                            if state[j] != State::Basic {
                                for e in start[j]..start[j + 1] {
                                    let r = rho[index[e]];
                                    if r.abs() > DROP {
                                        value += r * values[e];
                                    }
                                }
                            }
                            *out = value;
                        }
                    });
                for j in 0..n {
                    if self.alpha[j] != 0. {
                        self.marked[j] = true;
                        self.touched.push(j);
                    }
                }
            } else {
                for j in 0..n {
                    if self.state[j] == State::Basic {
                        continue;
                    }
                    let mut value = 0.;
                    for e in self.col_start[j]..self.col_start[j + 1] {
                        let rho = self.rho[self.col_index[e]];
                        if rho.abs() > DROP {
                            value += rho * self.col_value[e];
                        }
                    }
                    if value != 0. {
                        self.alpha[j] = value;
                        self.marked[j] = true;
                        self.touched.push(j);
                    }
                }
            }
            for &k in &self.rho_index {
                if self.rho[k].abs() > DROP && self.state[n + k] != State::Basic {
                    self.alpha[n + k] = -self.rho[k];
                    self.marked[n + k] = true;
                    self.touched.push(n + k);
                }
            }
            return;
        }
        self.stats.row_pricings += 1;
        for &k in &self.rho_index {
            let v = self.rho[k];
            if v.abs() <= DROP {
                continue;
            }
            let logical = n + k;
            if self.state[logical] != State::Basic {
                if !self.marked[logical] {
                    self.marked[logical] = true;
                    self.touched.push(logical);
                }
                self.alpha[logical] -= v;
            }
            for e in self.row_start[k]..self.row_start[k + 1] {
                let j = self.row_index[e];
                if self.state[j] != State::Basic {
                    if !self.marked[j] {
                        self.marked[j] = true;
                        self.touched.push(j);
                    }
                    self.alpha[j] += v * self.row_value[e];
                }
            }
        }
    }

    /// Bound-flipping ratio test with Harris tolerances. `s` is +1 if the
    /// leaving variable moves to its upper bound and −1 for the lower bound.
    /// A breakpoint is passed (its boxed variable flipped) only while the
    /// leaving variable stays infeasible by more than `slack`. Returns the
    /// entering variable and the dual step length `θ ≥ 0`; `self.flips`
    /// holds the variables passed on the way.
    fn ratio_test(&mut self, s: f64, infeasibility: f64, slack: f64) -> Option<(usize, f64)> {
        let _profile = crate::profile::enter("ratio_test");
        self.candidates.clear();
        self.flips.clear();
        let tol = self.controls.pivot_tolerance;
        for &j in &self.touched {
            if self.lower[j] == self.upper[j] {
                continue;
            }
            let a = s * self.alpha[j];
            let blocks = match self.state[j] {
                State::Lower => a > tol,
                State::Upper => a < -tol,
                State::Zero => a.abs() > tol,
                State::Basic => false,
            };
            if blocks {
                let d = self.d[j];
                self.candidates.push(Candidate {
                    j,
                    a,
                    ratio: (d / a).max(0.0),
                    harris: ((d + a.signum() * self.dtol[j]) / a).max(0.0),
                });
            }
        }
        if self.candidates.is_empty() {
            return None;
        }
        // Without a flip at the first breakpoint the Harris pass covers all
        // candidates and no ordering is needed.
        let first = self
            .candidates
            .iter()
            .copied()
            .min_by(|x, y| x.ratio.total_cmp(&y.ratio))
            .expect("nonempty");
        let first_drop = first.a.abs() * (self.upper[first.j] - self.lower[first.j]);
        if first_drop >= infeasibility - slack {
            let bound = self
                .candidates
                .iter()
                .fold(f64::INFINITY, |b, c| b.min(c.harris));
            let c = self
                .candidates
                .iter()
                .filter(|c| c.ratio <= bound)
                .max_by(|x, y| x.a.abs().total_cmp(&y.a.abs()))
                .copied()
                .unwrap_or(first);
            return Some((c.j, c.ratio));
        }
        self.candidates
            .sort_unstable_by(|x, y| x.ratio.total_cmp(&y.ratio));
        let mut slope = infeasibility;
        let mut k = 0;
        while k < self.candidates.len() {
            let c = self.candidates[k];
            let drop = c.a.abs() * (self.upper[c.j] - self.lower[c.j]);
            if drop < slope - slack {
                slope -= drop;
                self.flips.push(c.j);
                k += 1;
            } else {
                break;
            }
        }
        if k == self.candidates.len() {
            return None; // Every breakpoint passed: the row stays infeasible.
        }
        let mut bound = f64::INFINITY;
        let mut end = k;
        while end < self.candidates.len() && self.candidates[end].ratio <= bound {
            bound = bound.min(self.candidates[end].harris);
            end += 1;
        }
        let mut q = k;
        for t in k..end {
            let c = self.candidates[t];
            if c.ratio <= bound && c.a.abs() > self.candidates[q].a.abs() {
                q = t;
            }
        }
        let c = self.candidates[q];
        Some((c.j, c.ratio))
    }

    /// `B⁻¹ a_q` into `self.column`.
    fn compute_column(&mut self, q: usize) {
        let _profile = crate::profile::enter("column_setup");
        if self.column_index.len() < self.m / 8 {
            for &i in &self.column_index {
                self.column[i] = 0.;
            }
        } else {
            self.column.fill(0.);
        }
        Self::add_column(
            &self.col_start,
            &self.col_index,
            &self.col_value,
            self.n,
            q,
            1.0,
            &mut self.column,
        );
        let logical_row = q.saturating_sub(self.n);
        let limit = self.controls.seeded_ftran_limit;
        let seeds = (limit > 0).then(|| {
            let indices = if q < self.n {
                &self.col_index[self.col_start[q]..self.col_start[q + 1]]
            } else {
                std::slice::from_ref(&logical_row)
            };
            (indices, limit)
        });
        let lu = self.lu.as_mut().expect("factorized basis");
        lu.ftran_entering_indexed(&mut self.column, &mut self.column_index, seeds);
    }

    fn pivot(&mut self, r: usize, q: usize, theta: f64, s: f64, to_upper: bool) {
        let _profile = crate::profile::enter("pivot_other");
        let (n, m) = (self.n, self.m);
        let p = self.basic[r];
        if !self.flips.is_empty() {
            self.work.fill(0.0);
            for t in 0..self.flips.len() {
                let j = self.flips[t];
                // A breakpoint whose reduced cost already has the wrong sign
                // (within the Harris tolerance) lies at a negative step. The
                // cost shift puts it at zero, so passing it cannot lower the
                // dual objective; otherwise such near-zero columns can flip
                // back and forth in a cycle of positive steps.
                let wrong = match self.state[j] {
                    State::Lower => self.d[j] < 0.,
                    State::Upper => self.d[j] > 0.,
                    _ => false,
                };
                if wrong {
                    self.cost[j] -= self.d[j];
                    self.d[j] = 0.;
                    self.perturbed = true;
                    self.stats.cost_shifts += 1;
                }
                let old = self.value(j);
                self.state[j] = if self.state[j] == State::Lower {
                    State::Upper
                } else {
                    State::Lower
                };
                let new = self.value(j);
                self.x[j] = new;
                Self::add_column(
                    &self.col_start,
                    &self.col_index,
                    &self.col_value,
                    n,
                    j,
                    new - old,
                    &mut self.work,
                );
            }
            let lu = self.lu.as_mut().expect("factorized basis");
            lu.ftran(&mut self.work);
            for i in 0..m {
                self.x[self.basic[i]] -= self.work[i];
            }
            self.stats.bound_flips += self.flips.len() as u64;
        }
        let target = if to_upper {
            self.upper[p]
        } else {
            self.lower[p]
        };
        let step = (self.x[p] - target) / self.column[r];
        if step != 0.0 {
            for &i in &self.column_index {
                let v = self.column[i];
                if v != 0.0 {
                    self.x[self.basic[i]] -= step * v;
                }
            }
        }
        self.x[q] += step;
        self.x[p] = target;
        let t = s * theta;
        if t != 0.0 {
            for &j in &self.touched {
                self.d[j] -= t * self.alpha[j];
            }
        }
        self.d[p] = -t;
        // A Harris step that is clamped at zero leaves the entering column
        // with a slightly wrong-signed reduced cost. Shift its cost so the
        // updated duals stay those of the current costs; zeroing `d[q]` alone
        // makes them drift from the recomputed ones at every refactorization.
        let residual = self.d[q];
        if residual.abs() > 1e-14 {
            self.cost[q] -= residual;
            self.perturbed = true;
            self.stats.cost_shifts += 1;
        }
        self.d[q] = 0.0;
        if self.controls.steepest_edge {
            let _weights = crate::profile::enter("edge_weights");
            if self.controls.devex {
                let ar = self.column[r];
                let wr = self.weight[r].max(1.);
                let next = (wr / (ar * ar)).max(1.);
                for &i in &self.column_index {
                    if i != r {
                        self.weight[i] = self.weight[i].max(self.column[i] * self.column[i] * next);
                    }
                }
                self.weight[r] = next;
                if self.stats.updates % ((2 * m).max(256) as u64) == 0
                    || self
                        .column_index
                        .iter()
                        .any(|&i| !self.weight[i].is_finite())
                {
                    self.weight.fill(1.);
                    self.price_dirty.fill(true);
                    self.stats.weight_resets += 1;
                }
            } else {
                self.tau.copy_from_slice(&self.rho);
                let lu = self.lu.as_mut().expect("factorized basis");
                let limit = self.controls.seeded_update_solve_limit;
                if limit > 0 && self.rho_index.len() <= m.saturating_mul(limit) / 100 {
                    crate::profile::count("calls.seeded_edge_ftran", 1);
                    lu.ftran_seeded(&mut self.tau, &self.rho_index);
                } else {
                    lu.ftran(&mut self.tau);
                }
                let (wr, ar) = (self.weight[r], self.column[r]);
                for &i in &self.column_index {
                    let v = self.column[i];
                    if i != r && v != 0.0 {
                        let ratio = v / ar;
                        self.weight[i] = (self.weight[i]
                            + ratio * (ratio * wr - 2.0 * self.tau[i]))
                            .max(MIN_WEIGHT);
                    }
                }
                self.weight[r] = (wr / (ar * ar)).max(MIN_WEIGHT);
            }
        }
        let lu = self.lu.as_mut().expect("factorized basis");
        lu.update_sparse(r, &self.column, self.column_index.iter().copied());
        self.stats.ft_updates += u64::from(lu.uses_ft());
        self.stats.updates += 1;
        self.stats.peak_entries = self.stats.peak_entries.max(lu.entries());
        if self.m >= 512 && self.flips.is_empty() {
            for &i in &self.column_index {
                self.price_dirty[i / PRICE_BLOCK] = true;
            }
            self.price_dirty[r / PRICE_BLOCK] = true;
        } else if self.m >= 512 {
            self.price_dirty.fill(true);
        }
        self.basic[r] = q;
        self.state[q] = State::Basic;
        self.state[p] = if to_upper { State::Upper } else { State::Lower };
        if self.lower[p] == self.upper[p] {
            self.state[p] = State::Lower;
        }
    }

    fn random(&mut self) -> f64 {
        self.seed ^= self.seed << 13;
        self.seed ^= self.seed >> 7;
        self.seed ^= self.seed << 17;
        (self.seed >> 11) as f64 / (1u64 << 53) as f64
    }

    /// Shifts nonbasic costs away from zero reduced cost, keeping dual
    /// feasibility, to break dual degeneracy.
    fn perturb(&mut self) {
        self.perturbed = true;
        self.stats.perturbations += 1;
        for j in 0..self.n + self.m {
            if self.state[j] == State::Basic || self.lower[j] == self.upper[j] {
                continue;
            }
            let magnitude = 5e-7 * (1.0 + self.cost0[j].abs()) * (1.0 + self.random());
            let delta = match self.state[j] {
                State::Lower => magnitude,
                State::Upper => -magnitude,
                _ => continue,
            };
            self.cost[j] += delta;
            self.d[j] += delta;
        }
    }

    /// Restores the unperturbed costs; the caller recomputes duals.
    fn unperturb(&mut self) -> bool {
        if !self.perturbed {
            return false;
        }
        self.cost.clone_from(&self.cost0);
        self.perturbed = false;
        true
    }

    /// Fresh factorization, primal and dual values. Returns whether the
    /// dual simplex must restart (basis repaired or dual feasibility lost).
    fn refresh(&mut self) -> Result<bool> {
        let repaired = self.refactor()?;
        self.compute_dual();
        self.flip_to_dual_feasible();
        self.compute_primal();
        Ok(repaired || self.nonboxed_dual_infeasible())
    }

    /// Diagnostic state only in instrumented builds and when explicitly enabled.
    fn trace(&self, event: &str, iterations: u64) {
        #[cfg(feature = "kernel-profile")]
        if std::env::var_os("LPIP_TRACE_SIMPLEX").is_some() {
            let primal = (0..self.n + self.m)
                .map(|j| {
                    (self.lower[j] - self.x[j])
                        .max(self.x[j] - self.upper[j])
                        .max(0.)
                })
                .fold(0., f64::max);
            let bad = (0..self.n + self.m)
                .filter(|&j| {
                    self.state[j] != State::Basic
                        && !self.boxed(j)
                        && match self.state[j] {
                            State::Lower => self.d[j] < -self.dtol[j],
                            State::Upper => self.d[j] > self.dtol[j],
                            _ => self.d[j].abs() > self.dtol[j],
                        }
                })
                .count();
            eprintln!(
                "simplex {event} m={} n={} pivots={iterations} primal={primal:e} bad_dual={bad} refactors={} repairs={} perturbed={}",
                self.m, self.n, self.stats.refactors, self.stats.repairs, self.perturbed
            );
        }
        #[cfg(not(feature = "kernel-profile"))]
        let _ = (event, iterations);
    }

    fn phase_two(
        &mut self,
        budget: &mut Budget<'_>,
        iterations: &mut u64,
        mut cutoff: Option<&mut Cutoff<'_>>,
    ) -> Result<Outcome> {
        let mut streak = 0;
        loop {
            if let Some(s) = budget.stop() {
                return Ok(Outcome::Stopped(s));
            }
            if *iterations > self.iteration_guard {
                self.trace("iteration_guard", *iterations);
                return Ok(Outcome::Failure);
            }
            let adaptive = self.controls.adaptive_refactor;
            let (interval, cap) = (
                self.controls.refactor_interval,
                self.controls.max_factor_entries,
            );
            let lu = self.lu();
            if lu.needs_refactor(interval, cap, adaptive) && self.refresh()? {
                return Ok(Outcome::Restart);
            }
            let Some(r) = self.choose_row() else {
                return Ok(Outcome::Optimal);
            };
            if let Some(cutoff) = cutoff
                .as_deref_mut()
                .filter(|cutoff| *iterations > 0 && *iterations % cutoff.interval == 0)
            {
                if self.crosses_cutoff(cutoff)? {
                    // Only this internal caller sees GapLimit together with its
                    // verified bound. The MIP tree processes it as a closed node.
                    return Ok(Outcome::Stopped(Status::GapLimit));
                }
            }
            let p = self.basic[r];
            let to_upper = self.x[p] > self.upper[p];
            let target = if to_upper {
                self.upper[p]
            } else {
                self.lower[p]
            };
            let s = if to_upper { 1.0 } else { -1.0 };
            let infeasibility = (self.x[p] - target).abs();
            self.compute_row(r);
            let Some((q, theta)) = self.ratio_test(s, infeasibility, self.ptol[p]) else {
                if self.lu().updates() > 0 {
                    if self.refresh()? {
                        return Ok(Outcome::Restart);
                    }
                    continue;
                }
                self.ray = Some(self.rho.clone());
                return Ok(Outcome::Infeasible);
            };
            self.compute_column(q);
            let (from_column, from_row) = (self.column[r], self.alpha[q]);
            if (from_column - from_row).abs() > 1e-7 * from_column.abs() + 1e-11 {
                if self.lu().updates() > 0 {
                    if self.refresh()? {
                        return Ok(Outcome::Restart);
                    }
                    continue;
                }
                if from_column.abs() < 1e-12 {
                    self.trace("unsafe_pivot", *iterations);
                    return Ok(Outcome::Failure);
                }
            }
            #[cfg(feature = "work-budget")]
            if !crate::work_budget::pivot() {
                return Ok(Outcome::Stopped(
                    budget.stop().unwrap_or(Status::IterationLimit),
                ));
            }
            #[cfg(feature = "decision-capture")]
            if *iterations < 8 && std::env::var_os("LPIP_SERIAL_LP_PIVOTS").is_some() {
                use crate::decision_capture::{hex, write};
                write(
                    "serial_dual_pivot",
                    format!(
                        "\"position\":{r},\"leaving\":{p},\"entering\":{q},\"weight\":{},\"violation\":{},\"alpha\":{},\"theta_dual\":{}",
                        hex(self.weight[r]),
                        hex(infeasibility),
                        hex(from_row),
                        hex(theta),
                    ),
                );
            }
            self.stats.degenerate_pivots += u64::from(theta == 0.);
            streak = if theta == 0.0 { streak + 1 } else { 0 };
            self.pivot(r, q, theta, s, to_upper);
            budget.pivots += 1;
            *iterations += 1;
            #[cfg(test)]
            if self.cancel_after_pivot {
                budget.cancel.cancel();
            }
            if streak >= DEGENERATE_STREAK && !self.perturbed {
                self.perturb();
            }
        }
    }

    /// Auxiliary problem with every bound replaced by a small box around 0;
    /// its optimal basis is dual feasible for the true bounds unless the LP
    /// is dual infeasible. Returns `None` to continue with the true bounds.
    fn phase_one(
        &mut self,
        budget: &mut Budget<'_>,
        iterations: &mut u64,
        carry_costs: bool,
    ) -> Result<Option<Status>> {
        self.trace("phase1_enter", *iterations);
        let true_lower = self.lower.clone();
        let true_upper = self.upper.clone();
        for j in 0..self.n + self.m {
            let (l, u) = (true_lower[j], true_upper[j]);
            (self.lower[j], self.upper[j]) = match (l.is_finite(), u.is_finite()) {
                (true, true) => (0.0, 0.0),
                (true, false) => (0.0, 1.0),
                (false, true) => (-1.0, 0.0),
                (false, false) => (-1.0, 1.0),
            };
        }
        for j in 0..self.n + self.m {
            if self.state[j] != State::Basic {
                self.state[j] = self.state_from_dual(j);
            }
        }
        self.compute_primal();
        let before = *iterations;
        let mut outcome = self.phase_two(budget, iterations, None)?;
        self.stats.phase_one_pivots += *iterations - before;
        self.trace("phase1_auxiliary_finished", *iterations);
        // A basis dual feasible for the true bounds with the working
        // costs can enter Phase II. Classifying the original objective
        // still requires an unperturbed solve.
        let keep_costs = carry_costs
            && self.perturbed
            && matches!(outcome, Outcome::Optimal)
            && (0..self.n + self.m).all(|j| {
                if self.state[j] == State::Basic {
                    return true;
                }
                let d = self.d[j];
                match (true_lower[j].is_finite(), true_upper[j].is_finite()) {
                    (true, true) => true,
                    (true, false) => d >= -self.dtol[j],
                    (false, true) => d <= self.dtol[j],
                    (false, false) => d.abs() <= self.dtol[j],
                }
            });
        self.stats.phase_one_cost_carries += u64::from(keep_costs);
        if !keep_costs && self.unperturb() {
            self.compute_dual();
            if matches!(outcome, Outcome::Optimal) {
                outcome = Outcome::Restart;
            }
        }
        if !keep_costs && budget.settings.one_sided_mip && matches!(outcome, Outcome::Optimal) {
            let mut direction = vec![0.; self.col_of.len()];
            for (j, &c) in self.cols.iter().enumerate() {
                direction[c] = self.x[j] * self.col_scale[j];
            }
            self.recession = Some(direction);
        }
        self.lower = true_lower;
        self.upper = true_upper;
        for j in 0..self.n + self.m {
            if self.state[j] != State::Basic {
                self.state[j] = self.state_from_dual(j);
            }
        }
        self.compute_primal();
        Ok(match outcome {
            Outcome::Optimal if !keep_costs && self.nonboxed_dual_infeasible() => {
                Some(Status::Unbounded)
            }
            Outcome::Optimal | Outcome::Restart => None,
            Outcome::Stopped(s) => Some(s),
            Outcome::Infeasible | Outcome::Failure => Some(Status::NumericalFailure),
        })
    }

    /// The LP is dual infeasible: unbounded if primal feasible, else
    /// infeasible. Primal feasibility is decided with zero costs, where every
    /// basis is dual feasible.
    fn classify(&mut self, budget: &mut Budget<'_>, iterations: &mut u64) -> Result<Status> {
        let costs = std::mem::replace(&mut self.cost0, vec![0.0; self.n + self.m]);
        self.cost.fill(0.0);
        self.perturbed = false;
        self.compute_dual();
        self.trace("classify_enter", *iterations);
        let status = self.optimize(budget, iterations, false, false, None)?;
        self.trace("classify_finished", *iterations);
        self.cost0 = costs;
        self.cost.clone_from(&self.cost0);
        self.perturbed = false;
        self.compute_dual();
        Ok(match status {
            Status::Optimal => Status::Unbounded,
            s => s,
        })
    }

    /// For up to `limit` basic integer columns with the most fractional
    /// values, the BTRAN row of the basis inverse in original row units.
    /// Advisory only: the exact cut derivation re-aggregates the original
    /// rows with these multipliers and keeps every residual.
    pub fn tableau_order(&self, model: &Model, limit: usize) -> Vec<(usize, usize)> {
        let mut order: Vec<_> = self
            .basic
            .iter()
            .enumerate()
            .filter_map(|(i, &j)| {
                if j >= self.n {
                    return None;
                }
                let original = self.cols[j];
                let value = self.x[j] * self.col_scale[j];
                let fraction = (value - value.round()).abs();
                (model.kinds()[original].is_integral() && fraction > 1e-6)
                    .then_some((i, original, fraction))
            })
            .collect();
        order.sort_by(|a, b| b.2.total_cmp(&a.2).then(a.1.cmp(&b.1)));
        order.truncate(limit);
        order
            .into_iter()
            .map(|(row, column, _)| (row, column))
            .collect()
    }

    /// Degenerate nonbasic structural columns and free columns per row.
    /// Used as branch advice only and independent of certificate tolerances.
    pub fn branching_degeneracy(&self) -> f64 {
        let mut nonbasic = 0;
        let mut degenerate = 0;
        let mut free = 0;
        for j in 0..self.n {
            if self.upper[j] <= self.lower[j] {
                continue;
            }
            if self.state[j] != State::Basic {
                nonbasic += 1;
                degenerate += usize::from(self.d[j].abs() <= self.dtol[j]);
            }
            if self.x[j] > self.lower[j] + self.ptol[j] && self.x[j] < self.upper[j] - self.ptol[j]
            {
                free += 1;
            }
        }
        let share = degenerate as f64 / (nonbasic as f64).max(1.);
        let ratio = free as f64 / (self.m as f64).max(1.);
        let dual = if share >= 0.8 {
            10f64.powf(10. * (share - 0.7))
        } else {
            1.
        };
        dual * if ratio >= 2. { 10. * ratio } else { 1. }
    }

    pub fn tableau_weights(&mut self, model: &Model, basis_row: usize) -> Option<Vec<f64>> {
        #[cfg(feature = "simplex-ab")]
        if self.reference.is_some() {
            return self.reference_weights(model, basis_row);
        }
        let mut rho = vec![0.; self.m];
        rho[basis_row] = 1.;
        let mut index = Vec::new();
        self.lu.as_mut()?.btran_unit_indexed(
            basis_row,
            &mut rho,
            &mut index,
            self.controls.seeded_update_solve_limit,
        );
        let mut weights = vec![0.; model.m()];
        for (k, &row) in self.rows.iter().enumerate() {
            weights[row] = rho[k] * self.row_scale[k];
        }
        weights.iter().all(|v| v.is_finite()).then_some(weights)
    }
    /// The LP of `model`, which must extend this LP's model by appended rows:
    /// the combinatorial basis and nonbasic states are kept, the new rows'
    /// logicals become basic, and the enlarged factorization is rebuilt.
    pub fn extend_rows(&self, model: &Model, old_rows: usize) -> Result<Self> {
        if old_rows > model.m() || self.rows.iter().any(|&i| i >= old_rows) {
            return Err(Error::Backend("basis row mapping changed".into()));
        }
        let mut keep_rows = vec![true; model.m()];
        keep_rows[..old_rows].fill(false);
        for &i in &self.rows {
            keep_rows[i] = true;
        }
        let mut keep = vec![false; model.n()];
        for &j in &self.cols {
            keep[j] = true;
        }
        let mut next = Self::new(model, &keep_rows, &keep, self.controls)?;
        if next.cols != self.cols || !next.rows.starts_with(&self.rows) {
            return Err(Error::Backend("basis row mapping changed".into()));
        }
        next.basic[..self.m].copy_from_slice(&self.basic);
        next.state[..self.n + self.m].copy_from_slice(&self.state);
        next.weight[..self.m].copy_from_slice(&self.weight);
        next.primal_stale = true;
        next.dual_stale = true;
        next.next_id = self.next_id;
        next.stats = self.stats;
        Ok(next)
    }

    /// Rebuild after rows have been deleted. The old combinatorial basis
    /// refers to row positions in the old LP, so start with its logicals.
    pub fn rebuild_rows(&self, model: &Model, keep_rows: &[bool]) -> Result<Self> {
        let mut keep_columns = vec![false; model.n()];
        for &j in &self.cols {
            keep_columns[j] = true;
        }
        let mut next = Self::new(model, keep_rows, &keep_columns, self.controls)?;
        next.next_id = self.next_id;
        next.stats = self.stats;
        Ok(next)
    }

    /// Solves the LP from the current basis. `Optimal` is declared only with
    /// primal and dual values recomputed from scratch and feasible; with
    /// `fresh_optimum` (cold solves), also on a fresh factorization.
    pub fn solve(&mut self, budget: &mut Budget<'_>, fresh_optimum: bool) -> Result<Status> {
        self.solve_with_limit(budget, fresh_optimum, None)
    }

    pub fn solve_verified_cutoff(
        &mut self,
        budget: &mut Budget<'_>,
        model: &Model,
        bounds: &lp_ip_craft::Bounds,
        upper: f64,
        lattice: bool,
    ) -> Result<(Status, Option<f64>)> {
        let constant = self.sign
            * (model.objective_offset()
                + self
                    .col_of
                    .iter()
                    .enumerate()
                    .filter(|&(_, &col)| col == NIL)
                    .map(|(j, _)| self.fixed[j] * model.objective()[j])
                    .sum::<f64>());
        let mut cutoff = Cutoff {
            model,
            bounds,
            upper,
            constant,
            interval: budget.settings.dual_cutoff_interval,
            lattice,
            verified: None,
        };
        let status = self.solve_with_limit(budget, false, Some(&mut cutoff))?;
        Ok((status, cutoff.verified))
    }

    fn crosses_cutoff(&mut self, cutoff: &mut Cutoff<'_>) -> Result<bool> {
        let estimate = cutoff.constant
            + self.cost_scale
                * self.cost0[..self.n]
                    .iter()
                    .zip(&self.x)
                    .map(|(c, x)| c * x)
                    .sum::<f64>();
        let screen = crate::incumbent::cutoff_screen(cutoff.upper, cutoff.lattice);
        if estimate < screen - 1e-7 * (1. + cutoff.upper.abs()) {
            return Ok(false);
        }
        let mut prices: Vec<_> = self.basic.iter().map(|&j| self.cost0[j]).collect();
        self.lu
            .as_mut()
            .expect("factorized basis")
            .btran(&mut prices);
        let mut row_duals = vec![0.; cutoff.model.m()];
        for (k, &i) in self.rows.iter().enumerate() {
            let price = prices[k];
            if (price > 0. && self.lower[self.n + k].is_finite())
                || (price < 0. && self.upper[self.n + k].is_finite())
            {
                row_duals[i] = self.sign * self.cost_scale * self.row_scale[k] * price;
            }
        }
        if row_duals.iter().any(|v| !v.is_finite()) {
            return Ok(false);
        }
        let report =
            lp_ip_craft::safe_dual_bound_with_bounds(cutoff.model, cutoff.bounds, &row_duals)?;
        #[cfg(feature = "decision-capture")]
        let raw = report.bound.map(|b| crate::oriented(cutoff.model, b));
        cutoff.verified = report
            .bound
            .map(|b| crate::oriented(cutoff.model, b))
            .map(|b| {
                if cutoff.lattice {
                    crate::incumbent::lattice_ceil(b)
                } else {
                    b
                }
            })
            .filter(|&b| b >= cutoff.upper);
        #[cfg(feature = "decision-capture")]
        if let Some(b) = cutoff.verified {
            crate::decision_capture::push(crate::decision_capture::Proof {
                source: "in_simplex",
                j: None,
                side: None,
                value: None,
                sequence: None,
                lower: cutoff.bounds.lower.clone(),
                upper: cutoff.bounds.upper.clone(),
                bound: b,
                raw: raw.filter(|&r| r != b),
                row_duals,
            });
        }
        Ok(cutoff.verified.is_some())
    }

    fn solve_with_limit(
        &mut self,
        budget: &mut Budget<'_>,
        fresh_optimum: bool,
        cutoff: Option<&mut Cutoff<'_>>,
    ) -> Result<Status> {
        #[cfg(feature = "simplex-ab")]
        if crate::simplex_ab::active() {
            let started = std::time::Instant::now();
            let before = budget.pivots;
            let result = self.solve_kernel(budget, fresh_optimum, cutoff);
            crate::simplex_ab::record(started, budget.pivots - before, false);
            return result;
        }
        self.solve_kernel(budget, fresh_optimum, cutoff)
    }

    fn solve_kernel(
        &mut self,
        budget: &mut Budget<'_>,
        fresh_optimum: bool,
        cutoff: Option<&mut Cutoff<'_>>,
    ) -> Result<Status> {
        self.ray = None;
        self.recession = None;
        self.basis_id = None;
        if let Some(s) = budget.stop() {
            return Ok(s);
        }
        #[cfg(feature = "work-budget")]
        if !crate::work_budget::heuristic_lp() {
            return Ok(budget.stop().unwrap_or(Status::IterationLimit));
        }
        #[cfg(feature = "simplex-ab")]
        if let Some(factory) = crate::simplex_ab::factory() {
            if cutoff.is_some() {
                return Err(Error::Backend(
                    "comparison LP requires full reoptimization".into(),
                ));
            }
            return self.solve_reference(factory, budget);
        }
        let perturb_cold = self.controls.cold_start_perturbation
            && fresh_optimum
            && self.lu.is_none()
            && self.stats.refactors == 0
            && self.basic.iter().copied().eq(self.n..self.n + self.m);
        if self.lu.is_none() {
            self.refactor()?;
            self.dual_stale = true;
        }
        if self.dual_stale {
            self.compute_dual();
        }
        if self.primal_stale {
            self.compute_primal();
        }
        // Phase I classifies the original costs. Leave its starting basis
        // alone when nonboxed variables need dual infeasibility repair.
        if perturb_cold && !self.nonboxed_dual_infeasible() && self.choose_row().is_some() {
            self.perturb();
        }
        let mut iterations = 0u64;
        self.fresh_optimum = fresh_optimum;
        self.optimize(budget, &mut iterations, true, perturb_cold, cutoff)
    }

    /// Restartable driver: dual phase 1 when needed, phase 2, and the final
    /// unperturbed recomputation. Without `classify`, dual infeasibility can
    /// only come from perturbation drift (zero costs) and is recomputed away.
    fn optimize(
        &mut self,
        budget: &mut Budget<'_>,
        iterations: &mut u64,
        classify: bool,
        carry_phase_one_costs: bool,
        mut cutoff: Option<&mut Cutoff<'_>>,
    ) -> Result<Status> {
        let mut fresh = self.fresh_optimum;
        // Useful pivots may require many cost cleanups/refactorizations. Bound
        // consecutive no-progress restarts, not the number of successful ones.
        // The pivot guard and shared user budget still bound the whole solve.
        let mut previous_iterations = *iterations;
        let mut stalled_restarts = 0;
        loop {
            if let Some(status) = budget.stop() {
                return Ok(status);
            }
            if *iterations > previous_iterations {
                stalled_restarts = 0;
            } else {
                stalled_restarts += 1;
                if stalled_restarts > 12 {
                    self.trace("stalled_restart_limit", *iterations);
                    return Ok(Status::NumericalFailure);
                }
            }
            previous_iterations = *iterations;
            self.trace("restart", *iterations);
            if self.flip_to_dual_feasible() > 0 {
                self.compute_primal();
            }
            if self.nonboxed_dual_infeasible() {
                if self.unperturb() {
                    self.compute_dual();
                    continue;
                }
                if !classify {
                    self.compute_dual();
                    continue;
                }
                match self.phase_one(budget, iterations, carry_phase_one_costs)? {
                    None => continue,
                    Some(Status::Unbounded) => {
                        self.trace("dual_unbounded", *iterations);
                        return self.classify(budget, iterations);
                    }
                    Some(s) => return Ok(s),
                }
            }
            match self.phase_two(budget, iterations, cutoff.as_deref_mut())? {
                Outcome::Optimal => {
                    self.unperturb();
                    if fresh && self.lu().updates() > 0 && self.refactor()? {
                        self.compute_dual();
                        continue;
                    }
                    self.compute_dual();
                    self.compute_primal();
                    if self.flip_to_dual_feasible() > 0 {
                        self.compute_primal();
                    }
                    if self.nonboxed_dual_infeasible() || self.choose_row().is_some() {
                        fresh = true; // recheck on a fresh factorization
                        continue;
                    }
                    self.trace("optimal", *iterations);
                    return Ok(Status::Optimal);
                }
                Outcome::Restart => continue,
                Outcome::Infeasible => {
                    if self.unperturb() {
                        self.compute_dual();
                    }
                    return Ok(Status::Infeasible);
                }
                Outcome::Stopped(s) => {
                    if self.unperturb() {
                        self.compute_dual();
                    }
                    return Ok(s);
                }
                Outcome::Failure => {
                    self.trace("phase2_failure", *iterations);
                    return Ok(Status::NumericalFailure);
                }
            }
        }
    }
}

/// Row-wise copy of a scaled column matrix, with sorted column indices.
fn row_storage(
    m: usize,
    col_start: &[usize],
    col_index: &[usize],
    col_value: &[f64],
) -> (Vec<usize>, Vec<usize>, Vec<f64>) {
    let mut row_start = vec![0usize; m + 1];
    for &k in col_index {
        row_start[k + 1] += 1;
    }
    for k in 0..m {
        row_start[k + 1] += row_start[k];
    }
    let mut fill = row_start.clone();
    let mut row_index = vec![0usize; col_index.len()];
    let mut row_value = vec![0.0; col_value.len()];
    for (j, offsets) in col_start.windows(2).enumerate() {
        for e in offsets[0]..offsets[1] {
            let k = col_index[e];
            row_index[fill[k]] = j;
            row_value[fill[k]] = col_value[e];
            fill[k] += 1;
        }
    }
    (row_start, row_index, row_value)
}

/// `v * scale` for a finite or infinite bound; finite bounds must stay finite.
#[derive(Clone, Copy)]
enum Side {
    Lower,
    Upper,
}

/// A bound times a power-of-two scale. The product is exact unless it is
/// subnormal; an inexact one, an underflow to zero included, moves outward
/// by one subnormal step, so the scaled LP still relaxes the bound.
fn scaled(v: f64, scale: f64, side: Side) -> Result<f64> {
    if !v.is_finite() {
        return Ok(v);
    }
    let s = v * scale;
    if !s.is_finite() {
        return Err(Error::Unsupported(
            "bound out of range after power-of-two scaling".into(),
        ));
    }
    if s / scale == v {
        return Ok(s);
    }
    // |s| is subnormal, where neighbours are one smallest step apart.
    let step = f64::from_bits(1);
    Ok(match side {
        Side::Lower if s / scale > v => s - step,
        Side::Upper if s / scale < v => s + step,
        _ => s,
    })
}

/// Geometric-mean row and column scaling followed by column equilibration,
/// rounded to powers of two.
fn scale_factors(
    m: usize,
    col_start: &[usize],
    col_index: &[usize],
    col_value: &[f64],
) -> (Vec<f64>, Vec<f64>) {
    let n = col_start.len() - 1;
    let mut r = vec![1.0; m];
    let mut s = vec![1.0; n];
    let (small, large) = col_value
        .iter()
        .fold((f64::INFINITY, 0.0_f64), |(a, b), v| {
            (a.min(v.abs()), b.max(v.abs()))
        });
    if small >= 1.0 / 32.0 && large <= 32.0 {
        return (r, s); // already well scaled
    }
    let mut lo = vec![0.0_f64; m];
    let mut hi = vec![0.0_f64; m];
    for _ in 0..4 {
        lo.fill(f64::INFINITY);
        hi.fill(0.0);
        for j in 0..n {
            for e in col_start[j]..col_start[j + 1] {
                let (k, v) = (col_index[e], col_value[e].abs() * s[j]);
                lo[k] = lo[k].min(v);
                hi[k] = hi[k].max(v);
            }
        }
        for k in 0..m {
            if hi[k] > 0.0 {
                r[k] = 1.0 / (lo[k].sqrt() * hi[k].sqrt());
            }
        }
        for j in 0..n {
            let (mut a, mut b) = (f64::INFINITY, 0.0_f64);
            for e in col_start[j]..col_start[j + 1] {
                let v = col_value[e].abs() * r[col_index[e]];
                a = a.min(v);
                b = b.max(v);
            }
            if b > 0.0 {
                s[j] = 1.0 / (a.sqrt() * b.sqrt());
            }
        }
    }
    for v in &mut r {
        *v = pow2(*v);
    }
    for j in 0..n {
        let mut b = 0.0_f64;
        for e in col_start[j]..col_start[j + 1] {
            b = b.max(col_value[e].abs() * r[col_index[e]]);
        }
        s[j] = if b > 0.0 { pow2(1.0 / b) } else { 1.0 };
    }
    (r, s)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::NativeOptions;
    use lp_ip_craft::*;

    #[test]
    fn binary_projection_retargets_costs_on_a_warm_basis() {
        let model = Model::new(lp_ip_craft::ModelData {
            sense: Sense::Minimize,
            objective: vec![1., -1.],
            objective_offset: 0.,
            variables: lp_ip_craft::Bounds::new(vec![0.; 2], vec![1.; 2]),
            kinds: vec![VariableKind::Continuous; 2],
            matrix: lp_ip_craft::CsrMatrix::from_dense(1, 2, &[1., 1.]).unwrap(),
            rows: lp_ip_craft::Bounds::new(vec![1.], vec![1.]),
        })
        .unwrap();
        let mut lp = Lp::new(&model, &[true], &[true; 2], controls()).unwrap();
        let mut budget = Budget {
            start: crate::Instant::now(),
            settings: &crate::NativeOptions::default(),
            cancel: &lp_ip_craft::CancellationToken::default(),
            pivots: 0,
        };
        assert_eq!(lp.solve(&mut budget, true).unwrap(), Status::Optimal);
        assert_eq!(lp.point(), [0., 1.]);
        lp.retarget_binary_projection(&[0, 1], &[1., 0.], None);
        assert_eq!(lp.solve(&mut budget, false).unwrap(), Status::Optimal);
        assert_eq!(lp.point(), [1., 0.]);
    }

    #[test]
    fn changing_an_inactive_nonbasic_bound_preserves_the_warm_primal() {
        let model = Model::new(lp_ip_craft::ModelData {
            sense: Sense::Minimize,
            objective: vec![1.],
            objective_offset: 0.,
            variables: lp_ip_craft::Bounds::new(vec![0.], vec![10.]),
            kinds: vec![VariableKind::Continuous],
            matrix: lp_ip_craft::CsrMatrix::from_dense(1, 1, &[1.]).unwrap(),
            rows: lp_ip_craft::Bounds::new(vec![f64::NEG_INFINITY], vec![4.]),
        })
        .unwrap();
        let (status, mut lp) = solve(&model);
        assert_eq!(status, Status::Optimal);
        assert_eq!(lp.point(), [0.]);
        assert!(!lp.primal_stale);

        lp.set_bound(0, 0., 8.).unwrap();
        assert!(!lp.primal_stale);
        lp.set_bound(0, 1., 8.).unwrap();
        assert!(lp.primal_stale);
        lp.compute_primal();
        assert_eq!(lp.point(), [1.]);
    }

    fn controls() -> Controls {
        Controls {
            threads: 1,
            pivot_tolerance: 1e-9,
            refactor_interval: 16,
            basis_restore_update_limit: 16,
            adaptive_refactor: true,
            basis_update: crate::BasisUpdate::ForrestTomlin,
            factor_pivot_search: 4,
            factor_ordering: crate::FactorOrdering::Auto,
            max_factor_entries: usize::MAX,
            factor_replay: false,
            adaptive_pricing: true,
            seeded_ftran_limit: 0,
            seeded_update_solve_limit: 0,
            cold_start_perturbation: false,
            devex: false,
            steepest_edge: true,
            feasibility: 1e-7,
            dual: 1e-7,
        }
    }

    fn solve(model: &Model) -> (Status, Lp) {
        let settings = NativeOptions::default();
        let cancel = CancellationToken::default();
        let mut budget = Budget {
            start: std::time::Instant::now(),
            settings: &settings,
            cancel: &cancel,
            pivots: 0,
        };
        let mut lp = Lp::new(
            model,
            &vec![true; model.m()],
            &vec![true; model.n()],
            controls(),
        )
        .unwrap();
        let status = lp.solve(&mut budget, true).unwrap();
        (status, lp)
    }

    #[test]
    fn phase_one_can_carry_working_costs_and_still_optimize_original_costs() {
        let model = Model::new(ModelData {
            sense: Sense::Minimize,
            objective: vec![-1.],
            objective_offset: 0.,
            variables: Bounds::new(vec![0.], vec![f64::INFINITY]),
            kinds: vec![VariableKind::Continuous],
            matrix: CsrMatrix::from_dense(1, 1, &[1.]).unwrap(),
            rows: Bounds::new(vec![f64::NEG_INFINITY], vec![10.]),
        })
        .unwrap();
        let settings = NativeOptions::default();
        let cancel = CancellationToken::default();
        let mut budget = Budget {
            start: std::time::Instant::now(),
            settings: &settings,
            cancel: &cancel,
            pivots: 0,
        };
        let mut lp = Lp::new(&model, &[true], &[true], controls()).unwrap();
        lp.refactor().unwrap();
        // This working objective has a dual-feasible logical basis and
        // prefers x = 0. Cleanup must recover x = 10 for the original cost.
        lp.cost[0] = 1.;
        lp.perturbed = true;
        lp.compute_dual();
        let mut iterations = 0;
        assert_eq!(
            lp.phase_one(&mut budget, &mut iterations, true).unwrap(),
            None
        );
        assert!(lp.perturbed);
        assert_eq!(lp.stats.phase_one_cost_carries, 1);
        assert_eq!(
            lp.optimize(&mut budget, &mut iterations, true, true, None)
                .unwrap(),
            Status::Optimal,
        );
        assert!(!lp.perturbed);
        assert_eq!(lp.point(), vec![10.]);
    }

    #[test]
    fn wider_snapshot_restore_reuses_the_lu_and_preserves_the_relaxation() {
        let n = 20;
        let coefficients: Vec<_> = (0..n * n).map(|k| f64::from(k / n == k % n)).collect();
        let model = Model::new(ModelData {
            sense: Sense::Maximize,
            objective: vec![1.; n],
            objective_offset: 0.,
            variables: Bounds::new(vec![0.; n], vec![2.; n]),
            kinds: vec![VariableKind::Continuous; n],
            matrix: CsrMatrix::from_dense(n, n, &coefficients).unwrap(),
            rows: Bounds::new(vec![f64::NEG_INFINITY; n], vec![1.; n]),
        })
        .unwrap();
        let snapshot = Basis {
            id: 17,
            basic: (0..n).collect(),
            state: vec![State::Basic; n]
                .into_iter()
                .chain(vec![State::Upper; n])
                .collect(),
            weight: vec![1.; n],
        };
        let settings = NativeOptions::default();
        let cancel = CancellationToken::default();
        for (limit, warm) in [(16, 0), (32, 1)] {
            let mut controls = controls();
            controls.refactor_interval = 128;
            controls.basis_restore_update_limit = limit;
            let mut lp = Lp::new(&model, &[true; 20], &[true; 20], controls).unwrap();
            lp.refactor().unwrap();
            lp.restore(&snapshot);
            assert_eq!(lp.stats.warm_restores, warm);
            let mut budget = Budget {
                start: std::time::Instant::now(),
                settings: &settings,
                cancel: &cancel,
                pivots: 0,
            };
            assert_eq!(lp.solve(&mut budget, false).unwrap(), Status::Optimal);
            assert_eq!(lp.point(), vec![1.; n]);
        }
    }

    #[test]
    fn recompute_dual_respects_perturbed_basic_logical_cost() {
        let model = Model::new(ModelData {
            sense: Sense::Minimize,
            objective: vec![0.],
            objective_offset: 0.,
            variables: Bounds::new(vec![0.], vec![1.]),
            kinds: vec![VariableKind::Continuous],
            matrix: CsrMatrix::from_dense(1, 1, &[1.]).unwrap(),
            rows: Bounds::new(vec![f64::NEG_INFINITY], vec![1.]),
        })
        .unwrap();
        let mut lp = Lp::new(&model, &[true], &[true], controls()).unwrap();
        lp.refactor().unwrap();
        // Simulate a nonbasic logical whose perturbed cost survived its
        // pivot into the current basis.
        lp.perturbed = true;
        lp.cost[lp.n] = -1e-6;
        lp.compute_dual();
        assert_eq!(lp.pi[0], 1e-6);
        assert_eq!(lp.d[0], -lp.col_value[0] * 1e-6);
        lp.unperturb();
        lp.compute_dual();
        assert_eq!(lp.pi[0], 0.);
    }

    #[test]
    fn column_and_row_prices_match_on_dense_btran_with_logical_columns() {
        let m = 128;
        let n = 2 * m;
        let a: Vec<f64> = (0..m * n)
            .map(|e| if e / n == e % n { 4. } else { 0.125 })
            .collect();
        let model = Model::new(ModelData {
            sense: Sense::Minimize,
            objective: vec![1.; n],
            objective_offset: 0.,
            variables: Bounds::new(vec![0.; n], vec![2.; n]),
            kinds: vec![VariableKind::Continuous; n],
            matrix: CsrMatrix::from_dense(m, n, &a).unwrap(),
            rows: Bounds::new(vec![f64::NEG_INFINITY; m], vec![10.; m]),
        })
        .unwrap();
        let mut settings = controls();
        settings.basis_update = crate::BasisUpdate::Eta;
        let mut lps: Vec<Lp> = [false, true]
            .into_iter()
            .map(|column| {
                let mut c = settings;
                c.adaptive_pricing = column;
                let mut lp = Lp::new(&model, &vec![true; m], &vec![true; n], c).unwrap();
                for i in 0..m {
                    lp.basic[i] = i;
                    lp.state[i] = State::Basic;
                    lp.state[n + i] = State::Upper;
                }
                lp.refactor().unwrap();
                lp
            })
            .collect();
        for r in [0, 17, 127] {
            for lp in &mut lps {
                lp.compute_row(r);
            }
            for (a, b) in lps[0].alpha.iter().zip(&lps[1].alpha) {
                assert!((a - b).abs() < 1e-12);
            }
        }
        assert!(lps[0].stats.row_pricings > 0);
        assert!(lps[1].stats.column_pricings > 0);
    }

    #[test]
    fn basic_logicals_keep_zero_reduced_cost_under_perturbed_costs() {
        let n = 3;
        let model = Model::new(ModelData {
            sense: Sense::Minimize,
            objective: vec![1., 2., 3.],
            objective_offset: 0.,
            variables: Bounds::new(vec![0.; n], vec![1.; n]),
            kinds: vec![VariableKind::Continuous; n],
            matrix: CsrMatrix::from_dense(3, n, &[2., 1., 0., 1., 3., 1., 0., 1., 4.]).unwrap(),
            rows: Bounds::new(vec![f64::NEG_INFINITY; 3], vec![4.; 3]),
        })
        .unwrap();
        let mut lp = Lp::new(&model, &[true; 3], &[true; 3], controls()).unwrap();
        // Columns 0 and 2 and the logical of row 1 are basic.
        lp.basic = vec![0, n + 1, 2];
        lp.state = vec![
            State::Basic,
            State::Lower,
            State::Basic,
            State::Upper,
            State::Basic,
            State::Upper,
        ];
        lp.refactor().unwrap();
        // A perturbed or shifted logical cost, as `perturb` and `pivot` leave them.
        lp.cost[n + 1] = 3e-6;
        lp.cost[0] += 1e-6;
        lp.compute_dual();
        assert_eq!(lp.pi[1], -3e-6);
        for &j in &[0, 2] {
            let mut d = lp.cost[j];
            for e in lp.col_start[j]..lp.col_start[j + 1] {
                d -= lp.col_value[e] * lp.pi[lp.col_index[e]];
            }
            assert!(d.abs() < 1e-15, "basic column {j}: {d}");
        }
        // Nonbasic reduced costs follow from the same prices.
        let mut d1 = lp.cost[1];
        for e in lp.col_start[1]..lp.col_start[2] {
            d1 -= lp.col_value[e] * lp.pi[lp.col_index[e]];
        }
        assert!((lp.d[1] - d1).abs() < 1e-15);
        assert!((lp.d[n] - (lp.cost[n] + lp.pi[0])).abs() < 1e-15);
    }

    #[test]
    fn subnormal_bounds_round_outward_after_scaling() {
        let tiny = f64::from_bits(1);
        let quarter = 0.25;
        // Exact products, subnormal ones included, are kept.
        assert_eq!(scaled(8. * tiny, quarter, Side::Lower).unwrap(), 2. * tiny);
        assert_eq!(scaled(-3., quarter, Side::Upper).unwrap(), -0.75);
        // Underflow and inexact subnormal products move outward.
        assert_eq!(scaled(tiny, quarter, Side::Lower).unwrap(), 0.);
        assert_eq!(scaled(tiny, quarter, Side::Upper).unwrap(), tiny);
        assert_eq!(scaled(-tiny, quarter, Side::Lower).unwrap(), -tiny);
        assert_eq!(scaled(-tiny, quarter, Side::Upper).unwrap(), 0.);
        assert_eq!(scaled(3. * tiny, 0.5, Side::Lower).unwrap(), tiny);
        assert_eq!(scaled(3. * tiny, 0.5, Side::Upper).unwrap(), 2. * tiny);
        assert!(scaled(f64::MAX, 4., Side::Upper).is_err());
        // A row bound of the smallest subnormal under a 1/1024 row scale.
        let model = Model::new(ModelData {
            sense: Sense::Minimize,
            objective: vec![1., 1.],
            objective_offset: 0.,
            variables: Bounds::new(vec![0.; 2], vec![1.; 2]),
            kinds: vec![VariableKind::Continuous; 2],
            matrix: CsrMatrix::from_dense(1, 2, &[1024., 1024.]).unwrap(),
            rows: Bounds::new(vec![tiny], vec![f64::INFINITY]),
        })
        .unwrap();
        let (status, lp) = solve(&model);
        assert_eq!(status, Status::Optimal);
        assert!(lp.lower[2] <= tiny * lp.row_scale[0]);
    }

    #[test]
    fn cached_pricing_matches_full_scan_after_sparse_changes_and_reset() {
        let m = 1025;
        let model = Model::new(ModelData {
            sense: Sense::Minimize,
            objective: vec![0.; m],
            objective_offset: 0.,
            variables: Bounds::new(vec![0.; m], vec![2.; m]),
            kinds: vec![VariableKind::Continuous; m],
            matrix: CsrMatrix::new(m, m, (0..=m).collect(), (0..m).collect(), vec![1.; m]),
            rows: Bounds::new(vec![0.; m], vec![1.; m]),
        })
        .unwrap();
        let mut lp = Lp::new(&model, &vec![true; m], &vec![true; m], controls()).unwrap();
        for step in 0..300 {
            let p = (step * 67) % m;
            lp.x[lp.basic[p]] = (step % 7) as f64 - 3.;
            lp.weight[p] = 1. + (step % 3) as f64;
            lp.price_dirty[p / PRICE_BLOCK] = true;
            let mut expected = None;
            let mut score = 0.;
            for r in 0..m {
                let s = lp.row_score(r);
                if s > score {
                    score = s;
                    expected = Some(r);
                }
            }
            assert_eq!(lp.choose_row(), expected);
            assert_eq!(lp.choose_row(), expected);
            if step % 17 == 0 {
                lp.reset_to_slack();
            }
            if step % 23 == 0 {
                lp.set_bound(p, 0., 1.).unwrap();
            }
        }
    }

    #[test]
    fn scaling_is_by_powers_of_two() {
        for v in [1e-11, 0.3, 1.0, 7.0, 1e9] {
            let p = pow2(v);
            assert_eq!(p.to_bits() & ((1u64 << 52) - 1), 0, "{p}");
            assert!(p / v < 1.5 && v / p < 1.5);
        }
    }

    #[test]
    fn production_lp_duals_match_the_tutorial() {
        let model = Model::new(ModelData {
            sense: Sense::Maximize,
            objective: vec![45.0, 80.0, 110.0],
            objective_offset: 0.0,
            variables: Bounds::non_negative(3),
            kinds: vec![VariableKind::Continuous; 3],
            matrix: CsrMatrix::from_dense(
                3,
                3,
                &[5.0, 20.0, 25.0, 10.0, 15.0, 20.0, 1.0, 3.0, 5.0],
            )
            .unwrap(),
            rows: Bounds::new(vec![f64::NEG_INFINITY; 3], vec![400.0, 450.0, 60.0]),
        })
        .unwrap();
        let (status, lp) = solve(&model);
        assert_eq!(status, Status::Optimal);
        let x = lp.point();
        for (a, b) in x.iter().zip([30.0, 10.0, 0.0]) {
            assert!((a - b).abs() < 1e-9, "{x:?}");
        }
        let duals = lp.duals(&model);
        for (a, b) in duals.row_duals.iter().zip([0.0, 11.0 / 3.0, 25.0 / 3.0]) {
            assert!((a - b).abs() < 1e-9, "{duals:?}");
        }
        assert!(check::lp_residuals(&model, &x, &duals).unwrap().max() < 1e-9);
    }

    #[test]
    fn alternate_pricing_recovers_a_guarded_lp_and_shares_its_pivot_budget() {
        // This basis takes five weighted pivots or three unweighted ones.
        let model = Model::new(ModelData {
            sense: Sense::Maximize,
            objective: vec![3., 16., 10., 3.],
            objective_offset: 0.,
            variables: Bounds::new(vec![0.; 4], vec![2.; 4]),
            kinds: vec![VariableKind::Continuous; 4],
            matrix: CsrMatrix::from_dense(
                3,
                4,
                &[19., 2., 12., 18., 1., 9., 5., 19., 4., 11., 14., 12.],
            )
            .unwrap(),
            rows: Bounds::new(vec![f64::NEG_INFINITY; 3], vec![25., 14., 21.]),
        })
        .unwrap();
        for (limit, expected) in [(None, Status::Optimal), (Some(5), Status::IterationLimit)] {
            let options = NativeOptions {
                iteration_limit: limit,
                ..Default::default()
            };
            let cancel = CancellationToken::default();
            let mut budget = Budget {
                settings: &options,
                cancel: &cancel,
                start: std::time::Instant::now(),
                pivots: 0,
            };
            let mut lp = Lp::new(&model, &[true; 3], &[true; 4], controls()).unwrap();
            lp.iteration_guard = 3;
            assert_eq!(
                lp.solve(&mut budget, true).unwrap(),
                Status::NumericalFailure
            );
            assert_eq!(budget.pivots, 4);
            assert_eq!(lp.retry_unweighted(&mut budget).unwrap(), expected);
            assert!(lp.controls.steepest_edge);
            assert_eq!(budget.pivots, limit.unwrap_or(7));
            if expected == Status::Optimal {
                assert!(
                    check::lp_residuals(&model, &lp.point(), &lp.duals(&model))
                        .unwrap()
                        .max()
                        < 1e-7
                );
            }
        }
    }

    #[test]
    fn mixed_lattice_checks_a_fractional_relaxation_bound_below_the_incumbent() {
        let model = Model::new(ModelData {
            sense: Sense::Minimize,
            objective: vec![1., 0.],
            objective_offset: 0.,
            variables: Bounds::new(vec![0.; 2], vec![1.; 2]),
            kinds: vec![VariableKind::Binary, VariableKind::Continuous],
            matrix: CsrMatrix::from_dense(1, 2, &[2., -1.]).unwrap(),
            rows: Bounds::new(vec![1.], vec![f64::INFINITY]),
        })
        .unwrap();
        assert!(crate::incumbent::integer_lattice(&model));
        let (status, mut lp) = solve(&model);
        assert_eq!(status, Status::Optimal);
        assert_eq!(lp.point(), vec![0.5, 0.]);
        let mut cutoff = Cutoff {
            model: &model,
            bounds: model.variables(),
            upper: 1.,
            constant: 0.,
            interval: 1,
            lattice: false,
            verified: None,
        };
        assert!(!lp.crosses_cutoff(&mut cutoff).unwrap());
        cutoff.lattice = true;
        assert!(lp.crosses_cutoff(&mut cutoff).unwrap());
        assert_eq!(cutoff.verified, Some(1.));
    }

    /// The in-simplex cutoff may stop a warm node LP only with an outward-safe
    /// bound at or above the cutoff, never above the node's LP optimum, and
    /// never when the cutoff lies above that optimum. Both senses, an
    /// objective offset and narrowed node boxes are covered.
    #[test]
    fn verified_simplex_cutoff_is_a_safe_node_bound() {
        let mut state = 0x9e37_79b9_7f4a_7c15u64;
        let mut next = move || {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            state
        };
        let settings = NativeOptions {
            dual_cutoff_interval: 1,
            ..Default::default()
        };
        let cancel = CancellationToken::default();
        let (mut cut, mut kept) = (0, 0);
        for case in 0..60usize {
            let (m, n) = (6 + case % 5, 10 + case % 7);
            let a: Vec<f64> = (0..m * n)
                .map(|_| {
                    let r = next();
                    if r % 3 == 0 {
                        ((r >> 8) % 9) as f64 - 4.
                    } else {
                        0.
                    }
                })
                .collect();
            let model = Model::new(ModelData {
                sense: if case % 2 == 0 {
                    Sense::Minimize
                } else {
                    Sense::Maximize
                },
                objective: (0..n).map(|_| ((next() >> 8) % 11) as f64 - 5.).collect(),
                objective_offset: 1.5,
                variables: Bounds::new(vec![0.; n], vec![3.; n]),
                kinds: vec![VariableKind::Continuous; n],
                matrix: CsrMatrix::from_dense(m, n, &a).unwrap(),
                rows: Bounds::new(vec![f64::NEG_INFINITY; m], vec![4.; m]),
            })
            .unwrap();
            // The node removes about half of the columns the root optimum
            // uses, so the warm dual simplex has to climb; x = 0 stays feasible.
            let (status, root) = solve(&model);
            assert_eq!(status, Status::Optimal);
            let mut node = model.variables().clone();
            for (j, x) in root.point().into_iter().enumerate() {
                if x > 1e-9 && next() % 2 == 0 {
                    node.upper[j] = 0.;
                }
            }
            let mut data = model.data().clone();
            data.variables = node.clone();
            let (status, reference) = solve(&Model::new(data).unwrap());
            if status != Status::Optimal {
                continue;
            }
            let value = |x: Vec<f64>| {
                crate::oriented(
                    &model,
                    model.objective_offset()
                        + model
                            .objective()
                            .iter()
                            .zip(&x)
                            .map(|(c, v)| c * v)
                            .sum::<f64>(),
                )
            };
            let z = value(reference.point());
            let tol = 1e-7 * (1. + z.abs());
            for upper in [z - 0.5, z - 1e-3, z + 1e-6, z + 0.5] {
                let (status, mut lp) = solve(&model);
                assert_eq!(status, Status::Optimal);
                lp.set_bounds(&node.lower, &node.upper).unwrap();
                let mut budget = Budget {
                    start: std::time::Instant::now(),
                    settings: &settings,
                    cancel: &cancel,
                    pivots: 0,
                };
                let (status, bound) = lp
                    .solve_verified_cutoff(&mut budget, &model, &node, upper, false)
                    .unwrap();
                if let Some(b) = bound {
                    assert!(
                        b >= upper && b <= z + tol,
                        "case {case}: {b} vs {upper}, {z}"
                    );
                    assert_eq!(status, Status::GapLimit);
                    cut += 1;
                } else {
                    assert_eq!(status, Status::Optimal, "case {case}");
                    assert!((value(lp.point()) - z).abs() <= tol, "case {case}");
                    kept += 1;
                }
                if upper > z + tol {
                    assert!(bound.is_none(), "case {case}: false cutoff");
                }
            }
        }
        assert!(
            cut > 10 && kept > 10,
            "{cut} cutoffs, {kept} complete solves"
        );
    }

    #[test]
    fn infeasible_rows_have_a_verified_farkas_combination() {
        let model = Model::new(ModelData {
            sense: Sense::Minimize,
            objective: vec![1.0, 1.0],
            objective_offset: 0.0,
            variables: Bounds::new(vec![0.0; 2], vec![1.0; 2]),
            kinds: vec![VariableKind::Continuous; 2],
            matrix: CsrMatrix::from_dense(2, 2, &[1.0, 1.0, 1.0, -1.0]).unwrap(),
            rows: Bounds::new(vec![2.5, f64::NEG_INFINITY], vec![f64::INFINITY, 5.0]),
        })
        .unwrap();
        let (status, lp) = solve(&model);
        assert_eq!(status, Status::Infeasible);
        assert!(lp.infeasibility_verified());
    }

    #[test]
    fn numeric_workers_preserve_dense_reduced_costs_prices_and_touched_order() {
        let m = 73usize;
        let n = 4097usize;
        let mut a = vec![0.; m * n];
        for i in 0..m {
            for j in 0..n {
                a[i * n + j] = if j == i {
                    256.
                } else if (i * 7 + j * 13) % 11 == 0 {
                    0.
                } else {
                    ((i * 37 + j * 19) % 17 + 1) as f64 / 128.
                };
            }
        }
        let model = Model::new(lp_ip_craft::ModelData {
            sense: Sense::Maximize,
            objective: (0..n).map(|j| (1 + j % 7) as f64).collect(),
            objective_offset: 0.,
            variables: lp_ip_craft::Bounds::new(vec![0.; n], vec![2.; n]),
            kinds: vec![lp_ip_craft::VariableKind::Continuous; n],
            matrix: lp_ip_craft::CsrMatrix::from_dense(m, n, &a).unwrap(),
            rows: lp_ip_craft::Bounds::new(vec![f64::NEG_INFINITY; m], vec![512.; m]),
        })
        .unwrap();
        let mut expected = None;
        for threads in [1, 2, 4, 8] {
            let mut c = controls();
            c.threads = threads;
            let mut lp = Lp::new(&model, &vec![true; m], &vec![true; n], c).unwrap();
            lp.state.fill(State::Lower);
            for i in 0..m {
                lp.basic[i] = i;
                lp.state[i] = State::Basic;
            }
            assert!(!lp.refactor().unwrap());
            lp.compute_dual();
            let d: Vec<_> = lp.d.iter().map(|v| v.to_bits()).collect();
            let mut prices = Vec::new();
            for row in [0, m / 2, m - 1] {
                lp.compute_row(row);
                prices.push((
                    lp.alpha.iter().map(|v| v.to_bits()).collect::<Vec<_>>(),
                    lp.touched.clone(),
                ));
            }
            assert_eq!(lp.stats.column_pricings, 3, "exercise dense column pricing");
            let actual = (d, prices);
            if let Some(e) = &expected {
                assert_eq!(&actual, e, "width{threads}");
            } else {
                expected = Some(actual);
            }
            // Reusing the same execution and factor with changed costs must be fresh.
            lp.cost[m] += 0.25;
            lp.compute_dual();
            assert_ne!(lp.d[m].to_bits(), expected.as_ref().unwrap().0[m]);
        }
    }
}
