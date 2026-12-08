//! Global bound certificates from propagated prefixes of opposite-face exclusions.
use crate::{Budget, incumbent, mixed, oriented, presolve, propagate, root};
use lp_ip_craft::{Duals, Model, Options, PreparedDualBound, Result, VariableKind};

const MAX_TESTS: usize = 4096;
const MAX_STEPS: usize = 32;
const MAX_TERMS: u64 = 2_000_000;

struct Restriction {
    column: usize,
    upper: bool,
    value: f64,
    threshold: f64,
}

pub(crate) struct Proof {
    pub oriented_bound: f64,
    pub assumptions: usize,
    pub last_column: usize,
    pub last_value: f64,
}

/// Each threshold is a conservative dual bound on the opposite interval.
/// Every solution strictly below the smallest threshold in a prefix must
/// satisfy all its restrictions. A row contradiction under the prefix
/// therefore excludes the entire strict objective region.
pub(crate) fn prove(
    model: &Model,
    point: &[f64],
    duals: &Duals,
    options: &Options,
    budget: &Budget<'_>,
) -> Result<Option<Proof>> {
    let bounded = canonical_local_slacks(model, budget)?;
    let model = bounded.as_ref().unwrap_or(model);
    let bounds = model.variables();
    let mut prepared = PreparedDualBound::new(model, bounds, &duals.row_duals)?;
    let mut exclusions = Vec::new();
    let mut tests = 0;
    for (j, &value) in point.iter().enumerate() {
        if tests >= MAX_TESTS || budget.stop().is_some() {
            break;
        }
        if !model.kinds()[j].is_integral() {
            continue;
        }
        let lo = bounds.lower[j].ceil();
        let hi = bounds.upper[j].floor();
        let rc = oriented(model, duals.reduced_costs[j]);
        let upper = rc > budget.settings.dual_tolerance
            && (value - lo).abs() <= options.tolerances.integrality;
        let lower = rc < -budget.settings.dual_tolerance
            && (value - hi).abs() <= options.tolerances.integrality;
        if lo >= hi || !(upper || lower) {
            continue;
        }
        let at = if upper { lo } else { hi };
        if !at.is_finite() || at.abs() > (1_u64 << 51) as f64 {
            continue;
        }
        for step in 0..MAX_STEPS.min(MAX_TESTS - tests) {
            let value = if upper {
                at + step as f64
            } else {
                at - step as f64
            };
            if value <= lo && !upper || value >= hi && upper {
                break;
            }
            if upper {
                prepared.set_bound(j, value + 1., bounds.upper[j])?;
            } else {
                prepared.set_bound(j, bounds.lower[j], value - 1.)?;
            }
            tests += 1;
            if let Some(bound) = prepared.bound().bound {
                exclusions.push(Restriction {
                    column: j,
                    upper,
                    value,
                    threshold: oriented(model, bound),
                });
            }
        }
        prepared.set_bound(j, bounds.lower[j], bounds.upper[j])?;
    }
    exclusions.sort_unstable_by(|a, b| {
        b.threshold
            .total_cmp(&a.threshold)
            .then(a.column.cmp(&b.column))
            .then(a.value.total_cmp(&b.value))
    });
    Ok(conflict(model, &exclusions, options, budget))
}

fn conflict(
    model: &Model,
    exclusions: &[Restriction],
    options: &Options,
    budget: &Budget<'_>,
) -> Option<Proof> {
    if exclusions.is_empty() || budget.stop().is_some() {
        return None;
    }
    let mut local = model.variables().clone();
    let mut exact = propagate::Domain::new(model, true, options.tolerances.feasibility);
    exact.enable_statistics();
    let mut mixed = mixed::Domain::new(model, true, options.tolerances.feasibility);
    let mut changed = Vec::new();
    let mut assumptions = 0;
    for &Restriction {
        column: j,
        upper,
        value,
        threshold,
    } in exclusions
    {
        let work = exact.statistics().unwrap();
        if budget.stop().is_some()
            || work.terms_examined + work.rows_dequeued + mixed.stats.terms >= MAX_TERMS
        {
            break;
        }
        let endpoint = if upper {
            &mut local.upper[j]
        } else {
            &mut local.lower[j]
        };
        if (upper && *endpoint <= value) || (!upper && *endpoint >= value) {
            continue;
        }
        *endpoint = value;
        assumptions += 1;
        let proof = || Proof {
            oriented_bound: threshold,
            assumptions,
            last_column: j,
            last_value: value,
        };
        if local.lower[j] > local.upper[j] {
            return Some(proof());
        }
        changed.clear();
        changed.push(j);
        for _ in 0..4 {
            let previous = changed.len();
            if !exact.apply(&mut local, &mut changed, budget)
                || !mixed.apply(model, &mut local, &mut changed, budget)
            {
                return Some(proof());
            }
            if changed.len() == previous {
                break;
            }
        }
    }
    None
}

/// A single upper row with a negative slack coefficient remains feasible
/// after lowering its slack to the maximum needed over the other columns'
/// box. The oriented cost is nonnegative, so an optimum remains in the box.
fn canonical_local_slacks(model: &Model, budget: &Budget<'_>) -> Result<Option<Model>> {
    if !presolve::supported_arithmetic() {
        return Ok(None);
    }
    let a = model.matrix();
    let bounds = model.variables();
    let mut count = vec![0_u32; model.n()];
    for (&j, &c) in a.pattern.indices.iter().zip(&a.values) {
        if c != 0. {
            count[j] = count[j].saturating_add(1);
        }
    }
    let mut data = None;
    for i in 0..model.m() {
        if budget.stop().is_some() {
            return Ok(None);
        }
        let rhs = model.rows().upper[i];
        if model.rows().lower[i].is_finite() || !rhs.is_finite() {
            continue;
        }
        let terms = || a.pattern.indptr[i]..a.pattern.indptr[i + 1];
        for k in terms() {
            let (j, c) = (a.pattern.indices[k], a.values[k]);
            if count[j] != 1
                || c >= 0.
                || !bounds.lower[j].is_finite()
                || oriented(model, model.objective()[j]) < 0.
            {
                continue;
            }
            let integral = !model.kinds()[j].is_integral()
                && c == -1.
                && rhs.fract() == 0.
                && bounds.lower[j].fract() == 0.
                && terms().all(|p| {
                    p == k
                        || a.values[p] == 0.
                        || (model.kinds()[a.pattern.indices[p]].is_integral()
                            && a.values[p].fract() == 0.)
                });
            // The slack can take max(lower, integer activity - rhs), which
            // is an integer no larger than any feasible value of the slack.
            // The other entries are integral in the source model, so these
            // canonical replacements do not depend on each other.
            if integral {
                data.get_or_insert_with(|| model.data().clone()).kinds[j] = VariableKind::Integer;
            }
            if bounds.upper[j].is_finite() {
                continue;
            }
            let others = terms().filter(|&p| p != k && a.values[p] != 0.).map(|p| {
                let (col, coef) = (a.pattern.indices[p], a.values[p]);
                let endpoint = if coef > 0. {
                    bounds.upper[col]
                } else {
                    bounds.lower[col]
                };
                (coef, endpoint)
            });
            let Some((_, worst)) = incumbent::dot(others, 0.) else {
                continue;
            };
            let Some((need, _)) = incumbent::add(rhs, -worst) else {
                continue;
            };
            let Some(cap) = root::quotient(c, need, false) else {
                continue;
            };
            let cap = if integral || model.kinds()[j].is_integral() {
                cap.ceil()
            } else {
                cap
            };
            if cap.is_finite() {
                let data = data.get_or_insert_with(|| model.data().clone());
                data.variables.upper[j] = bounds.lower[j].max(cap);
            }
        }
    }
    data.map(Model::new).transpose()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{CancellationToken, Instant, NativeOptions};
    use lp_ip_craft::{Bounds, CsrMatrix, ModelData, Sense};

    #[test]
    fn conflict_bound_uses_the_global_opposite_face_in_both_senses() {
        for (sense, direction) in [(Sense::Minimize, 1.), (Sense::Maximize, -1.)] {
            let model = Model::new(ModelData {
                sense,
                objective: vec![0., 0., direction * 3.],
                objective_offset: 5.,
                variables: Bounds::new(vec![0.; 3], vec![1.; 3]),
                rows: Bounds::new(vec![1.], vec![1.]),
                matrix: CsrMatrix::from_dense(1, 3, &[2., -2., 1.]).unwrap(),
                kinds: vec![VariableKind::Binary; 3],
            })
            .unwrap();
            let settings = NativeOptions::default();
            let cancel = CancellationToken::default();
            let budget = Budget {
                start: Instant::now(),
                settings: &settings,
                cancel: &cancel,
                pivots: 0,
            };
            let proof = prove(
                &model,
                &[0.5, 0., 0.],
                &Duals {
                    row_duals: vec![0.],
                    reduced_costs: vec![0., 0., direction * 3.],
                },
                &Options::default(),
                &budget,
            )
            .unwrap()
            .unwrap();
            assert_eq!(proof.assumptions, 1);
            assert_eq!(proof.last_column, 2);
            assert_eq!(proof.last_value, 0.);
            let feasible = direction * (model.objective_offset() + model.objective()[2]);
            assert!(proof.oriented_bound <= feasible && feasible - proof.oriented_bound < 1e-12);
        }
    }

    #[test]
    fn canonical_slack_requires_integral_peers_rhs_and_its_lower_bound() {
        let settings = NativeOptions::default();
        let budget = Budget {
            start: Instant::now(),
            settings: &settings,
            cancel: &CancellationToken::default(),
            pivots: 0,
        };
        let original = ModelData {
            sense: Sense::Minimize,
            objective: vec![1., 1., 0.],
            objective_offset: 0.,
            variables: Bounds::new(vec![0.; 3], vec![f64::INFINITY, f64::INFINITY, 1.]),
            rows: Bounds::new(vec![f64::NEG_INFINITY], vec![0.]),
            matrix: CsrMatrix::from_dense(1, 3, &[-1., -1., 2.]).unwrap(),
            kinds: vec![
                VariableKind::Continuous,
                VariableKind::Continuous,
                VariableKind::Binary,
            ],
        };
        let both_continuous = Model::new(original.clone()).unwrap();
        let bounded = canonical_local_slacks(&both_continuous, &budget)
            .unwrap()
            .unwrap();
        assert_eq!(bounded.kinds(), both_continuous.kinds());
        assert_eq!(bounded.variables().upper, [2., 2., 1.]);

        let mut sole = original;
        sole.matrix = CsrMatrix::from_dense(1, 3, &[-1., 0., 2.]).unwrap();
        let exact = canonical_local_slacks(&Model::new(sole.clone()).unwrap(), &budget)
            .unwrap()
            .unwrap();
        assert_eq!(exact.kinds()[0], VariableKind::Integer);
        sole.variables.lower[0] = 0.5;
        let fractional = canonical_local_slacks(&Model::new(sole.clone()).unwrap(), &budget)
            .unwrap()
            .unwrap();
        assert_eq!(fractional.kinds()[0], VariableKind::Continuous);
        sole.variables.lower[0] = 0.;
        sole.rows.upper[0] = 0.5;
        let fractional = canonical_local_slacks(&Model::new(sole).unwrap(), &budget)
            .unwrap()
            .unwrap();
        assert_eq!(fractional.kinds()[0], VariableKind::Continuous);
    }
}
