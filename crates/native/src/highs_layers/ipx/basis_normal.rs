//! Basis-preconditioned KKT solve from HiGHS IPX. See LICENSE-HiGHS.
use super::{IpxError, IpxModel, basis::BasisFactor, dot, inf_norm, ordered_lu::OrderedLu};

type Entries = Vec<(usize, f64)>;

pub(super) struct SplitNormal<'a> {
    model: &'a IpxModel,
    scale: &'a [f64],
    basic: Vec<usize>,
    nonbasic: Vec<usize>,
    lu: OrderedLu,
    lower_rows: Vec<Entries>,
    upper_rows: Vec<Entries>,
    upper: Vec<Entries>,
    diagonal: Vec<f64>,
    normal_columns: Vec<Entries>,
}

fn transpose(columns: &[Entries]) -> Vec<Entries> {
    let mut rows = vec![Vec::new(); columns.len()];
    for (j, column) in columns.iter().enumerate() {
        for &(i, value) in column {
            rows[i].push((j, value));
        }
    }
    rows
}

fn sparse_dot(entries: &[(usize, f64)], rhs: &[f64]) -> f64 {
    entries
        .iter()
        .fold(0., |sum, &(i, value)| sum + rhs[i] * value)
}

fn scatter(entries: &[(usize, f64)], multiplier: f64, rhs: &mut [f64]) {
    for &(i, value) in entries {
        rhs[i] += multiplier * value;
    }
}

fn forward_upper(columns: &[Entries], diagonal: &[f64], rhs: &mut [f64]) {
    for (j, column) in columns.iter().enumerate().rev() {
        rhs[j] /= diagonal[j];
        scatter(column, -rhs[j], rhs);
    }
}

fn backward_lower(columns: &[Entries], rhs: &mut [f64]) {
    for (j, column) in columns.iter().enumerate().rev() {
        rhs[j] -= sparse_dot(column, rhs);
    }
}

impl<'a> SplitNormal<'a> {
    pub(super) fn new(
        model: &'a IpxModel,
        columns: Vec<usize>,
        scale: &'a [f64],
    ) -> Result<Self, IpxError> {
        let matrix = &model.matrix;
        let lu = match OrderedLu::try_ipx(matrix, &columns) {
            Some(lu) => lu,
            None => OrderedLu::from_simplex(&BasisFactor::new(matrix, columns.clone())?),
        };
        let basic = lu.slots.iter().map(|&p| columns[p]).collect::<Vec<_>>();
        let mut is_basic = vec![false; matrix.columns];
        for &j in &basic {
            is_basic[j] = true;
        }
        let nonbasic = (0..matrix.columns)
            .filter(|&j| !is_basic[j] && scale[j] > 0.)
            .collect::<Vec<_>>();
        let mut row_index = vec![0; matrix.rows];
        for (k, &i) in lu.rows.iter().enumerate() {
            row_index[i] = k;
        }
        let normal_columns = nonbasic
            .iter()
            .map(|&j| {
                let d = scale[j];
                (matrix.start[j]..matrix.start[j + 1])
                    .map(|k| (row_index[matrix.index[k]], matrix.value[k] * d))
                    .collect()
            })
            .collect();
        let lower_rows = transpose(&lu.lower);
        let upper_rows = transpose(&lu.upper);
        let mut upper = lu.upper.clone();
        let mut diagonal = lu.diagonal.clone();
        for (k, &j) in basic.iter().enumerate() {
            if scale[j].is_finite() {
                diagonal[k] *= scale[j];
                for (_, value) in &mut upper[k] {
                    *value *= scale[j];
                }
            }
        }
        Ok(Self {
            model,
            scale,
            basic,
            nonbasic,
            lu,
            lower_rows,
            upper_rows,
            upper,
            diagonal,
            normal_columns,
        })
    }

    fn forward(&self, rhs: &[f64]) -> Vec<f64> {
        let mut result = self.lu.rows.iter().map(|&row| rhs[row]).collect::<Vec<_>>();
        for (k, row) in self.lower_rows.iter().enumerate() {
            result[k] -= sparse_dot(row, &result);
        }
        forward_upper(&self.lu.upper, &self.lu.diagonal, &mut result);
        result
    }

    fn backward(&self, mut work: Vec<f64>) -> Vec<f64> {
        for (k, row) in self.upper_rows.iter().enumerate() {
            work[k] /= self.lu.diagonal[k];
            scatter(row, -work[k], &mut work);
        }
        backward_lower(&self.lu.lower, &mut work);
        let mut result = vec![0.; work.len()];
        for (&row, value) in self.lu.rows.iter().zip(work) {
            result[row] = value;
        }
        result
    }

    fn apply(&self, rhs: &[f64]) -> Vec<f64> {
        let mut work = rhs.to_vec();
        for (k, column) in self.upper.iter().enumerate() {
            work[k] -= sparse_dot(column, &work);
            work[k] /= self.diagonal[k];
        }
        backward_lower(&self.lu.lower, &mut work);
        let mut image = vec![0.; rhs.len()];
        for column in &self.normal_columns {
            scatter(column, sparse_dot(column, &work), &mut image);
        }
        for (k, column) in self.lu.lower.iter().enumerate() {
            scatter(column, -image[k], &mut image);
        }
        forward_upper(&self.upper, &self.diagonal, &mut image);
        for ((entry, &input), &j) in image.iter_mut().zip(rhs).zip(&self.basic) {
            *entry = if self.scale[j].is_finite() {
                *entry + input
            } else {
                0.
            };
        }
        image
    }

    fn conjugate_residuals(
        &self,
        mut residual: Vec<f64>,
        tolerance: f64,
    ) -> Result<(Vec<f64>, usize), IpxError> {
        let rows = residual.len();
        let mut lhs = vec![0.; rows];
        let mut image = self.apply(&residual);
        let mut cdot = dot(&residual, &image);
        let mut step = residual.clone();
        let mut image_step = image.clone();
        for iteration in 0..=rows + 100 {
            if inf_norm(&residual) <= tolerance {
                return Ok((lhs, iteration));
            }
            if iteration == rows + 100 {
                break;
            }
            if cdot <= 0. || !cdot.is_finite() {
                return Err(IpxError::NonPositiveSystem);
            }
            let alpha = cdot / dot(&image_step, &image_step);
            if !alpha.is_finite() {
                return Err(IpxError::NonPositiveSystem);
            }
            for i in 0..rows {
                lhs[i] += alpha * step[i];
                residual[i] -= alpha * image_step[i];
            }
            image = self.apply(&residual);
            let current = dot(&residual, &image);
            let beta = current / cdot;
            for i in 0..rows {
                step[i] = residual[i] + beta * step[i];
                image_step[i] = image[i] + beta * image_step[i];
            }
            cdot = current;
        }
        Err(IpxError::IterationLimit)
    }

    pub(super) fn solve(
        &self,
        first: &[f64],
        second: &[f64],
        tolerance: f64,
    ) -> Result<IpxKktSolution, IpxError> {
        let free = self
            .basic
            .iter()
            .map(|&j| {
                if self.scale[j].is_infinite() {
                    first[j]
                } else {
                    0.
                }
            })
            .collect::<Vec<_>>();
        let dual_free = free.iter().any(|&x| x != 0.).then(|| self.backward(free));
        let mut rhs = vec![0.; second.len()];
        for &j in &self.nonbasic {
            let d = self.scale[j];
            let a = dual_free
                .as_ref()
                .map_or(first[j], |y| first[j] - self.model.dot_column(j, y));
            self.model.scatter(j, (d * d) * a, &mut rhs);
        }
        let mut rhs = self.forward(&rhs);
        let primal = self.forward(second);
        for ((value, &b), &j) in rhs.iter_mut().zip(&primal).zip(&self.basic) {
            let d = self.scale[j];
            *value = if d.is_finite() {
                (*value - b) / d + first[j] * d
            } else {
                0.
            };
        }
        let (mut y, iterations) = self.conjugate_residuals(rhs, tolerance)?;
        for (value, &j) in y.iter_mut().zip(&self.basic) {
            let d = self.scale[j];
            *value = if d.is_finite() { *value / d } else { first[j] };
        }
        let y = self.backward(y);
        let mut x = vec![0.; first.len()];
        let mut work = second.to_vec();
        for &j in &self.nonbasic {
            x[j] = (first[j] - self.model.dot_column(j, &y)) * (self.scale[j] * self.scale[j]);
            self.model.scatter(j, -x[j], &mut work);
        }
        for (&j, value) in self.basic.iter().zip(self.forward(&work)) {
            x[j] = value;
        }
        Ok(IpxKktSolution { x, y, iterations })
    }
}

pub struct IpxKktSolution {
    pub x: Vec<f64>,
    pub y: Vec<f64>,
    pub iterations: usize,
}

impl IpxModel {
    /// Solve using the factorization of a supplied ordered IPX basis.
    pub fn solve_basis_kkt(
        &self,
        basis: Vec<usize>,
        scale: &[f64],
        first: &[f64],
        second: &[f64],
        tolerance: f64,
    ) -> Result<IpxKktSolution, IpxError> {
        SplitNormal::new(self, basis, scale)?.solve(first, second, tolerance)
    }
}
