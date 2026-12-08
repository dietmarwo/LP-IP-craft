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
use lp_ip_craft::{Bounds, Model};
use std::borrow::Cow;

/// Integer activities use the same widened row sides as domain propagation.
pub(crate) fn integer_row_limits(lower: f64, upper: f64, feasibility: f64) -> (f64, f64) {
    ((lower - feasibility).ceil(), (upper + feasibility).floor())
}

pub(crate) fn integer_activity(model: &Model, row: usize) -> bool {
    let a = model.matrix();
    (a.pattern.indptr[row]..a.pattern.indptr[row + 1]).all(|k| {
        let value = a.values[k];
        value == 0. || (value.fract() == 0. && model.kinds()[a.pattern.indices[k]].is_integral())
    })
}

/// A row view for cut derivation. The LP, tableau mapping and original-model
/// checks keep their stored bounds and column order.
pub(crate) fn cut_row_view(model: &Model, feasibility: f64) -> Option<Cow<'_, Model>> {
    let sides = model.rows();
    let mut changes = Vec::new();
    for (row, (&lower, &upper)) in sides.lower.iter().zip(&sides.upper).enumerate() {
        let (lo, hi) = integer_row_limits(lower, upper, feasibility);
        if lo <= hi && (lo != lower || hi != upper) && integer_activity(model, row) {
            changes.push((row, lo, hi));
        }
    }
    if changes.is_empty() {
        return Some(Cow::Borrowed(model));
    }
    let mut data = model.data().clone();
    for (row, lower, upper) in changes {
        data.rows.lower[row] = lower;
        data.rows.upper[row] = upper;
    }
    Model::new(data).ok().map(Cow::Owned)
}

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
fn anchor(lo: f64, hi: f64, value: f64, integer: bool) -> Option<(f64, f64, bool)> {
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

fn signed(value: Dy, sign: f64) -> Dy {
    if sign > 0. { value } else { value.neg() }
}

/// A nonnegative coordinate `z = sign * (x - bound)`.
pub(crate) struct SimpleBound {
    sign: f64,
    bound: Dy,
}

impl SimpleBound {
    pub fn closest(lo: f64, hi: f64, value: f64, integer: bool) -> Option<(Self, bool)> {
        let (bound, sign, fixed) = anchor(lo, hi, value, integer)?;
        Some((
            Self {
                sign,
                bound: Dy::from_f64(bound)?,
            },
            fixed,
        ))
    }

    pub fn lower(bound: f64) -> Option<Self> {
        Some(Self {
            sign: 1.,
            bound: Dy::from_f64(bound)?,
        })
    }

    pub fn upper(bound: f64) -> Option<Self> {
        Some(Self {
            sign: -1.,
            bound: Dy::from_f64(bound)?,
        })
    }

    /// Substitute an original coefficient. The second component is the
    /// constant moved to the other side of the transformed row.
    pub fn substitute(&self, coefficient: Dy) -> Option<(Dy, Dy)> {
        let offset = coefficient.mul(&self.bound)?;
        Some((signed(coefficient, self.sign), offset))
    }

    /// Return the original coefficient and constant in the expanded term.
    pub fn expand(&self, coefficient: Dy) -> Option<(Dy, Dy)> {
        let original = signed(coefficient, self.sign);
        let offset = original.mul(&self.bound)?.neg();
        Some((original, offset))
    }

    /// Integer coefficients stay in the packed accumulator used by GMI.
    pub fn expand_integer(&self, coefficient: Int) -> Option<(Int, Dy)> {
        let original = if self.sign > 0. {
            coefficient
        } else {
            coefficient.neg()
        };
        let offset = Dy::from_int(original.clone()).mul(&self.bound)?.neg();
        Some((original, offset))
    }

    pub fn complement(&self, lo: f64, hi: f64) -> Option<(Self, Dy)> {
        let opposite = Dy::from_f64(if self.sign > 0. {
            hi.floor()
        } else {
            lo.ceil()
        })?;
        let width = signed(opposite.sub(&self.bound)?, self.sign);
        width.is_positive().then_some((
            Self {
                sign: -self.sign,
                bound: opposite,
            },
            width,
        ))
    }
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
    substitute_columns_by(row, side, |j, _| links[j], divisor_point, acc)
}

pub(crate) fn substitute_columns_by(
    row: &[(usize, Dy)],
    side: Dy,
    link_for: impl Fn(usize, &Dy) -> Option<VariableBound>,
    divisor_point: Option<&[f64]>,
    acc: &mut Accumulator,
) -> Option<Substitution> {
    acc.clear();
    let mut scale = Int::from_u64(1);
    let mut use_links = Vec::with_capacity(row.len());
    for (j, coefficient) in row {
        let selected = if let Some(link) = link_for(*j, coefficient) {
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
pub(crate) struct ClosestBounds {
    distances: Vec<f64>,
    choices: Vec<Option<VariableBound>>,
}

impl ClosestBounds {
    pub fn new(vars: &Bounds, x: &[f64]) -> Self {
        Self {
            distances: x
                .iter()
                .enumerate()
                .map(|(j, &value)| (value - vars.lower[j]).min(vars.upper[j] - value).max(0.))
                .collect(),
            choices: vec![None; x.len()],
        }
    }

    pub fn offer(
        &mut self,
        vars: &Bounds,
        x: &[f64],
        column: usize,
        candidate: VariableBound,
    ) -> bool {
        if vars.lower[column] == vars.upper[column] {
            return false;
        }
        let b = (candidate.slope * x[candidate.binary] + candidate.offset) / candidate.coefficient;
        let distance = if candidate.coefficient > 0. {
            b - x[column]
        } else {
            x[column] - b
        };
        if !distance.is_finite() || distance < -1e-6 {
            return false;
        }
        let distance = distance.max(0.);
        let fractional = |j: usize| (x[j] - x[j].round()).abs() > 1e-6;
        let better_tie =
            |old: VariableBound| fractional(candidate.binary) && !fractional(old.binary);
        if distance < self.distances[column]
            || (distance == self.distances[column] && self.choices[column].is_none_or(better_tie))
        {
            self.distances[column] = distance;
            self.choices[column] = Some(candidate);
            true
        } else {
            false
        }
    }
}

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
    let mut closest = ClosestBounds::new(vars, x);
    for (column, candidate) in row_bounds(model).chain(probe_bounds.iter().copied()) {
        if budget.stop().is_some() || rational::work() >= cap {
            return None;
        }
        rational::charge(1);
        closest.offer(vars, x, column, candidate);
    }
    Some(closest.choices)
}

pub(crate) struct BoundChoices {
    pub closest: Vec<Option<VariableBound>>,
    pub lower: Vec<Option<VariableBound>>,
    pub upper: Vec<Option<VariableBound>>,
}

impl BoundChoices {
    /// On an LP-distance tie, prefer the side that leaves a nonnegative
    /// residual in this oriented row. A tied affine side transfers weight
    /// to its controlling binary, while a tied simple side drops the term.
    pub(crate) fn source_link(
        &self,
        model: &Model,
        point: &[f64],
        j: usize,
        coefficient: &Dy,
        feasibility: f64,
    ) -> Option<VariableBound> {
        let vars = model.variables();
        let x = point[j];
        let lower_distance = |bound: f64| (x - bound).max(0.);
        let upper_distance = |bound: f64| (bound - x).max(0.);
        let affine_bound = |link: VariableBound| {
            (link.slope * point[link.binary] + link.offset) / link.coefficient
        };
        let lower = self.lower[j];
        let upper = self.upper[j];
        let from_lower = lower_distance(lower.map_or(vars.lower[j], affine_bound));
        let from_upper = upper_distance(upper.map_or(vars.upper[j], affine_bound));
        if from_lower < from_upper - feasibility {
            lower
        } else if from_upper < from_lower - feasibility {
            upper
        } else if coefficient.is_positive() {
            lower
        } else {
            upper
        }
    }
}

/// The projected cover also considers the nearest bound on the side that
/// leaves a nonnegative residual in the oriented row. A tied affine side
/// retains the binary contribution of an otherwise discarded continuous term.
pub(crate) fn closest_bound_sides(
    model: &Model,
    x: &[f64],
    budget: &Budget<'_>,
    cap: u64,
    probe_bounds: &[(usize, VariableBound)],
) -> Option<BoundChoices> {
    collect_bound_sides(model, x, budget, cap, &[], probe_bounds)
}

/// Imply a new affine side from a direct gate and a conflict between its
/// permissive literal and another binary. The conflict table is extracted
/// over the expanded root box. The caller relaxes the direct gate's row side
/// before substitution, just as for an explicit link.
pub(crate) fn source_bound_sides(
    model: &Model,
    x: &[f64],
    budget: &Budget<'_>,
    cap: u64,
    feasibility: f64,
) -> Option<BoundChoices> {
    if feasibility >= crate::cut_effort::STAGE4_FEASIBILITY_LIMIT {
        return None;
    }
    let table = crate::cliques::Table::extract_for_cover(model, x, feasibility, budget, cap);
    let fractional = |j: usize| x[j] > feasibility && x[j] < 1. - feasibility;
    let mut derived = Vec::new();
    for (column, gate) in row_bounds(model) {
        if budget.stop().is_some() || rational::work() >= cap {
            break;
        }
        rational::charge(1);
        if !fractional(gate.binary) {
            continue;
        }
        let permissive = 2 * gate.binary + usize::from(gate.slope < 0.);
        for other in table.incident_literals(permissive) {
            if budget.stop().is_some() || rational::work() >= cap {
                break;
            }
            rational::charge(1);
            let binary = other / 2;
            if binary == gate.binary || !fractional(binary) {
                continue;
            }
            // k is the conflicting literal, and h the permissive one.
            // Since h <= 1 - k, replace |slope| h by |slope| (1 - k).
            let slope = gate.slope.abs();
            let offset = if gate.slope > 0. && other % 2 == 0 {
                let Some(offset) = Dy::from_f64(gate.offset)
                    .and_then(|value| value.add(&Dy::from_f64(slope)?))
                    .and_then(|value| value.upper())
                else {
                    continue;
                };
                offset
            } else if gate.slope < 0. && other % 2 != 0 {
                let Some(offset) = Dy::from_f64(gate.offset)
                    .and_then(|value| value.sub(&Dy::from_f64(slope)?))
                    .and_then(|value| value.upper())
                else {
                    continue;
                };
                offset
            } else {
                gate.offset
            };
            let slope = if other % 2 == 0 { -slope } else { slope };
            derived.push((
                column,
                VariableBound {
                    binary,
                    slope,
                    offset,
                    ..gate
                },
            ));
        }
    }
    collect_bound_sides(model, x, budget, cap, &derived, &[])
}

fn collect_bound_sides(
    model: &Model,
    x: &[f64],
    budget: &Budget<'_>,
    cap: u64,
    preferred: &[(usize, VariableBound)],
    probe_bounds: &[(usize, VariableBound)],
) -> Option<BoundChoices> {
    let work = model.m().saturating_add(model.n().saturating_mul(3));
    if budget.stop().is_some() || rational::work().saturating_add(work as u64) >= cap {
        return None;
    }
    rational::charge(work);
    let vars = model.variables();
    let mut closest = ClosestBounds::new(vars, x);
    let mut lower = ClosestBounds {
        distances: x
            .iter()
            .zip(&vars.lower)
            .map(|(&x, &l)| (x - l).max(0.))
            .collect(),
        choices: vec![None; x.len()],
    };
    let mut upper = ClosestBounds {
        distances: x
            .iter()
            .zip(&vars.upper)
            .map(|(&x, &u)| (u - x).max(0.))
            .collect(),
        choices: vec![None; x.len()],
    };
    for (column, side) in preferred
        .iter()
        .copied()
        .chain(row_bounds(model))
        .chain(probe_bounds.iter().copied())
    {
        if budget.stop().is_some() || rational::work() >= cap {
            return None;
        }
        rational::charge(1);
        closest.offer(vars, x, column, side);
        let selected = if side.coefficient > 0. {
            &mut upper
        } else {
            &mut lower
        };
        selected.offer(vars, x, column, side);
    }
    Some(BoundChoices {
        closest: closest.choices,
        lower: lower.choices,
        upper: upper.choices,
    })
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
    use lp_ip_craft::{Bounds, CsrMatrix, ModelData, Sense, Tolerances, VariableKind, check};
    use std::cmp::Ordering;

    #[test]
    fn source_gate_composition_checks_clique_in_the_expanded_box() {
        use crate::{NativeOptions, rational};
        use lp_ip_craft::CancellationToken;
        use std::time::Instant;

        let settings = NativeOptions::default();
        let cancel = CancellationToken::default();
        let budget = Budget {
            settings: &settings,
            cancel: &cancel,
            start: Instant::now(),
            pivots: 0,
        };
        let feasibility = 2f64.powi(-20);
        let point = [5., 0.5, 0.5, 0.];
        for (activity, binary, slope, offset) in [(1., 2, -10., 10.), (1_048_576., 1, 10., 0.)] {
            let model = Model::new(ModelData {
                sense: Sense::Minimize,
                objective: vec![0.; 4],
                objective_offset: 0.,
                variables: Bounds::new(vec![0.; 4], vec![10., 1., 1., 1.]),
                kinds: vec![
                    VariableKind::Continuous,
                    VariableKind::Binary,
                    VariableKind::Binary,
                    VariableKind::Continuous,
                ],
                matrix: CsrMatrix::from_dense(2, 4, &[1., -10., 0., 0., 0., 1., 1., activity])
                    .unwrap(),
                rows: Bounds::new(vec![f64::NEG_INFINITY; 2], vec![0., 1.]),
            })
            .unwrap();
            rational::reset_work();
            let links = source_bound_sides(&model, &point, &budget, 10_000, feasibility).unwrap();
            let link = links
                .source_link(&model, &point, 0, &Dy::from_f64(-1.).unwrap(), feasibility)
                .unwrap();
            assert_eq!(
                (link.binary, link.slope, link.offset),
                (binary, slope, offset)
            );
        }
    }

    #[test]
    fn simple_bound_substitution_and_complement_round_trip_exactly() {
        for lower in -4..4 {
            for width in 1..5 {
                let (lo, hi) = (f64::from(lower), f64::from(lower + width));
                for value in [lo, hi] {
                    let (coordinate, fixed) = SimpleBound::closest(lo, hi, value, true).unwrap();
                    assert!(!fixed);
                    let (opposite, span) = coordinate.complement(lo, hi).unwrap();
                    let (again, _) = opposite.complement(lo, hi).unwrap();
                    assert_eq!(span.bracket(), Some((f64::from(width), f64::from(width))));
                    assert_eq!(again.sign, coordinate.sign);
                    assert_eq!(again.bound.cmp(&coordinate.bound), Some(Ordering::Equal));

                    for numerator in -12..=12 {
                        let coefficient = Dy::from_f64(f64::from(numerator) / 4.).unwrap();
                        let (transformed, offset) =
                            coordinate.substitute(coefficient.clone()).unwrap();
                        let (complemented, complement_offset) =
                            opposite.substitute(coefficient.clone()).unwrap();
                        assert_eq!(complemented.cmp(&transformed.neg()), Some(Ordering::Equal));
                        assert_eq!(
                            complement_offset
                                .cmp(&offset.add(&transformed.mul(&span).unwrap()).unwrap()),
                            Some(Ordering::Equal)
                        );
                        let (expanded, constant) = coordinate.expand(transformed).unwrap();
                        assert_eq!(expanded.cmp(&coefficient), Some(Ordering::Equal));
                        assert!(offset.add(&constant).unwrap().is_zero());
                    }
                }
            }
        }
    }

    #[test]
    fn cut_row_sides_use_feasibility_before_integer_rounding() {
        let model = Model::new(ModelData {
            sense: Sense::Minimize,
            objective: vec![0.; 2],
            objective_offset: 0.,
            variables: Bounds::new(vec![0.; 2], vec![10.; 2]),
            kinds: vec![VariableKind::Integer, VariableKind::Continuous],
            matrix: CsrMatrix::from_dense(2, 2, &[1., 0., 1., 1.]).unwrap(),
            rows: Bounds::new(vec![3. + 1e-9; 2], vec![4. - 1e-9; 2]),
        })
        .unwrap();
        let tols = Tolerances::default();
        let view = cut_row_view(&model, tols.feasibility).unwrap();
        assert_eq!(view.rows().lower, [3., 3. + 1e-9]);
        assert_eq!(view.rows().upper, [4., 4. - 1e-9]);
        for point in [[3., 0.5], [4., 0.]] {
            assert!(
                check::evaluate(&model, &point, &tols)
                    .unwrap()
                    .feasible_candidate
            );
            assert!(
                check::evaluate(&view, &point, &tols)
                    .unwrap()
                    .feasible_candidate
            );
        }
        assert_eq!(model.rows().lower[0], 3. + 1e-9);
    }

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
