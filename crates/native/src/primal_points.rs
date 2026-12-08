//! Deterministic root starts and sampled rounding with checked propagation.
use crate::{Budget, NativeOptions, local_mip::Rng, oriented, propagate};
use lp_ip_craft::{Bounds, Model, Tolerances, check};

pub(crate) fn disable_in_child(settings: &mut NativeOptions) {
    settings.stage6_primal_portfolio = false;
    settings.sweep_neighborhood_repair = false;
    settings.root_incumbent_improvement = false;
    // These allowances belong to the main solve. Repeating them in each
    // component or sub-MIP would reuse the parent clock.
    settings.feasibility_jump &= !settings.feasibility_jump_sweep;
    settings.feasibility_jump_sweep = false;
    settings.preroot_trivial_points = false;
    settings.root_random_rounds = 0;
}

pub(crate) fn checked(
    model: &Model,
    original: &Model,
    point: &[f64],
    tolerances: &Tolerances,
) -> Option<f64> {
    let reduced = check::evaluate(model, point, tolerances).ok()?;
    if !reduced.feasible_candidate {
        return None;
    }
    if std::ptr::eq(model, original) {
        return Some(reduced.objective);
    }
    let source = check::evaluate(original, point, tolerances).ok()?;
    source.feasible_candidate.then_some(source.objective)
}

fn integer_box(model: &Model, bounds: &Bounds, j: usize) -> (f64, f64) {
    let (lo, hi) = (bounds.lower[j], bounds.upper[j]);
    if model.kinds()[j].is_integral() {
        (lo.ceil(), hi.floor())
    } else {
        (lo, hi)
    }
}

fn lock_point(model: &Model, budget: &Budget<'_>) -> Option<Vec<f64>> {
    let matrix = model.matrix();
    let bounds = model.variables();
    let mut locks = vec![[0u32; 2]; model.n()];
    for i in 0..model.m() {
        if budget.stop().is_some() {
            return None;
        }
        let finite = [
            model.rows().lower[i].is_finite(),
            model.rows().upper[i].is_finite(),
        ];
        for k in matrix.pattern.indptr[i]..matrix.pattern.indptr[i + 1] {
            let c = matrix.values[k];
            if c != 0. {
                let j = matrix.pattern.indices[k];
                let sign = usize::from(c < 0.);
                locks[j][0] += u32::from(finite[sign]);
                locks[j][1] += u32::from(finite[1 - sign]);
            }
        }
    }
    locks
        .into_iter()
        .enumerate()
        .map(|(j, [down, up])| {
            let (lo, hi) = integer_box(model, bounds, j);
            if lo > hi {
                return None;
            }
            let value = if up < down || (up == down && oriented(model, model.objective()[j]) < 0.) {
                hi
            } else {
                lo
            };
            Some(if value.is_finite() {
                value
            } else {
                0.0_f64.clamp(lo, hi)
            })
        })
        .collect()
}

pub(crate) struct Trivial {
    pub point: Option<Vec<f64>>,
    pub attempts: u64,
    pub source: &'static str,
    pub first_checked_at: Option<f64>,
}

pub(crate) fn trivial(
    model: &Model,
    original: &Model,
    tolerances: &Tolerances,
    budget: &Budget<'_>,
) -> Trivial {
    let mut result = Trivial {
        point: None,
        attempts: 0,
        source: "",
        first_checked_at: None,
    };
    let mut best = f64::INFINITY;
    let bounds = model.variables();
    for source in ["zero", "lower", "upper", "locks"] {
        if budget.stop().is_some() {
            break;
        }
        let point: Option<Vec<f64>> = match source {
            "zero" => Some(vec![0.; model.n()]),
            "locks" => lock_point(model, budget),
            _ => (0..model.n())
                .map(|j| {
                    let (lo, hi) = integer_box(model, bounds, j);
                    let value = if source == "lower" { lo } else { hi };
                    (lo <= hi && value.is_finite()).then_some(value)
                })
                .collect(),
        };
        if let Some(point) = point {
            result.attempts += 1;
            if let Some(objective) = checked(model, original, &point, tolerances) {
                result
                    .first_checked_at
                    .get_or_insert_with(|| budget.start.elapsed().as_secs_f64());
                let objective = oriented(original, objective);
                if objective < best {
                    best = objective;
                    result.source = source;
                    result.point = Some(point);
                }
            }
        }
    }
    result
}

pub(crate) fn randomized_rounding(
    model: &Model,
    original: &Model,
    bounds: &Bounds,
    seed: &[f64],
    tolerances: &Tolerances,
    budget: &Budget<'_>,
    trials: usize,
) -> (Option<Vec<f64>>, usize) {
    let mut settings = budget.settings.clone();
    let span = settings
        .time_limit_seconds
        .map_or(0.25, |s| (s * 0.005).min(0.25));
    let end = budget.start.elapsed().as_secs_f64() + span;
    settings.time_limit_seconds = Some(settings.time_limit_seconds.map_or(end, |s| s.min(end)));
    let local = Budget {
        settings: &settings,
        ..*budget
    };
    let mut rng = Rng(0x6162db9e);
    let mut attempts = 0;
    'trial: for _ in 0..trials {
        if local.stop().is_some() {
            break;
        }
        attempts += 1;
        let mut domain = propagate::Domain::new(model, true, tolerances.feasibility);
        let mut box_ = bounds.clone();
        let mut changed: Vec<_> = (0..model.n())
            .filter(|&j| {
                box_.lower[j] != model.variables().lower[j]
                    || box_.upper[j] != model.variables().upper[j]
            })
            .collect();
        if !domain.apply(&mut box_, &mut changed, &local) {
            break;
        }
        let start = rng.index(model.n().max(1));
        for offset in 0..model.n() {
            if local.stop().is_some() {
                break 'trial;
            }
            let j = (start + offset) % model.n();
            if !model.kinds()[j].is_integral() || box_.lower[j] == box_.upper[j] {
                continue;
            }
            let (lo, hi) = integer_box(model, &box_, j);
            if lo > hi {
                continue 'trial;
            }
            let anchor = seed[j].clamp(lo, hi);
            let probability = (anchor - anchor.floor()) * f64::from(1 << 24);
            let value = if (rng.index(1 << 24) as f64) < probability {
                anchor.ceil()
            } else {
                anchor.floor()
            };
            if !value.is_finite() {
                continue 'trial;
            }
            box_.lower[j] = value;
            box_.upper[j] = value;
            changed.clear();
            changed.push(j);
            if !domain.apply(&mut box_, &mut changed, &local) {
                continue 'trial;
            }
        }
        let point: Vec<_> = seed
            .iter()
            .enumerate()
            .map(|(j, &value)| value.max(box_.lower[j]).min(box_.upper[j]))
            .collect();
        if local.stop().is_none() && checked(model, original, &point, tolerances).is_some() {
            return (Some(point), attempts);
        }
    }
    (None, attempts)
}

#[cfg(test)]
mod tests {
    use super::*;
    use lp_ip_craft::{CancellationToken, CsrMatrix, ModelData, Sense, VariableKind};
    use std::time::Instant;

    fn model(rows: Bounds, coefficients: &[f64]) -> Model {
        Model::new(ModelData {
            sense: Sense::Minimize,
            objective: vec![1., 1.],
            objective_offset: 0.,
            variables: Bounds::new(vec![0.; 2], vec![1.; 2]),
            kinds: vec![VariableKind::Binary; 2],
            matrix: CsrMatrix::from_dense(rows.lower.len(), 2, coefficients).unwrap(),
            rows,
        })
        .unwrap()
    }

    #[test]
    fn lock_directed_start_passes_both_models() {
        let m = model(
            Bounds::new(vec![1., f64::NEG_INFINITY], vec![f64::INFINITY, 0.]),
            &[1., 0., 0., 1.],
        );
        let original = model(Bounds::fixed(vec![0., 1.]), &[1., 0., 0., 1.]);
        let settings = NativeOptions::default();
        let cancel = CancellationToken::default();
        let budget = Budget {
            start: Instant::now(),
            settings: &settings,
            cancel: &cancel,
            pivots: 0,
        };
        let tolerances = Tolerances::default();
        let start = trivial(&m, &m, &tolerances, &budget);
        assert_eq!(start.point, Some(vec![1., 0.]));
        assert_eq!(start.source, "locks");
        assert_eq!(start.attempts, 4);
        assert!(trivial(&m, &original, &tolerances, &budget).point.is_none());
    }

    #[test]
    fn root_rounding_propagates_instead_of_rounding_both_columns_up() {
        let m = model(Bounds::fixed(vec![1.]), &[1., 1.]);
        let settings = NativeOptions::default();
        let cancel = CancellationToken::default();
        let budget = Budget {
            start: Instant::now(),
            settings: &settings,
            cancel: &cancel,
            pivots: 0,
        };
        let tolerances = Tolerances::default();
        let (point, attempts) =
            randomized_rounding(&m, &m, m.variables(), &[0.6, 0.6], &tolerances, &budget, 1);
        assert_eq!(attempts, 1);
        let point = point.unwrap();
        assert_eq!(point.iter().sum::<f64>(), 1.);
        assert!(checked(&m, &m, &point, &tolerances).is_some());
    }
}
