// Serial row/column PRICE and the changing nonbasic partition in
// HighsSparseMatrix (HiGHS 1.16.0). See LICENSE-HiGHS.
use super::{IndexedVector, Orientation, SparseMatrix};
use std::ops::Range;

const TINY: f64 = 1e-14;
const ZERO: f64 = 1e-50;
const HYPER_PRICE_DENSITY: f64 = 0.1;

#[derive(Clone, Copy, Debug)]
pub enum PriceStrategy {
    Columns,
    Rows,
    RowsSwitch,
    RowsSwitchColumns,
}

#[derive(Clone, Debug)]
pub struct PricingMatrix {
    pub matrix: SparseMatrix,
    nonbasic: Vec<i8>,
    row_start: Vec<usize>,
    nonbasic_end: Vec<usize>,
    entries: Vec<(usize, f64)>,
}

pub fn empty_vector(size: usize) -> IndexedVector {
    IndexedVector {
        values: vec![0.; size],
        index: Vec::new(),
        dense: false,
        pack_requested: false,
        pack_index: Vec::new(),
        pack_value: Vec::new(),
        ticks: 0.,
    }
}

pub fn unit_vector(size: usize, position: usize, pack: bool) -> IndexedVector {
    let mut rhs = empty_vector(size);
    rhs.index.push(position);
    rhs.values[position] = 1.;
    rhs.pack_requested = pack;
    rhs
}

fn entries_in_column(a: &SparseMatrix, column: usize) -> Range<usize> {
    a.start[column]..a.start[column + 1]
}

pub fn collect_column(a: &SparseMatrix, rhs: &mut IndexedVector, column: usize, multiplier: f64) {
    let mut accumulate = |row: usize, coefficient: f64| {
        let old = rhs.values[row];
        let value = old + multiplier * coefficient;
        if old == 0. {
            rhs.index.push(row);
        }
        rhs.values[row] = if value.abs() < TINY { ZERO } else { value };
    };
    if column >= a.columns {
        accumulate(column - a.columns, 1.);
    } else {
        for p in entries_in_column(a, column) {
            accumulate(a.index[p], a.value[p]);
        }
    }
}

pub fn dot_column(a: &SparseMatrix, row: &[f64], column: usize) -> f64 {
    if column >= a.columns {
        return row[column - a.columns];
    }
    let mut dot = 0.;
    for p in entries_in_column(a, column) {
        dot += row[a.index[p]] * a.value[p];
    }
    dot
}

impl PricingMatrix {
    pub fn new(matrix: SparseMatrix, nonbasic: Vec<i8>) -> Self {
        assert_eq!(matrix.orientation, Orientation::Columnwise);
        assert_eq!(nonbasic.len(), matrix.columns + matrix.rows);
        let mut rowwise = matrix.clone();
        rowwise.set_orientation(Orientation::Rowwise);
        let mut nonbasic_end = Vec::with_capacity(matrix.rows);
        let mut entries = Vec::with_capacity(rowwise.index.len());
        for row in 0..matrix.rows {
            let range = rowwise.start[row]..rowwise.start[row + 1];
            let row_entries = range.map(|p| (rowwise.index[p], rowwise.value[p]));
            entries.extend(row_entries.clone().filter(|&(j, _)| nonbasic[j] != 0));
            nonbasic_end.push(entries.len());
            entries.extend(row_entries.filter(|&(j, _)| nonbasic[j] == 0));
        }
        Self {
            matrix,
            nonbasic,
            row_start: rowwise.start,
            nonbasic_end,
            entries,
        }
    }

    pub fn nonbasic(&self) -> &[i8] {
        &self.nonbasic
    }

    pub fn update(&mut self, entering: usize, leaving: usize) {
        self.nonbasic[entering] = 0;
        self.nonbasic[leaving] = 1;
        if entering < self.matrix.columns {
            for p in entries_in_column(&self.matrix, entering) {
                let row = self.matrix.index[p];
                let end = &mut self.nonbasic_end[row];
                let current = (self.row_start[row]..*end)
                    .find(|&p| self.entries[p].0 == entering)
                    .unwrap();
                *end -= 1;
                self.entries.swap(current, *end);
            }
        }
        if leaving < self.matrix.columns {
            for p in entries_in_column(&self.matrix, leaving) {
                let row = self.matrix.index[p];
                let end = &mut self.nonbasic_end[row];
                let current = (*end..self.row_start[row + 1])
                    .find(|&p| self.entries[p].0 == leaving)
                    .unwrap();
                self.entries.swap(current, *end);
                *end += 1;
            }
        }
    }

    pub fn price(
        &self,
        ep: &IndexedVector,
        history: f64,
        strategy: PriceStrategy,
    ) -> IndexedVector {
        let density = ep.index.len() as f64 / self.matrix.rows as f64;
        if matches!(strategy, PriceStrategy::Columns)
            || (matches!(strategy, PriceStrategy::RowsSwitchColumns) && density > 0.75)
        {
            let mut result = self.price_columns(ep);
            for (v, &nonbasic) in result.values.iter_mut().zip(&self.nonbasic) {
                *v *= f64::from(nonbasic);
            }
            return result;
        }
        if matches!(strategy, PriceStrategy::Rows) {
            self.price_rows(ep, f64::NEG_INFINITY, f64::INFINITY)
        } else {
            self.price_rows(ep, history, HYPER_PRICE_DENSITY)
        }
    }

    pub fn price_columns(&self, ep: &IndexedVector) -> IndexedVector {
        let mut out = empty_vector(self.matrix.columns);
        for j in 0..self.matrix.columns {
            let value = dot_column(&self.matrix, &ep.values, j);
            if value.abs() > TINY {
                out.values[j] = value;
                out.index.push(j);
            }
        }
        out
    }

    fn price_rows(&self, ep: &IndexedVector, history: f64, switch_density: f64) -> IndexedVector {
        let mut out = empty_vector(self.matrix.columns);
        let mut next = 0;
        let inv_columns = 1. / self.matrix.columns as f64;
        if history <= HYPER_PRICE_DENSITY {
            for &row in &ep.index {
                let row_entries = &self.entries[self.row_start[row]..self.nonbasic_end[row]];
                if out.index.len() + row_entries.len() >= self.matrix.columns
                    || out.index.len() as f64 * inv_columns > switch_density
                {
                    break;
                }
                let multiplier = ep.values[row];
                if multiplier != 0. {
                    for &(column, coefficient) in row_entries {
                        let old = out.values[column];
                        let value = old + multiplier * coefficient;
                        if old == 0. {
                            out.index.push(column);
                        }
                        out.values[column] = if value.abs() < TINY { ZERO } else { value };
                    }
                }
                next += 1;
            }
        }
        if next < ep.index.len() {
            for &row in &ep.index[next..] {
                let multiplier = ep.values[row];
                for &(column, coefficient) in
                    &self.entries[self.row_start[row]..self.nonbasic_end[row]]
                {
                    let value = out.values[column] + multiplier * coefficient;
                    out.values[column] = if value.abs() < TINY { ZERO } else { value };
                }
            }
            out.index.clear();
            for (j, v) in out.values.iter_mut().enumerate() {
                if v.abs() < TINY {
                    *v = 0.;
                } else {
                    out.index.push(j);
                }
            }
        } else {
            out.index.retain(|&j| {
                if out.values[j].abs() < TINY {
                    out.values[j] = 0.;
                    false
                } else {
                    true
                }
            });
        }
        out
    }
}
