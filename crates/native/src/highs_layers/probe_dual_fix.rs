//! Objective-aware probing locks from HiGHS 1.16.0. See LICENSE-HiGHS.
use super::{BoundChange, BoundSide, DomainBox, DomainRow};

#[derive(Clone, Debug)]
pub(super) struct ProbeDualFix {
    cost: Vec<f64>,
    locks: Vec<[usize; 2]>,
    reduced_locks: Vec<[usize; 2]>,
    sides: Vec<(usize, bool)>,
    redundant: Vec<[bool; 2]>,
    cursor: usize,
    global_end: usize,
    cached_global_end: usize,
    globals_to_fix: Vec<usize>,
    candidates: Vec<usize>,
    scheduled: Vec<bool>,
    touched: Vec<usize>,
    preferred: Vec<Option<BoundSide>>,
    zero_cost: Vec<(usize, BoundSide)>,
    pub(super) enabled: bool,
    pub(super) safe_end: Option<usize>,
}

impl ProbeDualFix {
    pub(super) fn new(cost: &[f64], rows: &[DomainRow]) -> Self {
        let mut locks = vec![[0; 2]; cost.len()];
        for row in rows {
            for &(column, value) in &row.entries {
                if value != 0. {
                    if row.lower.is_finite() {
                        locks[column][usize::from(value < 0.)] += 1;
                    }
                    if row.upper.is_finite() {
                        locks[column][usize::from(value > 0.)] += 1;
                    }
                }
            }
        }
        Self {
            cost: cost.to_vec(),
            locks,
            reduced_locks: vec![[0; 2]; cost.len()],
            sides: Vec::new(),
            redundant: vec![[false; 2]; rows.len()],
            cursor: 0,
            global_end: 0,
            cached_global_end: 0,
            globals_to_fix: Vec::new(),
            candidates: Vec::new(),
            scheduled: vec![false; cost.len()],
            touched: Vec::new(),
            preferred: vec![None; cost.len()],
            zero_cost: Vec::new(),
            enabled: false,
            safe_end: None,
        }
    }

    pub(super) fn record(&mut self, row: usize, upper: bool) {
        if std::mem::replace(&mut self.redundant[row][usize::from(upper)], true) {
            return;
        }
        self.sides.push((row, upper));
        if !self.enabled {
            self.global_end += 1;
        }
    }

    pub(super) fn has_side(&self, row: usize, upper: bool) -> bool {
        self.redundant[row][usize::from(upper)]
    }

    fn compatible(&self, column: usize, lock: usize) -> bool {
        if lock == 0 {
            self.cost[column] >= 0.
        } else {
            self.cost[column] <= 0.
        }
    }

    pub(super) fn begin(&mut self, rows: &[DomainRow], columns: &[DomainBox]) {
        self.enabled = true;
        self.safe_end = None;
        self.cursor = self.global_end;
        for column in self.touched.drain(..) {
            self.reduced_locks[column] = [0; 2];
        }
        for &(row, upper) in &self.sides[self.cached_global_end..self.global_end] {
            for &(column, coefficient) in &rows[row].entries {
                if coefficient == 0. {
                    continue;
                }
                let lock = usize::from((coefficient > 0.) == upper);
                self.locks[column][lock] -= 1;
                if self.locks[column][lock] == 0 && self.compatible(column, lock) {
                    self.globals_to_fix.push(column);
                }
            }
        }
        self.cached_global_end = self.global_end;
        self.globals_to_fix.retain(|&column| {
            if columns[column].lower == columns[column].upper || self.scheduled[column] {
                return false;
            }
            self.scheduled[column] = true;
            self.candidates.push(column);
            true
        });
    }

    pub(super) fn end(&mut self) {
        self.enabled = false;
        for (row, upper) in self.sides.drain(self.global_end..) {
            self.redundant[row][usize::from(upper)] = false;
        }
        self.zero_cost.clear();
        for column in self.candidates.drain(..) {
            self.scheduled[column] = false;
        }
    }

    pub(super) fn pending(&self) -> bool {
        self.enabled && (self.cursor < self.sides.len() || !self.candidates.is_empty())
    }

    pub(super) fn scan(&mut self, rows: &[DomainRow], columns: &[DomainBox]) -> Vec<BoundChange> {
        for &(row, upper) in &self.sides[self.cursor..] {
            for &(column, coefficient) in &rows[row].entries {
                if coefficient == 0. || columns[column].lower == columns[column].upper {
                    continue;
                }
                let lock = usize::from((coefficient > 0.) == upper);
                if !self.compatible(column, lock) {
                    continue;
                }
                let reduced = &mut self.reduced_locks[column];
                if *reduced == [0; 2] {
                    self.touched.push(column);
                }
                reduced[lock] += 1;
                if reduced[lock] == self.locks[column][lock] && !self.scheduled[column] {
                    self.scheduled[column] = true;
                    self.candidates.push(column);
                }
            }
        }
        self.cursor = self.sides.len();

        let mut changes = Vec::new();
        for column in std::mem::take(&mut self.candidates) {
            self.scheduled[column] = false;
            let bounds = columns[column];
            if bounds.lower == bounds.upper {
                continue;
            }
            let lower = bounds.lower.is_finite()
                && self.compatible(column, 0)
                && self.reduced_locks[column][0] == self.locks[column][0];
            let upper = bounds.upper.is_finite()
                && self.compatible(column, 1)
                && self.reduced_locks[column][1] == self.locks[column][1];
            let preferred = self.preferred[column];
            let side = if lower && preferred != Some(BoundSide::Lower) {
                BoundSide::Upper
            } else if upper && preferred != Some(BoundSide::Upper) {
                BoundSide::Lower
            } else {
                continue;
            };
            if self.cost[column] == 0. {
                self.zero_cost.push((column, side));
            } else {
                changes.push(Self::fix(column, side, bounds));
            }
        }
        changes
    }

    pub(super) fn zero_cost_batch(&mut self, position: usize) -> Vec<(usize, BoundSide)> {
        if !self.zero_cost.is_empty() {
            self.safe_end.get_or_insert(position);
        }
        std::mem::take(&mut self.zero_cost)
    }

    pub(super) fn remember(&mut self, column: usize, side: BoundSide) {
        self.preferred[column] = Some(side);
    }

    pub(super) fn fix(column: usize, side: BoundSide, bounds: DomainBox) -> BoundChange {
        BoundChange {
            column,
            side,
            value: match side {
                BoundSide::Upper => bounds.lower,
                BoundSide::Lower => bounds.upper,
            },
        }
    }
}
