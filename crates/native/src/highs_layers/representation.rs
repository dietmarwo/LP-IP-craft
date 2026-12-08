// Ported from HighsLpUtils.cpp, HighsLp.cpp, HighsSparseMatrix.cpp and HEkk.cpp,
// HiGHS 1.16.0, 06bd91ac81e83f29c36d9bbc99c5966e8882f180.
// Upstream copyright and license are in LICENSE-HiGHS.

use lp_ip_craft::{Model, Sense};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Orientation {
    Columnwise = 1,
    Rowwise = 2,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ScaleStrategy {
    Off = 0,
    Choose = 1,
    Equilibration = 2,
    ForcedEquilibration = 3,
    MaxValue = 4,
}

#[derive(Clone, Debug)]
pub struct SparseMatrix {
    pub rows: usize,
    pub columns: usize,
    pub start: Vec<usize>,
    pub index: Vec<usize>,
    pub value: Vec<f64>,
    pub orientation: Orientation,
}

impl SparseMatrix {
    fn dimensions(&self) -> (usize, usize) {
        match self.orientation {
            Orientation::Columnwise => (self.columns, self.rows),
            Orientation::Rowwise => (self.rows, self.columns),
        }
    }

    /// Stable counting transpose with the same within-vector order as HiGHS.
    pub fn set_orientation(&mut self, orientation: Orientation) {
        if self.orientation == orientation {
            return;
        }
        let (major, minor) = self.dimensions();
        let mut start = vec![0; minor + 1];
        for &idx in &self.index {
            start[idx + 1] += 1;
        }
        for i in 0..minor {
            start[i + 1] += start[i];
        }
        let mut position = start[..minor].to_vec();
        let mut index = vec![0; self.index.len()];
        let mut value = vec![0.; self.value.len()];
        for i in 0..major {
            for k in self.start[i]..self.start[i + 1] {
                let at = &mut position[self.index[k]];
                index[*at] = i;
                value[*at] = self.value[k];
                *at += 1;
            }
        }
        self.start = start;
        self.index = index;
        self.value = value;
        self.orientation = orientation;
    }

    fn scale(&mut self, cols: &[f64], rows: &[f64], inverse: bool) {
        let (major, _) = self.dimensions();
        let (outer, inner) = match self.orientation {
            Orientation::Columnwise => (cols, rows),
            Orientation::Rowwise => (rows, cols),
        };
        for (i, &factor) in outer.iter().enumerate().take(major) {
            for k in self.start[i]..self.start[i + 1] {
                let multiplier = factor * inner[self.index[k]];
                if inverse {
                    self.value[k] /= multiplier;
                } else {
                    self.value[k] *= multiplier;
                }
            }
        }
    }
}

#[derive(Clone, Debug)]
pub struct HiGhsLp {
    pub matrix: SparseMatrix,
    pub sense: Sense,
    pub offset: f64,
    pub cost: Vec<f64>,
    pub column_lower: Vec<f64>,
    pub column_upper: Vec<f64>,
    pub row_lower: Vec<f64>,
    pub row_upper: Vec<f64>,
    strategy: ScaleStrategy,
    scaled: bool,
    column_scale: Vec<f64>,
    row_scale: Vec<f64>,
}

impl From<&Model> for HiGhsLp {
    fn from(model: &Model) -> Self {
        let matrix = model.matrix();
        Self::new(
            SparseMatrix {
                rows: model.m(),
                columns: model.n(),
                start: matrix.pattern.indptr.clone(),
                index: matrix.pattern.indices.clone(),
                value: matrix.values.clone(),
                orientation: Orientation::Rowwise,
            },
            model.sense(),
            model.objective_offset(),
            model.objective().to_vec(),
            [
                model.variables().lower.clone(),
                model.variables().upper.clone(),
            ],
            [model.rows().lower.clone(), model.rows().upper.clone()],
        )
    }
}

impl HiGhsLp {
    pub fn new(
        matrix: SparseMatrix,
        sense: Sense,
        offset: f64,
        cost: Vec<f64>,
        [column_lower, column_upper]: [Vec<f64>; 2],
        [row_lower, row_upper]: [Vec<f64>; 2],
    ) -> Self {
        Self {
            matrix,
            sense,
            offset,
            cost,
            column_lower,
            column_upper,
            row_lower,
            row_upper,
            strategy: ScaleStrategy::Off,
            scaled: false,
            column_scale: Vec::new(),
            row_scale: Vec::new(),
        }
    }

    pub fn strategy(&self) -> ScaleStrategy {
        self.strategy
    }

    pub fn is_scaled(&self) -> bool {
        self.scaled
    }

    pub fn scaling(&self) -> (&[f64], &[f64]) {
        (&self.column_scale, &self.row_scale)
    }

    /// Keep the given rows in ascending order, retaining active column
    /// scaling and the corresponding row scales.
    pub fn retain_rows(&mut self, keep: &[usize]) {
        let mut new_index = vec![None; self.matrix.rows];
        for (row, &old) in keep.iter().enumerate() {
            new_index[old] = Some(row);
        }
        self.matrix.set_orientation(Orientation::Columnwise);
        let mut write = 0;
        for col in 0..self.matrix.columns {
            let start = self.matrix.start[col];
            let end = self.matrix.start[col + 1];
            self.matrix.start[col] = write;
            for read in start..end {
                if let Some(row) = new_index[self.matrix.index[read]] {
                    self.matrix.index[write] = row;
                    self.matrix.value[write] = self.matrix.value[read];
                    write += 1;
                }
            }
        }
        self.matrix.start[self.matrix.columns] = write;
        self.matrix.rows = keep.len();
        self.matrix.index.truncate(write);
        self.matrix.value.truncate(write);
        self.row_lower = keep.iter().map(|&row| self.row_lower[row]).collect();
        self.row_upper = keep.iter().map(|&row| self.row_upper[row]).collect();
        if !self.row_scale.is_empty() {
            self.row_scale = keep.iter().map(|&row| self.row_scale[row]).collect();
        }
    }

    /// Reuse the active model's scaling and scale only newly appended rows.
    pub fn scale_appended_rows(&mut self, parent: &Self, exponent_limit: i32) {
        if !parent.is_scaled() {
            self.consider_scaling(ScaleStrategy::Equilibration, exponent_limit);
            return;
        }
        assert!(!self.scaled && self.matrix.rows >= parent.matrix.rows);
        assert_eq!(self.matrix.columns, parent.matrix.columns);
        self.matrix.set_orientation(Orientation::Columnwise);
        self.column_scale.clone_from(&parent.column_scale);
        self.row_scale.clone_from(&parent.row_scale);
        let old_rows = self.row_scale.len();
        let mut max_values = vec![0.; self.matrix.rows - old_rows];
        for j in 0..self.matrix.columns {
            for k in self.matrix.start[j]..self.matrix.start[j + 1] {
                let i = self.matrix.index[k];
                if i >= old_rows {
                    let maximum = &mut max_values[i - old_rows];
                    *maximum = cpp_max(
                        *maximum,
                        (self.matrix.value[k] * self.column_scale[j]).abs(),
                    );
                }
            }
        }
        let cap = 2_f64.powi(exponent_limit);
        self.row_scale.extend(max_values.into_iter().map(|maximum| {
            if maximum == 0. {
                1.
            } else {
                limit(power_of_two(1. / maximum), cap)
            }
        }));
        self.apply_cost_and_bounds(false);
        self.matrix
            .scale(&self.column_scale, &self.row_scale, false);
        self.strategy = parent.strategy;
        self.scaled = true;
    }

    /// HEkk minimization cost and bounds. The auxiliary row columns have
    /// coefficient +1 and represent the negative original row activities.
    pub fn working_vectors(&self) -> (Vec<f64>, Vec<f64>, Vec<f64>) {
        let sign = if self.sense == Sense::Minimize {
            1.
        } else {
            -1.
        };
        (
            self.cost
                .iter()
                .map(|&c| sign * c)
                .chain(std::iter::repeat_n(0., self.matrix.rows))
                .collect(),
            self.column_lower
                .iter()
                .copied()
                .chain(self.row_upper.iter().map(|x| -*x))
                .collect(),
            self.column_upper
                .iter()
                .copied()
                .chain(self.row_lower.iter().map(|x| -*x))
                .collect(),
        )
    }

    pub fn consider_scaling(&mut self, strategy: ScaleStrategy, limit: i32) -> bool {
        self.matrix.set_orientation(Orientation::Columnwise);
        let allowed = self.matrix.columns > 0 && strategy != ScaleStrategy::Off;
        if !self.column_scale.is_empty() && !allowed {
            assert!(
                !self.scaled,
                "disable scaling after returning to original units"
            );
            self.clear_scale();
            return true;
        }
        if allowed
            && (self.strategy == ScaleStrategy::Off
                || (strategy != self.strategy && strategy != ScaleStrategy::Choose))
        {
            self.unscale();
            self.clear_scale();
            let selected = if strategy == ScaleStrategy::Choose {
                ScaleStrategy::ForcedEquilibration
            } else {
                strategy
            };
            let extent =
                self.matrix
                    .value
                    .iter()
                    .fold(Range::empty(f64::INFINITY, 0.), |mut r, a| {
                        r.add(a.abs());
                        r
                    });
            if !(extent.min >= 0.2 && extent.max <= 5.) {
                let mut columns = vec![1.; self.matrix.columns];
                let mut rows = vec![1.; self.matrix.rows];
                let cap = 2f64.powi(limit);
                let accepted = if selected == ScaleStrategy::MaxValue {
                    max_value(&mut self.matrix, &mut columns, &mut rows, cap)
                } else {
                    equilibrate(
                        &mut self.matrix,
                        &self.cost,
                        &mut columns,
                        &mut rows,
                        cap,
                        selected == ScaleStrategy::ForcedEquilibration,
                    )
                };
                if accepted {
                    self.column_scale = columns;
                    self.row_scale = rows;
                    self.apply_cost_and_bounds(false);
                    self.scaled = true;
                } else {
                    self.matrix.scale(&columns, &rows, true);
                }
            }
            self.strategy = selected;
            return self.scaled;
        }
        if !self.scaled && !self.column_scale.is_empty() {
            self.apply_cost_and_bounds(false);
            self.matrix
                .scale(&self.column_scale, &self.row_scale, false);
            self.scaled = true;
        }
        false
    }

    pub fn unscale(&mut self) {
        if self.scaled {
            self.apply_cost_and_bounds(true);
            self.matrix.scale(&self.column_scale, &self.row_scale, true);
            self.scaled = false;
        }
    }

    fn clear_scale(&mut self) {
        self.column_scale.clear();
        self.row_scale.clear();
        self.strategy = ScaleStrategy::Off;
    }

    fn apply_cost_and_bounds(&mut self, inverse: bool) {
        for (j, &scale) in self.column_scale.iter().enumerate() {
            if inverse {
                self.cost[j] /= scale;
                self.column_lower[j] *= scale;
                self.column_upper[j] *= scale;
            } else {
                self.cost[j] *= scale;
                self.column_lower[j] /= scale;
                self.column_upper[j] /= scale;
            }
        }
        for (i, &scale) in self.row_scale.iter().enumerate() {
            if inverse {
                self.row_lower[i] /= scale;
                self.row_upper[i] /= scale;
            } else {
                self.row_lower[i] *= scale;
                self.row_upper[i] *= scale;
            }
        }
    }
}

#[derive(Clone, Copy)]
struct Range {
    min: f64,
    max: f64,
}

impl Range {
    fn empty(min: f64, max: f64) -> Self {
        Self { min, max }
    }
    fn add(&mut self, value: f64) {
        self.min = cpp_min(self.min, value);
        self.max = cpp_max(self.max, value);
    }
    fn equilibration(self) -> f64 {
        1. / (self.min * self.max).sqrt()
    }
    fn ratio(self) -> f64 {
        self.max / self.min
    }
}

// Match std::min/max, including selection of the first operand for unordered
// comparisons. Empty sparse dimensions can exercise these cases.
fn cpp_min(a: f64, b: f64) -> f64 {
    if b < a { b } else { a }
}
fn cpp_max(a: f64, b: f64) -> f64 {
    if a < b { b } else { a }
}
fn limit(value: f64, cap: f64) -> f64 {
    cpp_min(cpp_max(1. / cap, value), cap)
}
fn power_of_two(value: f64) -> f64 {
    2f64.powf((value.ln() / 2f64.ln() + 0.5).floor())
}

fn max_value(a: &mut SparseMatrix, cols: &mut [f64], rows: &mut [f64], cap: f64) -> bool {
    let mut row_max = vec![0.; a.rows];
    let mut original = Range::empty(f64::INFINITY, 0.);
    for (&i, x) in a.index.iter().zip(&a.value) {
        let ab = x.abs();
        row_max[i] = cpp_max(row_max[i], ab);
        original.add(ab);
    }
    for (i, max) in row_max.into_iter().enumerate() {
        if max != 0. {
            rows[i] = limit(power_of_two(1. / max), cap);
        }
    }
    let mut scaled = Range::empty(f64::INFINITY, 0.);
    for (j, col) in cols.iter_mut().enumerate() {
        let span = a.start[j]..a.start[j + 1];
        let mut max = 0.;
        for k in span.clone() {
            a.value[k] *= rows[a.index[k]];
            max = cpp_max(max, a.value[k].abs());
        }
        if max != 0. {
            *col = limit(power_of_two(1. / max), cap);
            for k in span {
                a.value[k] *= *col;
                scaled.add(a.value[k].abs());
            }
        }
    }
    let poor_improvement = original.ratio() / scaled.ratio() <= 1.;
    !poor_improvement
}

fn equilibrate(
    a: &mut SparseMatrix,
    cost: &[f64],
    cols: &mut [f64],
    rows: &mut [f64],
    cap: f64,
    forced: bool,
) -> bool {
    let empty = Range::empty(1e200, 1. / 1e200);
    let include_cost = cost.iter().any(|&c| c != 0. && c.abs() < 0.1);
    let mut row_ranges = vec![empty; a.rows];
    for _ in 0..6 {
        row_ranges.fill(empty);
        for (j, col) in cols.iter_mut().enumerate() {
            let span = a.start[j]..a.start[j + 1];
            let mut range = empty;
            if include_cost && cost[j] != 0. {
                range.add(cost[j].abs());
            }
            for k in span.clone() {
                range.add(a.value[k].abs() * rows[a.index[k]]);
            }
            *col = limit(range.equilibration(), cap);
            for k in span {
                row_ranges[a.index[k]].add(a.value[k].abs() * *col);
            }
        }
        for (row, range) in rows.iter_mut().zip(&row_ranges) {
            *row = limit(range.equilibration(), cap);
        }
    }
    for factor in cols.iter_mut().chain(rows.iter_mut()) {
        *factor = power_of_two(*factor);
    }
    let mut original_rows = vec![empty; a.rows];
    let mut final_rows = vec![empty; a.rows];
    let mut original_matrix = Range::empty(f64::INFINITY, 0.);
    let mut final_matrix = Range::empty(1e200, 0.);
    let mut original_cols_log = 0.;
    let mut final_cols_log = 0.;
    let mut original_col_equilibration = empty;
    let mut final_col_equilibration = empty;
    for (j, &col) in cols.iter().enumerate() {
        let mut orig_col = empty;
        let mut final_col = empty;
        for k in a.start[j]..a.start[j + 1] {
            let i = a.index[k];
            let old = a.value[k].abs();
            orig_col.add(old);
            original_matrix.add(old);
            original_rows[i].add(old);
            a.value[k] *= col * rows[i];
            let new = a.value[k].abs();
            final_col.add(new);
            final_rows[i].add(new);
        }
        final_matrix.min = cpp_min(final_matrix.min, final_col.min);
        final_matrix.max = cpp_max(final_matrix.max, final_col.max);
        original_col_equilibration.add(orig_col.equilibration());
        final_col_equilibration.add(final_col.equilibration());
        original_cols_log += orig_col.equilibration().ln();
        final_cols_log += final_col.equilibration().ln();
    }
    let original_rows_log: f64 = original_rows.iter().map(|r| r.equilibration().ln()).sum();
    let final_rows_log: f64 = final_rows.iter().map(|r| r.equilibration().ln()).sum();
    // The reference computes the extreme column and row ratios from the
    // original and scaled equilibration factors, not the matrix values.
    let extreme = |data: &[Range]| {
        let mut range = Range::empty(1e200, 1. / 1e200);
        for r in data {
            range.add(r.equilibration());
        }
        range.ratio()
    };
    let extreme_improvement = (original_col_equilibration.ratio() + extreme(&original_rows))
        / (final_col_equilibration.ratio() + extreme(&final_rows));
    let distance = |sum: f64, size: usize| {
        let mean = (sum / size as f64).exp();
        cpp_max(mean, 1. / mean)
    };
    let mean_improvement = ((distance(original_cols_log, a.columns)
        * distance(original_rows_log, a.rows))
        / (distance(final_cols_log, a.columns) * distance(final_rows_log, a.rows)))
    .sqrt();
    let matrix_improvement = original_matrix.ratio() / final_matrix.ratio();
    let poor_improvement = extreme_improvement * mean_improvement * matrix_improvement < 1.;
    forced || !poor_improvement
}
