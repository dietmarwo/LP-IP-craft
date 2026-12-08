//! The sliced weighted tableau exchange heuristic from HiGHS IPX Maxvolume.
//! Copyright ERGO-Code. See LICENSE-HiGHS.
use super::{IpxError, IpxIterate, IpxModel, basis::BasisFactor};

struct Slice<'a> {
    model: &'a IpxModel,
    basis: BasisFactor,
    scale: Vec<f64>,
    inverse_basic: Vec<f64>,
    updates: usize,
}

impl IpxModel {
    /// Initial basis exchanges before the first basis-preconditioned iteration.
    pub fn first_maxvolume_basis(
        &self,
        point: &IpxIterate,
        columns: Vec<usize>,
    ) -> Result<Vec<usize>, IpxError> {
        let basis = BasisFactor::new(&self.matrix, columns)?;
        let (basis, _) = self.maxvolume(basis, self.crash_weights(point))?;
        Ok(basis.columns)
    }

    pub(super) fn maxvolume(
        &self,
        basis: BasisFactor,
        mut scale: Vec<f64>,
    ) -> Result<(BasisFactor, usize), IpxError> {
        let mut inverse_basic = Vec::with_capacity(basis.columns.len());
        for &j in &basis.columns {
            if scale[j] == 0. {
                return Err(IpxError::NeedsDependentRowCrash);
            }
            inverse_basic.push(1. / scale[j]);
            scale[j] = 0.;
        }
        let mut order = (0..basis.columns.len()).collect::<Vec<_>>();
        order.sort_unstable_by(|&i, &j| {
            inverse_basic[i]
                .total_cmp(&inverse_basic[j])
                .then(i.cmp(&j))
        });
        let mut slice = Slice {
            model: self,
            basis,
            scale,
            inverse_basic,
            updates: 0,
        };
        let count = order.len().min(5 + order.len() / 10_000);
        let mut memberships = vec![0; order.len()];
        for (i, row) in order.into_iter().enumerate() {
            memberships[row] = i % count;
        }
        for index in 0..count {
            slice.rotate(&memberships, index)?;
        }
        Ok((slice.basis, slice.updates))
    }
}

impl Slice<'_> {
    fn rotate(&mut self, memberships: &[usize], index: usize) -> Result<(), IpxError> {
        let initial = self
            .inverse_basic
            .iter()
            .zip(memberships)
            .map(|(&weight, &group)| if group == index { weight } else { 0. })
            .collect::<Vec<_>>();
        let dual = self.basis.backward(&initial);
        let mut weights = self
            .scale
            .iter()
            .enumerate()
            .map(|(j, &scale)| {
                if scale > 0. {
                    self.model.dot_column(j, &dual) * scale
                } else {
                    0.
                }
            })
            .collect::<Vec<_>>();
        let mut candidates = Vec::new();
        let mut skipped = 0;
        while skipped <= 10 {
            if candidates.is_empty() {
                candidates = largest_two(&weights).to_vec();
            }
            let Some(jn) = candidates.pop() else {
                break;
            };
            if weights[jn] == 0. {
                break;
            }
            let mut column = vec![0.; self.model.matrix.rows];
            self.model.scatter(jn, 1., &mut column);
            let primal = self.basis.forward(column);
            let mut maximum = 0_f64;
            let mut slot = 0;
            let mut used_weight = 0.;
            for (p, &pivot) in primal.iter().enumerate() {
                let scaled = pivot * self.scale[jn] * self.inverse_basic[p];
                if scaled.abs() > maximum && pivot.abs() > 1e-7 {
                    maximum = scaled.abs();
                    slot = p;
                }
                if memberships[p] == index {
                    used_weight += scaled;
                }
            }
            if maximum <= 2. {
                weights[jn] = 0.;
                self.scale[jn] = 0.;
                skipped += 1;
                continue;
            }
            let mut unit = vec![0.; self.model.matrix.rows];
            unit[slot] = 1.;
            let row = self.basis.backward(&unit);
            let pivot = self.model.dot_column(jn, &row);
            let leaving = self.basis.columns[slot];
            self.basis.exchange(&self.model.matrix, slot, jn)?;
            let entering_scale = self.scale[jn];
            let leaving_inverse = self.inverse_basic[slot];
            self.scale[leaving] = 1. / leaving_inverse;
            self.scale[jn] = 0.;
            self.inverse_basic[slot] = 1. / entering_scale;
            let included = f64::from(u8::from(memberships[slot] == index));
            let alpha = (included - used_weight) / (entering_scale * pivot);
            for (j, weight) in weights.iter_mut().enumerate() {
                if self.scale[j] > 0. && j != leaving {
                    *weight += alpha * self.model.dot_column(j, &row) * self.scale[j];
                }
            }
            weights[leaving] = included + alpha / leaving_inverse;
            weights[jn] = 0.;
            self.updates += 1;
            if self.updates > self.model.matrix.rows {
                return Err(IpxError::Stalled);
            }
            candidates.clear();
        }
        Ok(())
    }
}

fn largest_two(weights: &[f64]) -> [usize; 2] {
    let (mut best, mut next) = ((0, 0.), (0, 0.));
    for (j, weight) in weights.iter().map(|w| w.abs()).enumerate() {
        if weight > best.1 {
            next = best;
            best = (j, weight);
        } else if weight > next.1 {
            next = (j, weight);
        }
    }
    [next.0, best.0]
}
