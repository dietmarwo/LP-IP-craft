//! Model rows and the bound-change stack of HiGHS HighsDomain. See LICENSE-HiGHS.
use super::compensated::Compensated;
use super::domain::{
    BoundChange, BoundSide, DomainBox, PropagationOptions, round_bound, row_activity,
    row_propagation,
};
use super::mip_cliques::{Literal, ProbeCliques};
use super::probe_dual_fix::ProbeDualFix;
use super::representation::{Orientation, SparseMatrix};

mod conflict_analysis;
mod cut_propagation;
pub use conflict_analysis::LearnedConflict;
use cut_propagation::PropagatedCut;

#[derive(Clone, Debug)]
pub struct DomainRow {
    pub lower: f64,
    pub upper: f64,
    pub entries: Vec<(usize, f64)>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum DomainReason {
    Branch,
    Unspecified,
    Row(usize, BoundSide),
    Cut(usize),
    Clique(usize, bool),
    ConflictingBounds(usize),
    Conflict(usize),
}

#[derive(Clone, Copy, Debug)]
pub struct DomainRecord {
    pub change: BoundChange,
    pub reason: DomainReason,
    pub previous: f64,
    pub previous_record: Option<usize>,
}

#[derive(Clone, Debug)]
pub struct ModelDomain {
    pub columns: Vec<DomainBox>,
    pub changes: Vec<DomainRecord>,
    pub changed_columns: Vec<usize>,
    pub conflict: Option<DomainReason>,
    rows: Vec<DomainRow>,
    incidence: Vec<Vec<(usize, f64)>>,
    threshold: Vec<f64>,
    in_queue: Vec<bool>,
    queue: Vec<usize>,
    last: Vec<[Option<usize>; 2]>,
    changed: Vec<bool>,
    conflicts: Vec<WatchedConflict>,
    cuts: Vec<Option<PropagatedCut>>,
    cut_queue: Vec<usize>,
    cut_incidence: Vec<Vec<(usize, f64)>>,
    conflict_queue: Vec<usize>,
    watch_serial: usize,
    cliques: ProbeCliques,
    dual_fix: Option<ProbeDualFix>,
    binary_aliases: Vec<Option<(usize, bool)>>,
    conditional_bounds: Vec<[Vec<BoundChange>; 2]>,
    options: PropagationOptions,
}

#[derive(Clone, Debug)]
struct WatchedConflict {
    literals: Vec<BoundChange>,
    watches: ConflictWatches,
    pending: bool,
}

type ConflictWatches = [Option<(usize, usize)>; 2];

pub struct DomainSearchCheckpoint {
    trail: usize,
    changed_columns: Vec<usize>,
    thresholds: Vec<f64>,
    row_queue: Vec<usize>,
    conflict_queue: Vec<usize>,
    conflict_watches: Vec<(ConflictWatches, bool)>,
    watch_serial: usize,
    cuts: cut_propagation::Checkpoint,
}

impl ModelDomain {
    /// Save the propagation state of an open search node.
    pub fn search_checkpoint(&self) -> DomainSearchCheckpoint {
        debug_assert!(self.conflict.is_none() && self.dual_fix.is_none());
        DomainSearchCheckpoint {
            trail: self.changes.len(),
            changed_columns: self.changed_columns.clone(),
            thresholds: self.threshold.clone(),
            row_queue: self.queue.clone(),
            conflict_queue: self.conflict_queue.clone(),
            conflict_watches: self
                .conflicts
                .iter()
                .map(|c| (c.watches, c.pending))
                .collect(),
            watch_serial: self.watch_serial,
            cuts: self.cut_propagation_checkpoint(),
        }
    }

    /// Restore the parent domain. The caller may then admit conflicts learned
    /// after this checkpoint and propagate the surviving sibling.
    pub fn restore_search_checkpoint(&mut self, saved: DomainSearchCheckpoint) {
        for record in self.changes.drain(saved.trail..).rev() {
            let j = record.change.column;
            let side = usize::from(record.change.side == BoundSide::Upper);
            if side == 0 {
                self.columns[j].lower = record.previous;
            } else {
                self.columns[j].upper = record.previous;
            }
            self.last[j][side] = record.previous_record;
        }
        self.clear_changed_columns();
        self.changed_columns = saved.changed_columns;
        for &column in &self.changed_columns {
            self.changed[column] = true;
        }
        self.threshold = saved.thresholds;
        self.queue = saved.row_queue;
        self.in_queue.fill(false);
        for &row in &self.queue {
            self.in_queue[row] = true;
        }
        self.conflicts.truncate(saved.conflict_watches.len());
        for (conflict, (watches, pending)) in self.conflicts.iter_mut().zip(saved.conflict_watches)
        {
            conflict.watches = watches;
            conflict.pending = pending;
        }
        self.conflict_queue = saved.conflict_queue;
        self.watch_serial = saved.watch_serial;
        self.restore_cut_propagation(saved.cuts);
        self.conflict = None;
    }

    pub fn clear_changed_columns(&mut self) {
        for column in self.changed_columns.drain(..) {
            self.changed[column] = false;
        }
    }

    pub fn new(columns: Vec<DomainBox>, rows: Vec<DomainRow>, options: PropagationOptions) -> Self {
        let n = columns.len();
        let m = rows.len();
        let mut incidence = vec![Vec::new(); n];
        for (i, row) in rows.iter().enumerate() {
            for &(j, a) in &row.entries {
                incidence[j].push((i, a));
            }
        }
        let mut model = Self {
            columns,
            changes: Vec::new(),
            changed_columns: Vec::new(),
            conflict: None,
            rows,
            incidence,
            threshold: vec![0.; m],
            in_queue: vec![false; m],
            queue: Vec::new(),
            last: vec![[None; 2]; n],
            changed: vec![false; n],
            conflicts: Vec::new(),
            cuts: Vec::new(),
            cut_queue: Vec::new(),
            cut_incidence: Vec::new(),
            conflict_queue: Vec::new(),
            watch_serial: 0,
            cliques: ProbeCliques::default(),
            dual_fix: None,
            binary_aliases: Vec::new(),
            conditional_bounds: Vec::new(),
            options,
        };
        for i in 0..m {
            model.threshold[i] = model.threshold_for_row(i);
            model.mark(i);
        }
        model
    }

    pub(super) fn configure_probing(&mut self, matrix: &SparseMatrix) {
        assert_eq!(matrix.orientation, Orientation::Columnwise);
        for column in 0..matrix.columns {
            self.incidence[column] = (matrix.start[column]..matrix.start[column + 1])
                .map(|k| (matrix.index[k], matrix.value[k]))
                .collect();
        }
        self.cliques = ProbeCliques::new(matrix.columns);
        self.binary_aliases.resize(matrix.columns, None);
        self.conditional_bounds
            .resize_with(matrix.columns, Default::default);
    }

    pub(super) fn enable_dual_fix_probing(&mut self, cost: &[f64]) {
        self.dual_fix = Some(ProbeDualFix::new(cost, &self.rows));
        for row in 0..self.rows.len() {
            self.record_dual_fix_side(row, true);
            self.record_dual_fix_side(row, false);
        }
    }

    fn record_dual_fix_side(&mut self, row: usize, upper: bool) {
        let Some(dual_fix) = &self.dual_fix else {
            return;
        };
        let model_row = &self.rows[row];
        let bound = if upper {
            model_row.upper
        } else {
            model_row.lower
        };
        if !bound.is_finite() || dual_fix.has_side(row, upper) {
            return;
        }
        let (value, infinite) = row_activity(&self.columns, &model_row.entries, !upper);
        let sign = if upper { 1. } else { -1. };
        if infinite == 0 && sign * distance(value, bound) <= self.options.feasibility {
            self.dual_fix.as_mut().unwrap().record(row, upper);
        }
    }

    fn dual_fix_pending(&self) -> bool {
        self.dual_fix.as_ref().is_some_and(ProbeDualFix::pending)
    }

    pub(super) fn clique_edges(&self) -> impl Iterator<Item = super::mip_cliques::CliqueEdge> + '_ {
        self.cliques.edges()
    }

    pub fn active_clique_edges(&self) -> impl Iterator<Item = (usize, usize)> + '_ {
        self.clique_edges().filter_map(|[a, b]| {
            (self.binary(a.0) && self.binary(b.0))
                .then_some((2 * a.0 + usize::from(a.1), 2 * b.0 + usize::from(b.1)))
        })
    }

    pub(super) fn add_binary_edge(&mut self, a: Literal, b: Literal) {
        self.cliques.insert([a, b]);
    }

    pub(super) fn detach_binary_edge(&mut self, a: Literal, b: Literal) -> usize {
        self.cliques.remove_edge(a, b)
    }

    pub(super) fn detach_binary_column(&mut self, column: usize, fixed_value: bool) {
        self.cliques.remove_literal((column, fixed_value));
        self.cliques.remove_literal((column, !fixed_value));
    }

    pub(super) fn binary(&self, column: usize) -> bool {
        let bounds = self.columns[column];
        bounds.integral && bounds.lower == 0. && bounds.upper == 1.
    }

    pub(super) fn has_binary_edge(&self, a: Literal, b: Literal) -> bool {
        self.cliques.contains(a, b)
    }

    pub(super) fn resolve_binary(&self, (mut column, mut value): (usize, bool)) -> (usize, bool) {
        while let Some((related, invert)) = self.binary_aliases[column] {
            column = related;
            value ^= invert;
        }
        (column, value)
    }

    pub(super) fn alias_binary(&mut self, column: usize, related: usize, invert: bool) {
        debug_assert!(related < column);
        self.binary_aliases[column] = Some((related, invert));
        self.cliques.replace_column(column, related, invert);
    }

    pub(super) fn clique_count(&self) -> usize {
        self.cliques.len()
    }

    pub(super) fn conditional_side(&self, column: usize, value: bool) -> &[BoundChange] {
        &self.conditional_bounds[column][usize::from(value)]
    }

    pub(super) fn conditional_count(&self) -> usize {
        self.conditional_bounds
            .iter()
            .map(|bounds| bounds[0].len() + bounds[1].len())
            .sum()
    }

    pub(super) fn binary_degree(&self, column: usize, value: bool) -> usize {
        self.cliques.implications((column, value)).count()
    }

    pub(super) fn conditional_bounds(
        &self,
    ) -> impl Iterator<Item = (usize, bool, BoundChange)> + '_ {
        self.conditional_bounds
            .iter()
            .enumerate()
            .flat_map(|(from, values)| {
                values.iter().enumerate().flat_map(move |(value, changes)| {
                    changes
                        .iter()
                        .map(move |&change| (from, value != 0, change))
                })
            })
    }

    pub(super) fn add_conditional_bound(&mut self, from: usize, value: bool, change: BoundChange) {
        let list = &mut self.conditional_bounds[from][usize::from(value)];
        if let Some(existing) = list
            .iter_mut()
            .find(|entry| entry.column == change.column && entry.side == change.side)
        {
            if change.side == BoundSide::Lower {
                existing.value = existing.value.max(change.value);
            } else {
                existing.value = existing.value.min(change.value);
            }
        } else {
            list.push(change);
            list.sort_unstable_by_key(|entry| {
                (
                    std::cmp::Reverse(super::highs_hash::tie_hash(0, entry.column)),
                    entry.side == BoundSide::Upper,
                )
            });
        }
    }

    /// Run a temporary branch from a propagated domain, then unwind its
    /// bounds, reasons, and pending propagation state.
    pub(super) fn probe_binary(
        &mut self,
        column: usize,
        value: bool,
    ) -> (bool, Vec<DomainRecord>, Option<usize>) {
        debug_assert!(
            self.queue.is_empty() && self.conflict_queue.is_empty() && self.conflict.is_none()
        );
        let stack_start = self.changes.len();
        let changed_start = self.changed_columns.len();
        let thresholds = self.threshold.clone();
        let cut_state = self.cut_propagation_checkpoint();
        if let Some(dual_fix) = &mut self.dual_fix {
            dual_fix.begin(&self.rows, &self.columns);
        }
        self.change_bound(
            BoundChange {
                column,
                side: if value {
                    BoundSide::Lower
                } else {
                    BoundSide::Upper
                },
                value: f64::from(u8::from(value)),
            },
            DomainReason::Branch,
        );
        self.propagate();
        let safe_end = self.dual_fix.as_mut().and_then(|dual_fix| {
            dual_fix.end();
            dual_fix
                .safe_end
                .map(|end| end.saturating_sub(stack_start + 1))
        });
        let records = self.changes.split_off(stack_start);
        for record in records.iter().rev() {
            let column = record.change.column;
            if record.change.side == BoundSide::Lower {
                self.columns[column].lower = record.previous;
                self.last[column][0] = record.previous_record;
            } else {
                self.columns[column].upper = record.previous;
                self.last[column][1] = record.previous_record;
            }
        }
        for column in self.changed_columns.drain(changed_start..) {
            self.changed[column] = false;
        }
        for row in self.queue.drain(..) {
            self.in_queue[row] = false;
        }
        for conflict in self.conflict_queue.drain(..) {
            self.conflicts[conflict].pending = false;
        }
        self.threshold = thresholds;
        self.restore_cut_propagation(cut_state);
        (
            self.conflict.take().is_some(),
            records.into_iter().skip(1).collect(),
            safe_end,
        )
    }

    pub(super) fn rows(&self) -> &[DomainRow] {
        &self.rows
    }

    fn threshold_of(&self, column: usize, coefficient: f64) -> f64 {
        let col = self.columns[column];
        let t = self.options.feasibility;
        if col.lower == col.upper {
            return -t;
        }
        let range = col.upper - col.lower;
        if range.is_infinite() {
            return range;
        }
        let allowed = if col.integral {
            t
        } else {
            (0.3 * range).max(1000. * t)
        };
        (coefficient.abs() * (range - allowed)).max(t)
    }

    fn threshold_for_row(&self, i: usize) -> f64 {
        self.rows[i]
            .entries
            .iter()
            .map(|&(j, a)| self.threshold_of(j, a))
            .fold(-self.options.feasibility, f64::max)
    }

    fn activities(&self, i: usize) -> [(Compensated, usize); 2] {
        let entries = &self.rows[i].entries;
        [
            row_activity(&self.columns, entries, true),
            row_activity(&self.columns, entries, false),
        ]
    }

    fn row_sides(&self, i: usize, [min, max]: [(Compensated, usize); 2]) -> [bool; 2] {
        let row = &self.rows[i];
        let upper = row.upper.is_finite()
            && (max.1 > 0 || distance(max.0, row.upper) > self.options.feasibility);
        let lower = row.lower.is_finite()
            && (min.1 > 0 || -distance(min.0, row.lower) > self.options.feasibility);
        [upper, lower]
    }

    fn mark(&mut self, i: usize) {
        if self.in_queue[i] {
            return;
        }
        let [min, max] = self.activities(i);
        let [upper, lower] = self.row_sides(i, [min, max]);
        let row = &self.rows[i];
        let threshold = self.threshold[i];
        if upper && min.1 <= 1 && (min.1 == 1 || -distance(min.0, row.upper) <= threshold)
            || lower && max.1 <= 1 && (max.1 == 1 || distance(max.0, row.lower) <= threshold)
        {
            self.queue.push(i);
            self.in_queue[i] = true;
        }
    }

    pub fn change_bound(&mut self, change: BoundChange, reason: DomainReason) {
        if !self.cliques.enabled() {
            self.apply_bound(change, reason);
            return;
        }
        let mut pending = vec![(change, reason)];
        while let Some((change, reason)) = pending.pop() {
            let j = change.column;
            let original = self.columns[j];
            let binary = original.integral && original.lower == 0. && original.upper == 1.;
            self.apply_bound(change, reason);
            if self.conflict.is_some() {
                return;
            }
            let fixed = self.columns[j];
            if binary && fixed.lower == fixed.upper {
                let value = fixed.lower != 0.;
                pending.extend(
                    self.conditional_bounds[j][usize::from(value)]
                        .iter()
                        .rev()
                        .filter(|change| {
                            let bounds = self.columns[change.column];
                            let tolerance = self.options.feasibility;
                            match change.side {
                                BoundSide::Lower if !bounds.integral => {
                                    change.value > bounds.upper - tolerance
                                }
                                BoundSide::Upper if !bounds.integral => {
                                    change.value < bounds.lower + tolerance
                                }
                                BoundSide::Lower => change.value > bounds.lower + tolerance,
                                BoundSide::Upper => change.value < bounds.upper - tolerance,
                            }
                        })
                        .map(|&change| (change, DomainReason::Clique(j, value))),
                );
                pending.extend(self.cliques.implications((j, value)).rev().map(
                    |(column, excluded)| {
                        (
                            BoundChange {
                                column,
                                side: if excluded {
                                    BoundSide::Upper
                                } else {
                                    BoundSide::Lower
                                },
                                value: f64::from(u8::from(!excluded)),
                            },
                            DomainReason::Clique(j, value),
                        )
                    },
                ));
                if let Some((related, invert)) = self.binary_aliases[j] {
                    let allowed = value ^ invert;
                    pending.push((
                        BoundChange {
                            column: related,
                            side: if allowed {
                                BoundSide::Lower
                            } else {
                                BoundSide::Upper
                            },
                            value: f64::from(u8::from(allowed)),
                        },
                        DomainReason::Clique(j, value),
                    ));
                }
            }
        }
    }

    fn apply_bound(&mut self, mut change: BoundChange, reason: DomainReason) {
        let j = change.column;
        let col = self.columns[j];
        let lower = change.side == BoundSide::Lower;
        let direction = if lower { 1. } else { -1. };
        let (previous, opposite) = if lower {
            (col.lower, col.upper)
        } else {
            (col.upper, col.lower)
        };
        if col.integral {
            change.value = if lower {
                (change.value - self.options.feasibility).ceil()
            } else {
                (change.value + self.options.feasibility).floor()
            };
        }
        if direction * change.value <= direction * previous {
            if !matches!(reason, DomainReason::Branch) {
                return;
            }
            change.value = previous;
        }
        let outside = direction * (change.value - opposite);
        if outside > self.options.feasibility {
            self.conflict
                .get_or_insert(DomainReason::ConflictingBounds(self.changes.len()));
        } else if outside > 0. {
            change.value = opposite;
            if change.value == previous {
                return;
            }
        }
        let position = usize::from(!lower);
        let previous_record = self.last[j][position].replace(self.changes.len());
        self.changes.push(DomainRecord {
            change,
            reason,
            previous,
            previous_record,
        });
        if lower {
            self.columns[j].lower = change.value;
        } else {
            self.columns[j].upper = change.value;
        }
        if previous == change.value {
            return;
        }
        if !self.changed[j] {
            self.changed[j] = true;
            self.changed_columns.push(j);
        }
        if self.conflict.is_some() {
            return;
        }
        for p in 0..self.incidence[j].len() {
            let (i, a) = self.incidence[j][p];
            let increases_min = (a > 0.) == lower;
            self.record_dual_fix_side(i, !increases_min);
            let side = if increases_min {
                BoundSide::Upper
            } else {
                BoundSide::Lower
            };
            let delta = a * (change.value - if previous.is_infinite() { 0. } else { previous });
            if (increases_min && delta <= 0.) || (!increases_min && delta >= 0.) {
                self.threshold[i] = self.threshold[i].max(self.threshold_of(j, a));
                continue;
            }
            let row = &self.rows[i];
            let (rhs, sign) = if increases_min {
                (row.upper, 1.)
            } else {
                (row.lower, -1.)
            };
            if rhs.is_finite() {
                let activity = row_activity(&self.columns, &row.entries, increases_min);
                if activity.1 == 0 && sign * distance(activity.0, rhs) > self.options.feasibility {
                    self.conflict = Some(DomainReason::Row(i, side));
                    return;
                }
                if activity.1 <= 1 {
                    self.mark(i);
                }
            }
        }
        self.update_cut_activity(j, lower);
        if self.conflict.is_none() {
            self.update_conflicts(change, previous);
        }
    }

    pub fn propagate(&mut self) {
        while self.conflict.is_none()
            && (!self.queue.is_empty()
                || !self.cut_queue.is_empty()
                || !self.conflict_queue.is_empty()
                || self.dual_fix_pending())
        {
            self.propagate_conflicts();
            if self.conflict.is_some() {
                break;
            }
            let queue = std::mem::take(&mut self.queue);
            let mut updates = Vec::new();
            // HiGHS computes all candidates against one snapshot, then
            // applies them in queue order and upper-side first.
            for i in queue {
                self.in_queue[i] = false;
                let [upper, lower] = self.row_sides(i, self.activities(i));
                for (allowed, side, rhs) in [
                    (upper, BoundSide::Upper, self.rows[i].upper),
                    (lower, BoundSide::Lower, self.rows[i].lower),
                ] {
                    if allowed {
                        let result = row_propagation(
                            &self.columns,
                            &self.rows[i].entries,
                            rhs,
                            side,
                            self.options,
                        );
                        updates.extend(
                            result
                                .changes
                                .into_iter()
                                .map(|change| (change, DomainReason::Row(i, side))),
                        );
                    }
                }
                if upper || lower {
                    self.threshold[i] = self.threshold_for_row(i);
                }
            }
            for (change, reason) in updates {
                self.change_bound(change, reason);
                if self.conflict.is_some() {
                    break;
                }
            }
            if self.conflict.is_some() {
                break;
            }
            self.propagate_cut_rows();
            if self.conflict.is_some() {
                break;
            }
            if self.dual_fix_pending() {
                let changes = self
                    .dual_fix
                    .as_mut()
                    .unwrap()
                    .scan(&self.rows, &self.columns);
                for change in changes {
                    self.change_bound(change, DomainReason::Unspecified);
                    if self.conflict.is_some() {
                        break;
                    }
                }
            }
            if self.conflict.is_none()
                && self.queue.is_empty()
                && self.cut_queue.is_empty()
                && self.conflict_queue.is_empty()
                && !self.dual_fix_pending()
            {
                let zero_cost = self
                    .dual_fix
                    .as_mut()
                    .filter(|fix| fix.enabled)
                    .map(|fix| fix.zero_cost_batch(self.changes.len()))
                    .unwrap_or_default();
                for (column, side) in zero_cost {
                    let bounds = self.columns[column];
                    if bounds.lower == bounds.upper {
                        continue;
                    }
                    self.change_bound(
                        ProbeDualFix::fix(column, side, bounds),
                        DomainReason::Unspecified,
                    );
                    if self.conflict.is_some() {
                        break;
                    }
                    self.dual_fix.as_mut().unwrap().remember(column, side);
                }
            }
        }
    }

    fn active(&self, lit: BoundChange) -> bool {
        let column = self.columns[lit.column];
        match lit.side {
            BoundSide::Lower => lit.value <= column.lower,
            BoundSide::Upper => lit.value >= column.upper,
        }
    }

    pub fn add_conflict(&mut self, literals: Vec<BoundChange>) -> usize {
        let id = self.conflicts.len();
        let mut inactive = literals
            .iter()
            .enumerate()
            .filter_map(|(j, &lit)| (!self.active(lit)).then_some(j));
        let watched = [inactive.next(), inactive.next()];
        self.conflicts.push(WatchedConflict {
            literals,
            watches: [None; 2],
            pending: false,
        });
        for (i, lit) in watched.into_iter().enumerate() {
            if let Some(j) = lit {
                self.watch(id, i, j);
            }
        }
        self.mark_conflict(id);
        id
    }

    fn watch(&mut self, id: usize, slot: usize, lit: usize) {
        let watch = &mut self.conflicts[id].watches[slot];
        if watch.is_none_or(|(index, _)| index != lit) {
            *watch = Some((lit, self.watch_serial));
            self.watch_serial += 1;
        }
    }

    fn mark_conflict(&mut self, id: usize) {
        let conflict = &self.conflicts[id];
        if !conflict.pending
            && conflict
                .watches
                .iter()
                .flatten()
                .filter(|&&(j, _)| !self.active(conflict.literals[j]))
                .count()
                < 2
        {
            self.conflicts[id].pending = true;
            self.conflict_queue.push(id);
        }
    }

    fn update_conflicts(&mut self, change: BoundChange, previous: f64) {
        let mut candidates = Vec::new();
        for (id, conflict) in self.conflicts.iter().enumerate() {
            for &(j, seq) in conflict.watches.iter().flatten() {
                let lit = conflict.literals[j];
                if lit.column == change.column
                    && lit.side == change.side
                    && self.active(lit)
                    && if lit.side == BoundSide::Lower {
                        previous < lit.value
                    } else {
                        previous > lit.value
                    }
                {
                    candidates.push((seq, id));
                }
            }
        }
        // HiGHS inserts refreshed pointers at the head of each watched list.
        candidates.sort_unstable_by_key(|&(seq, _)| std::cmp::Reverse(seq));
        for (_, id) in candidates {
            self.mark_conflict(id);
        }
    }

    fn propagate_conflicts(&mut self) {
        while self.conflict.is_none() && !self.conflict_queue.is_empty() {
            for id in std::mem::take(&mut self.conflict_queue) {
                self.conflicts[id].pending = false;
                let rule = &self.conflicts[id];
                let mut inactive = rule
                    .literals
                    .iter()
                    .enumerate()
                    .filter_map(|(j, &lit)| (!self.active(lit)).then_some((j, lit)));
                let first = inactive.next();
                let second = inactive.next();
                let Some((j, lit)) = first else {
                    self.conflict = Some(DomainReason::Conflict(id));
                    break;
                };
                if let Some((k, _)) = second {
                    self.watch(id, 0, j);
                    self.watch(id, 1, k);
                    continue;
                }
                let integral = self.columns[lit.column].integral;
                let t = self.options.feasibility;
                let (side, mut value) = match lit.side {
                    BoundSide::Lower => (BoundSide::Upper, lit.value - t),
                    BoundSide::Upper => (BoundSide::Lower, lit.value + t),
                };
                if integral {
                    value = if side == BoundSide::Upper {
                        value.floor()
                    } else {
                        value.ceil()
                    };
                }
                self.change_bound(
                    BoundChange {
                        column: lit.column,
                        side,
                        value,
                    },
                    DomainReason::Conflict(id),
                );
                if self.conflict.is_some() {
                    break;
                }
            }
        }
    }

    /// Apply reduced-cost fixing when the supplied LP response has no
    /// reconvergence proof. Binary changes are deferred until the general
    /// integer updates have been applied.
    pub fn propagate_reduced_cost(
        &mut self,
        global: &[DomainBox],
        reduced_cost: &[f64],
        objective: f64,
        cutoff: f64,
    ) {
        let mut gap = Compensated::new(cutoff);
        gap.add(-objective);
        let tolerance = (10. * self.options.feasibility).max(self.options.epsilon * gap.value());
        let mut deferred = Vec::new();
        for (j, &cost) in reduced_cost.iter().enumerate() {
            let col = self.columns[j];
            if !col.integral || col.upper == col.lower || cost.abs() <= tolerance {
                continue;
            }
            let increase = cost * (col.upper - col.lower);
            let (side, endpoint, sign) = if increase > gap.value() {
                (BoundSide::Upper, col.lower, 1.)
            } else if increase < -gap.value() {
                (BoundSide::Lower, col.upper, -1.)
            } else {
                continue;
            };
            let mut bound = gap.divide(cost);
            bound.add(endpoint);
            bound.add(sign * self.options.feasibility);
            let value = round_bound(bound, side == BoundSide::Upper);
            if (side == BoundSide::Upper && value >= col.upper)
                || (side == BoundSide::Lower && value <= col.lower)
            {
                continue;
            }
            let change = BoundChange {
                column: j,
                side,
                value,
            };
            if global[j].integral && global[j].lower == 0. && global[j].upper == 1. {
                deferred.push(change);
            } else {
                self.change_bound(change, DomainReason::Unspecified);
                if self.conflict.is_some() {
                    return;
                }
            }
        }
        if !deferred.is_empty() {
            for change in deferred {
                self.change_bound(change, DomainReason::Unspecified);
                if self.conflict.is_some() {
                    return;
                }
            }
            self.propagate();
        }
    }
}

fn distance(mut value: Compensated, rhs: f64) -> f64 {
    value.add(-rhs);
    value.value()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn zero_cost_fixes_are_temporary_and_follow_the_safe_probe_prefix() {
        let bounds = DomainBox {
            lower: 0.,
            upper: 1.,
            integral: true,
        };
        let rows = vec![DomainRow {
            lower: 1.,
            upper: f64::INFINITY,
            entries: vec![(0, 1.), (1, 1.), (2, 1.)],
        }];
        let options = PropagationOptions {
            feasibility: 1e-6,
            epsilon: 1e-9,
        };
        let mut domain = ModelDomain::new(vec![bounds; 3], rows, options);
        domain.configure_probing(&SparseMatrix {
            rows: 1,
            columns: 3,
            start: vec![0, 1, 2, 3],
            index: vec![0; 3],
            value: vec![1.; 3],
            orientation: Orientation::Columnwise,
        });
        domain.propagate();
        domain.enable_dual_fix_probing(&[0.; 3]);

        let (infeasible, up, safe) = domain.probe_binary(0, true);
        assert!(!infeasible);
        assert_eq!(safe, Some(0));
        assert_eq!(
            up.iter()
                .map(|record| (
                    record.change.column,
                    record.change.side,
                    record.change.value
                ))
                .collect::<Vec<_>>(),
            [(1, BoundSide::Upper, 0.), (2, BoundSide::Upper, 0.)],
        );

        let (infeasible, down, safe) = domain.probe_binary(0, false);
        assert!(!infeasible);
        assert!(down.is_empty());
        assert_eq!(safe, None);
        assert!(
            domain
                .columns
                .iter()
                .all(|bound| bound.lower == 0. && bound.upper == 1.)
        );
        assert!(domain.changes.is_empty());
    }
}
