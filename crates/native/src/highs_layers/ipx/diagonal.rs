//! IPX diagonal KKT preconditioner and conjugate residuals. See LICENSE-HiGHS.
use super::{IpxError, IpxModel, dot, inf_norm};

pub(super) struct Diagonal<'a> {
    pub(super) model: &'a IpxModel,
    weights: Vec<f64>,
    diagonal: Vec<f64>,
    residual_scale: Vec<f64>,
}

impl<'a> Diagonal<'a> {
    pub(super) fn new(model: &'a IpxModel, weights: Vec<f64>) -> Self {
        let n = model.structural_columns;
        let a = &model.matrix;
        let mut diagonal = weights[n..].to_vec();
        for (j, &weight) in weights[..n].iter().enumerate() {
            for k in a.start[j]..a.start[j + 1] {
                diagonal[a.index[k]] += a.value[k] * weight * a.value[k];
            }
        }
        let residual_scale = weights[n..].iter().map(|w| 1. / w.sqrt()).collect();
        Self {
            model,
            weights,
            diagonal,
            residual_scale,
        }
    }

    fn normal(&self, rhs: &[f64], result: &mut [f64]) -> f64 {
        let n = self.model.structural_columns;
        let a = &self.model.matrix;
        for ((value, &x), &weight) in result.iter_mut().zip(rhs).zip(&self.weights[n..]) {
            *value = x * weight;
        }
        for (j, &weight) in self.weights[..n].iter().enumerate() {
            let residual = self.model.dot_column(j, rhs) * weight;
            for k in a.start[j]..a.start[j + 1] {
                result[a.index[k]] += residual * a.value[k];
            }
        }
        dot(rhs, result)
    }

    fn precondition(&self, rhs: &[f64], result: &mut [f64]) -> f64 {
        let mut value = 0.;
        for ((x, &r), &d) in result.iter_mut().zip(rhs).zip(&self.diagonal) {
            *x = r / d;
            value += *x * r;
        }
        value
    }

    fn conjugate_residuals(
        &self,
        mut residual: Vec<f64>,
        tolerance: f64,
        max_iter: usize,
        work: &mut usize,
    ) -> Result<Vec<f64>, IpxError> {
        let rows = residual.len();
        let mut lhs = vec![0.; rows];
        let mut pre_residual = vec![0.; rows];
        let mut normal_residual = vec![0.; rows];
        let mut pre_norm = self.precondition(&residual, &mut pre_residual);
        let mut cdot = self.normal(&pre_residual, &mut normal_residual);
        let mut step = pre_residual.clone();
        let mut normal_step = normal_residual.clone();
        for iteration in 0..=max_iter {
            let norm = residual
                .iter()
                .zip(&self.residual_scale)
                .fold(0_f64, |m, (&r, &s)| m.max((s * r).abs()));
            if norm <= tolerance {
                return Ok(lhs);
            }
            if iteration == max_iter {
                return Err(IpxError::IterationLimit);
            }
            if cdot <= 0. || !cdot.is_finite() {
                return Err(IpxError::NonPositiveSystem);
            }
            let pdot = self.precondition(&normal_step, &mut normal_residual);
            if pdot <= 0. || !pdot.is_finite() {
                return Err(IpxError::NonPositiveSystem);
            }
            let alpha = cdot / pdot;
            for i in 0..rows {
                lhs[i] += alpha * step[i];
                residual[i] -= alpha * normal_step[i];
                pre_residual[i] -= alpha * normal_residual[i];
            }
            let next = self.normal(&pre_residual, &mut normal_residual);
            let beta = next / cdot;
            for i in 0..rows {
                step[i] = pre_residual[i] + beta * step[i];
                normal_step[i] = normal_residual[i] + beta * normal_step[i];
            }
            cdot = next;
            *work += 1;
            if (iteration + 1) % 5 == 0 {
                let next_norm = self.precondition(&residual, &mut pre_residual);
                if next_norm >= pre_norm {
                    return Err(IpxError::Stalled);
                }
                pre_norm = next_norm;
            }
        }
        unreachable!("the final iteration observes the work limit")
    }

    pub(super) fn solve(
        &self,
        first: &[f64],
        second: &[f64],
        tolerance: f64,
        max_iter: usize,
        work: &mut usize,
    ) -> Result<(Vec<f64>, Vec<f64>), IpxError> {
        let n = self.model.structural_columns;
        let mut rhs = second.iter().map(|&v| -v).collect::<Vec<_>>();
        for (j, (&weight, &value)) in self.weights.iter().zip(first).enumerate() {
            self.model.scatter(j, weight * value, &mut rhs);
        }
        let y = self.conjugate_residuals(rhs, tolerance, max_iter, work)?;
        let mut x = vec![0.; self.weights.len()];
        x[n..].copy_from_slice(second);
        for j in 0..n {
            x[j] = self.weights[j] * (first[j] - self.model.dot_column(j, &y));
            self.model.scatter(j, -x[j], &mut x[n..]);
        }
        Ok((x, y))
    }

    pub(super) fn start(&self, work: &mut usize) -> Result<(Vec<f64>, Vec<f64>), IpxError> {
        let mut rhs = self.model.rhs.clone();
        let mut x = Vec::with_capacity(self.weights.len());
        for (j, (&lo, &hi)) in self.model.lower.iter().zip(&self.model.upper).enumerate() {
            let value = 0_f64.max(lo).min(hi);
            x.push(value);
            if value != 0. {
                self.model.scatter(j, -value, &mut rhs);
            }
        }
        let (correction, y) = self.solve(
            &vec![0.; x.len()],
            &rhs,
            0.1 * inf_norm(&rhs),
            rhs.len() + 100,
            work,
        )?;
        for (x, dx) in x.iter_mut().zip(correction) {
            *x += dx;
        }
        Ok((x, y))
    }
}
