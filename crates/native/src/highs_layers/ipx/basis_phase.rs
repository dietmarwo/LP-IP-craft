//! Live predictors and correctors using the basis-preconditioned IPX system.
//! HiGHS 1.16.0 IPX, copyright ERGO-Code. See LICENSE-HiGHS.
use super::{
    IpxError, IpxIterate, IpxModel, basis::BasisFactor, basis_normal::SplitNormal, dot, inf_norm,
};

pub struct IpxCenter {
    pub point: Vec<f64>,
    pub iterations: usize,
    pub centered: bool,
}

#[derive(Default)]
pub struct BasisProgress {
    pub iterations: usize,
    pub work: usize,
    pub changes: usize,
    pub dual_dropped: usize,
    pub finished: bool,
    pub centered: bool,
}

impl IpxModel {
    /// Compute the center for the supported primal IPX path.
    pub fn analytic_center(&self) -> Result<IpxCenter, IpxError> {
        let mut initial_steps = 0;
        let (point, stop) = self.diagonal_prefix(200, |i, _, _| initial_steps = i)?;
        if stop.is_none() {
            return Err(IpxError::IterationLimit);
        }
        let guess = self.crash_candidates(&point)?;
        let basis = self.crash_fixed_exchanges(&point, guess)?;
        let (point, progress) =
            self.basis_prefix(point, basis, 200 - initial_steps, |_, _, _| {})?;
        if !progress.finished {
            return Err(IpxError::IterationLimit);
        }
        Ok(IpxCenter {
            point: self.unscale_point(&point.x),
            iterations: initial_steps + progress.iterations,
            centered: progress.centered,
        })
    }

    /// Follow the main IPM steps starting at a successfully crashed basis.
    /// The returned work refers only to the basis-preconditioned steps.
    pub fn basis_prefix(
        &self,
        mut point: IpxIterate,
        columns: Vec<usize>,
        steps: usize,
        mut observe: impl FnMut(&BasisProgress, &IpxIterate, &[usize]),
    ) -> Result<(IpxIterate, BasisProgress), IpxError> {
        let mut basis = BasisFactor::new(&self.matrix, columns)?;
        for (j, (&lo, &hi)) in self.lower.iter().zip(&self.upper).enumerate() {
            if lo == hi {
                if basis.slot_of(j).is_some() {
                    return Err(IpxError::NeedsDependentRowCrash);
                }
                point.x[j] = lo;
                point.fix(j);
            }
        }
        let mut progress = BasisProgress::default();
        let bounds = self
            .lower
            .iter()
            .chain(&self.upper)
            .filter(|x| x.is_finite())
            .fold(inf_norm(&self.rhs), |v, x| v.max(x.abs()));
        for _ in 0..steps {
            let mut scale = self.crash_weights(&point);
            check_primal_drops(self, &point, &basis, &scale)?;
            let dual_exchanges =
                self.drop_dual(&mut point, &mut basis, &mut scale, &mut progress)?;
            let (updated, exchanges) = self.maxvolume(basis, scale.clone())?;
            progress.changes = exchanges + dual_exchanges;
            let normal = SplitNormal::new(self, updated.columns.clone(), &scale)?;
            basis = updated;
            let residual = point.residual(self);
            let step =
                point.predictor_corrector(self, &residual, point.mu(), |a, b, tolerance| {
                    let direction = normal.solve(a, b, tolerance)?;
                    progress.work += direction.iterations;
                    Ok((direction.x, direction.y))
                })?;
            point.take_step(&step);
            progress.iterations += 1;
            observe(&progress, &point, &basis.columns);
            let residuals = point.metrics(self);
            let dual = self.dual_objective(&point).abs();
            if residuals.0 <= 1e-7 * (1. + bounds)
                && residuals.1 <= 1e-7
                && dual <= 1e-8 * (1. + 0.5 * dual)
            {
                progress.finished = true;
                progress.centered =
                    self.center(&normal, &mut point, &mut progress, |progress, point| {
                        observe(progress, point, &basis.columns);
                    })?;
                break;
            }
        }
        Ok((point, progress))
    }

    fn center(
        &self,
        normal: &SplitNormal<'_>,
        point: &mut IpxIterate,
        progress: &mut BasisProgress,
        mut observe: impl FnMut(&BasisProgress, &IpxIterate),
    ) -> Result<bool, IpxError> {
        let frozen = point.mu();
        let (mut ratio, mut outliers) = centrality(point, frozen);
        for _ in 0..5 {
            if ratio < 100. {
                return Ok(true);
            }
            let centered_product = |slack: &[f64], dual: &[f64]| {
                slack
                    .iter()
                    .zip(dual)
                    .map(|(&x, &z)| {
                        if x.is_finite() && x > 0. {
                            -x * z + frozen
                        } else {
                            0.
                        }
                    })
                    .collect::<Vec<_>>()
            };
            let lower = centered_product(&point.xl, &point.zl);
            let upper = centered_product(&point.xu, &point.zu);
            let step = point.newton(
                self,
                &point.residual(self),
                [&lower, &upper],
                0.3 * point.mu().sqrt(),
                |a, b, tolerance| {
                    let direction = normal.solve(a, b, tolerance)?;
                    progress.work += direction.iterations;
                    Ok((direction.x, direction.y))
                },
            )?;
            let (primal, dual) = point.step_sizes(&step);
            let mut candidate = point.clone();
            candidate.update(&step, primal * 0.5, dual * 0.5, false);
            let mu = candidate.product(&step, 0., 0.);
            let result = centrality(&candidate, mu);
            if result.0 >= 1.5 * ratio && result.1 >= outliers {
                return Ok(false);
            }
            point.update(&step, primal * 0.5, dual * 0.5, true);
            progress.iterations += 1;
            observe(progress, point);
            (ratio, outliers) = centrality(point, point.mu());
        }
        Ok(ratio < 100.)
    }

    fn drop_dual(
        &self,
        point: &mut IpxIterate,
        basis: &mut BasisFactor,
        scales: &mut [f64],
        progress: &mut BasisProgress,
    ) -> Result<usize, IpxError> {
        if self.dual_objective(point) > 0. {
            return Ok(0);
        }
        let mut exchanges = 0;
        let candidates = (0..scales.len())
            .rev()
            .filter(|&j| basis.slot_of(j).is_none() && scales[j] > 0.)
            .collect::<Vec<_>>();
        for j in candidates {
            let (x, z) = if point.zl[j] >= point.zu[j] {
                (point.xl[j], point.zl[j])
            } else {
                (point.xu[j], point.zu[j])
            };
            if z >= 0.01 * x || z > 1e-9 {
                continue;
            }
            let mut column = vec![0.; self.matrix.rows];
            self.scatter(j, 1., &mut column);
            let primal = basis.forward(column);
            let mut best = (None, 2.);
            for (p, (&pivot, &basic)) in primal.iter().zip(&basis.columns).enumerate() {
                let volume = pivot.abs() * (1. / scales[basic]) * scales[j];
                if pivot.abs() > 1e-7 && volume > best.1 {
                    best = (Some(p), volume);
                }
            }
            if let Some(p) = best.0 {
                basis.exchange(&self.matrix, p, j)?;
                exchanges += 1;
            } else {
                point.fix(j);
                scales[j] = 0.;
                progress.dual_dropped += 1;
            }
        }
        Ok(exchanges)
    }

    fn dual_objective(&self, point: &IpxIterate) -> f64 {
        let mut objective = dot(&self.rhs, &point.y);
        for j in 0..self.matrix.columns {
            if point.fixed(j) {
                objective -= point.x[j] * self.dot_column(j, &point.y);
            } else {
                if point.xl[j].is_finite() {
                    objective += self.lower[j] * point.zl[j];
                }
                if point.xu[j].is_finite() {
                    objective -= self.upper[j] * point.zu[j];
                }
            }
        }
        objective
    }
}

fn check_primal_drops(
    model: &IpxModel,
    point: &IpxIterate,
    basis: &BasisFactor,
    scales: &[f64],
) -> Result<(), IpxError> {
    if model.dual_objective(point) <= 0. {
        for &j in &basis.columns {
            let (x, z) = if point.xl[j] <= point.xu[j] {
                (point.xl[j], point.zl[j])
            } else {
                (point.xu[j], point.zu[j])
            };
            if x < 0.01 * z && x <= 1e-9 && scales[j].is_finite() {
                return Err(IpxError::NeedsImpliedBound);
            }
        }
    }
    Ok(())
}

fn centrality(point: &IpxIterate, mu: f64) -> (f64, usize) {
    let mut low = mu;
    let mut high = mu;
    let mut outliers = 0;
    for (&x, &z) in point
        .xl
        .iter()
        .zip(&point.zl)
        .chain(point.xu.iter().zip(&point.zu))
    {
        if x.is_finite() && x > 0. {
            let product = x * z;
            low = low.min(product);
            high = high.max(product);
            outliers += usize::from(product < 0.1 * mu || product > mu / 0.1);
        }
    }
    (high / low, outliers)
}
