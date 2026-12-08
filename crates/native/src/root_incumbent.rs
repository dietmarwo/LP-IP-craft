//! Incumbent-conditioned root relaxations in the original objective coordinates.
use crate::*;

#[derive(Default)]
struct Work {
    bounds: Vec<String>,
    restarts: usize,
    folded: u64,
    solves: usize,
    cold_retries: usize,
    presolve_passes: usize,
    presolve_seconds: f64,
    neighborhoods: u64,
    neighborhood_nodes: u64,
    neighborhood_pivots: u64,
}

impl Work {
    fn finish(&self, report: &mut BackendReport, bound: Option<f64>, stop: &str, pivots: u64) {
        report
            .effective_options
            .retain(|(key, _)| !key.starts_with("diagnostics.root_incumbent_"));
        for (key, value) in [
            ("rounds", format!("[{}]", self.bounds.join(","))),
            ("bound", number(bound)),
            ("stop", stop.to_string()),
            ("pivots", pivots.to_string()),
            ("solves", self.solves.to_string()),
            ("restarts", self.restarts.to_string()),
            ("rows_folded", self.folded.to_string()),
            ("cold_retries", self.cold_retries.to_string()),
            ("presolve_passes", self.presolve_passes.to_string()),
            ("presolve_seconds", self.presolve_seconds.to_string()),
            ("neighborhoods", self.neighborhoods.to_string()),
            ("neighborhood_nodes", self.neighborhood_nodes.to_string()),
            ("neighborhood_pivots", self.neighborhood_pivots.to_string()),
        ] {
            report
                .effective_options
                .push((format!("diagnostics.root_incumbent_{key}"), value));
        }
    }
}

/// Original-coordinate dual snapshots survive a later incumbent admission.
#[derive(Default)]
pub(crate) struct State {
    retained: root_fix::RootDeductions,
    work: Work,
    bound: Option<f64>,
    attempts: usize,
    rounds: usize,
    pivots: u64,
}

fn number(value: Option<f64>) -> String {
    value
        .filter(|v| v.is_finite())
        .map_or_else(|| "null".into(), |v| v.to_string())
}

fn new_lp(working: &Model, options: &Options, budget: &Budget<'_>) -> Result<Lp> {
    Lp::new(
        working,
        &presolve::active_rows(working, working.variables(), budget.settings.presolve),
        &presolve::kept_columns(working, working.variables(), budget.settings),
        controls(working, options, budget.settings),
    )
}

fn fixed(model: &Model, bounds: &Bounds) -> usize {
    model
        .kinds()
        .iter()
        .enumerate()
        .filter(|&(j, k)| k.is_integral() && bounds.lower[j] == bounds.upper[j])
        .count()
}

/// A single objective carrier can be rounded in the improving direction
/// when all lower limits in that direction are integers after other integer
/// columns are fixed. Rows that only limit movement in the other direction
/// remain feasible. This gives every original point a no-worse representative
/// with the same values on the other columns.
pub(crate) fn integral_carrier(model: &Model) -> Option<usize> {
    let mut costs = model
        .objective()
        .iter()
        .enumerate()
        .filter(|&(_, c)| *c != 0.);
    let (j, &cost) = costs.next()?;
    if costs.next().is_some() || model.kinds()[j].is_integral() || cost.abs() != 1. {
        return None;
    }
    let down = oriented(model, cost) > 0.;
    let stop = if down {
        model.variables().lower[j]
    } else {
        model.variables().upper[j]
    };
    if stop.is_finite() && stop.fract() != 0. {
        return None;
    }
    let matrix = model.matrix();
    for i in 0..model.m() {
        let range = matrix.pattern.indptr[i]..matrix.pattern.indptr[i + 1];
        let Some(k) = range.clone().find(|&k| matrix.pattern.indices[k] == j) else {
            continue;
        };
        let coefficient = matrix.values[k];
        if coefficient == 0. {
            continue;
        }
        let side = if down == (coefficient > 0.) {
            model.rows().lower[i]
        } else {
            model.rows().upper[i]
        };
        if !side.is_finite() {
            continue;
        }
        let exact_ratio = |v: f64| {
            let ratio = v / coefficient;
            ratio.fract() == 0. && root::exact_product(coefficient, ratio, v)
        };
        if !exact_ratio(side)
            || range.filter(|&r| r != k).any(|r| {
                let value = matrix.values[r];
                value != 0.
                    && (!model.kinds()[matrix.pattern.indices[r]].is_integral()
                        || !exact_ratio(value))
            })
        {
            return None;
        }
    }
    Some(j)
}

fn checked_upper(
    model: &Model,
    carrier: Option<usize>,
    options: &Options,
    result: &mut SolveResult,
    pool: &mut Incumbents<'_, '_>,
    budget: &Budget<'_>,
) -> Result<f64> {
    let seed = result.candidate.as_ref();
    let mut upper = seed
        .into_iter()
        .chain(pool.certified.as_ref().map(|(point, _)| point))
        .filter_map(|point| incumbent::upper(model, point))
        .reduce(f64::min)
        .unwrap_or(f64::INFINITY);
    if let Some((j, seed)) = carrier.zip(seed) {
        let value = seed[j].round();
        if value != seed[j] && (value - seed[j]).abs() <= options.tolerances.feasibility {
            let mut point = seed.clone();
            point[j] = value;
            if let Some(proof) = incumbent::upper(model, &point) {
                upper = upper.min(proof);
                consider(
                    model,
                    point,
                    options,
                    result,
                    pool,
                    "root_incumbent_carrier",
                )?;
            }
        }
    }
    if !upper.is_finite() && budget.settings.rational_certification {
        if let Some(seed) = result.candidate.as_ref() {
            if let Some(witness) = witness::upper(model, seed, budget, witness::ATTEMPT_WORK).0 {
                upper = witness.upper;
                accept_witness(
                    model,
                    options,
                    result,
                    pool,
                    witness,
                    budget.pivots,
                    "root_incumbent",
                )?;
            }
        }
    }
    Ok(upper)
}

fn checked_solve(
    lp: &mut Lp,
    model: &Model,
    options: &Options,
    budget: &mut Budget<'_>,
    cold: bool,
) -> Status {
    let status = lp.solve(budget, cold).unwrap_or(Status::NumericalFailure);
    if status != Status::Optimal
        || accepted(
            model,
            model.variables(),
            &lp.point(),
            &lp.duals(model),
            options,
            budget.settings,
        )
    {
        status
    } else {
        Status::NumericalFailure
    }
}

fn refresh_cutoff(
    model: &Model,
    canonical: Option<&Model>,
    upper: f64,
    options: &Options,
) -> Option<f64> {
    let cutoff = if let Some(integer) = canonical {
        root_fix::improving_cutoff(integer, upper, true)
    } else {
        let margin = cutoff_policy::objective_margin(model, options);
        upper - (8. * margin).max(8. * f64::EPSILON * upper.abs())
    };
    (cutoff.is_finite() && cutoff < upper).then_some(cutoff)
}

fn lift_lattice(canonical: Option<&Model>, bound: f64) -> f64 {
    canonical.map_or(bound, |integer| {
        root_fix::lattice_bound(integer, bound, true)
    })
}

pub(crate) fn run(
    model: &Model,
    options: &Options,
    result: &mut SolveResult,
    pool: &mut Incumbents<'_, '_>,
    budget: &mut Budget<'_>,
    state: &mut State,
) -> Result<Option<f64>> {
    let settings = budget.settings;
    if !model.is_mip()
        || !settings.presolve
        || options.threads != 1
        || settings.tree_threads != 1
        || settings.root_incumbent_rounds == 0
        || !presolve::supported_arithmetic()
        || budget.stop().is_some()
        || settings
            .node_limit
            .is_some_and(|limit| result.nodes >= limit)
        || state.attempts >= 2
        || state.rounds >= settings.root_incumbent_rounds
    {
        return Ok(state.bound);
    }
    let State {
        retained,
        work,
        bound: prior_bound,
        attempts,
        rounds,
        pivots,
    } = state;
    let invocation = *attempts;
    *attempts += 1;
    let mut root_budget_settings = settings.clone();
    let phase_pivots = (model.nnz() as u64)
        .saturating_mul(2)
        .clamp(10_000, 250_000);
    let first_pivot = budget.pivots;
    let end = first_pivot.saturating_add(phase_pivots.saturating_sub(*pivots));
    root_budget_settings.iteration_limit =
        Some(settings.iteration_limit.map_or(end, |p| p.min(end)));
    let mut root_budget = Budget {
        settings: &root_budget_settings,
        ..*budget
    };
    let carrier = integral_carrier(model);
    let mut upper = checked_upper(model, carrier, options, result, pool, &root_budget)?;
    let active_carrier = carrier.filter(|_| {
        settings.presolve
            && settings.root_incumbent_restart
            && settings.root_incumbent_presolve_rule
    });
    let canonical = active_carrier
        .map(|j| {
            let mut data = model.data().clone();
            data.kinds[j] = lp_ip_craft::VariableKind::Integer;
            Model::new(data)
        })
        .transpose()?;
    let mut cutoff = refresh_cutoff(model, canonical.as_ref(), upper, options);
    let mut original_bound = *prior_bound;
    let mut working = model.clone();
    let mut lp = match new_lp(&working, options, &root_budget) {
        Ok(lp) => lp,
        Err(_) => {
            work.finish(
                &mut result.backend,
                original_bound.map(|b| oriented(model, b)),
                "lp_setup",
                *pivots,
            );
            return Ok(original_bound);
        }
    };
    let mut rebuilt = false;
    let mut updated = false;
    let mut inherited_cutoff = None;
    let mut restart_fixed = fixed(model, model.variables());
    let integer_columns = model
        .kinds()
        .iter()
        .filter(|kind| kind.is_integral())
        .count();
    let mut implication_links = settings
        .mip_implications
        .then(|| mip_presolve::implications(model, 0., &root_budget));
    let mut round = 0;
    let stop = loop {
        if root_budget.stop().is_some() {
            break "budget";
        }
        let from = root_budget.pivots;
        let mut status = checked_solve(
            &mut lp,
            &working,
            options,
            &mut root_budget,
            !updated || rebuilt,
        );
        work.solves += 1;
        let warm_status = status;
        let warm_pivots = root_budget.pivots - from;
        let warm_infeasibility_unverified = updated
            && !rebuilt
            && status == Status::Infeasible
            && inherited_cutoff.is_some()
            && !one_sided::infeasible(
                &one_sided::Node {
                    model,
                    bounds: working.variables(),
                    #[cfg(feature = "decision-capture")]
                    index: 0,
                    depth: 0,
                },
                &lp,
                &root_budget,
                None,
            )?;
        if updated
            && !rebuilt
            && (matches!(status, Status::NumericalFailure | Status::Unbounded)
                || warm_infeasibility_unverified)
            && root_budget.stop().is_none()
        {
            lp = match new_lp(&working, options, &root_budget) {
                Ok(lp) => lp,
                Err(_) => break "cold_setup",
            };
            status = checked_solve(&mut lp, &working, options, &mut root_budget, true);
            work.solves += 1;
            work.cold_retries += 1;
            work.bounds.push(format!(
                "{{\"stage\":\"cold_retry\",\"invocation\":{invocation},\"round\":{round},\"warm_status\":\"{}\",\"warm_pivots\":{warm_pivots},\"cold_pivots\":{}}}",
                warm_status.as_str(), root_budget.pivots - from - warm_pivots,
            ));
        }
        let domain = working.variables();
        let stage = if round == 0 {
            "first_lp"
        } else if rebuilt {
            "restart_lp"
        } else {
            "reoptimization"
        };
        let mut promoted = None;
        let mut objective = None;
        let mut restricted = None;
        #[cfg(feature = "decision-capture")]
        decision_capture::write_to("LPIP_ROOT_INCUMBENT_FILE", || {
            let snapshot = if status == Status::Optimal {
                let duals = lp.duals(&working);
                format!(
                    ",\"point\":{},\"row_duals\":{},\"reduced_costs\":{}",
                    decision_capture::floats(&lp.point()),
                    decision_capture::floats(&duals.row_duals),
                    decision_capture::floats(&duals.reduced_costs),
                )
            } else if let Some(prices) = lp.infeasibility_prices(&working) {
                format!(",\"farkas_prices\":{}", decision_capture::floats(&prices))
            } else {
                String::new()
            };
            format!(
                "{{\"event\":\"lp\",\"stage\":\"{stage}\",\"invocation\":{invocation},\"round\":{round},\"status\":\"{}\",\"box\":{}{snapshot}}}",
                status.as_str(),
                decision_capture::boxed(domain),
            )
        });
        if status == Status::Optimal {
            let point = lp.point();
            let duals = lp.duals(&working);
            {
                objective = Some(check::evaluate(model, &point, &options.tolerances)?.objective);
                restricted = retained.observe(
                    model,
                    domain,
                    &point,
                    &duals,
                    inherited_cutoff,
                    &root_budget,
                )?;
                if restricted.is_none() && one_sided::open_sides(model) > 0 {
                    // Shrinking the advice can remove a tiny wrong-sign
                    // residual at an open endpoint. Recheck each candidate
                    // multiplier on the original rows and active box.
                    for weight in [1e-11, 1e-9, 1e-7] {
                        if root_budget.stop().is_some() {
                            break;
                        }
                        let prices: Vec<_> =
                            duals.row_duals.iter().map(|y| (1. - weight) * y).collect();
                        restricted =
                            lp_ip_craft::safe_dual_bound_with_bounds(model, domain, &prices)?
                                .bound
                                .map(|b| oriented(model, b));
                        if restricted.is_some() {
                            #[cfg(feature = "decision-capture")]
                            decision_capture::write_to("LPIP_ROOT_INCUMBENT_FILE", || {
                                format!(
                                    "{{\"event\":\"dual_certificate\",\"invocation\":{invocation},\"round\":{round},\"row_duals\":{}}}",
                                    decision_capture::floats(&prices),
                                )
                            });
                            break;
                        }
                    }
                }
                promoted = match (restricted, inherited_cutoff) {
                    (Some(bound), Some(scope)) => root_fix::cutoff_bound(bound, scope, upper),
                    (bound, None) => bound,
                    _ => None,
                };
                if invocation == 0 && round == 0 && settings.root_reduced_cost_conflicts {
                    if let Some(proof) =
                        root_rc_conflict::prove(model, &point, &duals, options, &root_budget)?
                    {
                        original_bound = Some(
                            original_bound
                                .map_or(proof.oriented_bound, |b| b.max(proof.oriented_bound)),
                        );
                        work.bounds.push(format!(
                            "{{\"stage\":\"reduced_cost_conflict\",\"bound\":{},\"assumptions\":{},\"column\":{},\"value\":{}}}",
                            oriented(model, proof.oriented_bound), proof.assumptions, proof.last_column, proof.last_value,
                        ));
                    }
                }
                if invocation == 0 && round == 0 && settings.root_reduced_cost_submip {
                    let mut search =
                        rootcuts::Stats::seeded(result.nodes, result.candidate.clone());
                    rootcuts::reduced_cost_search(
                        model,
                        model,
                        &point,
                        &duals.reduced_costs,
                        options,
                        &mut root_budget,
                        &mut search,
                    )?;
                    result.nodes = search.nodes;
                    work.neighborhoods = search.reduced_cost_search.calls;
                    work.neighborhood_nodes = search.reduced_cost_search.nodes;
                    work.neighborhood_pivots = search.reduced_cost_search.pivots;
                    pool.pivots = root_budget.pivots;
                    if let Some(seed) = search.seed {
                        consider(
                            model,
                            seed,
                            options,
                            result,
                            pool,
                            "root_reduced_cost_neighborhood",
                        )?;
                    }
                    let new_upper =
                        checked_upper(model, carrier, options, result, pool, &root_budget)?;
                    if new_upper < upper {
                        work.bounds.push(format!(
                            "{{\"stage\":\"incumbent\",\"before\":{},\"after\":{},\"source\":\"reduced_cost_neighborhood\"}}",
                            number(Some(oriented(model, upper))), oriented(model, new_upper),
                        ));
                        upper = new_upper;
                        cutoff = refresh_cutoff(model, canonical.as_ref(), upper, options);
                    }
                }
            }
        } else if status == Status::Infeasible {
            if let Some(scope) = inherited_cutoff {
                let proof = one_sided::Node {
                    model,
                    bounds: domain,
                    #[cfg(feature = "decision-capture")]
                    index: 0,
                    depth: 0,
                };
                if one_sided::infeasible(&proof, &lp, &root_budget, None)? {
                    promoted = Some(scope);
                }
            }
        }
        if inherited_cutoff.is_some() {
            promoted = promoted.map(|b| lift_lattice(canonical.as_ref(), b));
        }
        if let Some(bound) = promoted {
            original_bound = Some(original_bound.map_or(bound, |old| old.max(bound)));
        }
        work.bounds.push(format!(
            "{{\"stage\":\"{stage}\",\"invocation\":{invocation},\"round\":{round},\"status\":\"{}\",\"objective\":{},\"restricted_bound\":{},\"bound\":{},\"cutoff\":{},\"pivots\":{},\"fixed\":{}}}",
            status.as_str(), number(objective),
            number(restricted.map(|b| oriented(model, b))),
            number(promoted.map(|b| oriented(model, b))),
            number(inherited_cutoff.map(|b| oriented(model, b))),
            root_budget.pivots - from, fixed(model, domain)
        ));
        if status != Status::Optimal {
            break if promoted.is_some() {
                "verified_cutoff_conflict"
            } else {
                status.as_str()
            };
        }
        let Some(cutoff) = cutoff.filter(|_| settings.root_incumbent_fixing) else {
            break if settings.root_incumbent_fixing {
                "no_checked_incumbent"
            } else {
                "fixing_disabled"
            };
        };
        if original_bound.is_some_and(|b| b >= cutoff) {
            break "bound_at_cutoff";
        }
        if *rounds >= settings.root_incumbent_rounds {
            break "round_limit";
        }
        let reduction = canonical.as_ref().unwrap_or(model);
        let deductions = retained.apply_with_implications(
            reduction,
            domain,
            None,
            cutoff,
            implication_links.as_mut(),
            &root_budget,
        )?;
        work.bounds.push(format!(
            "{{\"stage\":\"deductions\",\"round\":{round},\"cutoff\":{},\"changes\":{},\"complete\":{},\"tests\":{},\"integral_carrier\":{}}}",
            oriented(model, deductions.cutoff), deductions.changes.len(), deductions.complete, deductions.tests,
            active_carrier.map_or_else(|| "null".into(), |j| j.to_string()),
        ));
        let conflict = deductions.conflict.is_some();
        #[cfg(feature = "decision-capture")]
        decision_capture::write_to("LPIP_ROOT_INCUMBENT_FILE", || {
            use std::fmt::Write;
            let mut prior = domain.clone();
            let mut record = format!(
                "{{\"event\":\"deductions\",\"invocation\":{invocation},\"round\":{round},\"scope\":\"incumbent_cutoff\",\"oriented_cutoff\":{},\"complete\":{},\"conflict\":\"{:?}\",\"changes\":[",
                decision_capture::hex(deductions.cutoff),
                deductions.complete,
                deductions.conflict,
            );
            for (i, change) in deductions.changes.iter().enumerate() {
                let j = change.column;
                if i > 0 {
                    record.push(',');
                }
                let _ = write!(
                    record,
                    "{{\"column\":{j},\"before\":[{},{}],\"after\":[{},{}],\"reason\":\"{:?}\"}}",
                    decision_capture::hex(prior.lower[j]),
                    decision_capture::hex(prior.upper[j]),
                    decision_capture::hex(change.lower),
                    decision_capture::hex(change.upper),
                    change.reason,
                );
                prior.lower[j] = change.lower;
                prior.upper[j] = change.upper;
            }
            record.push_str("]}");
            record
        });
        let mut next = deductions.bounds;
        if let Some(j) = active_carrier {
            // Preserve the implications on the other columns, then lift
            // the carrier cap for an independently checked finite LP bound.
            next.lower[j] = model.variables().lower[j];
            next.upper[j] = model.variables().upper[j];
        }
        if conflict {
            let bound = lift_lattice(canonical.as_ref(), cutoff);
            original_bound = Some(original_bound.map_or(bound, |old| old.max(bound)));
        }
        if next == *domain {
            break if conflict {
                "verified_propagation_conflict"
            } else {
                "no_domain_progress"
            };
        }
        let newly_fixed = fixed(model, &next).saturating_sub(restart_fixed);
        rebuilt = settings.presolve
            && settings.root_incumbent_restart
            && newly_fixed > 0
            && (work.restarts == 0
                || newly_fixed as f64 >= 0.025 * (integer_columns - restart_fixed) as f64);
        let mut data = working.data().clone();
        data.variables = next;
        working = Model::new(data)?;
        if rebuilt {
            restart_fixed = fixed(model, working.variables());
            work.restarts += 1;
            {
                let started = Instant::now();
                rational::reset_work();
                work.folded += mip_presolve::fold_fixed_rows(&mut working, &root_budget)?;
                work.presolve_passes += 1;
                work.presolve_seconds += started.elapsed().as_secs_f64();
            }
            // Fixed-row folding preserves row and column IDs. No basis or
            // cut state can be lifted through the changed factorization matrix.
            if working.n() != model.n()
                || working.m() != model.m()
                || working.sense() != model.sense()
                || working.objective() != model.objective()
                || working.objective_offset() != model.objective_offset()
            {
                break "restart_map_check";
            }
            lp = match new_lp(&working, options, &root_budget) {
                Ok(lp) => lp,
                Err(_) => break "restart_setup",
            };
        } else {
            lp.set_bounds(&working.variables().lower, &working.variables().upper)?;
        }
        updated = true;
        inherited_cutoff = Some(cutoff);
        round += 1;
        *rounds += 1;
    };
    budget.pivots = root_budget.pivots;
    pool.pivots = budget.pivots;
    *pivots += budget.pivots - first_pivot;
    *prior_bound = original_bound;
    work.finish(
        &mut result.backend,
        original_bound.map(|b| oriented(model, b)),
        stop,
        *pivots,
    );
    Ok(original_bound)
}

#[cfg(test)]
mod tests {
    use super::*;
    use lp_ip_craft::{CsrMatrix, ModelData, VariableKind};

    // An integer optimum of 3, obtained at either endpoint of the binary
    // column. The continuous relaxation instead meets at (1.5, 0.5).
    fn split_epigraph(right_rhs: f64) -> Model {
        Model::new(ModelData {
            sense: Sense::Minimize,
            objective: vec![1., 0.],
            objective_offset: 0.,
            variables: Bounds::new(vec![0., 0.], vec![10., 1.]),
            kinds: vec![VariableKind::Continuous, VariableKind::Binary],
            matrix: CsrMatrix::from_dense(2, 2, &[1., -3., 1., 3.]).unwrap(),
            rows: Bounds::new(vec![0., right_rhs], vec![f64::INFINITY; 2]),
        })
        .unwrap()
    }

    fn solve_instance(model: &Model, presolve: bool, fixing: bool) -> SolveResult {
        NativeSolver::new(NativeOptions {
            root_only: true,
            root_incumbent_rounds: 4,
            root_incumbent_fixing: fixing,
            presolve,
            ..Default::default()
        })
        .solve(
            model,
            &Options::default(),
            Some(&WarmStart::from_primal(vec![3., 1.])),
            &CancellationToken::default(),
        )
        .unwrap()
    }

    #[test]
    fn root_proof_keeps_the_checked_incumbent_and_uses_original_coordinates() {
        let model = split_epigraph(3.);
        assert_eq!(integral_carrier(&model), Some(0));
        assert_eq!(integral_carrier(&split_epigraph(3.25)), None);
        let enabled = solve_instance(&model, true, true);
        assert_eq!(enabled.best_bound, Some(3.));
        assert_eq!(enabled.candidate, Some(vec![3., 1.]));
        let find = |result: &SolveResult, key: &str| {
            result
                .backend
                .effective_options
                .iter()
                .find(|(k, _)| k == key)
                .map(|(_, v)| v.clone())
        };
        let key = "diagnostics.root_incumbent_bound";
        assert_eq!(find(&enabled, key).as_deref(), Some("3"));
        let disabled = solve_instance(&model, true, false);
        let bound: f64 = find(&disabled, key).unwrap().parse().unwrap();
        assert!((bound - 1.5).abs() < 1e-8, "{bound}");
        assert!(find(&solve_instance(&model, false, true), key).is_none());
    }
}
