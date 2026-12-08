//! HiGHS IPX LP conversion and power-of-two equilibration. See LICENSE-HiGHS.
use crate::highs_layers::{HiGhsLp, Orientation, SparseMatrix};

#[derive(Debug, Clone, Copy, Eq, PartialEq)]
pub enum IpxError {
    EmptyModel,
    NeedsDualization,
    NeedsFreeColumnCrash,
    NeedsDependentRowCrash,
    NeedsImpliedBound,
    SingularCrash,
    IterationLimit,
    Stalled,
    NonPositiveSystem,
}

pub struct IpxModel {
    pub matrix: SparseMatrix,
    pub rhs: Vec<f64>,
    pub lower: Vec<f64>,
    pub upper: Vec<f64>,
    pub structural_columns: usize,
    original_columns: usize,
    undo_scale: Vec<f64>,
}

impl IpxModel {
    /// Convert the zero-cost LP used by the MIP analytic-center heuristic.
    pub fn primal(lp: &HiGhsLp) -> Result<Self, IpxError> {
        let mut input = lp.matrix.clone();
        input.set_orientation(Orientation::Columnwise);
        let mut row_map = vec![None; input.rows];
        let mut bounded = Vec::new();
        let mut rhs = Vec::new();
        let mut logical_lower = Vec::new();
        let mut logical_upper = Vec::new();
        for (i, (&lo, &hi)) in lp.row_lower.iter().zip(&lp.row_upper).enumerate() {
            if !lo.is_finite() && !hi.is_finite() {
                continue;
            }
            let row = rhs.len();
            row_map[i] = Some(row);
            if lo.is_finite() && hi.is_finite() && lo < hi {
                bounded.push((row, lo, hi));
                rhs.push(0.);
                logical_lower.push(0.);
                logical_upper.push(0.);
            } else if hi.is_finite() {
                rhs.push(hi);
                logical_lower.push(0.);
                logical_upper.push(if lo == hi { 0. } else { f64::INFINITY });
            } else {
                rhs.push(lo);
                logical_lower.push(f64::NEG_INFINITY);
                logical_upper.push(0.);
            }
        }
        let n = input.columns;
        let structural_columns = n + bounded.len();
        let rows = rhs.len();
        if rows == 0 || structural_columns == 0 {
            return Err(IpxError::EmptyModel);
        }
        if rows > 2 * structural_columns {
            return Err(IpxError::NeedsDualization);
        }
        let mut lower = lp.column_lower.clone();
        let mut upper = lp.column_upper.clone();
        let mut undo_scale = vec![1.; structural_columns];
        let mut matrix = SparseMatrix {
            columns: structural_columns + rows,
            rows,
            orientation: Orientation::Columnwise,
            start: vec![0],
            index: Vec::with_capacity(input.index.len() + bounded.len() + rows),
            value: Vec::with_capacity(input.value.len() + bounded.len() + rows),
        };
        let mut column = Vec::new();
        for j in 0..n {
            if lower[j] == f64::NEG_INFINITY && upper[j].is_finite() {
                lower[j] = -upper[j];
                upper[j] = f64::INFINITY;
                undo_scale[j] = -1.;
            }
            column.clear();
            for k in input.start[j]..input.start[j + 1] {
                if let Some(row) = row_map[input.index[k]] {
                    column.push((row, input.value[k] * undo_scale[j]));
                }
            }
            // IPX SparseMatrix::LoadFromArrays sorts entries before scaling.
            column.sort_unstable_by_key(|&(row, _)| row);
            for &(row, value) in &column {
                matrix.index.push(row);
                matrix.value.push(value);
            }
            matrix.start.push(matrix.index.len());
        }
        for (row, lo, hi) in bounded {
            matrix.index.push(row);
            matrix.value.push(-1.);
            matrix.start.push(matrix.index.len());
            lower.push(lo);
            upper.push(hi);
        }
        let (columns, row_factors) = equilibrate(&mut matrix, structural_columns);
        for j in 0..structural_columns {
            lower[j] /= columns[j];
            upper[j] /= columns[j];
            undo_scale[j] *= columns[j];
        }
        for i in 0..rows {
            rhs[i] *= row_factors[i];
            matrix.index.push(i);
            matrix.value.push(1.);
            matrix.start.push(matrix.index.len());
        }
        lower.extend(logical_lower);
        upper.extend(logical_upper);
        Ok(Self {
            matrix,
            rhs,
            lower,
            upper,
            structural_columns,
            original_columns: n,
            undo_scale,
        })
    }

    pub fn unscale_point(&self, x: &[f64]) -> Vec<f64> {
        (0..self.original_columns)
            .map(|j| x[j] * self.undo_scale[j])
            .collect()
    }
}

fn exponent(value: f64) -> i32 {
    if value == 0. {
        return 0;
    }
    // frexp exponent, with the same treatment of a subnormal value.
    let biased = ((value.to_bits() >> 52) & 0x7ff) as i32;
    if biased == 0 {
        exponent(value * 2_f64.powi(54)) - 54
    } else {
        biased - 1022
    }
}

fn factor(norm: f64) -> f64 {
    match exponent(norm) {
        e if e < 0 => 2_f64.powi((1 - e) / 2),
        e if e > 3 => 2_f64.powi(-((e - 2) / 2)),
        _ => 1.,
    }
}

fn equilibrate(matrix: &mut SparseMatrix, columns: usize) -> (Vec<f64>, Vec<f64>) {
    let mut scale_column = vec![1.; columns];
    let mut scale_row = vec![1.; matrix.rows];
    if matrix
        .value
        .iter()
        .all(|a| (0..=3).contains(&exponent(a.abs())))
    {
        return (scale_column, scale_row);
    }
    let mut column_norm = vec![0_f64; columns];
    let mut row_norm = vec![0_f64; matrix.rows];
    for _ in 0..10 {
        row_norm.fill(0.);
        for (j, maximum) in column_norm.iter_mut().enumerate() {
            *maximum = 0.;
            for k in matrix.start[j]..matrix.start[j + 1] {
                let v = matrix.value[k].abs();
                let i = matrix.index[k];
                *maximum = maximum.max(v);
                row_norm[i] = row_norm[i].max(v);
            }
        }
        let mut changed = false;
        for (norm, scale) in row_norm
            .iter_mut()
            .zip(&mut scale_row)
            .chain(column_norm.iter_mut().zip(&mut scale_column))
        {
            *norm = factor(*norm);
            *scale *= *norm;
            changed |= *norm != 1.;
        }
        if !changed {
            break;
        }
        for (j, &scale) in column_norm.iter().enumerate() {
            for k in matrix.start[j]..matrix.start[j + 1] {
                matrix.value[k] *= scale;
                matrix.value[k] *= row_norm[matrix.index[k]];
            }
        }
    }
    (scale_column, scale_row)
}
