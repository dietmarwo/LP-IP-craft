//! MIP bound admission from HiGHS 1.16.0 `checkOriginalModelBounds`.
//! See LICENSE-HiGHS.
use super::mip_cliques::{CliqueEdge, Literal, ProbeCliques, complement};
use super::{
    BoundChange, BoundSide, DomainBox, HiGhsLp, HighsRandom, SweepOptions, SweepReduction,
    SweepResult, compensated::Compensated, highs_hash::tie_hash,
};
use std::collections::{BTreeMap, HashSet, VecDeque};

pub(super) struct MipRowWorklist {
    sizes: Vec<usize>,
    singletons: VecDeque<usize>,
    changed: Vec<usize>,
    marked: Vec<bool>,
    column_sizes: Vec<usize>,
    singleton_columns: Vec<usize>,
    changed_columns: Vec<usize>,
    column_marked: Vec<bool>,
    implied: Vec<[Option<(f64, usize)>; 2]>,
    empty_row_conflict: Option<(usize, [f64; 2])>,
    variable_bounds: Vec<BTreeMap<(usize, bool), VariableBound>>,
    variable_bound_sources: Vec<Vec<(usize, usize, bool)>>,
}

#[derive(Clone, Copy)]
struct VariableBound {
    constant: f64,
    coefficient: f64,
    source: Option<usize>,
}

fn fractionality(value: f64) -> f64 {
    (value - value.round()).abs()
}

impl VariableBound {
    fn endpoint(self, value: bool) -> f64 {
        self.constant + if value { self.coefficient } else { 0. }
    }

    fn sign(self, upper: bool) -> bool {
        (self.coefficient < 0.) == upper
    }
}

impl MipRowWorklist {
    fn new(lp: &HiGhsLp) -> Self {
        let mut sizes = vec![0; lp.matrix.rows];
        for &row in &lp.matrix.index {
            sizes[row] += 1;
        }
        Self {
            marked: vec![true; sizes.len()],
            sizes,
            singletons: VecDeque::new(),
            changed: Vec::new(),
            column_sizes: lp.matrix.start.windows(2).map(|w| w[1] - w[0]).collect(),
            singleton_columns: Vec::new(),
            changed_columns: Vec::new(),
            column_marked: vec![true; lp.matrix.columns],
            implied: vec![[None; 2]; lp.matrix.columns],
            empty_row_conflict: None,
            variable_bounds: vec![BTreeMap::new(); lp.matrix.columns],
            variable_bound_sources: vec![Vec::new(); lp.matrix.rows],
        }
    }

    pub(super) fn unlink(&mut self, row: usize) {
        self.invalidate_variable_bound_row(row);
        self.sizes[row] -= 1;
        if self.sizes[row] == 1 {
            self.singletons.push_back(row);
        } else {
            self.mark(row);
        }
    }

    pub(super) fn link(&mut self, row: usize) {
        self.invalidate_variable_bound_row(row);
        self.sizes[row] += 1;
        self.mark(row);
    }

    pub(super) fn mark(&mut self, row: usize) {
        if !self.marked[row] {
            self.changed.push(row);
            self.marked[row] = true;
        }
    }

    pub(super) fn is_singleton(&self, row: usize) -> bool {
        self.sizes[row] == 1
    }

    pub(super) fn unlink_column(&mut self, column: usize) {
        self.column_sizes[column] -= 1;
        if self.column_sizes[column] == 1 {
            self.singleton_columns.push(column);
        } else {
            self.mark_column(column);
        }
    }

    pub(super) fn link_column(&mut self, column: usize) {
        self.column_sizes[column] += 1;
    }

    pub(super) fn mark_column(&mut self, column: usize) {
        if !self.column_marked[column] {
            self.changed_columns.push(column);
            self.column_marked[column] = true;
        }
    }

    fn add_variable_bound(
        &mut self,
        column: usize,
        binary: usize,
        upper: bool,
        bound: VariableBound,
        current: f64,
        tolerance: f64,
    ) {
        let direction = if upper { 1. } else { -1. };
        let strongest = direction * bound.endpoint(bound.sign(upper));
        if bound.coefficient == 0. || strongest >= direction * current - tolerance {
            return;
        }
        self.variable_bounds[column]
            .entry((binary, upper))
            .and_modify(|prior| {
                if strongest < direction * prior.endpoint(prior.sign(upper)) - tolerance {
                    *prior = bound;
                }
            })
            .or_insert(bound);
        if let Some(row) = bound.source {
            let entry = (column, binary, upper);
            if !self.variable_bound_sources[row].contains(&entry) {
                self.variable_bound_sources[row].push(entry);
            }
        }
    }

    pub(super) fn invalidate_variable_bound_row(&mut self, row: usize) {
        for (column, binary, upper) in self.variable_bound_sources[row].drain(..) {
            for side in [upper, !upper] {
                if let Some(bound) = self.variable_bounds[column].get_mut(&(binary, side)) {
                    if bound.source == Some(row) {
                        bound.source = None;
                    }
                }
            }
        }
    }

    pub(super) fn transform_variable_bounds(&mut self, column: usize, scale: f64, constant: f64) {
        for bound in self.implied[column].iter_mut().flatten() {
            bound.0 = (bound.0 - constant) / scale;
        }
        if scale < 0. {
            self.implied[column].swap(0, 1);
        }
        let bounds = &mut self.variable_bounds[column];
        if scale < 0. {
            *bounds = std::mem::take(bounds)
                .into_iter()
                .map(|((binary, side), bound)| ((binary, !side), bound))
                .collect();
        }
        for bound in bounds.values_mut() {
            bound.constant = (bound.constant - constant) / scale;
            bound.coefficient /= scale;
        }
    }

    fn set_implied_bound(
        &mut self,
        column: usize,
        row: usize,
        proposed: (bool, f64),
        bounds: [f64; 2],
        tolerance: f64,
        live_rows: &[usize],
    ) -> bool {
        let (upper, raw) = proposed;
        let values = &mut self.implied[column];
        let inherited = values.map(|bound| {
            bound
                .filter(|&(_, from)| live_rows.binary_search(&from).is_ok())
                .map(|(value, _)| value)
        });
        let [old_lower, old_upper] = [
            inherited[0].unwrap_or(f64::NEG_INFINITY),
            inherited[1].unwrap_or(f64::INFINITY),
        ];
        let threshold = 1000. * tolerance;
        if upper && raw < old_upper - threshold {
            values[1] = Some((raw, row));
            let free = old_lower >= bounds[0] - tolerance
                && old_upper > bounds[1] + tolerance
                && raw <= bounds[1] + tolerance;
            if old_upper >= bounds[1] - tolerance && raw < bounds[1] - tolerance {
                self.mark_column(column);
            }
            free || raw < bounds[1]
        } else if !upper && raw > old_lower + threshold {
            values[0] = Some((raw, row));
            let free = old_upper <= bounds[1] + tolerance
                && old_lower < bounds[0] - tolerance
                && raw >= bounds[0] - tolerance;
            if old_lower <= bounds[0] + tolerance && raw > bounds[0] + tolerance {
                self.mark_column(column);
            }
            free || raw > bounds[0]
        } else {
            false
        }
    }

    fn reset_implied_bound(&mut self, column: usize, row: usize, bounds: [f64; 2]) -> bool {
        let [lower, upper] = &mut self.implied[column];
        let mut changed = false;
        if lower.is_some_and(|(_, origin)| origin == row) {
            changed = lower.take().unwrap().0 > bounds[0];
        }
        if upper.is_some_and(|(_, origin)| origin == row) {
            changed |= upper.take().unwrap().0 < bounds[1];
        }
        changed
    }

    pub(super) fn drain(
        &mut self,
        state: &mut SweepResult,
        integral: &[bool],
        options: SweepOptions,
    ) -> bool {
        while let Some(row) = self.singletons.pop_front() {
            if self.sizes[row] > 1 {
                continue;
            }
            if let Ok(row) = state.rows.binary_search(&row) {
                if !state.mip_reduce_singleton(row, integral, options, self) {
                    return false;
                }
            }
        }
        true
    }

    pub(super) fn note_empty_row_conflict(&mut self, row: usize, sides: [f64; 2]) {
        self.empty_row_conflict = Some((row, sides));
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum MipBoundFailure {
    Column(usize),
    Row(usize),
}

pub struct MipRowPrefix {
    pub state: SweepResult,
    /// Dense position in the reduced state at which the scan stopped.
    pub pending_row: Option<usize>,
    worklist: MipRowWorklist,
    probing_cliques: Option<Vec<CliqueEdge>>,
    probing_counts: BTreeMap<usize, usize>,
    pub(super) probe_work: super::mip_probing::ProbeWork,
    probed_bounds: Vec<(usize, bool, BoundChange)>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum MipFastFailure {
    SingletonRows,
    ChangedRow(usize),
    DoubletonRow(usize),
    SingletonColumn(usize),
    ChangedColumn(usize),
}

impl MipRowPrefix {
    /// Original row and its remaining sides when substitution produces an
    /// empty row that excludes zero.
    pub fn empty_row_conflict(&self) -> Option<(usize, [f64; 2])> {
        self.worklist.empty_row_conflict
    }

    /// Apply the pending clique substitutions inherited through a child launch.
    /// Both column IDs refer to the child's input LP.
    pub fn apply_inherited_clique_substitutions(
        &mut self,
        substitutions: &[(usize, usize, f64, f64)],
        options: SweepOptions,
    ) {
        for &(column, related, scale, constant) in substitutions {
            let Ok(column) = self.state.columns.binary_search(&column) else {
                continue;
            };
            let Ok(related) = self.state.columns.binary_search(&related) else {
                continue;
            };
            self.state.apply_mip_affine(
                column,
                related,
                scale,
                constant,
                options,
                &mut self.worklist,
            );
        }
    }

    // An implied integer bound can force a dual sign when its source is
    // the only unbounded contribution to the corresponding dual activity.
    fn aggregate_dual_rows(&self, integral: &[bool], options: SweepOptions) -> Vec<[bool; 2]> {
        let state = &self.state;
        let lp = state.reduced.as_ref().expect("active MIP");
        let mut dual = vec![[false; 2]; state.rows.len()];
        for (column, &original) in state.columns.iter().enumerate() {
            let range = lp.matrix.start[column]..lp.matrix.start[column + 1];
            if range.len() <= 1 {
                continue;
            }
            for (side, direction) in [(0, 1.), (1, -1.)] {
                let Some((_, source)) = self.worklist.implied[original][side] else {
                    continue;
                };
                let Ok(row) = state.rows.binary_search(&source) else {
                    continue;
                };
                if !self.aggregate_implied_side(column, side, options.primal_tolerance)
                    || direction * lp.cost[column] < 0.
                    || (lp.row_lower[row].is_finite() && lp.row_upper[row].is_finite())
                {
                    continue;
                }
                let mut infinite = range.clone().filter(|&p| {
                    let i = lp.matrix.index[p];
                    if direction * lp.matrix.value[p] > 0. {
                        lp.row_lower[i].is_finite()
                    } else {
                        lp.row_upper[i].is_finite()
                    }
                });
                let Some(pivot) = infinite.next() else {
                    continue;
                };
                if lp.matrix.index[pivot] != row || infinite.next().is_some() {
                    continue;
                }
                let scale = 1. / lp.matrix.value[pivot];
                if integral[original]
                    && !state.mip_row_entries(row).iter().all(|&(j, a)| {
                        integral[state.columns[j]]
                            && fractionality(a * scale) <= options.small_matrix_value
                    })
                {
                    continue;
                }
                dual[row][usize::from(direction * lp.matrix.value[pivot] < 0.)] = true;
            }
        }
        dual
    }

    fn aggregate_implied_side(&self, column: usize, side: usize, tolerance: f64) -> bool {
        let lp = self.state.reduced.as_ref().expect("active MIP");
        let physical = [lp.column_lower[column], lp.column_upper[column]][side];
        if !physical.is_finite() {
            return true;
        }
        self.worklist.implied[self.state.columns[column]][side].is_some_and(|(value, row)| {
            self.state.rows.binary_search(&row).is_ok()
                && if side == 0 {
                    value >= physical - tolerance
                } else {
                    value <= physical + tolerance
                }
        })
    }

    fn visit_implied_dual_sources(&mut self, column: usize, options: SweepOptions) {
        if !self.state.tracks_mip_row_traversal() {
            return;
        }
        let original = self.state.columns[column];
        for (side, direction) in [(0, 1.), (1, -1.)] {
            let lp = self.state.reduced.as_ref().expect("active MIP");
            let Some((_, source)) = self.worklist.implied[original][side] else {
                continue;
            };
            let Ok(row) = self.state.rows.binary_search(&source) else {
                continue;
            };
            if !self.aggregate_implied_side(column, side, options.primal_tolerance)
                || direction * lp.cost[column] < 0.
                || (lp.row_lower[row].is_finite() && lp.row_upper[row].is_finite())
            {
                continue;
            }
            let mut infinite =
                (lp.matrix.start[column]..lp.matrix.start[column + 1]).filter(|&p| {
                    let r = lp.matrix.index[p];
                    if direction * lp.matrix.value[p] > 0. {
                        lp.row_lower[r].is_finite()
                    } else {
                        lp.row_upper[r].is_finite()
                    }
                });
            let Some(pivot) = infinite.next() else {
                continue;
            };
            if lp.matrix.index[pivot] == row && infinite.next().is_none() {
                self.state.visit_mip_coefficient(row, column);
            }
        }
    }

    fn certify_aggregate_doubleton(
        &self,
        row: usize,
        entries: [(usize, f64); 2],
        side: usize,
        integral: &[bool],
        options: SweepOptions,
    ) -> bool {
        let state = &self.state;
        let lp = state.reduced.as_ref().expect("active MIP");
        let [(column, pivot), (retained, other)] = entries;
        let sides = [lp.row_lower[row], lp.row_upper[row]];
        let rhs = sides[side];
        let slope = -other / pivot;
        let intercept = rhs / pivot;
        let range = lp.matrix.start[column]..lp.matrix.start[column + 1];
        if !intercept.is_finite() || !slope.is_finite() {
            return false;
        }
        if integral[state.columns[column]]
            && (!integral[state.columns[retained]]
                || slope != slope.round()
                || intercept != intercept.round()
                || range.clone().any(|p| {
                    let terms = state.mip_row_entries(lp.matrix.index[p]);
                    terms.len() < 2
                        || terms.iter().any(|&(j, a)| {
                            !integral[state.columns[j]]
                                || fractionality(a / lp.matrix.value[p])
                                    > options.small_matrix_value
                        })
                }))
        {
            return false;
        }

        // Restrict this pass to substitutions that preserve the feasible set.
        // The retained box must imply the old bounds on the eliminated column.
        let mut image = [lp.column_lower[retained], lp.column_upper[retained]];
        if slope < 0. {
            image.swap(0, 1);
        }
        for endpoint in &mut image {
            *endpoint = slope.mul_add(*endpoint, intercept);
        }
        if !(image[0] >= lp.column_lower[column] && image[1] <= lp.column_upper[column]) {
            return false;
        }

        // A live opposite row must force the selected side to equality.
        sides[0] == sides[1]
            || range.filter(|&p| lp.matrix.index[p] != row).any(|p| {
                let i = lp.matrix.index[p];
                let a = lp.matrix.value[p];
                let ratio = a / pivot;
                let required = if side == usize::from(ratio > 0.) {
                    lp.row_lower[i] >= ratio * rhs
                } else {
                    lp.row_upper[i] <= ratio * rhs
                };
                required
                    && a == ratio * pivot
                    && state.mip_row_entries(i).iter().all(|&(j, value)| {
                        (j == column && value == a) || (j == retained && value == ratio * other)
                    })
                    && state.mip_row_entries(i).len() == 2
            })
    }

    /// Process implied-free doubletons before the child parallel-row pass.
    pub fn aggregate_implied_doubletons(
        &mut self,
        integral: &[bool],
        options: SweepOptions,
        mut observe: impl FnMut(usize, usize, f64, usize, usize, [(usize, f64); 2]),
    ) -> bool {
        let dual = self.aggregate_dual_rows(integral, options);
        let lp = self.state.reduced.as_ref().expect("active MIP");
        let mut candidates = Vec::new();
        for (row, &id) in self.state.rows.iter().enumerate() {
            if self.worklist.sizes[id] != 2 {
                continue;
            }
            let sides = [lp.row_lower[row], lp.row_upper[row]];
            let side = usize::from(dual[row][1] || sides[0] == sides[1]);
            if !dual[row][side] && sides[0] != sides[1] {
                continue;
            }
            for (column, _) in self.state.mip_row_entries(row) {
                if (0..2)
                    .all(|side| self.aggregate_implied_side(column, side, options.primal_tolerance))
                {
                    let col = self.state.columns[column];
                    candidates.push((
                        self.worklist.column_sizes[col],
                        tie_hash(col, id),
                        id,
                        col,
                        side,
                    ));
                }
            }
        }
        candidates.sort_unstable();
        for (_, _, id, col, side) in candidates {
            let (Ok(row), Ok(column)) = (
                self.state.rows.binary_search(&id),
                self.state.columns.binary_search(&col),
            ) else {
                continue;
            };
            let Ok(entries) = <[_; 2]>::try_from(self.state.mip_row_entries(row)) else {
                continue;
            };
            let Some(pivot) = entries.iter().position(|&(j, _)| j == column) else {
                continue;
            };
            let [eliminate, retain] = [entries[pivot], entries[1 - pivot]];
            if !self.certify_aggregate_doubleton(row, [eliminate, retain], side, integral, options)
            {
                continue;
            }
            let lp = self.state.reduced.as_ref().expect("active MIP");
            let sides = [lp.row_lower[row], lp.row_upper[row]];
            let rhs = sides[side];
            let kind = if sides[0] == sides[1] {
                2
            } else if side == 1 {
                1
            } else {
                0
            };
            observe(
                id,
                col,
                rhs,
                kind,
                self.worklist.column_sizes[col],
                entries.map(|(j, a)| (self.state.columns[j], a)),
            );
            self.state.apply_mip_aggregate_doubleton(
                row,
                eliminate,
                retain,
                rhs,
                options,
                &mut self.worklist,
            );
            if !self.drain_singletons(integral, options) {
                return false;
            }
        }
        true
    }

    /// Continue the finite integer test path through shifts, fixed columns,
    /// singleton rows and monotone column reductions in column order.
    pub fn scan_columns(&mut self, integral: &[bool], options: SweepOptions) -> Option<usize> {
        let mut j = 0;
        while let Some(&original) = self.state.columns.get(j) {
            match self
                .state
                .mip_reduce_column(j, integral, options, &mut self.worklist)
            {
                Some(false) => {
                    self.visit_implied_dual_sources(j, options);
                    j += 1;
                }
                Some(true) => (),
                None => return Some(original),
            }
            self.worklist.column_marked[original] = false;
        }
        None
    }

    /// Drain row singletons at the entry to the fast presolve loop.
    pub fn drain_singletons(&mut self, integral: &[bool], options: SweepOptions) -> bool {
        self.worklist.drain(&mut self.state, integral, options)
    }

    /// Drain the row worklists at entry to the sparsification pass.
    pub fn sparsify_prelude(&mut self, integral: &[bool], options: SweepOptions) -> bool {
        self.drain_singletons(integral, options)
            && self.scan_doubleton_rows(integral, options).is_none()
    }

    /// Process pending changes in the order they were queued.
    pub fn scan_changed_rows(&mut self, integral: &[bool], options: SweepOptions) -> Option<usize> {
        let changed = std::mem::take(&mut self.worklist.changed);
        for id in changed {
            let Ok(row) = self.state.rows.binary_search(&id) else {
                continue;
            };
            if row_rule(&mut self.state, row, integral, options, &mut self.worklist).is_none() {
                return Some(id);
            }
            self.worklist.marked[id] = self.state.rows.binary_search(&id).is_err();
        }
        None
    }

    pub fn scan_singleton_columns(
        &mut self,
        integral: &[bool],
        options: SweepOptions,
    ) -> Option<usize> {
        let mut index = 0;
        while let Some(&id) = self.worklist.singleton_columns.get(index) {
            index += 1;
            let Ok(col) = self.state.columns.binary_search(&id) else {
                continue;
            };
            if self
                .state
                .mip_reduce_column(col, integral, options, &mut self.worklist)
                .is_none()
            {
                return Some(id);
            }
        }
        self.worklist.singleton_columns.retain(|id| {
            self.state.columns.binary_search(id).is_ok() && self.worklist.column_sizes[*id] <= 1
        });
        None
    }

    pub fn scan_changed_columns(
        &mut self,
        integral: &[bool],
        options: SweepOptions,
    ) -> Option<usize> {
        let changed = std::mem::take(&mut self.worklist.changed_columns);
        for id in changed {
            let Ok(col) = self.state.columns.binary_search(&id) else {
                continue;
            };
            match self
                .state
                .mip_reduce_column(col, integral, options, &mut self.worklist)
            {
                Some(false) => self.visit_implied_dual_sources(col, options),
                Some(true) => (),
                None => return Some(id),
            }
            self.worklist.column_marked[id] = self.state.columns.binary_search(&id).is_err();
        }
        None
    }

    /// Merge exact parallel rows with no singleton columns. The reference
    /// also checks parallel columns and pairs with singleton columns.
    pub fn merge_parallel_rows(&mut self, options: SweepOptions) {
        self.state.reset_mip_matrix_order();
        self.state
            .scan_parallel_row_pairs(options, |state, removed, columns| {
                self.worklist.marked[removed] = true;
                self.worklist.invalidate_variable_bound_row(removed);
                for &(column, _) in columns {
                    self.worklist.unlink_column(state.columns[column]);
                    let lp = state.reduced.as_ref().expect("active MIP");
                    if self.worklist.reset_implied_bound(
                        state.columns[column],
                        removed,
                        [lp.column_lower[column], lp.column_upper[column]],
                    ) {
                        state.mark_mip_column_rows(column, &mut self.worklist);
                    }
                }
                if let Some(SweepReduction::ParallelRow {
                    retained,
                    lower_tightened,
                    upper_tightened,
                    ..
                }) = state.reductions.last()
                {
                    if *lower_tightened || *upper_tightened {
                        self.worklist.mark(*retained);
                        self.worklist.invalidate_variable_bound_row(*retained);
                    }
                }
            });
    }

    /// Rewrite one-sided finite-box rows using the knapsack cover pass.
    pub fn strengthen_inequalities(
        &mut self,
        integral: &[bool],
        options: SweepOptions,
    ) -> Result<usize, usize> {
        self.strengthen_inequalities_with_order(integral, options, |_, _, _| {})
    }

    /// Replay the row traversal separately from the cover calculation.
    pub fn strengthen_inequalities_with_order(
        &mut self,
        integral: &[bool],
        options: SweepOptions,
        mut order: impl FnMut(usize, &[usize], &mut [(usize, f64)]),
    ) -> Result<usize, usize> {
        let limit = (self.state.columns.len() / 20).max(1000);
        let mut row = 0;
        let mut count = 0;
        while let Some(&original) = self.state.rows.get(row) {
            if !(2..=limit).contains(&self.worklist.sizes[original]) {
                row += 1;
                continue;
            }
            let lp = self.state.reduced.as_ref().expect("active MIP");
            let [lower, upper] = [lp.row_lower[row], lp.row_upper[row]];
            if lower.is_finite() == upper.is_finite() {
                row += 1;
                continue;
            }
            let (direction, bound) = if upper.is_finite() {
                (1., upper)
            } else {
                (-1., lower)
            };
            let mut entries = self.state.mip_strengthening_entries(row);
            order(original, &self.state.columns, &mut entries);
            let mut violation = Compensated::new(-direction * bound);
            let mut negligible = Compensated::new(0.);
            let mut terms = Vec::with_capacity(entries.len());
            for &(column, coefficient) in &entries {
                let [lo, hi] = [lp.column_lower[column], lp.column_upper[column]];
                if !lo.is_finite() || !hi.is_finite() {
                    terms.clear();
                    break;
                }
                let complemented = direction * coefficient > 0.;
                let weight = coefficient.abs();
                let width = hi - lo;
                let endpoint = if complemented { hi } else { lo };
                violation.add_product(endpoint, direction * coefficient);
                let contribution = Compensated::product(width, weight);
                if !integral[self.state.columns[column]]
                    || contribution.value() <= options.primal_tolerance
                {
                    add_sum(&mut negligible, contribution);
                } else {
                    terms.push(CoverTerm {
                        column: Some((column, coefficient, endpoint)),
                        width: Compensated::new(width),
                        weight: Compensated::new(weight),
                    });
                }
            }
            if terms.is_empty() {
                row += 1;
                continue;
            }
            if violation.value() <= options.primal_tolerance {
                if row_rule(&mut self.state, row, integral, options, &mut self.worklist).is_none() {
                    return Err(original);
                }
                row += usize::from(self.state.rows.get(row) == Some(&original));
                continue;
            }
            let mut side = Compensated::new(bound);
            for (term, reduction) in strengthen_cover(terms, violation, negligible, options) {
                let (column, coefficient, endpoint) = term;
                add_sum(&mut side, reduction.multiply(endpoint));
                let updated = coefficient + reduction.value();
                let updated = if updated.abs() <= options.small_matrix_value {
                    0.
                } else {
                    updated
                };
                let column_id = self.state.columns[column];
                self.worklist.mark_column(column_id);
                self.worklist.mark(original);
                if self.state.set_mip_coefficient(row, column, updated) {
                    self.worklist.invalidate_variable_bound_row(original);
                    if updated == 0. {
                        self.worklist.unlink(original);
                        self.worklist.unlink_column(column_id);
                    }
                }
                count += 1;
            }
            let lp = self.state.reduced.as_mut().expect("active MIP");
            if side.value() != bound {
                self.worklist.invalidate_variable_bound_row(original);
            }
            if direction > 0. {
                lp.row_upper[row] = side.value();
            } else {
                lp.row_lower[row] = side.value();
            }
            row += 1;
        }
        Ok(count)
    }

    pub(super) fn probing_edges(
        &self,
        integral: &[bool],
        options: SweepOptions,
    ) -> Vec<(usize, bool, usize, bool)> {
        let lp = self.state.reduced.as_ref().expect("active MIP");
        let binary = mip_binaries(lp, &self.state.columns, integral);
        let mut seen = HashSet::new();
        let mut edges = Vec::new();
        for row in 0..self.state.rows.len() {
            let terms = self.state.mip_row_entries(row);
            for side in [(1., lp.row_upper[row]), (-1., -lp.row_lower[row])] {
                let Some((slack, literals)) =
                    binary_row(lp, &terms, side, &binary, options.primal_tolerance)
                else {
                    continue;
                };
                for (i, &(a, av, weight)) in literals.iter().enumerate() {
                    for &(b, bv, other) in &literals[i + 1..] {
                        let edge = (a, av, b, bv);
                        if weight + other > slack && seen.insert(edge) {
                            edges.push(edge);
                        }
                    }
                }
            }
        }
        edges
    }

    /// Ranked candidates for the initial finite-box MIP probing pass.
    /// The scores count pairwise implications extracted from the current rows.
    pub fn initial_probing_order(
        &self,
        integral: &[bool],
        options: SweepOptions,
        seed: u32,
    ) -> Vec<(usize, usize, usize, u32)> {
        let lp = self.state.reduced.as_ref().expect("active MIP");
        let binary = mip_binaries(lp, &self.state.columns, integral);
        let mut implications = vec![[0_usize; 2]; binary.len()];
        for (a, av, b, bv) in self.probing_edges(integral, options) {
            implications[a][usize::from(av)] += 1;
            implications[b][usize::from(bv)] += 1;
        }
        let mut random = HighsRandom::seed(seed);
        let mut candidates = Vec::new();
        for (column, &binary) in binary.iter().enumerate() {
            if binary {
                let [down, up] = implications[column];
                candidates.push((
                    self.state.columns[column],
                    down.saturating_mul(up).min(5000),
                    (down + up).min(100),
                    random.integer(),
                ));
            }
        }
        candidates.sort_unstable_by_key(|&(column, product, total, draw)| {
            (
                std::cmp::Reverse(product),
                std::cmp::Reverse(total),
                draw,
                column,
            )
        });
        candidates
    }

    fn prepare_initial_cliques(&self, integral: &[bool], options: SweepOptions) -> Vec<CliqueEdge> {
        let lp = self.state.reduced.as_ref().expect("active MIP");
        let binary = mip_binaries(lp, &self.state.columns, integral);
        let mut cliques = ProbeCliques::new(binary.len());
        let mut aliases = vec![None::<(usize, bool)>; binary.len()];
        for row in 0..self.state.rows.len() {
            let terms = self.state.mip_row_entries(row);
            for side in [(1., lp.row_upper[row]), (-1., -lp.row_lower[row])] {
                let Some((slack, mut literals)) =
                    binary_row(lp, &terms, side, &binary, options.primal_tolerance)
                else {
                    continue;
                };
                literals.sort_unstable_by(|&(a, _, w), &(b, _, other)| {
                    other.total_cmp(&w).then(b.cmp(&a))
                });
                for k in (1..literals.len()).rev() {
                    let (b, value, weight) = literals[k];
                    let outcomes = &literals[..k];
                    let last =
                        outcomes.partition_point(|&(_, _, candidate)| weight + candidate > slack);
                    for &(a, other_value, _) in &outcomes[..last] {
                        let resolve = |(mut column, mut value): Literal| {
                            while let Some((related, inverse)) = aliases[column] {
                                column = related;
                                value ^= inverse;
                            }
                            (column, value)
                        };
                        let a = resolve((a, other_value));
                        let b = resolve((b, value));
                        if a.0 == b.0 || cliques.contains(a, b) {
                            continue;
                        }
                        if cliques.contains(complement(a), complement(b)) {
                            cliques.remove_edge(complement(a), complement(b));
                            let column = a.0.max(b.0);
                            let related = a.0.min(b.0);
                            let invert = a.1 == b.1;
                            aliases[column] = Some((related, invert));
                            cliques.replace_column(column, related, invert);
                        } else {
                            cliques.insert([a, b]);
                        }
                    }
                    if last == k {
                        break;
                    }
                }
            }
        }
        cliques
            .edges()
            .map(|[a, b]| {
                [
                    (self.state.columns[a.0], a.1),
                    (self.state.columns[b.0], b.1),
                ]
            })
            .collect()
    }

    pub(super) fn initial_clique_edges(
        &self,
        integral: &[bool],
        options: SweepOptions,
    ) -> Vec<CliqueEdge> {
        let Some(initial) = &self.probing_cliques else {
            return self
                .probing_edges(integral, options)
                .into_iter()
                .map(|(a, av, b, bv)| [(a, av), (b, bv)])
                .collect();
        };
        initial
            .iter()
            .filter_map(|&[a, b]| {
                let a_col = self.state.columns.binary_search(&a.0).ok()?;
                let b_col = self.state.columns.binary_search(&b.0).ok()?;
                Some([(a_col, a.1), (b_col, b.1)])
            })
            .collect()
    }

    pub(super) fn past_probes(&self, column: usize) -> usize {
        self.probing_counts.get(&column).copied().unwrap_or(0)
    }

    pub(super) fn replace_enumeration_row(
        &mut self,
        row: usize,
        side: f64,
        terms: &[(usize, f64)],
    ) {
        self.state
            .rewrite_mip_row(row, true, side, terms, &mut self.worklist);
    }

    pub(super) fn remove_enumeration_row(&mut self, row: usize) {
        self.state.drop_mip_row(row, &mut self.worklist);
        self.state
            .reductions
            .push(SweepReduction::RedundantRow { row });
    }

    pub(super) fn active_implied_bounds(&self) -> impl Iterator<Item = BoundChange> + '_ {
        self.state
            .columns
            .iter()
            .enumerate()
            .flat_map(move |(column, &original)| {
                [BoundSide::Lower, BoundSide::Upper]
                    .into_iter()
                    .zip(self.worklist.implied[original])
                    .filter_map(move |(side, bound)| {
                        let (value, row) = bound?;
                        (value.is_finite() && self.state.rows.binary_search(&row).is_ok())
                            .then_some(BoundChange {
                                column,
                                side,
                                value,
                            })
                    })
            })
    }

    pub(super) fn probed_bounds(&self) -> impl Iterator<Item = (usize, bool, BoundChange)> + '_ {
        self.probed_bounds
            .iter()
            .filter_map(|&(original, value, mut change)| {
                let from = self.state.columns.binary_search(&original).ok()?;
                change.column = self.state.columns.binary_search(&change.column).ok()?;
                Some((from, value, change))
            })
    }

    pub(super) fn retained_variable_bounds(
        &self,
    ) -> impl Iterator<Item = (usize, usize, bool, f64, f64)> + '_ {
        self.state
            .columns
            .iter()
            .enumerate()
            .flat_map(move |(column, &original)| {
                self.worklist.variable_bounds[original].iter().filter_map(
                    move |(&(binary, upper), bound)| {
                        let binary = self.state.columns.binary_search(&binary).ok()?;
                        Some((column, binary, upper, bound.constant, bound.coefficient))
                    },
                )
            })
    }

    /// Apply global probing deductions to the active presolve model.
    pub fn apply_probing(&mut self, probing: &super::MipProbing, options: SweepOptions) -> bool {
        self.finish_probing(probing, options, true)
    }

    pub(super) fn finish_probing(
        &mut self,
        probing: &super::MipProbing,
        options: SweepOptions,
        merge_variable_bounds: bool,
    ) -> bool {
        if probing.infeasible() {
            return false;
        }
        self.state.reset_mip_matrix_order();
        let columns = self.state.columns.clone();
        self.probe_work = probing.work();
        let mut column = 0;
        for bounds in probing.boxes() {
            let lp = self.state.reduced.as_mut().expect("active MIP");
            let changed =
                lp.column_lower[column] < bounds.lower || lp.column_upper[column] > bounds.upper;
            lp.column_lower[column] = bounds.lower;
            lp.column_upper[column] = bounds.upper;
            if changed {
                self.state.mark_mip_column_rows(column, &mut self.worklist);
            }
            if bounds.lower == bounds.upper {
                self.state
                    .remove_mip_fixed_column(column, bounds.lower, None, &mut self.worklist);
            } else {
                column += 1;
            }
        }
        for substitution in probing.substitutions() {
            let Ok(column) = self
                .state
                .columns
                .binary_search(&columns[substitution.column])
            else {
                continue;
            };
            let Ok(related) = self
                .state
                .columns
                .binary_search(&columns[substitution.related])
            else {
                continue;
            };
            self.probe_work.deleted += usize::from(self.state.apply_mip_affine(
                column,
                related,
                substitution.scale,
                substitution.constant,
                options,
                &mut self.worklist,
            ));
        }
        let edges = probing.edges().collect::<Vec<_>>();
        if merge_variable_bounds {
            let edge_set = edges
                .iter()
                .map(|&[a, b]| {
                    if a < b {
                        (a.0, a.1, b.0, b.1)
                    } else {
                        (b.0, b.1, a.0, a.1)
                    }
                })
                .collect();
            self.merge_variable_bounds(&edge_set, &columns, options, true);
        }
        for column in probing.probed() {
            *self.probing_counts.entry(columns[column]).or_default() += 1;
        }
        self.probed_bounds = probing
            .conditional_bounds()
            .map(|(from, value, mut change)| {
                change.column = columns[change.column];
                (columns[from], value, change)
            })
            .collect();
        self.probing_cliques = Some(
            edges
                .into_iter()
                .map(|[a, b]| [(columns[a.0], a.1), (columns[b.0], b.1)])
                .collect(),
        );
        true
    }

    /// Apply substitutions proved by complementary two-literal edges.
    /// Edges are extracted from the current rows in row and side order.
    /// Larger clique reductions and probing use a separate pass.
    pub fn substitute_binary_edges(&mut self, integral: &[bool], options: SweepOptions) -> usize {
        if self.probing_cliques.is_none() {
            self.probing_cliques = Some(self.prepare_initial_cliques(integral, options));
        }
        self.state.reset_mip_matrix_order();
        let lp = self.state.reduced.as_ref().expect("active MIP");
        let binary = mip_binaries(lp, &self.state.columns, integral);
        let mut edges = HashSet::new();
        let mut replacements = vec![None; self.state.columns.len()];
        let mut substitutions = Vec::new();
        for row in 0..self.state.rows.len() {
            let terms = self.state.mip_row_entries(row);
            for (direction, side) in [(1., lp.row_upper[row]), (-1., -lp.row_lower[row])] {
                let Some((available, mut literals)) = binary_row(
                    lp,
                    &terms,
                    (direction, side),
                    &binary,
                    options.primal_tolerance,
                ) else {
                    continue;
                };
                literals.retain(|&(j, _, _)| replacements[j].is_none());
                for (index, &(stay, stay_value, weight)) in literals.iter().enumerate() {
                    for &(column, value, other_weight) in &literals[index + 1..] {
                        if weight + other_weight <= available {
                            continue;
                        }
                        let edge = (stay, stay_value, column, value);
                        if replacements[column].is_none()
                            && replacements[stay].is_none()
                            && edges.contains(&(stay, !stay_value, column, !value))
                        {
                            let invert = value == stay_value;
                            replacements[column] = Some(stay);
                            substitutions.push((
                                self.state.columns[column],
                                self.state.columns[stay],
                                invert,
                            ));
                        }
                        edges.insert(edge);
                    }
                }
            }
        }
        let columns = self.state.columns.clone();
        let mut applied = 0;
        for (column, related, invert) in substitutions {
            let Ok(column) = self.state.columns.binary_search(&column) else {
                continue;
            };
            let Ok(related) = self.state.columns.binary_search(&related) else {
                continue;
            };
            let (scale, constant) = if invert { (-1., 1.) } else { (1., 0.) };
            applied += usize::from(self.state.apply_mip_affine(
                column,
                related,
                scale,
                constant,
                options,
                &mut self.worklist,
            ));
        }
        self.merge_variable_bounds(&edges, &columns, options, false);
        applied
    }

    fn merge_variable_bounds(
        &mut self,
        edges: &HashSet<(usize, bool, usize, bool)>,
        columns: &[usize],
        options: SweepOptions,
        from_probing: bool,
    ) {
        let mut excluded = HashSet::new();
        let mut degree = BTreeMap::new();
        for &(a, av, b, bv) in edges {
            excluded.insert((columns[a], av, columns[b], bv));
            *degree.entry((columns[a], av)).or_insert(0) += 1;
            *degree.entry((columns[b], bv)).or_insert(0) += 1;
        }
        let mut merged = Vec::new();
        let lp = self.state.reduced.as_ref().expect("active MIP");
        for (column, &id) in self.state.columns.iter().enumerate() {
            if lp.column_lower[column] == 0. && lp.column_upper[column] == 1. {
                continue;
            }
            let bounds = &self.worklist.variable_bounds[id];
            for upper in [false, true] {
                let direction = if upper { 1. } else { -1. };
                let mut base = if upper {
                    lp.column_upper[column]
                } else {
                    lp.column_lower[column]
                };
                let active: Vec<_> = bounds
                    .iter()
                    .filter_map(|(&(j, side), bound)| {
                        let position = self.state.columns.binary_search(&j).ok()?;
                        (side == upper
                            && lp.column_lower[position] == 0.
                            && lp.column_upper[position] == 1.)
                            .then_some((j, *bound))
                    })
                    .collect();
                for &(_, b) in &active {
                    let weak = b.endpoint(!b.sign(upper));
                    if direction * weak < direction * base {
                        base = weak;
                    }
                }
                if !base.is_finite() {
                    continue;
                }
                let opposite = if upper {
                    lp.column_lower[column]
                } else {
                    lp.column_upper[column]
                };
                let range = direction * (base - opposite);
                let entries: Vec<_> = active
                    .into_iter()
                    .filter_map(|(bin, bound)| {
                        let value = bound.sign(upper);
                        let gain = direction * (base - bound.endpoint(value));
                        (gain > options.primal_tolerance
                            && gain <= range + options.primal_tolerance)
                            .then_some((bin, value, gain, bound.source))
                    })
                    .collect();
                let origins: Vec<_> = entries
                    .iter()
                    .map(|&(bin, value, gain, origin)| {
                        let pos = self.state.rows.binary_search(&origin?).ok()?;
                        let terms = self.state.mip_row_entries(pos);
                        let bin = self.state.columns.binary_search(&bin).ok()?;
                        if terms.len() != 2 {
                            return None;
                        }
                        let a = terms.iter().find(|&&(j, _)| j == column)?.1;
                        let b = terms.iter().find(|&&(j, _)| j == bin)?.1;
                        let row_lower = lp.row_lower[pos];
                        let row_upper = lp.row_upper[pos];
                        let (side, unused) = if upper == (a > 0.) {
                            (row_upper, row_lower)
                        } else {
                            (row_lower, row_upper)
                        };
                        let tight = (side - if value { b } else { 0. }) / a;
                        let loose = (side - if value { 0. } else { b }) / a;
                        (side.is_finite()
                            && !unused.is_finite()
                            && (tight - (base - direction * gain)).abs()
                                <= options.primal_tolerance
                            && direction * loose >= direction * base - options.primal_tolerance)
                            .then_some(self.state.rows[pos])
                    })
                    .collect();
                for (i, &(bin, value, gain, _)) in entries.iter().enumerate() {
                    let Some(row) = origins[i] else {
                        continue;
                    };
                    let proven: Vec<_> = entries
                        .iter()
                        .enumerate()
                        .filter(|&(j, &(other, other_value, _, _))| {
                            i != j
                                && if bin < other {
                                    excluded.contains(&(bin, value, other, other_value))
                                } else {
                                    excluded.contains(&(other, other_value, bin, value))
                                }
                        })
                        .map(|(j, &(other, other_value, other_gain, _))| {
                            (j, other, other_value, other_gain)
                        })
                        .collect();
                    let &[(j, related, related_value, related_gain)] = proven.as_slice() else {
                        continue;
                    };
                    let other_row = origins[j];
                    if other_row.is_some()
                        && (degree[&(bin, value)], i) < (degree[&(related, related_value)], j)
                    {
                        continue;
                    }
                    let mut rhs = Compensated::new(base);
                    let mut coefficients = vec![(id, 1.)];
                    let mut clique = [(bin, value, gain), (related, related_value, related_gain)];
                    if from_probing {
                        clique.sort_by_key(|&(id, value, _)| {
                            let dense = columns.binary_search(&id).expect("active bound column");
                            (
                                std::cmp::Reverse(degree[&(id, value)]),
                                std::cmp::Reverse(tie_hash(0, dense) >> 48),
                            )
                        });
                    }
                    for (index, val, magnitude) in clique {
                        if !val {
                            rhs.add(-direction * magnitude);
                        }
                        coefficients
                            .push((index, if val { direction } else { -direction } * magnitude));
                    }
                    merged.push((row, other_row, upper, rhs.value(), coefficients));
                }
            }
        }
        let mut consumed = HashSet::new();
        for (row, other, upper, rhs, terms) in merged {
            if consumed.contains(&row) || other.is_some_and(|origin| consumed.contains(&origin)) {
                continue;
            }
            if let Some(other) = other {
                consumed.insert(other);
                self.state.drop_mip_row(other, &mut self.worklist);
            }
            if consumed.insert(row) {
                self.state
                    .rewrite_mip_row(row, upper, rhs, &terms, &mut self.worklist);
            }
        }
    }

    fn scan_doubleton_rows(&mut self, integral: &[bool], options: SweepOptions) -> Option<usize> {
        let mut after = None;
        loop {
            let lp = self.state.reduced.as_ref().expect("active MIP");
            let next = self
                .state
                .rows
                .iter()
                .enumerate()
                .filter_map(|(index, &row)| {
                    let size = self.worklist.sizes[row];
                    let key = (size, row);
                    (size <= 2
                        && lp.row_lower[index] == lp.row_upper[index]
                        && after.is_none_or(|previous| key > previous))
                    .then_some((key, index))
                })
                .min();
            let (key, index) = next?;
            match row_rule(
                &mut self.state,
                index,
                integral,
                options,
                &mut self.worklist,
            ) {
                None => return Some(key.1),
                Some(true) => after = None,
                Some(false) => after = Some(key),
            }
        }
    }

    /// Run the fast presolve passes in order, observing each group boundary.
    pub fn fast_scan(
        &mut self,
        integral: &[bool],
        options: SweepOptions,
        mut observe: impl FnMut(&'static str, &SweepResult),
    ) -> Result<(), MipFastFailure> {
        loop {
            let rows = self.state.rows.len();
            let cols = self.state.columns.len();
            if !self.drain_singletons(integral, options) {
                return Err(MipFastFailure::SingletonRows);
            }
            observe("singletons", &self.state);
            if let Some(row) = self.scan_changed_rows(integral, options) {
                return Err(MipFastFailure::ChangedRow(row));
            }
            observe("changed-rows", &self.state);
            if let Some(row) = self.scan_doubleton_rows(integral, options) {
                return Err(MipFastFailure::DoubletonRow(row));
            }
            observe("doubletons", &self.state);
            if let Some(col) = self.scan_singleton_columns(integral, options) {
                return Err(MipFastFailure::SingletonColumn(col));
            }
            observe("singleton-columns", &self.state);
            if let Some(col) = self.scan_changed_columns(integral, options) {
                return Err(MipFastFailure::ChangedColumn(col));
            }
            observe("changed-columns", &self.state);
            let row_reduction = 100. * (rows - self.state.rows.len()) as f64 / rows.max(1) as f64;
            let col_reduction =
                100. * (cols - self.state.columns.len()) as f64 / cols.max(1) as f64;
            if row_reduction.max(col_reduction) <= 0.01 {
                break;
            }
        }
        Ok(())
    }
}

struct CoverTerm {
    column: Option<(usize, f64, f64)>,
    width: Compensated,
    weight: Compensated,
}

fn add_sum(sum: &mut Compensated, value: Compensated) {
    sum.add(value.hi);
    sum.lo += value.lo;
}

fn product(left: Compensated, right: Compensated) -> Compensated {
    let mut result = left.multiply(right.hi);
    result.add(left.hi * right.lo);
    result
}

fn subtract(sum: &mut Compensated, value: Compensated) {
    sum.add(-value.hi);
    sum.lo -= value.lo;
}

fn cover_round_up(mut value: Compensated, tolerance: f64) -> f64 {
    value.add(-tolerance);
    let rounded = value.value().ceil();
    value.add(-rounded);
    rounded + value.value().ceil()
}

fn strengthen_cover(
    mut terms: Vec<CoverTerm>,
    mut violation: Compensated,
    mut negligible: Compensated,
    options: SweepOptions,
) -> Vec<((usize, f64, f64), Compensated)> {
    let tolerance = options.primal_tolerance;
    let small = (100. * tolerance).max(tolerance * violation.value());
    let mut active: Vec<_> = (0..terms.len()).collect();
    let mut cover = Vec::new();
    loop {
        let mut lambda = violation;
        subtract(&mut lambda, negligible);
        if lambda.value() <= small || active.is_empty() {
            break;
        }
        active.sort_unstable_by(|&i, &j| {
            terms[j]
                .weight
                .value()
                .total_cmp(&terms[i].weight.value())
                .then(j.cmp(&i))
        });
        cover.clear();
        for &index in active.iter().rev() {
            let term = &terms[index];
            let mut remainder = lambda;
            subtract(&mut remainder, product(term.width, term.weight));
            if term.width.value() <= 1000.
                && term.weight.value() > small
                && remainder.value() <= small
            {
                cover.push(index);
            } else {
                lambda = remainder;
            }
        }
        if cover.is_empty() || lambda.value() <= small {
            break;
        }
        let mut alpha = terms[cover[0]].weight;
        for &index in &cover[1..] {
            let candidate = terms[index].weight;
            let (a, b) = (candidate.value(), alpha.value());
            if if a <= 1e-3 || b <= 1e-3 { a > b } else { a < b } {
                alpha = candidate;
            }
        }
        let rhs = cover_round_up(lambda.divide(alpha.value()), tolerance).max(1.);
        let mut slack = Compensated::new(-rhs);
        let mut step = Compensated::new(f64::INFINITY);
        let weights: Vec<_> = cover
            .iter()
            .map(|&i| {
                let weight = terms[i].weight;
                let minimum = if weight.value() < lambda.value() {
                    weight
                } else {
                    lambda
                };
                let coefficient =
                    cover_round_up(minimum.divide(alpha.value()), options.small_matrix_value);
                add_sum(&mut slack, terms[i].width.multiply(coefficient));
                let ratio = weight.divide(coefficient);
                if ratio.value() <= step.value() {
                    step = ratio;
                }
                coefficient
            })
            .collect();
        let max_step = violation.divide(rhs);
        if max_step.value() <= step.value() {
            step = max_step;
        }
        subtract(&mut violation, step.multiply(rhs));
        for (&i, coefficient) in cover.iter().zip(weights) {
            let term = &mut terms[i];
            subtract(&mut term.weight, step.multiply(coefficient));
            let residual = product(term.weight, term.width);
            if residual.value() <= tolerance {
                if term.weight.value() > 0. {
                    add_sum(&mut negligible, residual);
                }
                term.weight = Compensated::new(0.);
            }
        }
        active.retain(|&i| terms[i].weight.value() > 0.);
        let contribution = product(step, slack);
        if contribution.value() <= tolerance {
            add_sum(&mut negligible, contribution);
        } else {
            active.push(terms.len());
            terms.push(CoverTerm {
                column: None,
                width: slack,
                weight: step,
            });
        }
    }
    let threshold = violation.value() + tolerance;
    active
        .into_iter()
        .filter_map(|index| {
            let term = &terms[index];
            let column = term.column?;
            if term.weight.value() <= threshold {
                return None;
            }
            let mut delta = violation;
            subtract(&mut delta, term.weight);
            Some((column, delta.multiply(1.0_f64.copysign(column.1))))
        })
        .collect()
}

fn mip_binaries(lp: &HiGhsLp, columns: &[usize], integral: &[bool]) -> Vec<bool> {
    columns
        .iter()
        .enumerate()
        .map(|(j, &id)| integral[id] && lp.column_lower[j] == 0. && lp.column_upper[j] == 1.)
        .collect()
}

type BinaryLiteral = (usize, bool, f64);

fn binary_row(
    lp: &HiGhsLp,
    terms: &[(usize, f64)],
    (direction, side): (f64, f64),
    binary: &[bool],
    tolerance: f64,
) -> Option<(f64, Vec<BinaryLiteral>)> {
    if !side.is_finite() {
        return None;
    }
    let contribution = activity(terms, lp, direction < 0.).multiply(direction);
    if !contribution.value().is_finite() {
        return None;
    }
    let mut slack = Compensated::new(side);
    subtract(&mut slack, contribution);
    let literals = terms
        .iter()
        .filter_map(|&(j, a)| binary[j].then_some((j, direction * a > 0., a.abs())))
        .collect();
    Some((slack.value() + tolerance, literals))
}

fn activity(terms: &[(usize, f64)], lp: &HiGhsLp, upper: bool) -> Compensated {
    let mut sum = Compensated::new(0.);
    for &(j, coefficient) in terms {
        let bound = if (coefficient > 0.) == upper {
            lp.column_upper[j]
        } else {
            lp.column_lower[j]
        };
        sum.add_product(bound, coefficient);
    }
    sum
}

fn gcd(mut a: u64, mut b: u64) -> u64 {
    while b != 0 {
        (a, b) = (b, a % b);
    }
    a
}

fn cover_round_down(value: Compensated) -> f64 {
    let rounded = value.value().floor();
    let mut remainder = value;
    remainder.add(-rounded);
    rounded + remainder.value().floor()
}

fn rational_denominator(value: f64, tolerance: f64) -> u64 {
    const LIMIT: u64 = 1000;
    let integer = value as u64;
    let mut numerators = [integer, 1];
    let mut denominators = [1, 0];
    let mut fraction = Compensated::new(value);
    fraction.add(-(integer as f64));
    while fraction.value() > tolerance {
        let reciprocal = Compensated::new(1.).divide(fraction.value());
        if reciprocal.value() > (1_u64 << 53) as f64 {
            break;
        }
        let integer = reciprocal.value() as u64;
        let next = denominators[0] * integer + denominators[1];
        if next > LIMIT {
            break;
        }
        denominators = [next, denominators[0]];
        numerators = [numerators[0] * integer + numerators[1], numerators[0]];
        fraction = reciprocal;
        fraction.add(-(integer as f64));
    }
    let factor = (LIMIT - denominators[1]) / denominators[0];
    numerators[1] += numerators[0] * factor;
    denominators[1] += denominators[0] * factor;
    let error = |i: usize| (value - numerators[i] as f64 / denominators[i] as f64).abs();
    if error(0) < error(1) {
        denominators[0]
    } else {
        denominators[1]
    }
}

pub(super) fn lattice_scale(terms: &[(usize, f64)], down: f64, up: f64) -> Option<f64> {
    if terms.iter().all(|&(_, a)| a.fract() == 0.) {
        let divisor = terms.iter().fold(0, |d, &(_, a)| gcd(d, a.abs() as u64));
        return Some(1. / divisor as f64);
    }
    let &(.., first) = terms.last()?;
    let (minimum, maximum) = terms.iter().fold((first, first), |(min, max), &(_, a)| {
        (
            if a.abs() < min.abs() { a } else { min },
            if a.abs() > max.abs() { a } else { max },
        )
    });
    let exponent = |a: f64| (((a.to_bits() >> 52) & 2047) as i32) - 1022;
    let smallest = if minimum < -down || minimum > up {
        exponent(minimum)
    } else {
        0
    };
    let shift = (3 + (-smallest).max(0)).min(32 - exponent(maximum).min(32));
    let mut base = 75_u64.checked_shl(shift as u32)?;
    let mut denominator = base;
    let mut divisor = 0;
    for (index, &(_, a)) in terms.iter().rev().enumerate() {
        let scaled = |factor| Compensated::product(a, factor as f64);
        let rounded = |mut value: Compensated| {
            value.add(up);
            cover_round_down(value)
        };
        let mut value = scaled(denominator);
        let mut integer = rounded(value);
        value.add(-integer);
        if value.value() > down {
            if index != 0 {
                value = scaled(base);
                value.add(-cover_round_down(value));
            }
            denominator = denominator.checked_mul(rational_denominator(value.value(), up))?;
            value = scaled(denominator);
            integer = rounded(value);
            value.add(-integer);
            if value.value() > down {
                return None;
            }
        }
        divisor = gcd(divisor, integer.abs() as u64);
        if index > 0 && denominator > u32::MAX.into() && divisor > 0 {
            denominator /= divisor;
            base /= gcd(base, divisor);
            divisor = 1;
        }
    }
    (divisor > 0).then_some(denominator as f64 / divisor as f64)
}

// HiGHS strengthens a one-sided integral row with Chvatal-Gomory rounding
// when a common lattice scale cannot be found.
fn cg_strengthen_row(
    terms: &mut [(usize, f64)],
    lp: &HiGhsLp,
    direction: f64,
    bound: f64,
    options: SweepOptions,
) -> Option<f64> {
    let mut rhs = Compensated::new(-bound);
    let (mut minimum, mut maximum) = (f64::INFINITY, 0_f64);
    for &(j, a) in terms.iter() {
        let coefficient = -direction * a;
        let endpoint = if coefficient < 0. {
            lp.column_upper[j]
        } else {
            lp.column_lower[j]
        };
        rhs.add_product(-coefficient, endpoint);
        minimum = minimum.min(a.abs());
        maximum = maximum.max(a.abs());
    }
    let mut scales = vec![1.];
    if maximum / minimum <= 1e5 {
        for t in 1..=5 {
            let t = f64::from(t);
            scales.extend([t / maximum, t / minimum, (2. * t - 1.) / (2. * minimum)]);
        }
    }
    scales.sort_unstable_by(f64::total_cmp);
    scales.dedup();
    let epsilon = options.small_matrix_value;
    for scale in scales {
        let rounded_rhs = cover_round_up(rhs.multiply(scale), options.primal_tolerance);
        if rounded_rhs <= options.primal_tolerance {
            continue;
        }
        let ratio = rhs.divide(rounded_rhs);
        let rounded = terms
            .iter()
            .map(|&(_, a)| cover_round_up(Compensated::product(a.abs(), scale), 1e-14))
            .collect::<Vec<_>>();
        let mut improves = false;
        if !terms.iter().zip(&rounded).all(|(&(_, a), &new)| {
            let threshold = ratio.multiply(new).value();
            improves |= a.abs() > threshold + epsilon;
            a.abs() >= threshold - epsilon
        }) || !improves
        {
            continue;
        }
        let mut rhs = Compensated::new(rounded_rhs);
        for ((j, a), new) in terms.iter_mut().zip(rounded) {
            let (coefficient, endpoint) = if -direction * *a < 0. {
                (-new, lp.column_upper[*j])
            } else {
                (new, lp.column_lower[*j])
            };
            rhs.add_product(coefficient, endpoint);
            let updated = -direction * coefficient;
            if (updated - *a).abs() > epsilon {
                *a = updated;
            }
        }
        return Some(-rhs.value());
    }
    None
}

/// The integral, finite-box part of HPresolve's row inequality pass. Work in
/// upper-side coordinates, flipping a one-sided lower row temporarily.
fn integer_inequality(
    state: &mut SweepResult,
    row: usize,
    integral: &[bool],
    options: SweepOptions,
    worklist: &mut MipRowWorklist,
) -> Option<bool> {
    let mut terms = state.mip_row_entries(row);
    let lp = state.reduced.as_mut().expect("active row");
    let (lo, hi) = (lp.row_lower[row], lp.row_upper[row]);
    if !terms
        .iter()
        .all(|&(j, _)| lp.column_lower[j].is_finite() && lp.column_upper[j].is_finite())
    {
        return None;
    }
    let tolerance = options.primal_tolerance;
    let redundant = |terms: &[(usize, f64)], lp: &HiGhsLp| {
        activity(terms, lp, false).value() >= lp.row_lower[row] - tolerance
            && activity(terms, lp, true).value() <= lp.row_upper[row] + tolerance
    };
    if redundant(&terms, lp) {
        state.record_redundant_mip_row(row, worklist);
        return Some(true);
    }
    if terms
        .iter()
        .any(|&(j, a)| !integral[state.columns[j]] || a.abs() >= (1_u64 << 40) as f64)
    {
        return None;
    }
    if lo.is_finite() && hi.is_finite() {
        if terms.iter().any(|&(_, a)| a.fract() != 0.) {
            return None;
        }
        let divisor = terms.iter().fold(0, |d, &(_, a)| gcd(d, a.abs() as u64));
        if divisor > 1 {
            let scale = 1. / divisor as f64;
            let lower = cover_round_up(Compensated::product(lo, scale), tolerance);
            let mut rounded_upper = Compensated::product(hi, scale);
            rounded_upper.add(tolerance);
            let upper = cover_round_down(rounded_upper);
            if upper < lower {
                return None;
            }
            lp.row_lower[row] = lower;
            lp.row_upper[row] = upper;
            worklist.invalidate_variable_bound_row(state.rows[row]);
            for (column, coefficient) in terms.iter_mut().rev() {
                *coefficient = (*coefficient * scale).round();
                state.set_mip_coefficient(row, *column, *coefficient);
                worklist.mark_column(state.columns[*column]);
            }
            for &(column, _) in &terms {
                state.visit_mip_coefficient(row, column);
            }
        }
        propagate_integer_row(state, row, &terms, tolerance, worklist, &mut Vec::new());
        return Some(false);
    }
    let direction = if hi.is_finite() { 1. } else { -1. };
    let bound = if hi.is_finite() { hi } else { -lo };
    let mut changed_columns = Vec::new();

    // Try the opposite binary bound with original, physical activities.
    for &(j, a) in terms.iter().rev() {
        if lp.column_upper[j] != lp.column_lower[j] + 1. {
            continue;
        }
        let mut opposite = activity(&terms, lp, direction < 0.).multiply(direction);
        opposite.add(a.abs());
        if opposite.value() > bound + tolerance {
            if direction * a > 0. {
                lp.column_upper[j] = lp.column_lower[j] + 0.;
            } else {
                lp.column_lower[j] = lp.column_upper[j];
            }
            changed_columns.push(j);
        }
    }
    if redundant(&terms, lp) {
        for j in changed_columns {
            state.mark_mip_column_rows(j, worklist);
        }
        state.record_redundant_mip_row(row, worklist);
        return Some(true);
    }

    // Integer-lattice rounding visits every coefficient, including terms
    // whose numeric value stays the same. This queues the affected columns
    // for the later dual-fixing pass in the same fast iteration.
    let epsilon = options.small_matrix_value;
    let (down, up) = if direction > 0. {
        (tolerance, epsilon)
    } else {
        (epsilon, tolerance)
    };
    let mut bound = bound;
    let mut lattice_pass = false;
    // HPresolve takes the lattice scale over its sorted row. The denominator
    // recurrence retains the GCD accumulated before a denominator update.
    let sorted_for_scale = terms.iter().rev().copied().collect::<Vec<_>>();
    if let Some(scale) = lattice_scale(&sorted_for_scale, down, up) {
        let mut scaled_bound = Compensated::product(bound, scale);
        let mut minimum_tightening: f64 = 0.;
        let scaled: Vec<_> = terms
            .iter()
            .map(|&(column, value)| {
                let coefficient = Compensated::product(value, scale);
                let mut nearest = coefficient;
                nearest.add(0.5);
                let nearest = cover_round_down(nearest);
                let mut error = Compensated::new(nearest);
                subtract(&mut error, coefficient);
                if direction * error.value() > epsilon {
                    add_sum(
                        &mut scaled_bound,
                        error.multiply(direction * lp.column_upper[column]),
                    );
                } else if direction * error.value() < -epsilon {
                    minimum_tightening = minimum_tightening.max(error.value().abs());
                }
                nearest
            })
            .collect();
        let mut round_input = scaled_bound;
        round_input.add(tolerance);
        let rounded_bound = cover_round_down(round_input);
        scaled_bound.add(-rounded_bound);
        if scaled_bound.value() >= minimum_tightening - epsilon
            && !(scale > 100. && scaled.iter().any(|a| a.abs() > 1000.))
        {
            bound = rounded_bound;
            lattice_pass = true;
            // HiGHS visits every lattice coefficient through addToMatrix, which
            // invalidates row-backed variable bounds even when the delta is zero.
            worklist.invalidate_variable_bound_row(state.rows[row]);
            for ((j, a), scaled) in terms.iter_mut().zip(scaled).rev() {
                worklist.mark_column(state.columns[*j]);
                *a = scaled;
            }
        }
    } else if let Some(stronger) = cg_strengthen_row(&mut terms, lp, direction, bound, options) {
        bound = stronger;
    }
    let max_coefficient = activity(&terms, lp, direction > 0.)
        .multiply(direction)
        .value()
        - bound;
    let original_row = state.rows[row];
    if max_coefficient < -tolerance {
        for j in changed_columns {
            state.mark_mip_column_rows(j, worklist);
        }
        state.record_redundant_mip_row(row, worklist);
        return Some(true);
    }
    if max_coefficient < 0. {
        return None;
    }
    let mut edits = Vec::with_capacity(terms.len());
    let mut strengthened = Compensated::new(bound);
    for &mut (j, ref mut coefficient) in &mut terms {
        let a = direction * *coefficient;
        let new = if a > max_coefficient + tolerance {
            direction * max_coefficient
        } else if a < -max_coefficient - tolerance {
            -direction * max_coefficient
        } else {
            *coefficient
        };
        if new != *coefficient {
            let at = if a > 0. {
                lp.column_upper[j]
            } else {
                lp.column_lower[j]
            };
            strengthened.add_product(direction * (new - *coefficient), at);
        }
        *coefficient = new;
        edits.push((j, new));
    }
    bound = strengthened.value();
    let side = if direction > 0. {
        &mut lp.row_upper[row]
    } else {
        &mut lp.row_lower[row]
    };
    let target = direction * bound;
    if *side != target {
        worklist.invalidate_variable_bound_row(original_row);
        *side = target;
    }
    // Apply in row order. The implied-bound pass uses the strengthened row.
    for (col, a) in edits {
        let original = state.columns[col];
        {
            let lp = state.reduced.as_ref().expect("active row");
            if worklist.reset_implied_bound(
                original,
                original_row,
                [lp.column_lower[col], lp.column_upper[col]],
            ) {
                state.mark_mip_column_rows(col, worklist);
            }
        }
        if lattice_pass {
            state.visit_mip_coefficient(row, col);
        }
        if state.set_mip_coefficient(row, col, a) {
            worklist.invalidate_variable_bound_row(original_row);
            worklist.mark_column(original);
            if a == 0. {
                worklist.unlink(original_row);
                worklist.unlink_column(original);
            }
        }
    }
    terms.retain(|&(_, a)| a != 0.);
    propagate_integer_row(
        state,
        row,
        &terms,
        tolerance,
        worklist,
        &mut changed_columns,
    );
    Some(false)
}

fn propagate_integer_row(
    state: &mut SweepResult,
    row: usize,
    terms: &[(usize, f64)],
    tolerance: f64,
    worklist: &mut MipRowWorklist,
    changed_columns: &mut Vec<usize>,
) {
    let original_row = state.rows[row];
    let lp = state.reduced.as_mut().expect("active row");
    for &(j, a) in terms.iter().rev() {
        for (direction, bound) in [(1., lp.row_upper[row]), (-1., -lp.row_lower[row])] {
            if !bound.is_finite() {
                continue;
            }
            let upper = direction * a > 0.;
            let previous = if upper {
                lp.column_lower[j]
            } else {
                lp.column_upper[j]
            };
            let mut residual = activity(terms, lp, direction < 0.).multiply(direction);
            residual.add_product(-direction * a, previous);
            let mut rhs = Compensated::new(bound);
            rhs.add(-residual.value());
            let implied = rhs.divide(direction * a).value();
            if worklist.set_implied_bound(
                state.columns[j],
                original_row,
                (upper, implied),
                [lp.column_lower[j], lp.column_upper[j]],
                tolerance,
                &state.rows,
            ) {
                changed_columns.push(j);
            }
            if upper && implied < lp.column_upper[j] - tolerance {
                let next = (implied + tolerance).floor();
                if next != lp.column_upper[j] {
                    lp.column_upper[j] = next;
                    changed_columns.push(j);
                }
            } else if !upper && implied > lp.column_lower[j] + tolerance {
                let next = (implied - tolerance).ceil();
                if next != lp.column_lower[j] {
                    lp.column_lower[j] = next;
                    changed_columns.push(j);
                }
            }
        }
    }
    for j in changed_columns.drain(..) {
        state.mark_mip_column_rows(j, worklist);
    }
}

fn extract_variable_bounds(
    state: &SweepResult,
    row: usize,
    integral: &[bool],
    tolerance: f64,
    worklist: &mut MipRowWorklist,
) {
    let lp = state.reduced.as_ref().expect("active MIP");
    let terms = state.mip_row_entries(row);
    let bounds = |j| [lp.column_lower[j], lp.column_upper[j]];
    let mut binary = terms
        .iter()
        .filter(|&&(j, _)| integral[state.columns[j]] && bounds(j) == [0., 1.]);
    let Some(&(binary_col, binary_coefficient)) = binary.next() else {
        return;
    };
    if binary.next().is_some() {
        return;
    }
    for (side, row_upper) in [(lp.row_upper[row], true), (lp.row_lower[row], false)] {
        if !side.is_finite() {
            continue;
        }
        let mut residual = activity(&terms, lp, !row_upper);
        if !residual.value().is_finite() {
            continue;
        }
        if (binary_coefficient > 0.) != row_upper {
            residual.add(-binary_coefficient);
        }
        for &(column, a) in &terms {
            let [lo, hi] = bounds(column);
            if column == binary_col || lo == hi {
                continue;
            }
            let endpoint = if (a > 0.) != row_upper { hi } else { lo };
            let mut rhs = Compensated::new(side);
            subtract(&mut rhs, residual);
            rhs.add_product(endpoint, a);
            let mut constant = rhs.divide(a).value();
            let mut coefficient = -binary_coefficient / a;
            let upper = row_upper == (a > 0.);
            let direction = if upper { 1. } else { -1. };
            if integral[state.columns[column]] {
                let floor = (direction * constant).floor();
                let fraction = direction * constant - floor;
                if (0.005..=0.995).contains(&fraction) {
                    let base = (-direction * coefficient + 1e-12).floor();
                    let part = -direction * coefficient - base;
                    constant = direction * floor;
                    coefficient = -direction * (base + (part - fraction).max(0.) / (1. - fraction));
                }
            }
            let source = (terms.len() == 2
                && !(lp.row_upper[row].is_finite() && lp.row_lower[row].is_finite()))
            .then_some(state.rows[row]);
            let current = if upper { hi } else { lo };
            worklist.add_variable_bound(
                state.columns[column],
                state.columns[binary_col],
                upper,
                VariableBound {
                    constant,
                    coefficient,
                    source,
                },
                current,
                tolerance,
            );
        }
    }
}

fn row_rule(
    state: &mut SweepResult,
    row: usize,
    integral: &[bool],
    options: SweepOptions,
    worklist: &mut MipRowWorklist,
) -> Option<bool> {
    if worklist.sizes[state.rows[row]] <= 1 {
        state
            .mip_reduce_singleton(row, integral, options, worklist)
            .then_some(true)
    } else if state.substitute_integer_doubleton(row, integral, options, worklist) {
        worklist.drain(state, integral, options).then_some(true)
    } else {
        let result = integer_inequality(state, row, integral, options, worklist);
        if result == Some(false) {
            extract_variable_bounds(state, row, integral, options.primal_tolerance, worklist);
        }
        result
    }
}

/// Round the integral columns in place, then check the row sides. The first
/// invalid pair stops the scan and no later column is changed.
pub fn mip_presolve_bounds(
    columns: &mut [DomainBox],
    rows: &[[f64; 2]],
    feasibility: f64,
) -> Result<(), MipBoundFailure> {
    for (i, column) in columns.iter_mut().enumerate() {
        if column.integral {
            column.lower = (column.lower - feasibility).ceil();
            column.upper = (column.upper + feasibility).floor();
        }
        if column.lower > column.upper {
            return Err(MipBoundFailure::Column(i));
        }
    }
    if let Some(i) = rows.iter().position(|&[lower, upper]| lower > upper) {
        return Err(MipBoundFailure::Row(i));
    }
    Ok(())
}

/// Apply the supported initial MIP row rules in order, retaining the mutable
/// state and reverse transformations at the first unsupported row.
pub fn mip_initial_row_prefix(
    lp: HiGhsLp,
    integral: &[bool],
    options: SweepOptions,
) -> Result<MipRowPrefix, MipBoundFailure> {
    mip_initial_row_prefix_with_order(lp, integral, options, false)
}

/// Run the row prefix with an optional sparse traversal shadow for strengthening.
pub fn mip_initial_row_prefix_with_order(
    mut lp: HiGhsLp,
    integral: &[bool],
    options: SweepOptions,
    track_row_traversal: bool,
) -> Result<MipRowPrefix, MipBoundFailure> {
    assert_eq!(integral.len(), lp.matrix.columns);
    let mut columns = (0..lp.matrix.columns)
        .map(|j| DomainBox {
            lower: lp.column_lower[j],
            upper: lp.column_upper[j],
            integral: integral[j],
        })
        .collect::<Vec<_>>();
    let row_bounds = lp
        .row_lower
        .iter()
        .zip(&lp.row_upper)
        .map(|(&l, &u)| [l, u])
        .collect::<Vec<_>>();
    mip_presolve_bounds(&mut columns, &row_bounds, options.primal_tolerance)?;
    for (j, col) in columns.iter().enumerate() {
        lp.column_lower[j] = col.lower;
        lp.column_upper[j] = col.upper;
    }
    let mut state = SweepResult::mip_presolve_start(lp, track_row_traversal);
    let mut worklist = MipRowWorklist::new(state.reduced.as_ref().expect("admitted MIP"));
    let mut position = 0;
    while let Some(&row) = state.rows.get(position) {
        match row_rule(&mut state, position, integral, options, &mut worklist) {
            Some(true) => position = state.rows.partition_point(|&i| i < row),
            Some(false) => position += 1,
            None => break,
        }
        worklist.marked[row] = false;
    }
    Ok(MipRowPrefix {
        pending_row: (position < state.rows.len()).then_some(position),
        state,
        worklist,
        probing_cliques: None,
        probing_counts: BTreeMap::new(),
        probe_work: Default::default(),
        probed_bounds: Vec::new(),
    })
}
