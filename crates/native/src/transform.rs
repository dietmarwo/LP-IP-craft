//! Exact nonnegative coordinates for cut generation.
//!
//! The choice of simple or affine bounds follows HiGHS's
//! `HighsTransformedLp` and `HighsImplications` (MIT, 68b9b17). The
//! substitutions and their inverses use dyadics, as required by the
//! enclosure step. For c-MIR with variable bounds, see Marchand and
//! Wolsey, "Aggregation and Mixed Integer Rounding to Solve MIPs" (2001).
use crate::{
    Budget,
    dyadic::{Dy, Int},
    rational,
};
use lp_ip_craft::Model;

/// Sparse exact accumulator over the model columns, reused across
/// candidates so a derivation never allocates a dense vector.
pub(crate) struct Accumulator {
    values: Vec<Dy>,
    seen: Vec<bool>,
    touched: Vec<usize>,
}
impl Accumulator {
    pub(crate) fn new(n: usize) -> Self {
        Self {
            values: vec![Dy::zero(); n],
            seen: vec![false; n],
            touched: Vec::new(),
        }
    }
    pub fn add(&mut self, j: usize, v: &Dy) -> Option<()> {
        if v.is_zero() {
            return Some(());
        }
        if !self.seen[j] {
            self.seen[j] = true;
            self.touched.push(j);
        }
        self.values[j] = self.values[j].add(v)?;
        Some(())
    }
    pub fn clear(&mut self) {
        for &j in &self.touched {
            self.values[j] = Dy::zero();
            self.seen[j] = false;
        }
        self.touched.clear();
    }
    /// Nonzero entries in column order; leaves the accumulator empty.
    pub fn drain(&mut self) -> Vec<(usize, Dy)> {
        self.touched.sort_unstable();
        let mut out = Vec::with_capacity(self.touched.len());
        for &j in &self.touched {
            let v = std::mem::replace(&mut self.values[j], Dy::zero());
            self.seen[j] = false;
            if !v.is_zero() {
                out.push((j, v));
            }
        }
        self.touched.clear();
        out
    }
}

/// Nearest finite legal bound, represented as `z = sign * (value - bound)`.
/// Integer quantities use integral anchors, including integer row activities.
pub(crate) fn anchor(lo: f64, hi: f64, value: f64, integer: bool) -> Option<(f64, f64, bool)> {
    let (lo, hi) = if integer {
        (lo.ceil(), hi.floor())
    } else {
        (lo, hi)
    };
    if lo > hi {
        return None;
    }
    if lo.is_finite() && (!hi.is_finite() || value - lo <= hi - value) {
        Some((lo, 1., lo == hi))
    } else if hi.is_finite() {
        Some((hi, -1., lo == hi))
    } else {
        None
    }
}

pub(crate) fn signed(value: Dy, sign: f64) -> Dy {
    if sign > 0. { value } else { value.neg() }
}

/// A model row side `coefficient * x <= slope * binary + offset`. A
/// negative coefficient describes a lower bound. No floating-point division
/// or rounding is used to create this representation.
#[derive(Clone, Copy)]
pub(crate) struct VariableBound {
    pub binary: usize,
    pub coefficient: f64,
    pub slope: f64,
    pub offset: f64,
    pub from_probe: bool,
}

/// `slack = slope * binary + offset - coefficient * x >= 0`.
pub(crate) struct BoundSlack {
    pub column: usize,
    pub binary: usize,
    coefficient: Dy,
    slope: Dy,
    offset: Dy,
}

impl VariableBound {
    pub fn slack(self, column: usize) -> Option<BoundSlack> {
        Some(BoundSlack {
            column,
            binary: self.binary,
            coefficient: Dy::from_f64(self.coefficient)?,
            slope: Dy::from_f64(self.slope)?,
            offset: Dy::from_f64(self.offset)?,
        })
    }
}

impl BoundSlack {
    /// Replace a multiple of x by multiples of the binary and nonnegative
    /// slack, plus a constant. The input row can be scaled by a positive
    /// integer first, so the division is exact even for nonunit bounds.
    pub fn substitute(&self, value: &Dy) -> Option<(Dy, Dy, Dy)> {
        let ratio = value.div_exact(&self.coefficient)?;
        Some((
            ratio.mul(&self.slope)?,
            ratio.neg(),
            ratio.mul(&self.offset)?,
        ))
    }

    /// Expand a slack coefficient into the original column, binary and
    /// constant. The caller subtracts the constant from the row side.
    pub fn expand(&self, value: &Dy) -> Option<(Dy, Dy, Dy)> {
        Some((
            value.mul(&self.coefficient)?.neg(),
            value.mul(&self.slope)?,
            value.mul(&self.offset)?,
        ))
    }
}

/// Odd part of a nonzero binary64 value's mantissa.
fn odd_part(v: f64) -> u64 {
    let bits = v.to_bits();
    let fraction = bits & ((1u64 << 52) - 1);
    let mantissa = if (bits >> 52) & 2047 == 0 {
        fraction
    } else {
        fraction | (1u64 << 52)
    };
    mantissa >> mantissa.trailing_zeros()
}
fn gcd(mut a: u64, mut b: u64) -> u64 {
    while b != 0 {
        (a, b) = (b, a % b);
    }
    a
}
/// Exact image of a row after replacing continuous columns with affine slacks.
pub(crate) struct Substitution {
    pub columns: Vec<(usize, Dy)>,
    pub slacks: Vec<(Dy, BoundSlack)>,
    pub side: Dy,
    pub scale: Int,
    pub binary_scales: Vec<f64>,
}

/// Multiply the row by a common positive integer before substituting
/// nonunit bounds, so each quotient is dyadic. A link that would make the
/// scale too large is left in the original column space.
pub(crate) fn substitute_columns(
    row: &[(usize, Dy)],
    side: Dy,
    links: &[Option<VariableBound>],
    divisor_point: Option<&[f64]>,
    acc: &mut Accumulator,
) -> Option<Substitution> {
    acc.clear();
    let mut scale = Int::from_u64(1);
    let mut use_links = Vec::with_capacity(row.len());
    for &(j, _) in row {
        let selected = if let Some(link) = links[j] {
            let odd = odd_part(link.coefficient);
            let (_, r) = scale.div_rem_euclid(&Int::from_u64(odd))?;
            let factor = odd / gcd(r.to_u64()?, odd);
            let next = scale.mul(&Int::from_u64(factor))?;
            if next.bits() <= 256 {
                scale = next;
                Some(link)
            } else {
                None
            }
        } else {
            None
        };
        use_links.push(selected);
    }
    let scale_dy = Dy::from_int(scale.clone());
    let mut side = side.mul(&scale_dy)?;
    let mut slacks = Vec::new();
    let mut binary_scales = Vec::new();
    for ((j, value), link) in row.iter().zip(use_links) {
        let coefficient = value.mul(&scale_dy)?;
        if let Some(link) = link {
            if let Some(x) = divisor_point {
                let hint = (value.upper()? * link.slope / link.coefficient).abs();
                let y = x[link.binary];
                if y > 1e-6 && y < 1. - 1e-6 && hint.is_normal() && !binary_scales.contains(&hint) {
                    binary_scales.push(hint);
                }
            }
            let slack = link.slack(*j)?;
            let (binary, slack_coefficient, offset) = slack.substitute(&coefficient)?;
            side = side.sub(&offset)?;
            acc.add(link.binary, &binary)?;
            slacks.push((slack_coefficient, slack));
        } else {
            acc.add(*j, &coefficient)?;
        }
    }
    Some(Substitution {
        columns: acc.drain(),
        slacks,
        side,
        scale,
        binary_scales,
    })
}

/// The homogeneous nonnegative links used by flow cover and legacy MIR.
/// The last matching row wins to preserve the established selection order.
pub(crate) fn flow_bounds(model: &Model) -> Vec<Option<VariableBound>> {
    let mut bounds = vec![None; model.n()];
    for (column, side) in row_bounds(model) {
        if side.offset == 0. && side.coefficient > 0. && side.slope > 0. {
            bounds[column] = Some(side);
        }
    }
    bounds
}

/// Use the affine side nearest the relaxation point, provided that it is
/// at least as close as the best finite simple side. The distances only
/// rank valid input rows; every returned link is still an exact row side.
pub(crate) fn closest_bounds(
    model: &Model,
    x: &[f64],
    budget: &Budget<'_>,
    cap: u64,
    probe_bounds: &[(usize, VariableBound)],
) -> Option<Vec<Option<VariableBound>>> {
    let work = model.m().saturating_add(model.n());
    if budget.stop().is_some() || rational::work().saturating_add(work as u64) >= cap {
        return None;
    }
    rational::charge(work);
    let vars = model.variables();
    let mut best: Vec<_> = (0..model.n())
        .map(|j| (x[j] - vars.lower[j]).min(vars.upper[j] - x[j]).max(0.))
        .collect();
    let mut bounds: Vec<Option<VariableBound>> = vec![None; model.n()];
    for (column, candidate) in row_bounds(model).chain(probe_bounds.iter().copied()) {
        if budget.stop().is_some() || rational::work() >= cap {
            return None;
        }
        rational::charge(1);
        if vars.lower[column] == vars.upper[column] {
            continue;
        }
        let b = (candidate.slope * x[candidate.binary] + candidate.offset) / candidate.coefficient;
        let distance = if candidate.coefficient > 0. {
            b - x[column]
        } else {
            x[column] - b
        };
        if !distance.is_finite() || distance < -1e-6 {
            continue;
        }
        let distance = distance.max(0.);
        let candidate_fractional = (x[candidate.binary] - x[candidate.binary].round()).abs() > 1e-6;
        let better_tie = |old: VariableBound| {
            candidate_fractional && (x[old.binary] - x[old.binary].round()).abs() <= 1e-6
        };
        if distance < best[column]
            || (distance == best[column] && bounds[column].is_none_or(better_tie))
        {
            best[column] = distance;
            bounds[column] = Some(candidate);
        }
    }
    Some(bounds)
}

/// Candidate binary-controlled bounds come directly from finite two-term
/// model row sides. The caller decides which candidates to retain.
pub(crate) fn row_bounds(model: &Model) -> impl Iterator<Item = (usize, VariableBound)> + '_ {
    let a = model.matrix();
    let vars = model.variables();
    let rows = model.rows();
    (0..model.m()).flat_map(move |i| {
        let start = a.pattern.indptr[i];
        let stop = a.pattern.indptr[i + 1];
        let pair = (stop - start == 2).then(|| {
            let j = a.pattern.indices[start];
            let k = a.pattern.indices[start + 1];
            let is_binary = |j: usize| {
                model.kinds()[j].is_integral() && vars.lower[j] == 0. && vars.upper[j] == 1.
            };
            if !model.kinds()[j].is_integral() && is_binary(k) {
                Some((j, k, a.values[start], a.values[start + 1]))
            } else if !model.kinds()[k].is_integral() && is_binary(j) {
                Some((k, j, a.values[start + 1], a.values[start]))
            } else {
                None
            }
        });
        pair.flatten()
            .into_iter()
            .flat_map(move |(column, binary, c, d)| {
                [(1., rows.upper[i]), (-1., -rows.lower[i])]
                    .into_iter()
                    .filter(move |(_, offset)| offset.is_finite() && c != 0. && d != 0.)
                    .map(move |(sign, offset)| {
                        (
                            column,
                            VariableBound {
                                binary,
                                coefficient: sign * c,
                                slope: -sign * d,
                                offset,
                                from_probe: false,
                            },
                        )
                    })
            })
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cmp::Ordering;

    #[test]
    fn affine_bound_substitution_round_trips_exactly() {
        for coefficient in [-3., 3.] {
            let map = VariableBound {
                binary: 2,
                coefficient,
                slope: -5.5,
                offset: 0.125,
                from_probe: false,
            }
            .slack(1)
            .unwrap();
            assert_eq!((map.column, map.binary), (1, 2));
            let value = Dy::from_f64(3.75).unwrap();
            let (binary, slack, offset) = map.substitute(&value).unwrap();
            let (undo, rest, constant) = map.expand(&slack).unwrap();
            assert_eq!(undo.cmp(&value), Some(Ordering::Equal));
            assert!(rest.add(&binary).unwrap().is_zero());
            assert!(constant.add(&offset).unwrap().is_zero());
        }
    }
}
