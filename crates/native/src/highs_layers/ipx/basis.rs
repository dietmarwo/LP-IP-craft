//! Fixed logical-variable exchanges for IPX's full-rank crash path.
//! HiGHS 1.16.0 IPX, copyright ERGO-Code. See LICENSE-HiGHS.
use super::{IpxError, IpxIterate, IpxModel};
use crate::highs_layers::{Factor, IndexedVector, SparseMatrix, unit_vector};

pub(super) struct BasisFactor {
    pub(super) factor: Factor,
    pub(super) columns: Vec<usize>,
    slots: Vec<usize>,
    position: Vec<Option<usize>>,
}

impl BasisFactor {
    pub(super) fn new(a: &SparseMatrix, columns: Vec<usize>) -> Result<Self, IpxError> {
        let factor = Factor::build(a, &columns, 0.0625, 1e-3).ok_or(IpxError::SingularCrash)?;
        let mut position = vec![None; a.columns];
        for (i, &j) in columns.iter().enumerate() {
            position[j] = Some(i);
        }
        let mut slots = vec![0; columns.len()];
        for (i, &j) in factor.basics.iter().enumerate() {
            slots[position[j].expect("factored basis position")] = i;
        }
        Ok(Self {
            factor: factor.factor,
            columns,
            slots,
            position,
        })
    }

    fn tableau_vector(&self, column: usize) -> IndexedVector {
        let pos = self.position[column].expect("tableau basic variable");
        let mut row = unit_vector(self.columns.len(), self.slots[pos], false);
        self.factor.btran(&mut row, 0.);
        row
    }

    pub(super) fn slot_of(&self, column: usize) -> Option<usize> {
        self.position[column]
    }

    pub(super) fn pivot_columns(&self) -> Vec<usize> {
        let mut columns = vec![0; self.columns.len()];
        for (slot, &row) in self.slots.iter().enumerate() {
            columns[self.factor.l_pivot_lookup[row]] = slot;
        }
        columns
    }

    pub(super) fn exchange(
        &mut self,
        matrix: &SparseMatrix,
        slot: usize,
        column: usize,
    ) -> Result<(), IpxError> {
        let mut columns = self.columns.clone();
        columns[slot] = column;
        *self = Self::new(matrix, columns)?;
        Ok(())
    }

    pub(super) fn forward(&self, mut rhs: Vec<f64>) -> Vec<f64> {
        let factor = &self.factor;
        for (k, &row) in factor.l_pivot_index.iter().enumerate() {
            let sum = (factor.lr_start[k]..factor.lr_start[k + 1]).fold(0., |sum, i| {
                sum + rhs[factor.lr_index[i]] * factor.lr_value[i]
            });
            rhs[row as usize] -= sum;
        }
        for (k, &row) in factor.u_pivot_index.iter().enumerate().rev() {
            let row = row as usize;
            let pivot = rhs[row] / factor.u_pivot_value[k];
            for i in factor.u_start[k]..factor.u_end[k] {
                rhs[factor.u_index[i]] -= pivot * factor.u_value[i];
            }
            rhs[row] = pivot;
        }
        self.slots.iter().map(|&row| rhs[row]).collect()
    }

    pub(super) fn backward(&self, rhs: &[f64]) -> Vec<f64> {
        let factor = &self.factor;
        let mut values = vec![0.; self.columns.len()];
        for (&row, &value) in self.slots.iter().zip(rhs) {
            values[row] = value;
        }
        for (k, &row) in factor.u_pivot_index.iter().enumerate() {
            let row = row as usize;
            let pivot = values[row] / factor.u_pivot_value[k];
            for i in factor.ur_start[k]..factor.ur_end[k] {
                values[factor.ur_index[i]] -= pivot * factor.ur_value[i];
            }
            values[row] = pivot;
        }
        for (k, &row) in factor.l_pivot_index.iter().enumerate().rev() {
            let sum = (factor.l_start[k]..factor.l_start[k + 1]).fold(0., |sum, i| {
                sum + values[factor.l_index[i]] * factor.l_value[i]
            });
            values[row as usize] -= sum;
        }
        values
    }
}

impl IpxModel {
    /// Reuse sparse Rust factorization to exchange fixed logicals out of the
    /// ordered crash basis. The caller provides the original crash candidates.
    pub fn crash_fixed_exchanges(
        &self,
        point: &IpxIterate,
        initial: Vec<usize>,
    ) -> Result<Vec<usize>, IpxError> {
        let weights = self.crash_weights(point);
        let mut basis = BasisFactor::new(&self.matrix, initial)?;
        let n = self.structural_columns;
        let mut remaining = (n..self.matrix.columns)
            .filter(|&j| weights[j] == 0. && basis.position[j].is_some())
            .collect::<Vec<_>>();
        // If a stability exchange is needed repeatedly without completing the
        // current fixed variable, treat the crash as unresolved.
        let max_exchanges = self.matrix.rows;
        let mut exchanges = 0;
        while let Some(leaving) = remaining.pop() {
            let dual = basis.tableau_vector(leaving);
            let pivot_row = (0..self.matrix.columns)
                .filter(|&j| basis.position[j].is_none() && (j >= n || weights[j] != 0.))
                .map(|j| (j, self.dot_column(j, &dual.values).abs()))
                .collect::<Vec<_>>();
            let mut largest = (0, 0.);
            let mut nonfixed = 0_f64;
            for &(j, magnitude) in &pivot_row {
                if magnitude > largest.1 {
                    largest = (j, magnitude);
                }
                if weights[j] != 0. {
                    nonfixed = nonfixed.max(magnitude);
                }
            }
            let entering = if largest.1 > 4. && nonfixed < 1. {
                remaining.push(largest.0);
                largest.0
            } else {
                if nonfixed <= 1e-6 {
                    return Err(IpxError::NeedsDependentRowCrash);
                }
                let mut best = (0, 0.);
                for &(j, magnitude) in &pivot_row {
                    let scaled = magnitude * weights[j];
                    if magnitude >= 0.1 * nonfixed && scaled > best.1 {
                        best = (j, scaled);
                    }
                }
                best.0
            };
            let pos = basis.position[leaving].expect("fixed logical position");
            basis.columns[pos] = entering;
            basis = BasisFactor::new(&self.matrix, basis.columns)?;
            exchanges += 1;
            if exchanges > max_exchanges {
                return Err(IpxError::Stalled);
            }
        }
        Ok(basis.columns)
    }
}
