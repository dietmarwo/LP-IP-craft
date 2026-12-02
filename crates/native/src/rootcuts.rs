//! Root LP separation stage: checked solves, exact cuts and retained bases.
use crate::*;
#[derive(Default)]
pub(crate) struct Stats {
    pub pivots: u64,
    pub nodes: u64,
    pub gmi: u64,
    pub small_gap_skips: u64,
    pub mir: u64,
    pub flow_covers: u64,
    pub path: u64,
    pub lot_sizing_cuts: u64,
    pub lot_sizing_pivots: u64,
    pub choice_mass: u64,
    pub choice_precedence_rows: u64,
    pub choice_precedence_signs: u64,
    pub route_improvements: u64,
    pub route_work: usize,
    pub mixed_root: root_fix::Stats,
    pub root_probe: root_fix::ProbeStats,
    pub covers: u64,
    pub lifted: u64,
    pub exact_work: u64,
    pub gmi_work: u64,
    pub affine_gmi_rows: u64,
    pub affine_gmi_slacks: u64,
    pub probe_affine_links: u64,
    pub probe_affine_selected: u64,
    pub flow_work: u64,
    pub path_work: certified_cuts::PathStats,
    pub candidates: u64,
    pub rejected: u64,
    pub vubs: u64,
    pub basis_reuses: u64,
    /// Cut rows slack at the final root LP optimum, removed before search.
    pub pruned: u64,
    pub cut_pool: cutpool::Pool,
    pub cut_seconds: f64,
    pub selection_seconds: f64,
    pub tableau_solves: u64,
    pub heuristic_pivots: u64,
    /// RENS sub-MIP nodes, and whether it improved the root seed.
    pub rens_nodes: u64,
    pub rens_found: u64,
    pub grouped: grouped::Stats,
    pub bound: Option<f64>,
    pub initial_objective: Option<f64>,
    pub stages: Vec<String>,
    pub seed: Option<Vec<f64>>,
    pub primal: primal::Stats,
    pub stop: &'static str,
}
fn number(v: Option<f64>) -> String {
    v.filter(|v| v.is_finite())
        .map_or_else(|| "null".into(), |v| v.to_string())
}
#[allow(clippy::too_many_arguments)]
pub(crate) fn run(
    model: &mut Model,
    original: &Model,
    options: &Options,
    settings: &NativeOptions,
    start: Option<&WarmStart>,
    cancel: &CancellationToken,
    began: Instant,
    policy: Option<&root_policy::Policy>,
    lot_sizing: Option<lot_sizing::Separator>,
    mut pilot: Option<&mut local_mip_bench::Trace<'_>>,
) -> Result<Stats> {
    let mut stats = Stats {
        seed: start.map(|s| s.primal.clone()),
        ..Default::default()
    };
    let root_budget = policy.map(|_| root_policy::Policy::budget(settings));
    let mut budget = Budget {
        start: began,
        settings: root_budget.as_ref().unwrap_or(settings),
        cancel,
        pivots: 0,
    };
    if policy.is_some() && budget.stop().is_some() {
        stats.stop = "root_budget";
        return Ok(stats);
    }
    let mut choice_mass = (settings.choice_mass_rounds > 0
        || settings.choice_route_passes > 0
        || settings.choice_order_presolve)
        .then(|| choice_mass::Separator::new(model, &budget))
        .filter(|s| !s.is_empty());
    if let Some(separator) = choice_mass
        .as_ref()
        .filter(|_| settings.choice_order_presolve)
    {
        let (cuts, signs) = separator.precedence(model, &budget)?;
        stats.choice_precedence_rows = cuts as u64;
        stats.choice_precedence_signs = signs as u64;
    }
    if let Some(s) = choice_mass
        .as_ref()
        .filter(|_| settings.choice_route_passes > 0)
    {
        (stats.route_improvements, stats.route_work) =
            choice_route::improve(model, &s.pairs, options, &budget, &mut stats.seed)?;
    }
    let mut lp = match Lp::new(
        model,
        &vec![true; model.m()],
        &presolve::kept_columns(model, model.variables(), settings),
        controls(model, options, settings),
    ) {
        Ok(lp) => lp,
        Err(_) if policy.is_some() => {
            stats.stop = "lp_setup";
            return Ok(stats);
        }
        Err(e) => return Err(e),
    };
    let cuts_from = model.m();
    if let Some(mut separator) = lot_sizing {
        #[cfg(feature = "decision-capture")]
        decision_capture::model_record("LPIP_WINDOW_FILE", "root", model);
        let stage = Instant::now();
        for round in 0..settings.lot_sizing_cut_rounds {
            if budget.stop().is_some()
                || budget.settings.node_limit.is_some_and(|n| stats.nodes >= n)
            {
                break;
            }
            stats.nodes += 1;
            if lp.solve(&mut budget, round == 0)? != Status::Optimal {
                break;
            }
            let x = lp.point();
            if x.iter().any(|v| !v.is_finite()) {
                break;
            }
            let cuts = separator.separate(&x, &budget);
            if cuts.is_empty() {
                break;
            }
            #[cfg(feature = "decision-capture")]
            decision_capture::window_batch(round, budget.pivots, &cuts);
            let old_rows = model.m();
            certified_cuts::append(model, &cuts)?;
            stats.lot_sizing_cuts += cuts.len() as u64;
            match lp.extend_rows(model, old_rows) {
                Ok(extended) => {
                    lp = extended;
                    stats.basis_reuses += 1;
                }
                Err(_) => {
                    // The appended rows are valid even if the warm basis
                    // cannot be recovered. Let the search rebuild the LP.
                    stats.stop = "lot_sizing_basis_extension";
                    stats.pivots = budget.pivots;
                    stats.lot_sizing_pivots = budget.pivots;
                    return Ok(stats);
                }
            }
        }
        stats.lot_sizing_pivots = budget.pivots;
        stats.stages.push(format!(
            "{{\"stage\":\"lot_sizing\",\"seconds\":{},\"cuts\":{},\"pivots\":{}}}",
            stage.elapsed().as_secs_f64(),
            stats.lot_sizing_cuts,
            stats.lot_sizing_pivots
        ));
    }
    let generic_rounds = policy.map_or_else(
        || {
            if settings.gmi_cuts
                || settings.mir_cuts
                || settings.flow_cover_cuts
                || settings.path_cuts
            {
                settings.mip_cut_rounds
            } else {
                0
            }
        },
        |p| p.rounds,
    );
    let delay = if choice_mass.is_some() && generic_rounds > 0 {
        settings.root_cut_delay.min(settings.choice_mass_rounds)
    } else {
        0
    };
    let cut_upper = (settings.root_cut_gap > 0.)
        .then(|| {
            stats
                .seed
                .as_deref()
                .and_then(|seed| certified_start(original, seed, &budget))
        })
        .flatten();
    let rounds = (generic_rounds + delay).max(if choice_mass.is_some() {
        settings.choice_mass_rounds
    } else {
        0
    });
    let mut stagnant = 0;
    let mut previous: Option<f64> = None;
    let mut families = policy.map_or([settings.gmi_cuts, settings.mir_cuts], |p| p.families);
    let probe_affine = settings.probing_affine_bounds
        && !root::needs_finite_bounds(model)
        && presolve::supported_arithmetic();
    let mut probe_bounds = None;
    let initial_nnz = model.nnz();
    const POLICY_EXACT_WORK: u64 = 4_000_000;
    stats.stop = "round_limit";
    // Rows from here on are root cuts; `last` is the latest accepted optimum
    // and the row count it belongs to.
    let mut last: Option<(usize, Vec<f64>)> = None;
    for round in 0..=rounds {
        if budget.stop().is_some() || budget.settings.node_limit.is_some_and(|n| stats.nodes >= n) {
            stats.stop = "root_budget";
            break;
        }
        let before = (stats.nodes, budget.pivots);
        stats.nodes += 1;
        let t = Instant::now();
        let status = lp
            .solve(&mut budget, round == 0 && stats.lot_sizing_cuts == 0)
            .unwrap_or(Status::NumericalFailure);
        if let Some(trace) = &mut pilot {
            trace.stage("presolve_root_lp", (stats.nodes, budget.pivots), before, t);
        }
        if status != Status::Optimal {
            stats.stop = "lp_status";
            stats.stages.push(format!("{{\"round\":{round},\"status\":\"{}\",\"bound\":null,\"objective\":null,\"seconds\":{}}}",status.as_str(),t.elapsed().as_secs_f64()));
            break;
        }
        let x = lp.point();
        let duals = lp.duals(model);
        if !accepted(model, model.variables(), &x, &duals, options, settings) {
            stats.stop = "lp_check";
            break;
        }
        let objective = check::evaluate(model, &x, &options.tolerances)?.objective;
        last = Some((model.m(), x.clone()));
        let bound = if settings.one_sided_mip && one_sided::open_sides(model) > 0 {
            // Each round can append rows, so its certificate uses the exact
            // matrix of this solve. Only the scalar bound survives a rewrite.
            one_sided::Certificates::default()
                .bound(
                    &one_sided::Node {
                        model,
                        bounds: model.variables(),
                        #[cfg(feature = "decision-capture")]
                        index: stats.nodes,
                        depth: 0,
                    },
                    &duals.row_duals,
                    None,
                    Some(oriented(model, objective)),
                    options,
                    &mut budget,
                )?
                .map(|b| oriented(model, b))
        } else {
            safe_dual_bound_with_bounds(model, model.variables(), &duals.row_duals)?.bound
        };
        if let Some(b) = bound {
            stats.bound = Some(stats.bound.map_or(b, |old| {
                if model.sense() == Sense::Minimize {
                    old.max(b)
                } else {
                    old.min(b)
                }
            }));
        }
        if round == 0 {
            stats.initial_objective = Some(objective);
        }
        stats.stages.push(format!("{{\"round\":{round},\"status\":\"optimal\",\"bound\":{},\"objective\":{objective},\"seconds\":{},\"elapsed_seconds\":{},\"rows\":{},\"pivots\":{}}}",number(bound),t.elapsed().as_secs_f64(),began.elapsed().as_secs_f64(),model.m(),budget.pivots));
        if let Some(old) = previous {
            let improvement = (objective - old).abs();
            if improvement < settings.root_cut_progress * (1.0f64 + f64::abs(old)) {
                stagnant += 1;
            } else {
                stagnant = 0;
            }
        }
        previous = Some(objective);
        if round == 0 && settings.root_heuristics && budget.stop().is_none() {
            let settings_limit = budget.settings.root_heuristic_pivot_limit.map(|cap| {
                let mut controls = budget.settings.clone();
                let end = budget.pivots.saturating_add(cap);
                controls.iteration_limit =
                    Some(controls.iteration_limit.map_or(end, |limit| limit.min(end)));
                controls
            });
            let mut search = Budget {
                settings: settings_limit.as_ref().unwrap_or(budget.settings),
                ..budget
            };
            stats.primal = primal::run(
                model,
                &mut lp,
                options,
                &mut search,
                &mut stats.nodes,
                &mut stats.seed,
                pilot.as_deref_mut(),
            )?;
            stats.heuristic_pivots += search.pivots - budget.pivots;
            budget.pivots = search.pivots;
            if budget.stop().is_some() || settings.node_limit.is_some_and(|n| stats.nodes >= n) {
                break;
            }
            let before = (stats.nodes, budget.pivots);
            let started = pilot.as_ref().map(|_| Instant::now());
            stats.nodes += 1;
            let status = lp
                .solve(&mut budget, false)
                .unwrap_or(Status::NumericalFailure);
            if let Some((trace, started)) = pilot.as_deref_mut().zip(started) {
                trace.stage(
                    "root_lp_restore",
                    (stats.nodes, budget.pivots),
                    before,
                    started,
                );
            }
            if status != Status::Optimal
                || !accepted(
                    model,
                    model.variables(),
                    &lp.point(),
                    &lp.duals(model),
                    options,
                    settings,
                )
            {
                break;
            }
        }
        if policy.is_some() {
            if !root_policy::Policy::can_improve(model, &x, bound, start, options) {
                stats.stop = "integral_or_closed";
                break;
            }
            if stats.exact_work >= POLICY_EXACT_WORK
                || model.nnz() > initial_nnz.saturating_mul(12).saturating_add(128)
            {
                stats.stop = "separation_work";
                break;
            }
        }
        if stagnant >= 3 {
            stats.stop = "low_progress";
            break;
        }
        if round == rounds {
            break;
        }
        // While both families keep contributing after the first round,
        // dense cuts are dropped (support above max(50, n/4), like SCIP's
        // relative support limit). Combined rounds otherwise accumulate
        // dense rank-2 cuts whose exact derivations dominate root time on
        // assignment models. Single-family policies, and combined once a
        // family has stopped, keep every cut.
        let max_terms = if round >= 1 && families == [true, true] {
            50.max(model.n() / 4)
        } else {
            usize::MAX
        };
        let work = if policy.is_some() {
            settings
                .cut_exact_work
                .min(POLICY_EXACT_WORK.saturating_sub(stats.exact_work))
        } else {
            settings.cut_exact_work
        };
        let generic = round >= delay && round - delay < generic_rounds;
        if generic
            && cut_upper.zip(bound).is_some_and(|(upper, bound)| {
                (upper - oriented(model, bound)).max(0.) <= settings.root_cut_gap
            })
            && families.iter().any(|&x| x)
        {
            families.fill(false);
            stats.small_gap_skips += 1;
        }
        let separation = (generic && settings.mip_diagnostics).then(Instant::now);
        let (mut selected, cuts) = if generic {
            let probe_bounds: &[(usize, transform::VariableBound)] = if probe_affine
                && ((settings.gmi_affine_bounds && families[0])
                    || (settings.path_cuts && settings.path_cut_strategy == "transformed"))
                && path_cmir::eligible(model, &x)
            {
                probe_bounds.get_or_insert_with(|| {
                    let links = mip_presolve::probing_affine_bounds(
                        model,
                        options.tolerances.feasibility,
                        &budget,
                    );
                    stats.probe_affine_links = links.len() as u64;
                    links
                })
            } else {
                &[]
            };
            certified_cuts::separate(
                model,
                &mut lp,
                &x,
                &budget,
                certified_cuts::Separation {
                    families,
                    max_terms,
                    cap: work,
                    probe_bounds,
                },
            )
        } else {
            (Vec::new(), certified_cuts::Stats::default())
        };
        if let Some(separator) = choice_mass
            .as_mut()
            .filter(|_| round < settings.choice_mass_rounds)
        {
            let additional = separator.separate(&x, &budget);
            stats.choice_mass += additional.len() as u64;
            selected.extend(additional);
        }
        // A family whose cuts were not selected this round is not separated
        // again; the other family then gets the whole work budget.
        if generic {
            for (active, family) in families.iter_mut().zip(["gmi", "mir"]) {
                *active &= selected.iter().any(|c| c.family == family);
            }
        }
        stats.cut_seconds += separation.map_or(0., |t| t.elapsed().as_secs_f64());
        stats.selection_seconds += cuts.selection_seconds;
        stats.tableau_solves += cuts.tableau_solves;
        stats.exact_work += cuts.work;
        stats.gmi_work += cuts.gmi_work;
        stats.probe_affine_selected += cuts.probe_affine_selected;
        stats.affine_gmi_rows += cuts.affine_gmi_rows;
        stats.affine_gmi_slacks += cuts.affine_gmi_slacks;
        stats.flow_work += cuts.flow_work;
        stats.path_work.add(&cuts.path);
        stats.candidates += cuts.candidates;
        stats.rejected += cuts.rejected;
        stats.vubs = stats.vubs.max(cuts.vubs);
        let old_rows = model.m();
        stats.gmi += selected.iter().filter(|c| c.family == "gmi").count() as u64;
        stats.mir += selected.iter().filter(|c| c.family == "mir").count() as u64;
        stats.flow_covers += selected.iter().filter(|c| c.family == "flow_cover").count() as u64;
        stats.path += selected.iter().filter(|c| c.family == "path").count() as u64;
        certified_cuts::append(model, &selected)?;
        if settings.root_separation && (round < generic_rounds || choice_mass.is_none()) {
            let c = cuts::separate(model, &x, settings.cover_lifting, cancel)?;
            stats.covers += c.added as u64;
            stats.lifted += c.lifted as u64;
        }
        if model.m() == old_rows {
            if round < delay {
                continue;
            }
            stats.stop = "no_selected_cut";
            break;
        }
        match lp.extend_rows(model, old_rows) {
            Ok(extended) => lp = extended,
            Err(_) if policy.is_some() => {
                // Any appended inequalities passed the same validity checks
                // as manual separation. The tree can rebuild on that model.
                stats.stop = "basis_extension";
                break;
            }
            Err(e) => return Err(e),
        }
        stats.basis_reuses += 1;
    }
    if let Some((first, final_value)) = stats.initial_objective.zip(previous) {
        stats.cut_pool.root_progress = oriented(model, final_value - first).max(0.);
    }
    if let Some((rows, x)) = last {
        if rows == model.m() && settings.mixed_root_rounds > 0 && budget.stop().is_none() {
            if let Some(seed) = stats.seed.as_ref() {
                if let Some(upper) = certified_start(original, seed, &budget) {
                    for _ in 0..settings.mixed_root_rounds.min(6) {
                        if budget.stop().is_some()
                            || settings.node_limit.is_some_and(|n| stats.nodes >= n)
                        {
                            break;
                        }
                        let duals = lp.duals(model);
                        let Some(bounds) = root_fix::narrow(
                            model,
                            seed,
                            upper,
                            &duals,
                            &budget,
                            &mut stats.mixed_root,
                        )?
                        else {
                            break;
                        };
                        if seed
                            .iter()
                            .enumerate()
                            .any(|(j, &v)| v < bounds.lower[j] || v > bounds.upper[j])
                        {
                            break;
                        }
                        let mut data = model.data().clone();
                        data.variables = bounds;
                        let next = Model::new(data)?;
                        lp.set_bounds(&next.variables().lower, &next.variables().upper)?;
                        *model = next;
                        stats.mixed_root.applied += 1;
                        stats.nodes += 1;
                        let started = Instant::now();
                        if lp.solve(&mut budget, false)? != Status::Optimal {
                            break;
                        }
                        let duals = lp.duals(model);
                        let bound = safe_dual_bound_with_bounds(
                            model,
                            model.variables(),
                            &duals.row_duals,
                        )?
                        .bound;
                        if let Some(b) = bound {
                            let clipped = oriented(model, oriented(model, b).min(upper));
                            stats.bound = Some(stats.bound.map_or(clipped, |old| {
                                oriented(model, oriented(model, old).max(oriented(model, clipped)))
                            }));
                        }
                        stats.stages.push(format!(
                            "{{\"stage\":\"mixed_root_fix\",\"bound\":{},\"elapsed_seconds\":{},\"seconds\":{},\"pivots\":{}}}",
                            number(bound), began.elapsed().as_secs_f64(),
                            started.elapsed().as_secs_f64(), budget.pivots
                        ));
                    }
                }
            }
        }
        // Incumbent-opposite root probes need a certified start; Rust 1.85
        // has no let chains, hence the nested matches.
        let probe_seed = stats.seed.as_ref().filter(|_| {
            rows == model.m() && settings.root_probe_limit > 0 && budget.stop().is_none()
        });
        if let Some(seed) = probe_seed {
            if let Some(upper) = certified_start(original, seed, &budget) {
                if let Some(bounds) = root_fix::probe(
                    model,
                    &mut lp,
                    seed,
                    upper,
                    &mut stats.nodes,
                    &mut budget,
                    &mut stats.root_probe,
                )? {
                    let mut data = model.data().clone();
                    data.variables = bounds;
                    *model = Model::new(data)?;
                    stats.mixed_root.applied += 1;
                }
            }
        }
        if rows == model.m() && rows > cuts_from && choice_mass.is_none() {
            let selection = settings
                .lot_sizing_zero_dual_limit
                .filter(|_| stats.lot_sizing_cuts > 0)
                .map(|limit| (lp.duals(model).row_duals, limit));
            let retain = selection
                .as_ref()
                .map(|(prices, limit)| (prices.as_slice(), *limit));
            let pool = (settings.node_separation && settings.node_cut_source != "mir")
                .then_some(&mut stats.cut_pool);
            stats.pruned = prune_slack(model, cuts_from, &x, retain, pool)?;
        }
        if settings.root_heuristics && budget.stop().is_none() {
            rens(model, &x, options, &mut budget, &mut stats, pilot)?;
        }
        if settings.grouped_heuristics {
            stats.grouped = grouped::improve(
                model,
                &x,
                options,
                &mut budget,
                began,
                &mut stats.nodes,
                &mut stats.seed,
            )?;
        }
    }
    stats.pivots = budget.pivots;
    Ok(stats)
}
fn certified_start(model: &Model, seed: &[f64], budget: &Budget<'_>) -> Option<f64> {
    incumbent::upper(model, seed).or_else(|| {
        budget
            .settings
            .rational_certification
            .then(|| {
                witness::upper(model, seed, budget, witness::ATTEMPT_WORK)
                    .0
                    .map(|w| w.upper)
            })
            .flatten()
    })
}
/// RENS: the sub-MIP of `model` in which every integer column that is
/// integral at the root optimum `x` is fixed and every other one is
/// restricted to its two neighbouring integers, when at least half of the
/// integer columns are fixed. It is solved with a node budget of 50 per
/// heuristic LP call. Its incumbents are feasible for
/// `model`, and only those are kept, as the search's start; its status and
/// bound say nothing about `model` and are discarded.
fn rens(
    model: &Model,
    x: &[f64],
    options: &Options,
    budget: &mut Budget<'_>,
    stats: &mut Stats,
    mut pilot: Option<&mut local_mip_bench::Trace<'_>>,
) -> Result<()> {
    let settings = budget.settings;
    let started = pilot.as_ref().map(|_| Instant::now());
    let before = (stats.nodes, budget.pivots);
    let mut data = model.data().clone();
    let (mut open, mut fixed) = (0, 0);
    for (j, &v) in x.iter().enumerate() {
        if !model.kinds()[j].is_integral() {
            continue;
        }
        let (lo, hi) = (
            data.variables.lower[j].ceil(),
            data.variables.upper[j].floor(),
        );
        if (v - v.round()).abs() <= 1e-6 {
            fixed += 1;
            let r = v.round().clamp(lo, hi);
            data.variables.lower[j] = r;
            data.variables.upper[j] = r;
        } else {
            data.variables.lower[j] = lo.max(v.floor());
            data.variables.upper[j] = hi.min(v.ceil());
            open += 1;
        }
    }
    let nodes = 50 * settings.heuristic_lp_calls as u64;
    let nodes = settings
        .node_limit
        .map_or(nodes, |n| n.saturating_sub(stats.nodes).min(nodes));
    // Like SCIP's minimum fixing rate: with fewer than half the integer
    // columns fixed, the sub-MIP is nearly the whole problem.
    if open == 0 || nodes == 0 || fixed < open {
        return Ok(());
    }
    let allowed = settings
        .root_heuristic_pivot_limit
        .map(|cap| cap.saturating_sub(stats.heuristic_pivots));
    let Some(r) = submip::solve(data, options, budget, nodes, allowed) else {
        return Ok(());
    };
    stats.nodes += r.nodes;
    stats.rens_nodes += r.nodes;
    stats.heuristic_pivots += r.iterations;
    if let Some(c) = r.candidate {
        if primal::candidate(
            model,
            c,
            options,
            &mut stats.seed,
            pilot
                .as_deref_mut()
                .map(|p| (p, "rens", (stats.nodes, budget.pivots))),
        )? {
            stats.rens_found += 1;
        }
    }
    if let Some((trace, started)) = pilot.zip(started) {
        trace.stage("rens", (stats.nodes, budget.pivots), before, started);
    }
    Ok(())
}
/// Removes cut rows (index `from` on) that are strictly slack at the root LP
/// optimum `x`. Optionally also removes tight rows with zero prices. A
/// certificate with zero price on a dropped row still applies to the
/// smaller LP. Dropping valid inequalities preserves integer feasibility.
fn prune_slack(
    model: &mut Model,
    from: usize,
    x: &[f64],
    retain: Option<(&[f64], usize)>,
    pool: Option<&mut cutpool::Pool>,
) -> Result<u64> {
    let a = model.matrix();
    let rows = model.rows();
    let slack = |i: usize| {
        let activity: f64 = (a.pattern.indptr[i]..a.pattern.indptr[i + 1])
            .map(|k| a.values[k] * x[a.pattern.indices[k]])
            .sum();
        let margin = |b: f64| 1e-6 * (1. + b.abs());
        (!rows.lower[i].is_finite() || activity > rows.lower[i] + margin(rows.lower[i]))
            && (!rows.upper[i].is_finite() || activity < rows.upper[i] - margin(rows.upper[i]))
    };
    let mut keep: Vec<bool> = (0..model.m())
        .map(|i| i < from || retain.map_or_else(|| !slack(i), |(duals, _)| duals[i] != 0.))
        .collect();
    if let Some((_, limit)) = retain.filter(|(_, limit)| *limit > 0) {
        let mut tight: Vec<_> = (from..model.m())
            .filter(|&i| !keep[i] && !slack(i))
            .collect();
        tight.sort_unstable_by_key(|&i| (a.pattern.indptr[i + 1] - a.pattern.indptr[i], i));
        for i in tight.into_iter().take(limit) {
            keep[i] = true;
        }
    }
    let removed = keep.iter().filter(|k| !**k).count() as u64;
    if removed == 0 {
        return Ok(0);
    }
    if let Some(pool) = pool {
        let cuts = (from..model.m())
            .filter(|&i| {
                !keep[i] && rows.lower[i] == f64::NEG_INFINITY && rows.upper[i].is_finite()
            })
            .take(cutpool::MAX_PENDING)
            .map(|i| certified_cuts::Cut {
                terms: (a.pattern.indptr[i]..a.pattern.indptr[i + 1])
                    .filter(|&k| a.values[k] != 0.)
                    .map(|k| (a.pattern.indices[k], a.values[k]))
                    .collect(),
                rhs: rows.upper[i],
                family: "root_pool",
            })
            .collect();
        pool.seed(cuts);
    }
    *model = retain_rows(model, &keep)?;
    Ok(removed)
}

/// Build a compact model, preserving the order of the retained rows.
pub(crate) fn retain_rows(model: &Model, keep: &[bool]) -> Result<Model> {
    let a = model.matrix();
    let rows = model.rows();
    let mut data = model.data().clone();
    let (mut indptr, mut indices, mut values) = (vec![0], Vec::new(), Vec::new());
    let (mut lower, mut upper) = (Vec::new(), Vec::new());
    for i in (0..model.m()).filter(|&i| keep[i]) {
        let range = a.pattern.indptr[i]..a.pattern.indptr[i + 1];
        indices.extend_from_slice(&a.pattern.indices[range.clone()]);
        values.extend_from_slice(&a.values[range]);
        indptr.push(values.len());
        lower.push(rows.lower[i]);
        upper.push(rows.upper[i]);
    }
    data.matrix.pattern.rows = lower.len();
    data.matrix.pattern.indptr = indptr;
    data.matrix.pattern.indices = indices;
    data.matrix.values = values;
    data.rows.lower = lower;
    data.rows.upper = upper;
    Model::new(data)
}
