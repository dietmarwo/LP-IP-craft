//! Serial initialization and diagonal-preconditioned IPX interior-point iterations.
//! HiGHS 1.16.0 IPX, copyright (c) 2018-2019 ERGO-Code. See LICENSE-HiGHS.
mod basis;
mod basis_normal;
mod basis_phase;
mod crash;
mod diagonal;
mod maxvolume;
mod model;
mod ordered_lu;

pub use basis_normal::IpxKktSolution;
pub use basis_phase::IpxCenter;
use diagonal::Diagonal;
pub use model::{IpxError, IpxModel};

#[derive(Clone)]
pub struct IpxIterate {
    pub x: Vec<f64>,
    pub xl: Vec<f64>,
    pub xu: Vec<f64>,
    pub y: Vec<f64>,
    pub zl: Vec<f64>,
    pub zu: Vec<f64>,
}

struct Residual {
    primal: Vec<f64>,
    dual: Vec<f64>,
    lower: Vec<f64>,
    upper: Vec<f64>,
}

impl IpxModel {
    fn dot_column(&self, j: usize, rhs: &[f64]) -> f64 {
        let a = &self.matrix;
        (a.start[j]..a.start[j + 1]).fold(0., |sum, k| sum + rhs[a.index[k]] * a.value[k])
    }

    fn scatter(&self, j: usize, value: f64, rhs: &mut [f64]) {
        let a = &self.matrix;
        for k in a.start[j]..a.start[j + 1] {
            rhs[a.index[k]] += value * a.value[k];
        }
    }

    /// Generate the diagonal-preconditioned prefix and report where it stops.
    pub fn diagonal_prefix(
        &self,
        max_steps: usize,
        mut observe: impl FnMut(usize, usize, &IpxIterate),
    ) -> Result<(IpxIterate, Option<IpxError>), IpxError> {
        let mut work = 0;
        let init = Diagonal::new(self, vec![1.; self.lower.len()]);
        let (x, y) = init.start(&mut work)?;
        let mut point = IpxIterate::initial(self, x, y);
        observe(0, work, &point);
        let rows = self.matrix.rows;
        let limit = 500.min(10 + rows / 20);
        for i in 1..=max_steps {
            let residual = point.residual(self);
            let mu = point.mu();
            let diag = Diagonal::new(self, point.weights(mu));
            let step = match point.predictor_corrector(self, &residual, mu, |a, b, tolerance| {
                diag.solve(a, b, tolerance, limit, &mut work)
            }) {
                Ok(step) => step,
                Err(reason) => return Ok((point, Some(reason))),
            };
            point.take_step(&step);
            observe(i, work, &point);
        }
        Ok((point, None))
    }
}

impl IpxIterate {
    fn fixed(&self, j: usize) -> bool {
        self.xl[j] == 0.
    }

    fn fix(&mut self, j: usize) {
        self.xl[j] = 0.;
        self.xu[j] = 0.;
        self.zl[j] = 0.;
        self.zu[j] = 0.;
    }

    fn initial(model: &IpxModel, x: Vec<f64>, y: Vec<f64>) -> Self {
        let mut xl = Vec::with_capacity(x.len());
        let mut xu = Vec::with_capacity(x.len());
        let mut infeasibility = 0_f64;
        for (j, &value) in x.iter().enumerate() {
            xl.push(value - model.lower[j]);
            xu.push(model.upper[j] - value);
            infeasibility = infeasibility.max(-xl[j]).max(-xu[j]);
        }
        let shift = 1. + 1.5 * infeasibility;
        let (mut xsum, mut zsum, mut mu) = (1., 1., 1.);
        for (lo, hi) in xl.iter_mut().zip(&mut xu) {
            *lo += shift;
            *hi += shift;
            for &v in [&*lo, &*hi] {
                if v.is_finite() {
                    xsum += v;
                    zsum += 1.;
                    mu += v;
                }
            }
        }
        let xshift = 0.5 * mu / zsum;
        let zshift = 0.5 * mu / xsum;
        let mut zl = Vec::with_capacity(x.len());
        let mut zu = Vec::with_capacity(x.len());
        for (lo, hi) in xl.iter_mut().zip(&mut xu) {
            *lo += xshift;
            *hi += xshift;
            zl.push(if lo.is_finite() { 1. + zshift } else { 0. });
            zu.push(if hi.is_finite() { 1. + zshift } else { 0. });
        }
        Self {
            x,
            xl,
            xu,
            y,
            zl,
            zu,
        }
    }

    fn residual(&self, model: &IpxModel) -> Residual {
        let mut primal = model.rhs.clone();
        let mut dual = Vec::with_capacity(self.x.len());
        let mut lower = Vec::with_capacity(self.x.len());
        let mut upper = Vec::with_capacity(self.x.len());
        for (j, &x) in self.x.iter().enumerate() {
            model.scatter(j, -x, &mut primal);
            dual.push(if self.fixed(j) {
                0.
            } else {
                -self.zl[j] + self.zu[j] - model.dot_column(j, &self.y)
            });
            lower.push(if self.xl[j].is_finite() && !self.fixed(j) {
                model.lower[j] - x + self.xl[j]
            } else {
                0.
            });
            upper.push(if self.xu[j].is_finite() && !self.fixed(j) {
                model.upper[j] - x - self.xu[j]
            } else {
                0.
            });
        }
        Residual {
            primal,
            dual,
            lower,
            upper,
        }
    }

    pub fn metrics(&self, model: &IpxModel) -> (f64, f64, f64) {
        let r = self.residual(model);
        (
            inf_norm(&r.primal)
                .max(inf_norm(&r.lower))
                .max(inf_norm(&r.upper)),
            inf_norm(&r.dual),
            self.mu(),
        )
    }

    fn weights(&self, mu: f64) -> Vec<f64> {
        let mut regularization = mu;
        let mut weights = Vec::with_capacity(self.x.len());
        for j in 0..self.x.len() {
            let g = self.zl[j] / self.xl[j] + self.zu[j] / self.xu[j];
            if g != 0. {
                regularization = regularization.min(g);
            }
            weights.push(1. / g);
        }
        for w in &mut weights {
            if w.is_infinite() {
                *w = 1. / regularization;
            }
        }
        weights
    }

    fn predictor_corrector(
        &self,
        model: &IpxModel,
        residual: &Residual,
        mu: f64,
        mut solve: impl FnMut(&[f64], &[f64], f64) -> Result<(Vec<f64>, Vec<f64>), IpxError>,
    ) -> Result<Self, IpxError> {
        let lower = self
            .xl
            .iter()
            .zip(&self.zl)
            .map(|(&x, &z)| if x.is_finite() && x > 0. { -x * z } else { 0. })
            .collect::<Vec<_>>();
        let upper = self
            .xu
            .iter()
            .zip(&self.zu)
            .map(|(&x, &z)| if x.is_finite() && x > 0. { -x * z } else { 0. })
            .collect::<Vec<_>>();
        let tolerance = 0.3 * mu.sqrt();
        let affine = self.newton(model, residual, [&lower, &upper], tolerance, &mut solve)?;
        let (primal, dual) = affine.boundary(self);
        let ratio = self.product(&affine, primal.0, dual.0) / mu;
        let centered = ratio * ratio * ratio * mu;
        let correct = |x: &[f64], product: Vec<f64>, dx: &[f64], dz: &[f64]| {
            (0..x.len())
                .map(|j| {
                    if x[j].is_finite() && x[j] > 0. {
                        product[j] + centered - dx[j] * dz[j]
                    } else {
                        0.
                    }
                })
                .collect::<Vec<_>>()
        };
        let lower = correct(&self.xl, lower, &affine.xl, &affine.zl);
        let upper = correct(&self.xu, upper, &affine.xu, &affine.zu);
        self.newton(model, residual, [&lower, &upper], tolerance, solve)
    }

    fn newton(
        &self,
        model: &IpxModel,
        residual: &Residual,
        [sl, su]: [&[f64]; 2],
        tolerance: f64,
        solve: impl FnOnce(&[f64], &[f64], f64) -> Result<(Vec<f64>, Vec<f64>), IpxError>,
    ) -> Result<Self, IpxError> {
        let n = self.x.len();
        let mut rhs = Vec::with_capacity(n);
        for j in 0..n {
            let mut h = -residual.dual[j];
            if self.xl[j].is_finite() && !self.fixed(j) {
                h += (sl[j] + self.zl[j] * residual.lower[j]) / self.xl[j];
            }
            if self.xu[j].is_finite() && !self.fixed(j) {
                h -= (su[j] - self.zu[j] * residual.upper[j]) / self.xu[j];
            }
            rhs.push(h);
        }
        let (dx, mut dy) = solve(&rhs, &residual.primal, tolerance)?;
        for y in &mut dy {
            *y = -*y;
        }
        let mut step = Self {
            x: dx,
            y: dy,
            xl: vec![0.; n],
            xu: vec![0.; n],
            zl: vec![0.; n],
            zu: vec![0.; n],
        };
        for j in 0..n {
            let lo = self.xl[j].is_finite();
            let hi = self.xu[j].is_finite();
            if self.fixed(j) || (!lo && !hi) {
                continue;
            }
            step.xl[j] = step.x[j] - residual.lower[j];
            step.xu[j] = residual.upper[j] - step.x[j];
            step.zl[j] = (sl[j] - self.zl[j] * step.xl[j]) / self.xl[j];
            step.zu[j] = (su[j] - self.zu[j] * step.xu[j]) / self.xu[j];
            let atdy = model.dot_column(j, &step.y);
            if lo && (!hi || self.zl[j] * self.xu[j] >= self.zu[j] * self.xl[j]) {
                step.zl[j] = residual.dual[j] + step.zu[j] - atdy;
            } else {
                step.zu[j] = -residual.dual[j] + step.zl[j] + atdy;
            }
        }
        Ok(step)
    }

    fn mu(&self) -> f64 {
        let (mut total, mut count) = (0., 0);
        for (&x, &z) in self
            .xl
            .iter()
            .zip(&self.zl)
            .chain(self.xu.iter().zip(&self.zu))
        {
            if x.is_finite() && x > 0. {
                total += x * z;
                count += 1;
            }
        }
        if count == 0 { 0. } else { total / count as f64 }
    }

    fn product(&self, step: &Self, primal: f64, dual: f64) -> f64 {
        let (mut total, mut count) = (0., 0);
        for j in 0..self.x.len() {
            if self.xl[j].is_finite() && !self.fixed(j) {
                total += (self.xl[j] + primal * step.xl[j]) * (self.zl[j] + dual * step.zl[j]);
                count += 1;
            }
            if self.xu[j].is_finite() && !self.fixed(j) {
                total += (self.xu[j] + primal * step.xu[j]) * (self.zu[j] + dual * step.zu[j]);
                count += 1;
            }
        }
        if count == 0 { 0. } else { total / count as f64 }
    }

    fn boundary(&self, point: &Self) -> ((f64, usize, bool), (f64, usize, bool)) {
        let xl = boundary(&point.xl, &self.xl);
        let xu = boundary(&point.xu, &self.xu);
        let zl = boundary(&point.zl, &self.zl);
        let zu = boundary(&point.zu, &self.zu);
        let select = |lo: (f64, usize), hi: (f64, usize)| {
            if lo.0 <= hi.0 {
                (lo.0, lo.1, true)
            } else {
                (hi.0, hi.1, false)
            }
        };
        (select(xl, xu), select(zl, zu))
    }

    fn step_sizes(&self, step: &Self) -> (f64, f64) {
        let ((maxp, p, pl), (maxd, d, dl)) = step.boundary(self);
        let gamma = 0.9;
        let mu = self.product(step, maxp, maxd) / (1. / (1. - gamma));
        let primal = if maxp == 1. {
            1.
        } else {
            let (x, z, dx, dz) = if pl {
                (&self.xl, &self.zl, &step.xl, &step.zl)
            } else {
                (&self.xu, &self.zu, &step.xu, &step.zu)
            };
            ((x[p] - mu / (z[p] + maxd * dz[p])) / -dx[p]).max(gamma * maxp)
        }
        .min(1.);
        let dual = if maxd == 1. {
            1.
        } else {
            let (x, z, dx, dz) = if dl {
                (&self.xl, &self.zl, &step.xl, &step.zl)
            } else {
                (&self.xu, &self.zu, &step.xu, &step.zu)
            };
            ((z[d] - mu / (x[d] + maxp * dx[d])) / -dz[d]).max(gamma * maxd)
        }
        .min(1.);
        (primal, dual)
    }

    fn take_step(&mut self, step: &Self) {
        let (primal, dual) = self.step_sizes(step);
        self.update(step, primal.min(1. - 1e-6), dual.min(1. - 1e-6), true);
    }

    fn update(&mut self, step: &Self, primal: f64, dual: f64, floor: bool) {
        for j in 0..self.x.len() {
            self.x[j] += primal * step.x[j];
            if self.xl[j].is_finite() && !self.fixed(j) {
                self.xl[j] += primal * step.xl[j];
                self.zl[j] += dual * step.zl[j];
                if floor {
                    self.xl[j] = self.xl[j].max(1e-30);
                    self.zl[j] = self.zl[j].max(1e-30);
                }
            }
            if self.xu[j].is_finite() && !self.fixed(j) {
                self.xu[j] += primal * step.xu[j];
                self.zu[j] += dual * step.zu[j];
                if floor {
                    self.xu[j] = self.xu[j].max(1e-30);
                    self.zu[j] = self.zu[j].max(1e-30);
                }
            }
        }
        for (y, &dy) in self.y.iter_mut().zip(&step.y) {
            *y += dual * dy;
        }
    }
}

fn boundary(x: &[f64], dx: &[f64]) -> (f64, usize) {
    let mut alpha = 1.;
    let mut index = 0;
    for (j, (&x, &dx)) in x.iter().zip(dx).enumerate() {
        if x + alpha * dx < 0. {
            alpha = -(x * (1. - f64::EPSILON)) / dx;
            index = j;
        }
    }
    (alpha, index)
}

fn inf_norm(x: &[f64]) -> f64 {
    x.iter().fold(0_f64, |m, &x| m.max(x.abs()))
}
fn dot(x: &[f64], y: &[f64]) -> f64 {
    x.iter().zip(y).fold(0., |s, (&x, &y)| s + x * y)
}
