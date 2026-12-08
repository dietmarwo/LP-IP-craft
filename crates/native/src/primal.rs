//! Root guided diving and L1 feasibility pump. Their LPs never supply proof bounds.
use crate::*;
use lp_ip_craft::VariableKind;
#[derive(Default)]
pub(crate) struct Stats {
    pub calls: u64,
    pub candidates: u64,
    pub cycles: u64,
    pub failures: u64,
    pub binary_projections: u64,
    pub repair: Option<crate::boolean_feasibility::Trial>,
}

/// Try the binary pump on the compact model before expensive root cuts.
/// Neither the feasibility LP nor the projection objectives carry proof work.
pub(crate) fn compact_binary_pump(
    model: &Model,
    options: &Options,
    global: &Budget<'_>,
) -> (Option<Vec<f64>>, Stats, u64, u64) {
    #[cfg(feature = "work-budget")]
    let _scope = crate::work_budget::heuristic_scope();
    let mut settings = global.settings.clone();
    let elapsed = global.start.elapsed().as_secs_f64();
    let remaining = settings
        .time_limit_seconds
        .map(|end| (end - elapsed).max(0.));
    settings.time_limit_seconds = Some(elapsed + remaining.map_or(12., |s| (s * 0.3).min(18.)));
    let limit = settings.root_heuristic_pivot_limit.unwrap_or(100_000);
    settings.iteration_limit = Some(settings.iteration_limit.map_or(limit, |p| p.min(limit)));
    settings.heuristic_lp_calls = settings.heuristic_lp_calls.min(32);
    let mut budget = Budget {
        settings: &settings,
        ..*global
    };
    let mut nodes = 0;
    let mut best = None;
    let mut stats = Stats::default();
    let mut repair_seed = Vec::new();
    // Keep the search on the least-cost binary face. Bounds found here
    // stay private even if the face is infeasible or work runs out.
    let mut data = model.data().clone();
    for (j, &coefficient) in model.objective().iter().enumerate() {
        let cost = oriented(model, coefficient);
        if cost > 0. {
            data.variables.upper[j] = data.variables.lower[j];
        } else if cost < 0. {
            data.variables.lower[j] = data.variables.upper[j];
        }
    }
    if let Ok(mut compact) = Model::new(data) {
        let inferred = root::infer_bounds(
            &mut compact,
            options.tolerances.feasibility,
            budget.cancel,
            budget.start,
            settings.time_limit_seconds,
        );
        if inferred.is_err() || !allowed(&budget, nodes) {
            return (best, stats, nodes, budget.pivots);
        }
        if let Ok(mut lp) = Lp::new(
            &compact,
            &presolve::kept_rows(&compact, compact.variables(), &settings),
            &presolve::kept_columns(&compact, compact.variables(), &settings),
            controls(&compact, options, &settings),
        ) {
            nodes += 1;
            if lp.solve(&mut budget, true).ok() == Some(Status::Optimal) {
                stats = run(
                    &compact,
                    &mut lp,
                    options,
                    &mut budget,
                    &mut nodes,
                    &mut best,
                    None,
                    Some(&mut repair_seed),
                )
                .unwrap_or_default();
            }
        }
        if best.is_none() && !repair_seed.is_empty() && global.stop().is_none() {
            let mut repair =
                crate::boolean_feasibility::repair_cardinality(&compact, &repair_seed, &budget);
            if let Some(point) = repair.point.take() {
                match candidate(model, point, options, &mut best, None) {
                    Ok(true) => repair.outcome = "checked",
                    _ => repair.outcome = "rejected",
                }
            }
            stats.repair = Some(repair);
        }
    }
    (best, stats, nodes, budget.pivots)
}
pub(crate) fn candidate(
    model: &Model,
    x: Vec<f64>,
    options: &Options,
    best: &mut Option<Vec<f64>>,
    observation: Option<(
        &mut local_mip_bench::Trace<'_>,
        &'static str,
        local_mip_bench::Work,
    )>,
) -> Result<bool> {
    if !check::evaluate(model, &x, &options.tolerances)?.feasible_candidate {
        return Ok(false);
    }
    let value = |v: &[f64]| {
        oriented(
            model,
            model.objective_offset()
                + model
                    .objective()
                    .iter()
                    .zip(v)
                    .map(|(c, x)| c * x)
                    .sum::<f64>(),
        )
    };
    if best.as_ref().is_none_or(|old| value(&x) < value(old)) {
        if let Some((trace, source, work)) = observation {
            trace.checked_point(&x, options, source, work);
        }
        *best = Some(x);
        return Ok(true);
    }
    Ok(false)
}
fn allowed(budget: &Budget<'_>, nodes: u64) -> bool {
    budget.stop().is_none() && budget.settings.node_limit.is_none_or(|n| nodes < n)
}
#[allow(clippy::too_many_arguments)]
pub(crate) fn run(
    model: &Model,
    lp: &mut Lp,
    options: &Options,
    budget: &mut Budget<'_>,
    nodes: &mut u64,
    best: &mut Option<Vec<f64>>,
    mut pilot: Option<&mut local_mip_bench::Trace<'_>>,
    mut repair_seed: Option<&mut Vec<f64>>,
) -> Result<Stats> {
    let mut stats = Stats::default();
    if (0..model.n()).any(|j| {
        model.kinds()[j].is_integral()
            && model.variables().lower[j].ceil() > model.variables().upper[j].floor()
    }) {
        return Ok(stats);
    }
    let initial = lp.point();
    let rounded = |x: &[f64]| -> Vec<f64> {
        (0..model.n())
            .map(|j| {
                if model.kinds()[j].is_integral() {
                    x[j].round().clamp(
                        model.variables().lower[j].ceil(),
                        model.variables().upper[j].floor(),
                    )
                } else {
                    x[j]
                }
            })
            .collect()
    };
    if candidate(
        model,
        rounded(&initial),
        options,
        best,
        pilot
            .as_deref_mut()
            .map(|p| (p, "root_rounding", (*nodes, budget.pivots))),
    )? {
        stats.candidates += 1;
    }
    let cap = budget.settings.heuristic_lp_calls;
    let mut direct = Vec::new();
    if budget.settings.root_binary_pump {
        direct.extend((0..model.n()).filter(|&j| {
            model.kinds()[j].is_integral()
                && model.variables().lower[j] == 0.
                && model.variables().upper[j] == 1.
        }));
    }
    let dive_cap = if !direct.is_empty() && best.is_none() {
        0
    } else {
        (cap / 2).min(8)
    };
    let snapshot = lp.snapshot();
    let mut lower = model.variables().lower.clone();
    let mut upper = model.variables().upper.clone();
    for _ in 0..dive_cap {
        if !allowed(budget, *nodes) {
            break;
        }
        let x = lp.point();
        let j = (0..model.n())
            .filter(|&j| {
                model.kinds()[j].is_integral()
                    && lower[j] != upper[j]
                    && (x[j] - x[j].round()).abs() > 1e-6
            })
            .max_by(|&a, &b| {
                (x[a] - x[a].round())
                    .abs()
                    .total_cmp(&(x[b] - x[b].round()).abs())
            });
        let Some(j) = j else {
            break;
        };
        let value = x[j].round().clamp(lower[j].ceil(), upper[j].floor());
        lower[j] = value;
        upper[j] = value;
        lp.set_bounds(&lower, &upper)?;
        let before = (*nodes, budget.pivots);
        let started = pilot.as_ref().map(|_| Instant::now());
        *nodes += 1;
        stats.calls += 1;
        let status = lp.solve(budget, false).unwrap_or(Status::NumericalFailure);
        if let Some((trace, started)) = pilot.as_deref_mut().zip(started) {
            trace.stage("root_diving", (*nodes, budget.pivots), before, started);
        }
        if status != Status::Optimal {
            stats.failures += 1;
            break;
        }
        if candidate(
            model,
            rounded(&lp.point()),
            options,
            best,
            pilot
                .as_deref_mut()
                .map(|p| (p, "root_diving", (*nodes, budget.pivots))),
        )? {
            stats.candidates += 1;
        }
    }
    // Parent bounds and combinatorial basis are restored on every normal outcome,
    // including infeasible/limited probes. They are not used as proof information.
    lp.set_bounds(&model.variables().lower, &model.variables().upper)?;
    lp.restore(&snapshot);
    let integers: Vec<_> = (0..model.n())
        .filter(|&j| model.kinds()[j].is_integral())
        .collect();
    if integers.is_empty()
        || (0..model.n()).any(|j| {
            !model.variables().lower[j].is_finite() || !model.variables().upper[j].is_finite()
        })
    {
        return Ok(stats);
    }
    let mut point = initial;
    let mut seen = std::collections::BTreeSet::new();
    let mut projection: Option<Lp> = None;
    let pump_from = stats.calls as usize;
    let remaining;
    let auxiliary = if direct.is_empty() {
        &integers
    } else {
        remaining = integers
            .iter()
            .copied()
            .filter(|&j| {
                let (lo, hi) = (model.variables().lower[j], model.variables().upper[j]);
                lo != hi && (lo != 0. || hi != 1.)
            })
            .collect();
        &remaining
    };
    let binary = !direct.is_empty() && auxiliary.is_empty() && integers.len() == model.n();
    let mut rng = local_mip::Rng(0x4072_d8be);
    while (stats.calls as usize) < cap && allowed(budget, *nodes) {
        let mut target = rounded(&point);
        if binary {
            for &j in &direct {
                target[j] = (point[j] + 0.4 + 0.2 * rng.unit()).floor().clamp(0., 1.);
            }
        }
        let key = |target: &[f64]| {
            integers
                .iter()
                .map(|&j| target[j].to_bits())
                .collect::<Vec<_>>()
        };
        if !seen.insert(key(&target)) {
            stats.cycles += 1;
            if binary {
                let mut escaped = false;
                for _ in 0..2 {
                    for _ in 0..10 {
                        let j = direct[rng.index(direct.len())];
                        target[j] = 1. - target[j];
                    }
                    if seen.insert(key(&target)) {
                        escaped = true;
                        break;
                    }
                }
                if !escaped {
                    break;
                }
            } else {
                if stats.cycles > 3 {
                    break;
                }
                let at = (stats.cycles as usize - 1) % integers.len();
                let j = integers[at];
                let l = model.variables().lower[j].ceil();
                let u = model.variables().upper[j].floor();
                if l == u {
                    break;
                }
                target[j] += if target[j] < u { 1. } else { -1. };
            }
        }
        let mut found = false;
        let mut alpha = if binary { 0. } else { 1. };
        for attempt in 0..8 {
            if attempt == 7 {
                alpha = 1.;
            }
            let rounding = if alpha == 1. {
                target.clone()
            } else {
                rounded(
                    &point
                        .iter()
                        .zip(&target)
                        .map(|(&x, &t)| (1. - alpha) * x + alpha * t)
                        .collect::<Vec<_>>(),
                )
            };
            found = candidate(
                model,
                rounding,
                options,
                best,
                pilot
                    .as_deref_mut()
                    .map(|p| (p, "l1_pump", (*nodes, budget.pivots))),
            )?;
            if found || alpha == 1. || budget.stop().is_some() {
                break;
            }
            alpha = direct
                .iter()
                .filter_map(|&j| {
                    let delta = target[j] - point[j];
                    let crossing = (0.5 - point[j]) / delta;
                    (crossing > alpha + 0.01 && crossing < 1.).then_some(crossing + 1e-8)
                })
                .fold(1., f64::min);
        }
        if found {
            stats.candidates += 1;
            break;
        }
        if !allowed(budget, *nodes) {
            break;
        }
        if let Some(seed) = repair_seed.as_deref_mut() {
            seed.clone_from(&target);
        }
        // Build the L1 projection once. Retargeting changes the binary costs
        // and the general-integer auxiliary bounds without rebuilding its basis.
        let n = model.n();
        let reach = |j: usize, t: f64| {
            (t - model.variables().lower[j])
                .abs()
                .max((model.variables().upper[j] - t).abs())
        };
        let weights = binary.then(|| {
            direct
                .iter()
                .map(|_| 1. + 2e-4 * (rng.unit() - 0.5))
                .collect::<Vec<_>>()
        });
        let projection = match projection.as_mut() {
            Some(lp) => {
                if !direct.is_empty() {
                    lp.retarget_binary_projection(&direct, &target, weights.as_deref());
                }
                for (at, &j) in auxiliary.iter().enumerate() {
                    let t = target[j];
                    lp.set_row_bounds(model.m() + 2 * at, f64::NEG_INFINITY, t)?;
                    lp.set_row_bounds(model.m() + 2 * at + 1, f64::NEG_INFINITY, -t)?;
                    lp.set_bound(n + at, 0., reach(j, t))?;
                }
                lp
            }
            None => {
                let mut data = model.data().clone();
                data.sense = Sense::Minimize;
                data.objective.fill(0.);
                data.objective_offset = 0.;
                data.kinds.fill(VariableKind::Continuous);
                // For a binary column |x - t| equals x at t = 0 and 1 - x
                // at t = 1. Constants do not matter to the projection.
                for (i, &j) in direct.iter().enumerate() {
                    data.objective[j] = weights
                        .as_ref()
                        .map_or(1., |w| w[i])
                        .copysign(0.5 - target[j]);
                }
                for (at, &j) in auxiliary.iter().enumerate() {
                    let k = n + at;
                    data.objective.push(1.);
                    data.variables.lower.push(0.);
                    data.variables.upper.push(reach(j, target[j]));
                    data.kinds.push(VariableKind::Continuous);
                    for (sign, rhs) in [(1., target[j]), (-1., -target[j])] {
                        data.matrix.pattern.indices.extend([j, k]);
                        data.matrix.values.extend([sign, -1.]);
                        data.matrix.pattern.indptr.push(data.matrix.values.len());
                        data.matrix.pattern.rows += 1;
                        data.rows.lower.push(f64::NEG_INFINITY);
                        data.rows.upper.push(rhs);
                    }
                }
                data.matrix.pattern.cols = data.objective.len();
                let auxiliary = Model::new(data)?;
                projection.insert(Lp::new(
                    &auxiliary,
                    &vec![true; auxiliary.m()],
                    &vec![true; auxiliary.n()],
                    controls(&auxiliary, options, budget.settings),
                )?)
            }
        };
        let cold = stats.calls as usize == pump_from;
        let before = (*nodes, budget.pivots);
        let started = pilot.as_ref().map(|_| Instant::now());
        *nodes += 1;
        stats.calls += 1;
        stats.binary_projections += u64::from(!direct.is_empty());
        let status = projection
            .solve(budget, cold)
            .unwrap_or(Status::NumericalFailure);
        if let Some((trace, started)) = pilot.as_deref_mut().zip(started) {
            trace.stage("l1_pump", (*nodes, budget.pivots), before, started);
        }
        if status != Status::Optimal {
            stats.failures += 1;
            break;
        }
        point = projection.point()[..n].to_vec();
        if candidate(
            model,
            rounded(&point),
            options,
            best,
            pilot
                .as_deref_mut()
                .map(|p| (p, "l1_pump", (*nodes, budget.pivots))),
        )? {
            stats.candidates += 1;
            break;
        }
    }
    Ok(stats)
}
