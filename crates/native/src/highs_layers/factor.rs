// Serial sparse factor operations ported from util/HFactor.cpp and
// util/HVectorBase.cpp at HiGHS 1.16.0, 06bd91ac81e83f29c36d9bbc99c5966e8882f180.
// Upstream copyright and license are in LICENSE-HiGHS.

const TINY: f64 = 1e-14;
const ZERO: f64 = 1e-50;
const HYPER_CANCEL: f64 = 0.05;
const REINDEX: f64 = 0.1;

/// The serial factor-update clock from HEkk::updateFactor. The caller supplies
/// the ticks from its entering-column transform and edge-weight vector.
#[derive(Default)]
pub struct FactorClock {
    pub build_ticks: f64,
    pub total_ticks: f64,
    pub updates: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(i32)]
pub enum FactorHint {
    None = 0,
    UpdateLimit = 1,
    SyntheticClock = 2,
}

impl FactorClock {
    pub fn charge(&mut self, column_ticks: f64, edge_ticks: f64) {
        self.total_ticks += column_ticks;
        self.total_ticks += edge_ticks;
    }

    pub fn updated(&mut self, update_limit: usize) -> FactorHint {
        self.updates += 1;
        if self.total_ticks >= self.build_ticks && self.updates >= 50 {
            FactorHint::SyntheticClock
        } else if self.updates >= update_limit {
            FactorHint::UpdateLimit
        } else {
            FactorHint::None
        }
    }
}

#[derive(Debug)]
pub struct IndexedVector {
    pub values: Vec<f64>,
    pub index: Vec<usize>,
    pub dense: bool,
    pub pack_requested: bool,
    pub pack_index: Vec<usize>,
    pub pack_value: Vec<f64>,
    pub ticks: f64,
}

impl IndexedVector {
    fn tight(&mut self) {
        self.index.retain(|&i| {
            if self.values[i].abs() >= TINY {
                true
            } else {
                self.values[i] = 0.;
                false
            }
        });
    }

    fn pack(&mut self) {
        if std::mem::take(&mut self.pack_requested) {
            self.pack_index.clone_from(&self.index);
            self.pack_value = self.index.iter().map(|&i| self.values[i]).collect();
        }
    }

    fn reindex(&mut self) {
        if self.index.len() as f64 > self.values.len() as f64 * REINDEX {
            self.index.clear();
            self.index.extend(
                self.values
                    .iter()
                    .enumerate()
                    .filter_map(|(i, &x)| (x != 0.).then_some(i)),
            );
        }
    }

    fn density(&self) -> f64 {
        self.index.len() as f64 * (1. / self.values.len() as f64)
    }

    fn append_nonzero(&mut self, row: usize, value: f64) {
        if self.values[row] == 0. {
            self.index.push(row);
        }
        self.values[row] = if value.abs() < TINY { ZERO } else { value };
    }
}

#[derive(Debug)]
pub struct Factor {
    pub l_pivot_index: Vec<i32>,
    pub l_pivot_lookup: Vec<usize>,
    pub l_start: Vec<usize>,
    pub l_index: Vec<usize>,
    pub l_value: Vec<f64>,
    pub lr_start: Vec<usize>,
    pub lr_index: Vec<usize>,
    pub lr_value: Vec<f64>,
    pub u_pivot_lookup: Vec<usize>,
    pub u_pivot_index: Vec<i32>,
    pub u_pivot_value: Vec<f64>,
    pub u_start: Vec<usize>,
    pub u_end: Vec<usize>,
    pub u_index: Vec<usize>,
    pub u_value: Vec<f64>,
    pub ur_start: Vec<usize>,
    pub ur_end: Vec<usize>,
    pub ur_space: Vec<usize>,
    pub ur_index: Vec<usize>,
    pub ur_value: Vec<f64>,
    pub pf_start: Vec<usize>,
    pub pf_index: Vec<usize>,
    pub pf_value: Vec<f64>,
    pub pf_pivot_index: Vec<usize>,
    pub pf_pivot_value: Vec<f64>,
    pub u_entries: i64,
}

struct Triangular<'a> {
    pivots: &'a [i32],
    lookup: &'a [usize],
    diagonal: Option<&'a [f64]>,
    start: &'a [usize],
    end: &'a [usize],
    index: &'a [usize],
    value: &'a [f64],
}

impl Triangular<'_> {
    fn run(
        &self,
        rhs: &mut IndexedVector,
        expected_density: f64,
        hyper_limit: f64,
        reverse: bool,
        rows: usize,
    ) {
        if rhs.dense || rhs.density() > HYPER_CANCEL || expected_density > hyper_limit {
            rhs.index.clear();
            rhs.dense = false;
            let mut extra_entries = 0;
            for j in 0..self.pivots.len() {
                let i = if reverse {
                    self.pivots.len() - j - 1
                } else {
                    j
                };
                extra_entries += self.substitute(i, rhs);
            }
            if self.diagonal.is_some() {
                rhs.ticks += (extra_entries * 15 + (self.pivots.len() - rows) * 10) as f64;
            }
            return;
        }

        // The reference visits input indices in supplied order, then follows
        // each sparse column in storage order. Postorder determines the
        // sequence of floating-point operations as well as the sparse output.
        let mut visited = vec![false; self.pivots.len()];
        let mut postorder = Vec::new();
        let mut stack = Vec::new();
        let mut pivots = 0;
        let mut entries = 0;
        for &row in &rhs.index {
            let root = self.lookup[row];
            if visited[root] {
                continue;
            }
            visited[root] = true;
            stack.push((root, self.start[root]));
            while let Some((node, edge)) = stack.last_mut() {
                if *edge == self.end[*node] {
                    postorder.push(*node);
                    stack.pop();
                    continue;
                }
                let child = self.lookup[self.index[*edge]];
                *edge += 1;
                if !visited[child] {
                    visited[child] = true;
                    if child >= rows {
                        pivots += 1;
                        entries += self.end[child] - self.start[child];
                    }
                    stack.push((child, self.start[child]));
                }
            }
        }
        rhs.ticks += (pivots * 20 + entries * 10) as f64;
        rhs.index.clear();
        for i in postorder.into_iter().rev() {
            self.substitute(i, rhs);
        }
    }

    fn substitute(&self, i: usize, rhs: &mut IndexedVector) -> usize {
        let Ok(row) = usize::try_from(self.pivots[i]) else {
            return 0;
        };
        let mut multiplier = rhs.values[row];
        if multiplier.abs() <= TINY {
            rhs.values[row] = 0.;
            return 0;
        }
        if let Some(diagonal) = self.diagonal {
            multiplier /= diagonal[i];
            rhs.values[row] = multiplier;
        }
        rhs.index.push(row);
        for k in self.start[i]..self.end[i] {
            rhs.values[self.index[k]] -= multiplier * self.value[k];
        }
        if i >= rhs.values.len() {
            self.end[i] - self.start[i]
        } else {
            0
        }
    }
}

impl Factor {
    pub fn ftran(&self, rhs: &mut IndexedVector, expected_density: f64) {
        let indexed = !rhs.dense;
        let rows = self.l_pivot_index.len();
        Triangular {
            pivots: &self.l_pivot_index,
            lookup: &self.l_pivot_lookup,
            diagonal: None,
            start: &self.l_start,
            end: &self.l_start[1..],
            index: &self.l_index,
            value: &self.l_value,
        }
        .run(rhs, expected_density, 0.15, false, rows);
        self.ftran_updates(rhs);
        rhs.tight();
        rhs.pack();
        Triangular {
            pivots: &self.u_pivot_index,
            lookup: &self.u_pivot_lookup,
            diagonal: Some(&self.u_pivot_value),
            start: &self.u_start,
            end: &self.u_end,
            index: &self.u_index,
            value: &self.u_value,
        }
        .run(rhs, expected_density, 0.10, true, rows);
        if indexed {
            rhs.reindex();
        }
    }

    pub fn btran(&self, rhs: &mut IndexedVector, expected_density: f64) {
        let indexed = !rhs.dense;
        let rows = self.l_pivot_index.len();
        Triangular {
            pivots: &self.u_pivot_index,
            lookup: &self.u_pivot_lookup,
            diagonal: Some(&self.u_pivot_value),
            start: &self.ur_start,
            end: &self.ur_end,
            index: &self.ur_index,
            value: &self.ur_value,
        }
        .run(rhs, expected_density, 0.15, false, rows);
        rhs.tight();
        rhs.pack();
        self.btran_updates(rhs);
        rhs.tight();
        Triangular {
            pivots: &self.l_pivot_index,
            lookup: &self.l_pivot_lookup,
            diagonal: None,
            start: &self.lr_start,
            end: &self.lr_start[1..],
            index: &self.lr_index,
            value: &self.lr_value,
        }
        .run(rhs, expected_density, 0.10, true, rows);
        if indexed {
            rhs.reindex();
        }
    }

    fn ftran_updates(&self, rhs: &mut IndexedVector) {
        for (i, &row) in self.pf_pivot_index.iter().enumerate() {
            let old = rhs.values[row];
            let mut next = old;
            for k in self.pf_start[i]..self.pf_start[i + 1] {
                next -= rhs.values[self.pf_index[k]] * self.pf_value[k];
            }
            if old != 0. || next != 0. {
                rhs.append_nonzero(row, next);
            }
        }
        let pivots = self.pf_pivot_index.len();
        let entries = self.pf_start[pivots];
        rhs.ticks += (pivots * 20 + entries * 5) as f64;
        if entries / (pivots + 1) < 5 {
            rhs.ticks += (entries * 5) as f64;
        }
    }

    fn btran_updates(&self, rhs: &mut IndexedVector) {
        let mut work = 0;
        for (i, &row) in self.pf_pivot_index.iter().enumerate().rev() {
            let x = rhs.values[row];
            if x == 0. {
                continue;
            }
            let range = self.pf_start[i]..self.pf_start[i + 1];
            work += range.len();
            for k in range {
                let row = self.pf_index[k];
                let value = rhs.values[row] - x * self.pf_value[k];
                rhs.append_nonzero(row, value);
            }
        }
        rhs.ticks += (work * 15 + self.pf_pivot_index.len() * 10) as f64;
    }

    /// One serial Forrest–Tomlin update using the packed vectors from U
    /// and U transpose, in the order produced by the two transforms.
    pub fn update(
        &mut self,
        row: usize,
        alpha: f64,
        col_index: &[usize],
        col_value: &[f64],
        row_index: &[usize],
        row_value: &[f64],
    ) {
        let old = self.u_pivot_lookup[row];
        let pivot = self.u_pivot_value[old];
        self.u_pivot_index[old] = -1;

        for k in self.ur_start[old]..self.ur_end[old] {
            let i = self.u_pivot_lookup[self.ur_index[k]];
            self.u_end[i] -= 1;
            let last = self.u_end[i];
            let found = (self.u_start[i]..=last)
                .find(|&x| self.u_index[x] == row)
                .unwrap();
            self.u_index[found] = self.u_index[last];
            self.u_value[found] = self.u_value[last];
        }
        for k in self.u_start[old]..self.u_end[old] {
            let i = self.u_pivot_lookup[self.u_index[k]];
            self.ur_end[i] -= 1;
            let last = self.ur_end[i];
            let found = (self.ur_start[i]..=last)
                .find(|&x| self.ur_index[x] == row)
                .unwrap();
            self.ur_space[i] += 1;
            self.ur_index[found] = self.ur_index[last];
            self.ur_value[found] = self.ur_value[last];
        }

        let start = self.u_index.len();
        self.u_start.push(start);
        for (&j, &x) in col_index.iter().zip(col_value) {
            if j != row {
                self.u_index.push(j);
                self.u_value.push(x);
            }
        }
        let end = self.u_index.len();
        self.u_end.push(end);
        self.u_entries += (end - start + 1) as i64;
        for k in start..end {
            let i = self.u_pivot_lookup[self.u_index[k]];
            if self.ur_space[i] == 0 {
                let length = self.ur_end[i] - self.ur_start[i];
                let position = self.ur_index.len();
                let space = (length as f64 * 1.1 + 5.) as usize;
                self.ur_index.resize(position + space, 0);
                self.ur_value.resize(position + space, 0.);
                self.ur_index
                    .copy_within(self.ur_start[i]..self.ur_end[i], position);
                self.ur_value
                    .copy_within(self.ur_start[i]..self.ur_end[i], position);
                self.ur_start[i] = position;
                self.ur_end[i] = position + length;
                self.ur_space[i] = space - length;
            }
            self.ur_space[i] -= 1;
            let put = self.ur_end[i];
            self.ur_end[i] += 1;
            self.ur_index[put] = row;
            self.ur_value[put] = self.u_value[k];
        }
        self.ur_start.push(self.ur_start[old]);
        self.ur_end.push(self.ur_start[old]);
        self.ur_space
            .push(self.ur_space[old] + self.ur_end[old] - self.ur_start[old]);
        self.u_pivot_lookup[row] = self.u_pivot_index.len();
        self.u_pivot_index
            .push(i32::try_from(row).expect("32-bit row index"));
        self.u_pivot_value.push(pivot * alpha);

        for (&j, &x) in row_index.iter().zip(row_value) {
            if j != row {
                self.pf_index.push(j);
                self.pf_value.push(-x * pivot);
            }
        }
        self.u_entries += (self.pf_index.len() - self.pf_start.last().unwrap()) as i64;
        self.pf_pivot_index.push(row);
        self.pf_start.push(self.pf_index.len());
        self.u_entries -= (self.u_end[old] - self.u_start[old]) as i64;
        self.u_entries -= (self.ur_end[old] - self.ur_start[old]) as i64;
    }
}
