//! Numerical incumbent thresholds in original objective units and minimization
//! orientation. Certified endpoints remain separate.
//!
//! The scalar threshold adapts HiGHS 1.16.0
//! `HighsMipSolverData::computeNewUpperLimit` from
//! `highs/mip/HighsMipSolverData.cpp` at f3f113d230429a8c0014b12ab0dd1a3847e58c55
//! (MIT, see `LICENSE-HiGHS`). The native solver guards its own verified
//! dyadic objective spacing and retains representably distinct endpoints
//! in original objective units.
use lp_ip_craft::{Evaluation, Model, Options};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum IncumbentPolicy {
    /// Require a certified incumbent endpoint for cutoff pruning.
    #[default]
    Certified,
    /// Permit numerical closure with a checked incumbent and a valid node bound.
    Numerical,
}

impl IncumbentPolicy {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Certified => "certified",
            Self::Numerical => "numerical",
        }
    }
}

pub(crate) struct NumericalCutoff {
    pub point: Vec<f64>,
    pub evaluation: Evaluation,
    pub upper: f64,
    pub certified_upper: f64,
    pub optimality_limit: f64,
}

#[derive(Default)]
pub(crate) struct NumericalStats {
    pub qualification_rejections: [u64; 5],
    pub original_rejections: u64,
    pub eligible_regions: u64,
    pub prunes: u64,
    pub fixings: u64,
    pub updates: u64,
    pub last_node: u64,
    pub last_pivot: u64,
    pub last_seconds: f64,
}

#[derive(Clone, Copy)]
pub(crate) enum Rejection {
    Coordinates,
    Domain,
    Candidate,
    ObjectiveMovement,
    RowGuard,
}

pub(crate) fn objective_lattice(model: &Model) -> Option<f64> {
    let max_cost = model
        .objective()
        .iter()
        .map(|c| c.abs())
        .fold(0.0, f64::max);
    if max_cost == 0.0 {
        return None;
    }
    // Limit scaling so the integer coefficients and the entire objective
    // range are representable with spare precision.
    let mut scale = 1.0;
    loop {
        if max_cost * scale >= (1_u64 << 50) as f64 || scale > (1_u64 << 32) as f64 {
            return None;
        }
        if model.objective().iter().all(|c| (c * scale).fract() == 0.0) {
            break;
        }
        scale *= 2.0;
    }
    let mut divisor = 0_u64;
    let mut magnitude = model.objective_offset().abs() * scale;
    for (j, (&cost, kind)) in model.objective().iter().zip(model.kinds()).enumerate() {
        if cost == 0.0 {
            continue;
        }
        if !kind.is_integral() {
            return None;
        }
        magnitude += cost.abs()
            * scale
            * model.variables().lower[j]
                .abs()
                .max(model.variables().upper[j].abs());
        let mut coefficient = (cost.abs() * scale) as u64;
        while coefficient != 0 {
            let remainder = divisor % coefficient;
            divisor = coefficient;
            coefficient = remainder;
        }
    }
    (divisor != 0 && magnitude < (1_u64 << 49) as f64).then_some(divisor as f64 / scale)
}

pub(crate) fn next_down(value: f64) -> f64 {
    if value == f64::NEG_INFINITY || value.is_nan() {
        value
    } else if value == 0.0 {
        -f64::from_bits(1)
    } else if value > 0.0 {
        f64::from_bits(value.to_bits() - 1)
    } else {
        f64::from_bits(value.to_bits() + 1)
    }
}

pub(crate) fn next_up(value: f64) -> f64 {
    -next_down(-value)
}

pub(crate) fn limit(
    value: f64,
    origin: f64,
    margin: f64,
    spacing: Option<f64>,
    absolute_gap: f64,
    relative_gap: f64,
) -> f64 {
    let requested_gap = absolute_gap.max(relative_gap * value.abs());
    if let Some(step) = spacing {
        let lattice = origin + (((value - origin) / step - 0.5).floor() * step);
        let gap_limit = if requested_gap > 0.0 {
            value - ((requested_gap / step) - 1e-9).ceil() * step
        } else {
            value
        };
        let threshold = lattice.min(gap_limit);
        (threshold + margin.min(0.25 * step))
            .max(next_up(threshold))
            .min(next_down(value))
    } else {
        (value - margin.max(requested_gap)).min(next_down(value))
    }
}

/// Lattice display rounding can weaken a valid raw bound just above the
/// previous lattice value. Keep that raw endpoint: the removed region was
/// bounded by an independently checked dual/opposite-face proof, and its
/// cutoff threshold can lie between lattice values.
pub(crate) fn preserve_lattice_bound(bound: f64) -> f64 {
    bound.max(crate::incumbent::lattice_ceil(bound))
}

/// A row feasibility tolerance is not an objective error bound. Restrict
/// admission to floating-point-sized row residuals, and screen each residual
/// in objective units using the largest direct cost/row-coefficient ratio.
/// Exact/certified incumbents use the independent certified path.
pub(crate) fn guarded_rows(model: &Model, point: &[f64], margin: f64) -> Option<()> {
    use crate::dyadic::Dy;
    let matrix = model.matrix();
    let bounds = model.rows();
    let scale = model
        .objective()
        .iter()
        .map(|c| c.abs())
        .fold(0.0, f64::max);
    let mut objective_error = 0.0;
    for row in 0..model.m() {
        let entries = matrix.pattern.indptr[row]..matrix.pattern.indptr[row + 1];
        let terms = entries
            .clone()
            .map(|k| (matrix.values[k], point[matrix.pattern.indices[k]]));
        let (lower, upper) = crate::incumbent::dot(terms, 0.0)?;
        if lower >= bounds.lower[row] && upper <= bounds.upper[row] {
            continue;
        }
        // An exact dyadic row evaluation resolves cancellation near a side.
        let activity = entries.clone().try_fold(Dy::from_f64(0.0)?, |sum, k| {
            let a = Dy::from_f64(matrix.values[k])?;
            let x = Dy::from_f64(point[matrix.pattern.indices[k]])?;
            sum.add(&a.mul(&x)?)
        })?;
        let mut violation = 0.0_f64;
        if let Some(side) = Dy::from_f64(bounds.lower[row]) {
            let (_, residual) = side.add(&activity.mul(&Dy::from_f64(-1.0)?)?)?.bracket()?;
            violation = violation.max(residual);
        }
        if let Some(side) = Dy::from_f64(-bounds.upper[row]) {
            let (_, residual) = activity.add(&side)?.bracket()?;
            violation = violation.max(residual);
        }
        if violation == 0.0 {
            continue;
        }
        let mut magnitude = 0.0;
        let mut amplification = 0.0_f64;
        for k in entries {
            let j = matrix.pattern.indices[k];
            if model.kinds()[j].is_integral()
                || model.variables().lower[j] == model.variables().upper[j]
            {
                continue;
            }
            let coefficient = matrix.values[k].abs();
            magnitude += coefficient * point[j].abs();
            amplification = amplification.max(scale / coefficient);
        }
        if violation > 128.0 * f64::EPSILON * magnitude {
            return None;
        }
        objective_error += violation * amplification;
        if !objective_error.is_finite() || objective_error > margin {
            return None;
        }
    }
    Some(())
}

/// Test every original row with a fast outward enclosure, falling back to
/// exact dyadic arithmetic when cancellation makes the enclosure inconclusive.
fn exact_rows(model: &Model, point: &[f64]) -> Option<()> {
    use crate::dyadic::Dy;
    use std::cmp::Ordering;
    let matrix = model.matrix();
    let bounds = model.rows();
    for row in 0..model.m() {
        let mut entries = matrix.pattern.indptr[row]..matrix.pattern.indptr[row + 1];
        let terms = entries
            .clone()
            .map(|k| (matrix.values[k], point[matrix.pattern.indices[k]]));
        let (lo, hi) = crate::incumbent::dot(terms, 0.0)?;
        if lo >= bounds.lower[row] && hi <= bounds.upper[row] {
            continue;
        }
        let activity = entries.try_fold(Dy::from_f64(0.0)?, |sum, k| {
            let coefficient = Dy::from_f64(matrix.values[k])?;
            let value = Dy::from_f64(point[matrix.pattern.indices[k]])?;
            sum.add(&coefficient.mul(&value)?)
        })?;
        if let Some(side) = Dy::from_f64(bounds.lower[row]) {
            if activity.cmp(&side)? == Ordering::Less {
                return None;
            }
        }
        if let Some(side) = Dy::from_f64(bounds.upper[row]) {
            if activity.cmp(&side)? == Ordering::Greater {
                return None;
            }
        }
    }
    Some(())
}

fn exact_objective_upper(model: &Model, point: &[f64]) -> Option<f64> {
    use crate::dyadic::Dy;
    let mut costs = model.objective().iter().copied().zip(point.iter().copied());
    let offset = crate::oriented(model, model.objective_offset());
    let total = costs.try_fold(Dy::from_f64(offset)?, |sum, (coefficient, value)| {
        let coefficient = Dy::from_f64(crate::oriented(model, coefficient))?;
        let value = Dy::from_f64(value)?;
        sum.add(&coefficient.mul(&value)?)
    })?;
    total.bracket().map(|(_, upper)| upper)
}

pub(crate) fn objective_margin(model: &Model, options: &Options) -> f64 {
    let scale = model
        .objective()
        .iter()
        .map(|c| c.abs())
        .fold(0.0, f64::max);
    options.tolerances.feasibility * scale.min(1.0)
}

pub(crate) fn qualify(
    model: &Model,
    working: &Model,
    point: &[f64],
    options: &Options,
    settings: &crate::NativeOptions,
) -> Option<NumericalCutoff> {
    qualify_with_reason(model, working, point, options, settings).ok()
}

pub(crate) fn qualify_with_reason(
    model: &Model,
    working: &Model,
    point: &[f64],
    options: &Options,
    settings: &crate::NativeOptions,
) -> std::result::Result<NumericalCutoff, Rejection> {
    qualify_checked(model, working, point, options, settings, None)
}

/// A verified rational point may have slightly infeasible rounded display
/// coordinates. Its certified objective endpoint remains a separate quantity.
pub(crate) fn qualify_witness(
    model: &Model,
    working: &Model,
    witness: &crate::witness::Witness,
    options: &Options,
    settings: &crate::NativeOptions,
) -> std::result::Result<NumericalCutoff, Rejection> {
    qualify_checked(
        model,
        working,
        &witness.point,
        options,
        settings,
        Some(witness.upper),
    )
}

fn qualify_checked(
    model: &Model,
    working: &Model,
    point: &[f64],
    options: &Options,
    settings: &crate::NativeOptions,
    exact_upper: Option<f64>,
) -> std::result::Result<NumericalCutoff, Rejection> {
    // Valid working bounds and the original incumbent share an objective.
    if model.objective() != working.objective()
        || model.objective_offset() != working.objective_offset()
        || model.sense() != working.sense()
        || model.n() != point.len()
    {
        return Err(Rejection::Coordinates);
    }
    let mut snapped = point.to_vec();
    for (j, value) in snapped.iter_mut().enumerate() {
        let mut lower = model.variables().lower[j];
        let mut upper = model.variables().upper[j];
        if model.kinds()[j].is_integral() {
            lower = lower.ceil();
            upper = upper.floor();
            *value = value.round();
        }
        if lower > upper {
            return Err(Rejection::Domain);
        }
        *value = value.clamp(lower, upper);
    }
    let e = lp_ip_craft::check::evaluate(model, &snapped, &options.tolerances)
        .map_err(|_| Rejection::Candidate)?;
    if !e.feasible_candidate {
        return Err(Rejection::Candidate);
    }
    let margin = objective_margin(model, options);
    let snap_error = model
        .objective()
        .iter()
        .zip(&snapped)
        .zip(point)
        .map(|((&c, &snapped), &given)| c.abs() * (snapped - given).abs())
        .sum::<f64>();
    if snap_error > margin {
        return Err(Rejection::ObjectiveMovement);
    }
    let checked_value = crate::oriented(model, e.objective);
    let upper = if let Some(upper) = exact_upper {
        upper
    } else {
        exact_rows(model, &snapped).ok_or(Rejection::RowGuard)?;
        exact_objective_upper(model, &snapped).ok_or(Rejection::ObjectiveMovement)?
    };
    if !upper.is_finite() || (checked_value - upper).abs() > margin {
        return Err(Rejection::ObjectiveMovement);
    }
    let certified_upper = upper;
    let value = checked_value.max(certified_upper);
    let origin = crate::oriented(model, model.objective_offset());
    let spacing = settings
        .objective_lattice
        .then(|| objective_lattice(model))
        .flatten();
    if margin == 0.0 || value - next_down(value) > spacing.unwrap_or(margin * 2.0) {
        return Err(Rejection::ObjectiveMovement);
    }
    let upper = limit(value, origin, margin, spacing, 0.0, 0.0);
    let optimality_limit = limit(
        value,
        origin,
        margin,
        spacing,
        settings.mip_absolute_gap.unwrap_or(0.0),
        settings.mip_relative_gap.unwrap_or(0.0),
    );
    if !upper.is_finite() || upper >= value {
        return Err(Rejection::ObjectiveMovement);
    }
    Ok(NumericalCutoff {
        point: snapped,
        evaluation: e,
        upper,
        certified_upper,
        optimality_limit,
    })
}

#[cfg(test)]
mod tests {
    use super::{limit, next_down};

    #[test]
    fn unproved_integral_leaf_is_retained_when_repair_is_disabled() {
        use crate::{IncumbentPolicy, NativeOptions, NativeSolver};
        use lp_ip_craft::*;
        let model = Model::new(ModelData {
            sense: Sense::Maximize,
            objective: vec![0.0, 1.0, 0.0],
            objective_offset: 0.0,
            variables: Bounds::new(vec![0.0; 3], vec![1.0; 3]),
            kinds: vec![
                VariableKind::Continuous,
                VariableKind::Continuous,
                VariableKind::Binary,
            ],
            matrix: CsrMatrix::from_dense(
                2,
                3,
                &[1.0, 1.0, 0.0, 1.0, 1.0 + 2.0_f64.powi(-47), 0.0],
            )
            .unwrap(),
            rows: Bounds::fixed(vec![1.0, 1.0]),
        })
        .unwrap();
        let result = NativeSolver::new(NativeOptions {
            incumbent_policy: IncumbentPolicy::Numerical,
            repair_integral_leaves: false,
            rational_certification: false,
            presolve: false,
            decompose: false,
            ..NativeOptions::default()
        })
        .solve(
            &model,
            &Options::default(),
            None,
            &CancellationToken::default(),
        )
        .unwrap();
        assert_eq!(result.status, Status::NumericalFailure);
        assert!(result.best_bound.is_some_and(|b| b >= 0.0));
        assert!(result.evaluation.is_some_and(|e| e.feasible_candidate));
        assert!(
            result
                .backend
                .effective_options
                .iter()
                .any(|(key, value)| { key == "diagnostics.leaf_repair_attempts" && value == "0" })
        );
        assert!(result.backend.effective_options.iter().any(|(key, value)| {
            key == "diagnostics.leaf_open" && value.parse::<u64>().is_ok_and(|count| count > 0)
        }));
    }

    #[test]
    fn original_face_recheck_requires_one_integer_assignment_in_the_whole_region() {
        use lp_ip_craft::*;
        let model = Model::new(ModelData {
            sense: Sense::Minimize,
            objective: vec![1.0, 1.0],
            objective_offset: 0.0,
            variables: Bounds::new(vec![0.0, 0.0], vec![10.0, 10.0]),
            kinds: vec![VariableKind::Continuous, VariableKind::Integer],
            matrix: CsrMatrix::new(0, 2, vec![0], vec![], vec![]),
            rows: Bounds::new(vec![], vec![]),
        })
        .unwrap();
        assert!(
            crate::fixed_integer_region(&model, &Bounds::new(vec![0.0, 0.5], vec![1.0, 2.0]),)
                .is_none()
        );
        let covered =
            crate::fixed_integer_region(&model, &Bounds::new(vec![-1.0, 0.5], vec![1.0, 1.9]))
                .unwrap();
        assert_eq!(covered.lower, vec![0.0, 1.0]);
        assert_eq!(covered.upper, vec![1.0, 1.0]);
    }

    #[test]
    fn continuous_limits_use_original_objective_units() {
        assert_eq!(limit(-4.0, 0.0, 0.125, None, 0.0, 0.0), -4.125);
        assert_eq!(limit(4.0, 5.0, 0.125, None, 0.5, 0.25), 3.0);
        assert_eq!(limit(32.0, 0.0, 0.0, None, 0.0, 0.0), next_down(32.0));
    }

    #[test]
    fn lattice_display_preserves_a_proved_conditional_endpoint() {
        let improving = 340_158.0;
        let cutoff = limit(improving + 1.0, 0.0, 1e-7, Some(1.0), 0.0, 0.0);
        let below = next_down(cutoff);
        let above = super::next_up(cutoff);
        assert!(improving < cutoff);
        assert_eq!(crate::incumbent::lattice_ceil(cutoff), improving);
        assert_eq!(super::preserve_lattice_bound(below), below);
        assert!(super::preserve_lattice_bound(below) < cutoff);
        assert_eq!(super::preserve_lattice_bound(cutoff), cutoff);
        assert_eq!(super::preserve_lattice_bound(above), above);
    }

    #[test]
    fn lattice_limit_preserves_the_next_improving_value() {
        assert_eq!(limit(-3.5, 0.5, 0.125, Some(2.0), 0.0, 0.0), -5.375);
        assert_eq!(limit(4.5, 0.5, 0.125, Some(2.0), 0.0, 0.0), 2.625);
        assert_eq!(limit(4.5, 0.5, 0.125, Some(2.0), 3.0, 0.0), 0.625);
    }
}
