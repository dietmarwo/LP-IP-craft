//! Bounded binary root heuristic with reversible exact propagation.
use crate::{Budget, cliques, propagate};
use lp_ip_craft::{Bounds, Model, Tolerances, check};

#[derive(Default)]
pub(crate) struct Stats {
    pub trials: u64,
    pub backtracks: u64,
    pub terms: u64,
}

struct Decision {
    position: usize,
    trail: usize,
    alternative: Option<f64>,
}

pub(crate) fn search(
    model: &Model,
    original: &Model,
    bounds: &Bounds,
    guidance: &[f64],
    tolerances: &Tolerances,
    budget: &Budget<'_>,
    cliques: Option<&cliques::Table>,
) -> (Option<Vec<f64>>, Stats) {
    let mut stats = Stats::default();
    let effort = budget.settings.fix_propagate_effort;
    let setup = model.nnz().saturating_add(model.n().saturating_mul(2)) as u64;
    if setup >= effort
        || !model.kinds().iter().all(|kind| kind.is_integral())
        || !model
            .variables()
            .lower
            .iter()
            .zip(&model.variables().upper)
            .all(|(&l, &u)| (l == 0. || l == 1.) && (u == 0. || u == 1.))
    {
        return (None, stats);
    }
    let mut local_settings = budget.settings.clone();
    let local_end = budget.start.elapsed().as_secs_f64() + 0.5;
    local_settings.time_limit_seconds = Some(
        local_settings
            .time_limit_seconds
            .map_or(local_end, |whole| whole.min(local_end)),
    );
    let local = Budget {
        settings: &local_settings,
        ..*budget
    };

    let mut box_bounds = bounds.clone();
    let mut domain = propagate::Domain::new(model, true, tolerances.feasibility);
    domain.enable_statistics();
    let propagate =
        |domain: &mut propagate::Domain, bounds: &mut Bounds, changed: &mut Vec<usize>| {
            if !domain.apply(bounds, changed, &local) {
                return false;
            }
            if let Some(table) = cliques {
                let count = changed.len();
                return table.propagate(bounds, changed, &local)
                    && (changed.len() == count || domain.apply(bounds, changed, &local));
            }
            true
        };
    let mut changed: Vec<_> = (0..model.n())
        .filter(|&j| {
            bounds.lower[j] != model.variables().lower[j]
                || bounds.upper[j] != model.variables().upper[j]
        })
        .collect();
    if !propagate(&mut domain, &mut box_bounds, &mut changed) {
        return (None, stats);
    }
    let mut order: Vec<_> = (0..model.n())
        .filter(|&j| box_bounds.lower[j] != box_bounds.upper[j])
        .collect();
    order.sort_unstable_by(|&a, &b| {
        (guidance[b] - 0.5)
            .abs()
            .total_cmp(&(guidance[a] - 0.5).abs())
            .then_with(|| a.cmp(&b))
    });

    let mut trail = Vec::new();
    let mut decisions = Vec::new();
    let mut cursor = 0;
    let mut feasible = true;
    loop {
        let work = domain.statistics().unwrap();
        stats.terms = work.terms_examined;
        if setup
            .saturating_add(stats.terms)
            .saturating_add(work.rows_dequeued)
            .saturating_add(stats.trials)
            >= effort
            || local.stop().is_some()
        {
            return (None, stats);
        }
        let mut next = None;
        if feasible {
            while cursor < order.len()
                && box_bounds.lower[order[cursor]] == box_bounds.upper[order[cursor]]
            {
                cursor += 1;
            }
            if let Some(&column) = order.get(cursor) {
                let value = f64::from(guidance[column] >= 0.5);
                decisions.push(Decision {
                    position: cursor,
                    trail: trail.len(),
                    alternative: Some(1. - value),
                });
                next = Some((column, value));
            } else {
                let point = &box_bounds.lower;
                let checked = |m: &Model| {
                    check::evaluate(m, point, tolerances).is_ok_and(|x| x.feasible_candidate)
                };
                if checked(model) && checked(original) {
                    return (Some(point.clone()), stats);
                }
            }
        }
        while next.is_none() {
            let Some(decision) = decisions.last_mut() else {
                return (None, stats);
            };
            if stats.backtracks >= budget.settings.fix_propagate_backtracks {
                return (None, stats);
            }
            stats.backtracks += 1;
            let changed = &trail[decision.trail..];
            for &j in changed {
                // Propagation can only move a free binary to one endpoint.
                box_bounds.lower[j] = 0.;
                box_bounds.upper[j] = 1.;
            }
            domain.reset(&box_bounds, changed);
            trail.truncate(decision.trail);
            cursor = decision.position;
            if let Some(value) = decision.alternative.take() {
                next = Some((order[cursor], value));
            } else {
                decisions.pop();
            }
        }
        let (column, value) = next.unwrap();
        stats.trials += 1;
        box_bounds.lower[column] = value;
        box_bounds.upper[column] = value;
        changed.clear();
        changed.push(column);
        feasible = propagate(&mut domain, &mut box_bounds, &mut changed);
        trail.extend_from_slice(&changed);
        cursor += 1;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::NativeOptions;
    use lp_ip_craft::{CancellationToken, CsrMatrix, ModelData, Sense, VariableKind};
    use std::time::Instant;

    fn binary(rows: &[f64], lower: Vec<f64>, upper: Vec<f64>) -> Model {
        Model::new(ModelData {
            objective: vec![1.; 3],
            objective_offset: 0.,
            sense: Sense::Minimize,
            variables: Bounds::new(vec![0.; 3], vec![1.; 3]),
            rows: Bounds::new(lower.clone(), upper),
            matrix: CsrMatrix::from_dense(lower.len(), 3, rows).unwrap(),
            kinds: vec![VariableKind::Binary; 3],
        })
        .unwrap()
    }

    fn check_with(model: &Model, original: &Model) -> (Option<Vec<f64>>, Stats) {
        let options = NativeOptions {
            fix_propagate_effort: 50_000,
            ..NativeOptions::default()
        };
        search(
            model,
            original,
            model.variables(),
            &[0.1, 0.99, 0.2],
            &Tolerances::default(),
            &Budget {
                start: Instant::now(),
                settings: &options,
                cancel: &CancellationToken::default(),
                pivots: 0,
            },
            None,
        )
    }

    #[test]
    fn failed_trial_is_reversed_before_trying_the_other_value() {
        let model = binary(
            &[1., 1., 0., 0., 1., 1., 1., 0., 1.],
            vec![1., 1., 1.],
            vec![1., 1., f64::INFINITY],
        );
        let (candidate, stats) = check_with(&model, &model);
        assert_eq!(candidate, Some(vec![1., 0., 1.]));
        assert!(stats.backtracks > 0);
    }

    #[test]
    fn leaf_requires_an_original_model_check() {
        let model = binary(&[1., 1., 0., 0., 1., 1.], vec![1., 1.], vec![1., 1.]);
        let original = binary(
            &[1., 1., 0., 0., 1., 1., 1., 0., 1.],
            vec![1., 1., 1.],
            vec![1., 1., f64::INFINITY],
        );
        let (candidate, stats) = check_with(&model, &original);
        assert_eq!(candidate, Some(vec![1., 0., 1.]));
        assert!(stats.backtracks > 0);
    }

    #[test]
    fn reversible_search_matches_exhaustive_binary_oracle() {
        let mut state = 8755_u32;
        let mut next = |modulus| {
            state ^= state << 13;
            state ^= state >> 17;
            state ^= state << 5;
            (state % modulus) as i32
        };
        let mut feasible = 0;
        for trial in 0..256 {
            let coefficients: Vec<_> = (0..12).map(|_| next(7) - 3).collect();
            let width: Vec<_> = (0..4).map(|_| next(5)).collect();
            let lower: Vec<_> = if trial % 2 == 0 {
                let feasible_mask = next(8);
                coefficients
                    .chunks_exact(3)
                    .zip(&width)
                    .map(|(row, &w)| {
                        (0..3)
                            .map(|j| row[j] * (feasible_mask >> j & 1))
                            .sum::<i32>()
                            - next(w as u32 + 1)
                    })
                    .collect()
            } else {
                (0..4).map(|_| next(7) - 4).collect()
            };
            let upper: Vec<_> = lower.iter().zip(width).map(|(a, w)| a + w).collect();
            let floats = |values: &[i32]| values.iter().copied().map(f64::from).collect::<Vec<_>>();
            let model = binary(&floats(&coefficients), floats(&lower), floats(&upper));
            let accepts = |mask: i32| {
                coefficients.chunks_exact(3).enumerate().all(|(i, row)| {
                    let value = (0..3).map(|j| row[j] * (mask >> j & 1)).sum::<i32>();
                    (lower[i]..=upper[i]).contains(&value)
                })
            };
            let (candidate, _) = check_with(&model, &model);
            let expected = (0..8).any(accepts);
            assert_eq!(candidate.is_some(), expected);
            if let Some(point) = candidate {
                let mask = point.iter().enumerate().fold(0, |mask, (j, &value)| {
                    assert!(value == 0. || value == 1.);
                    mask | ((value as i32) << j)
                });
                assert!(accepts(mask));
            }
            feasible += usize::from(expected);
        }
        assert!((25..230).contains(&feasible));
    }
}
