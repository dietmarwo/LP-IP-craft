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
    pub mixed_covers: u64,
    pub mixed_cover_work: u64,
    pub path: u64,
    pub zero_half_cuts: u64,
    pub zero_half_work: u64,
    pub zero_half_attempts: u64,
    pub zero_half_generated: u64,
    pub lot_sizing_cuts: u64,
    pub lot_sizing_pivots: u64,
    pub choice_mass: u64,
    pub choice_precedence_rows: u64,
    pub choice_precedence_signs: u64,
    pub route_improvements: u64,
    pub route_work: usize,
    pub mixed_root: root_fix::Stats,
    pub root_probe: root_fix::ProbeStats,
    pub closed_by_incumbent: bool,
    pub numerical_cutoff_ready: bool,
    pub covers: u64,
    pub lifted: u64,
    pub exact_work: u64,
    pub gmi_work: u64,
    pub affine_gmi_rows: u64,
    pub affine_gmi_slacks: u64,
    pub probe_affine_calls: u64,
    pub probe_affine_trials: u64,
    pub probe_affine_patience_stops: u64,
    pub probe_affine_seconds: f64,
    pub probe_affine_links: u64,
    pub probe_affine_selected: u64,
    pub flow_work: u64,
    pub path_work: certified_cuts::PathStats,
    pub staged_cut_sweeps: u64,
    pub staged_cut_resolves: u64,
    pub staged_propagation_calls: u64,
    pub staged_propagated_bounds: u64,
    pub staged_propagated_fixings: u64,
    pub candidates: u64,
    pub rejected: u64,
    pub family_yield: [certified_cuts::Yield; cut_effort::FAMILIES.len()],
    pub family_selected: [u64; cut_effort::FAMILIES.len()],
    pub stage4_work: [u64; 2],
    pub stage4_polish_attempts: u64,
    pub stage4_polish_accepted: u64,
    pub stage4_polish_pivots: u64,
    pub family_checked: [u64; cut_effort::FAMILIES.len()],
    pub family_tight: [u64; cut_effort::FAMILIES.len()],
    pub family_priced: [u64; cut_effort::FAMILIES.len()],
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
    pub reduced_cost_search: submip::ReducedCostStats,
    pub grouped: grouped::Stats,
    pub bound: Option<f64>,
    pub initial_objective: Option<f64>,
    pub stages: Vec<String>,
    pub seed: Option<Vec<f64>>,
    pub primal: primal::Stats,
    pub stop: &'static str,
    pub added_generic_rows: usize,
    prior_heuristic_work: submip::WorkCredit,
}

impl Stats {
    pub(crate) fn seeded(nodes: u64, seed: Option<Vec<f64>>) -> Self {
        Self {
            nodes,
            seed,
            ..Self::default()
        }
    }

    pub fn heuristic_work(&self, pivots: u64) -> submip::WorkCredit {
        submip::WorkCredit {
            lp_pivots: self
                .prior_heuristic_work
                .lp_pivots
                .saturating_add(pivots.saturating_sub(self.heuristic_pivots)),
            heuristic_pivots: self
                .prior_heuristic_work
                .heuristic_pivots
                .saturating_add(self.heuristic_pivots),
        }
    }

    fn heuristic_allowance(&self, budget: &Budget<'_>) -> Option<u64> {
        let cap = budget
            .settings
            .root_heuristic_pivot_limit
            .map(|cap| cap.saturating_sub(self.heuristic_pivots));
        if budget.settings.heuristic_shared_work && budget.settings.heuristic_effort > 0. {
            let remaining = self
                .heuristic_work(budget.pivots)
                .remaining(budget.settings.heuristic_effort);
            Some(cap.map_or(remaining, |cap| cap.min(remaining)))
        } else {
            cap
        }
    }
}
fn number(v: Option<f64>) -> String {
    v.filter(|v| v.is_finite())
        .map_or_else(|| "null".into(), |v| v.to_string())
}

fn polish_stage4(lp: &mut Lp, budget: &mut Budget<'_>, stats: &mut Stats) -> Option<Status> {
    if budget.stop().is_some() || budget.settings.node_limit.is_some_and(|n| stats.nodes >= n) {
        return None;
    }
    stats.nodes += 1;
    stats.stage4_polish_attempts += 1;
    let before = budget.pivots;
    let result = lp
        .polish_residuals(budget)
        .unwrap_or(Status::NumericalFailure);
    stats.stage4_polish_pivots += budget.pivots - before;
    Some(budget.stop().unwrap_or(result))
}

struct TrackedRow {
    row: usize,
    family: usize,
}

struct CutSweep {
    order: Vec<usize>,
    work_limit: u64,
    work: u64,
    cuts: usize,
}

impl CutSweep {
    fn new(enabled: [bool; cut_effort::FAMILIES.len()]) -> Option<Self> {
        // Enabled row cuts see the results of earlier families in the sweep.
        let order: Vec<_> = [6, 7, 5, 0, 2, 1, 3, 4]
            .into_iter()
            .filter(|&i| enabled[i])
            .collect();
        (order.len() > 1).then_some(Self {
            order,
            work_limit: 0,
            work: 0,
            cuts: 0,
        })
    }

    fn begin(&mut self, work_limit: u64) {
        self.work_limit = work_limit;
        self.work = 0;
        self.cuts = 0;
    }

    fn share(&self, slot: usize, cuts: usize, aggregate: bool) -> (cut_effort::Work, usize) {
        let family = self.order[slot];
        let mut allocation = [0; cut_effort::FAMILIES.len()];
        if family == 7 && !aggregate {
            return (allocation, 0);
        }
        let remaining = self.order[slot..]
            .iter()
            .filter(|&&id| aggregate || id != 7)
            .count();
        let work = self.work_limit.saturating_sub(self.work);
        allocation[family] = work.div_ceil(remaining as u64);
        (
            allocation,
            cuts.saturating_sub(self.cuts).div_ceil(remaining),
        )
    }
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
    phase_deadline: Option<f64>,
    policy: Option<&root_policy::Policy>,
    lot_sizing: Option<lot_sizing::Separator>,
    prior_heuristic_work: submip::WorkCredit,
    mut pilot: Option<&mut local_mip_bench::Trace<'_>>,
) -> Result<Stats> {
    let mut stats = Stats {
        seed: start.map(|s| s.primal.clone()),
        prior_heuristic_work,
        ..Default::default()
    };
    let mut root_budget = policy.map(|_| root_policy::Policy::budget(settings));
    if let Some(until) = phase_deadline {
        let root = root_budget.get_or_insert_with(|| settings.clone());
        root.time_limit_seconds = Some(
            root.time_limit_seconds
                .map_or(until, |limit| limit.min(until)),
        );
    }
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
    let aggregate = settings.aggregated_cover_cuts
        && mixed_cover::aggregate_eligible(model, options.tolerances.feasibility);
    let generic_rounds = policy.map_or_else(
        || {
            if settings.gmi_cuts
                || settings.mir_cuts
                || settings.flow_cover_cuts
                || settings.mixed_integer_cover_cuts
                || settings.single_row_cover_cuts
                || settings.source_binary_cover_cuts
                || aggregate
                || settings.path_cuts
                || settings.zero_half_cuts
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
    let match_tolerance = settings.mip_plateau_tolerance.filter(|&t| t > 0.);
    let bound_lattice = settings.objective_lattice && incumbent::integer_lattice(original);
    let mut matched_upper = None;
    let mut families = policy.map_or([settings.gmi_cuts, settings.mir_cuts], |p| p.families);
    let mut sweep = if settings.root_cut_reoptimize && choice_mass.is_none() {
        CutSweep::new([
            families[0],
            families[1],
            settings.path_cuts,
            settings.flow_cover_cuts,
            settings.mixed_integer_cover_cuts,
            settings.single_row_cover_cuts,
            settings.source_binary_cover_cuts,
            aggregate,
        ])
    } else {
        None
    };
    let groups = sweep.as_ref().map_or(1, |sweep| sweep.order.len());
    let generic_stages = generic_rounds * groups;
    let rounds = (generic_stages + delay).max(if choice_mass.is_some() {
        settings.choice_mass_rounds
    } else {
        0
    });
    let mut stagnant = 0;
    let mut previous: Option<f64> = None;
    let mut previous_sweep: Option<f64> = None;
    let mut smoothed_progress = 0.;
    let probe_affine = settings.probing_affine_bounds
        && (!root::needs_finite_bounds(model) || settings.one_sided_root_fixing)
        && presolve::supported_arithmetic();
    let mut probe_bounds = None;
    let initial_nnz = model.nnz();
    const POLICY_EXACT_WORK: u64 = 4_000_000;
    stats.stop = "round_limit";
    // Rows from here on are root cuts; `last` is the latest accepted optimum
    // and the row count it belongs to.
    let mut last: Option<(usize, Vec<f64>)> = None;
    let mut last_reduced_costs = None;
    let mut last_bound = None;
    let mut observed_cuts = Vec::<TrackedRow>::new();
    let mut stage4_rows = Vec::new();
    let mut stage4_appended = false;
    for round in 0..=rounds {
        if budget.stop().is_some() || budget.settings.node_limit.is_some_and(|n| stats.nodes >= n) {
            stats.stop = "root_budget";
            break;
        }
        let generic = round >= delay && round - delay < generic_stages;
        let slot = round.saturating_sub(delay) % groups;
        let solve_lp = sweep.is_none() || last.as_ref().is_none_or(|(rows, _)| *rows != model.m());
        let t = Instant::now();
        if solve_lp {
            let before = (stats.nodes, budget.pivots);
            stats.nodes += 1;
            stats.staged_cut_resolves += u64::from(slot > 0);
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
        }
        let mut x = lp.point();
        let mut duals = lp.duals(model);
        let mut checked = accepted(model, model.variables(), &x, &duals, options, settings);
        let stage4_reopt = solve_lp && std::mem::take(&mut stage4_appended);
        if !checked && stage4_reopt {
            let pivots_before = budget.pivots;
            if let Some(polished) = polish_stage4(&mut lp, &mut budget, &mut stats) {
                if polished == Status::Optimal {
                    x = lp.point();
                    duals = lp.duals(model);
                    checked = accepted(model, model.variables(), &x, &duals, options, settings);
                    stats.stage4_polish_accepted += u64::from(checked);
                }
                if settings.mip_diagnostics {
                    stats.stages.push(format!(
                        "{{\"stage\":\"stage4_polish\",\"round\":{round},\"status\":\"{}\",\"accepted\":{checked},\"pivots\":{}}}",
                        polished.as_str(),
                        budget.pivots - pivots_before,
                    ));
                }
                if !checked {
                    // The attempt replaced the basis. Leave the previously
                    // checked bound as the only evidence for this pass.
                    last = None;
                }
            }
        }
        if !checked {
            stats.stop = if stage4_reopt && budget.stop().is_some() {
                "root_budget"
            } else {
                "lp_check"
            };
            break;
        }
        let objective = check::evaluate(model, &x, &options.tolerances)?.objective;
        if settings.mip_diagnostics && solve_lp {
            stats.family_checked.fill(0);
            stats.family_tight.fill(0);
            stats.family_priced.fill(0);
            let matrix = model.matrix();
            for cut in &observed_cuts {
                let i = cut.row;
                let family = cut.family;
                let range = matrix.pattern.indptr[i]..matrix.pattern.indptr[i + 1];
                let rhs = model.rows().upper[i];
                stats.family_checked[family] += 1;
                let margin = 1e-6 * (1. + rhs.abs());
                let priced = duals.row_duals[i] != 0.;
                let activity: f64 = range
                    .map(|k| matrix.values[k] * x[matrix.pattern.indices[k]])
                    .sum();
                stats.family_tight[family] += u64::from((rhs - activity).abs() <= margin);
                stats.family_priced[family] += u64::from(priced);
            }
        }
        last = Some((model.m(), x.clone()));
        if settings.root_reduced_cost_submip
            && (settings.root_incumbent_rounds == 0
                || options.threads != 1
                || settings.tree_threads != 1
                || !presolve::supported_arithmetic())
        {
            last_reduced_costs = Some(duals.reduced_costs.clone());
        }
        let bound = if !solve_lp {
            last_bound
        } else if settings.one_sided_mip && one_sided::open_sides(model) > 0 {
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
        #[cfg(feature = "decision-capture")]
        if settings.source_binary_cover_cuts || settings.aggregated_cover_cuts {
            decision_capture::stage4_point(
                round,
                model,
                &lp,
                &x,
                &duals,
                bound,
                options.tolerances.feasibility,
            );
        }
        last_bound = bound;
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
        if solve_lp {
            let next_family =
                sweep
                    .as_ref()
                    .filter(|_| generic)
                    .map_or_else(String::new, |sweep| {
                        format!(
                            ",\"next_family\":\"{}\"",
                            cut_effort::FAMILIES[sweep.order[slot]]
                        )
                    });
            stats.stages.push(format!("{{\"round\":{round}{next_family},\"status\":\"optimal\",\"bound\":{},\"objective\":{objective},\"seconds\":{},\"elapsed_seconds\":{},\"rows\":{},\"pivots\":{}}}",number(bound),t.elapsed().as_secs_f64(),began.elapsed().as_secs_f64(),model.m(),budget.pivots));
        }
        if let Some(b) = stats
            .bound
            .filter(|_| bound_lattice || match_tolerance.is_some())
        {
            let lower = oriented(model, b);
            let lattice_bound = if bound_lattice {
                lower.max(incumbent::lattice_ceil(lower))
            } else {
                lower
            };
            let upper = *matched_upper.get_or_insert_with(|| {
                stats
                    .seed
                    .as_deref()
                    .and_then(|seed| certified_start(original, seed, &budget))
            });
            if bound_lattice && upper == Some(lattice_bound) {
                stats.bound = Some(oriented(model, lattice_bound));
                stats.closed_by_incumbent = true;
                stats.stop = "certified_lattice_at_root";
                break;
            }
            if upper
                .zip(match_tolerance)
                .is_some_and(|(u, tolerance)| u == lower || plateau_gap(lower, u, tolerance))
            {
                stats.closed_by_incumbent = true;
                stats.stop = "certified_gap_at_root";
                break;
            }
        }
        if numerical_cutoff_reached(original, model, options, settings, &stats) {
            // This only ends separation. The tree still accounts for the
            // root and independently adopts the incumbent in original units.
            stats.numerical_cutoff_ready = true;
            stats.stop = "numerical_cutoff_at_root";
            break;
        }
        if slot == 0 {
            let progress_value = if settings.root_cut_smooth_progress {
                stats.bound.map(|b| oriented(model, b))
            } else {
                Some(objective)
            };
            if let Some((old, current)) = previous_sweep.zip(progress_value) {
                let raw = (current - old).abs() / (1. + old.abs());
                let stalled = if settings.root_cut_smooth_progress {
                    smoothed_progress = (2. * raw + smoothed_progress) / 3.;
                    smoothed_progress < settings.root_cut_progress
                } else {
                    (current - old).abs() < settings.root_cut_progress * (1. + old.abs())
                };
                stagnant = if stalled { stagnant + 1 } else { 0 };
            }
            previous_sweep = progress_value;
        }
        previous = Some(objective);
        if round == 0
            && settings.root_heuristics
            && budget.stop().is_none()
            && (!settings.heuristic_shared_work || stats.heuristic_allowance(&budget) != Some(0))
        {
            let settings_limit = stats.heuristic_allowance(&budget).map(|cap| {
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
            stats.primal = {
                #[cfg(feature = "work-budget")]
                let _scope = crate::work_budget::heuristic_scope();
                primal::run(
                    model,
                    &mut lp,
                    options,
                    &mut search,
                    &mut stats.nodes,
                    &mut stats.seed,
                    pilot.as_deref_mut(),
                    None,
                )?
            };
            matched_upper = None;
            stats.heuristic_pivots += search.pivots - budget.pivots;
            budget.pivots = search.pivots;
            if budget.stop().is_some() || settings.node_limit.is_some_and(|n| stats.nodes >= n) {
                break;
            }
            if numerical_cutoff_reached(original, model, options, settings, &stats) {
                // The pre-heuristic LP bound already covers this unchanged
                // root. A restore solve cannot improve this decision.
                stats.numerical_cutoff_ready = true;
                stats.stop = "numerical_cutoff_at_root";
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
        let max_terms = if round / groups >= 1 && families == [true, true] {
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
        if generic
            && cut_upper.zip(bound).is_some_and(|(upper, bound)| {
                (upper - oriented(model, bound)).max(0.) <= settings.root_cut_gap
            })
            && families.iter().any(|&x| x)
        {
            families.fill(false);
            stats.small_gap_skips += 1;
        }
        let aggregate_now =
            aggregate && mixed_cover::aggregate_eligible(model, options.tolerances.feasibility);
        let (allocations, cut_limit) = if let Some(sweep) = &mut sweep {
            if slot == 0 {
                sweep.begin(work);
                stats.staged_cut_sweeps += u64::from(generic);
            }
            let (share, cut_limit) = sweep.share(slot, settings.mip_cut_limit, aggregate_now);
            (Some(share), cut_limit)
        } else {
            (None, settings.mip_cut_limit)
        };
        let separate = generic
            && cut_limit > 0
            && (sweep.is_none() || allocations.is_some_and(|a| a.iter().any(|&v| v > 0)));
        let separation = (separate && settings.mip_diagnostics).then(Instant::now);
        let (mut selected, cuts) = if separate {
            let probe_bounds: &[(usize, transform::VariableBound)] = if probe_affine
                && ((settings.gmi_affine_bounds
                    && families[0]
                    && allocations.is_none_or(|a| a[0] > 0))
                    || (settings.path_cuts
                        && settings.path_cut_strategy == "transformed"
                        && allocations.is_none_or(|a| a[2] > 0)))
                && path_cmir::eligible(model, &x)
            {
                probe_bounds.get_or_insert_with(|| {
                    let started = settings.mip_diagnostics.then(Instant::now);
                    let probe = mip_presolve::probing_affine_bounds(
                        model,
                        options.tolerances.feasibility,
                        &budget,
                        Some(&x),
                    );
                    stats.probe_affine_calls += 1;
                    stats.probe_affine_seconds +=
                        started.map_or(0., |time| time.elapsed().as_secs_f64());
                    stats.probe_affine_trials += probe.probes;
                    stats.probe_affine_patience_stops += probe.patience_stops;
                    stats.probe_affine_links = probe.links.len() as u64;
                    probe.links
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
                    cut_limit,
                    probe_bounds,
                    feasibility: options.tolerances.feasibility,
                    allocations,
                    aggregate_eligible: aggregate_now,
                },
            )
        } else {
            (Vec::new(), certified_cuts::Stats::default())
        };
        let mut half_work = 0;
        if settings.zero_half_cuts && generic && slot + 1 == groups && budget.stop().is_none() {
            let work_limit = if let Some(sweep) = &sweep {
                sweep.work_limit.saturating_sub(sweep.work)
            } else {
                work
            };
            let (half, yield_stats) = crate::zero_half::separate(
                model,
                &x,
                &budget,
                work_limit.saturating_sub(cuts.work).min(200_000),
                cut_limit,
                options.tolerances.feasibility,
            );
            half_work = yield_stats.work;
            stats.zero_half_work += half_work;
            stats.zero_half_attempts += yield_stats.attempts;
            stats.zero_half_generated += yield_stats.generated;
            if !half.is_empty() {
                selected.extend(half);
                selected = certified_cuts::select(model, selected, &x, cut_limit, max_terms);
            }
        }
        if separate
            && settings.mip_diagnostics
            && (settings.source_binary_cover_cuts || settings.aggregated_cover_cuts)
        {
            let family = |index: usize| {
                let name = cut_effort::FAMILIES[index];
                let selected_count = selected.iter().filter(|c| c.family == name).count();
                format!(
                    "\"{name}\":{{\"attempts\":{},\"offered\":{},\"selected\":{},\"exact_work\":{}}}",
                    cuts.family_yield[index].attempts,
                    cuts.family_yield[index].offered,
                    selected_count,
                    cuts.family_work[index],
                )
            };
            stats.stages.push(format!(
                "{{\"stage\":\"stage4_separation\",\"round\":{round},\"rows\":{},\"objective\":{},\"bound\":{},{},{}}}",
                model.m(), number(Some(objective)), number(bound), family(6), family(7),
            ));
        }
        stats.added_generic_rows += selected.len();
        if let Some(separator) = choice_mass
            .as_mut()
            .filter(|_| round < settings.choice_mass_rounds)
        {
            let additional = separator.separate(&x, &budget);
            stats.choice_mass += additional.len() as u64;
            selected.extend(additional);
        }
        if separate && sweep.is_none() {
            // Stop an unsuccessful tableau or row family after a full round.
            for (active, family) in families.iter_mut().zip(["gmi", "mir"]) {
                *active &= selected.iter().any(|c| c.family == family);
            }
        }
        if let Some(sweep) = &mut sweep {
            sweep.work += cuts.work + half_work;
            sweep.cuts += selected.len();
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
        stats.mixed_cover_work += cuts.family_work[4];
        stats.stage4_work[0] += cuts.family_work[6];
        stats.stage4_work[1] += cuts.family_work[7];
        stats.path_work.add(&cuts.path);
        stats.candidates += cuts.candidates;
        stats.rejected += cuts.rejected;
        for (sum, current) in stats.family_yield.iter_mut().zip(cuts.family_yield) {
            sum.add(current);
        }
        stats.vubs = stats.vubs.max(cuts.vubs);
        let old_rows = model.m();
        stats.gmi += selected.iter().filter(|c| c.family == "gmi").count() as u64;
        stats.mir += selected.iter().filter(|c| c.family == "mir").count() as u64;
        stats.flow_covers += selected.iter().filter(|c| c.family == "flow_cover").count() as u64;
        stats.mixed_covers += selected
            .iter()
            .filter(|c| c.family == "mixed_cover")
            .count() as u64;
        stats.path += selected.iter().filter(|c| c.family == "path").count() as u64;
        stats.zero_half_cuts += selected.iter().filter(|c| c.family == "zero_half").count() as u64;
        for (offset, cut) in selected.iter().enumerate() {
            if let Some(family) = cut_effort::FAMILIES.iter().position(|&f| f == cut.family) {
                if settings.mip_diagnostics || family >= 6 {
                    stats.family_selected[family] += 1;
                }
                if settings.mip_diagnostics {
                    observed_cuts.push(TrackedRow {
                        row: old_rows + offset,
                        family,
                    });
                }
            }
        }
        stage4_rows.extend(
            selected
                .iter()
                .enumerate()
                .filter(|(_, cut)| cut_effort::STAGE4.contains(&cut.family))
                .map(|(offset, cut)| (old_rows + offset, cut.family)),
        );
        certified_cuts::append(model, &selected)?;
        stage4_appended = stage4_rows.last().is_some_and(|&(row, _)| row >= old_rows);
        #[cfg(feature = "decision-capture")]
        if settings.source_binary_cover_cuts || settings.aggregated_cover_cuts {
            decision_capture::stage4_cuts("appended", &selected, &x);
        }
        if settings.root_separation
            && slot + 1 == groups
            && (round < generic_rounds || choice_mass.is_none())
        {
            let c = cuts::separate(
                model,
                &x,
                settings.cover_lifting,
                options.tolerances.feasibility,
                cancel,
            )?;
            stats.covers += c.added as u64;
            stats.lifted += c.lifted as u64;
        }
        if model.m() == old_rows {
            if round < delay
                || sweep
                    .as_ref()
                    .is_some_and(|sweep| slot + 1 < groups || sweep.cuts > 0)
            {
                continue;
            }
            stats.stop = "no_selected_cut";
            break;
        }
        match lp.extend_rows(model, old_rows) {
            Ok(extended) => lp = extended,
            Err(_) if policy.is_some() || sweep.is_some() => {
                // Any appended inequalities passed the same validity checks
                // as manual separation. The tree can rebuild on that model.
                stats.stop = "basis_extension";
                break;
            }
            Err(e) => return Err(e),
        }
        stats.basis_reuses += 1;
        if (sweep.is_some() || settings.root_cut_smooth_progress)
            && settings.root_cut_propagation
            && (!root::needs_finite_bounds(model) || settings.one_sided_root_fixing)
        {
            stats.staged_propagation_calls += 1;
            if let Some((bounds, tightened, fixed)) =
                propagate_after_cuts(model, options, &budget, stats.seed.as_deref())
            {
                let mut data = model.data().clone();
                data.variables = bounds;
                let next = Model::new(data)?;
                lp.set_bounds(&next.variables().lower, &next.variables().upper)?;
                *model = next;
                stats.staged_propagated_bounds += tightened;
                stats.staged_propagated_fixings += fixed;
            }
        }
    }
    if let Some((first, final_value)) = stats.initial_objective.zip(previous) {
        stats.cut_pool.root_progress = oriented(model, final_value - first).max(0.);
    }
    if let Some((rows, x)) =
        last.filter(|_| !stats.closed_by_incumbent && !stats.numerical_cutoff_ready)
    {
        if let Some(costs) = last_reduced_costs.filter(|_| rows == model.m()) {
            reduced_cost_search(
                model,
                original,
                &x,
                &costs,
                options,
                &mut budget,
                &mut stats,
            )?;
        }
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
        if rows == model.m() && model.m() > cuts_from && choice_mass.is_none() {
            let selection = settings
                .lot_sizing_zero_dual_limit
                .filter(|_| rows == model.m() && stats.lot_sizing_cuts > 0)
                .map(|limit| (lp.duals(model).row_duals, limit));
            let retain = selection
                .as_ref()
                .map(|(prices, limit)| (prices.as_slice(), *limit));
            let pool = (settings.node_separation && settings.node_cut_source != "mir")
                .then_some(&mut stats.cut_pool);
            stats.pruned = prune_slack(model, cuts_from, &x, retain, pool, &stage4_rows)?;
        }
        if settings.root_heuristics && budget.stop().is_none() {
            rens(model, &x, options, &mut budget, &mut stats, pilot)?;
        }
        if settings.grouped_heuristics {
            let limit = settings
                .heuristic_shared_work
                .then(|| stats.heuristic_allowance(&budget))
                .flatten();
            let controls = limit.map(|limit| {
                let mut controls = budget.settings.clone();
                let end = budget.pivots.saturating_add(limit);
                controls.iteration_limit =
                    Some(controls.iteration_limit.map_or(end, |cap| cap.min(end)));
                controls
            });
            let mut search = Budget {
                settings: controls.as_ref().unwrap_or(budget.settings),
                ..budget
            };
            stats.grouped = grouped::improve(
                model,
                &x,
                options,
                &mut search,
                began,
                &mut stats.nodes,
                &mut stats.seed,
            )?;
            if settings.heuristic_shared_work {
                stats.heuristic_pivots += search.pivots - budget.pivots;
            }
            budget.pivots = search.pivots;
        }
    }
    stats.pivots = budget.pivots;
    Ok(stats)
}

fn propagate_after_cuts(
    model: &Model,
    options: &Options,
    budget: &Budget<'_>,
    seed: Option<&[f64]>,
) -> Option<(Bounds, u64, u64)> {
    let feasibility = options.tolerances.feasibility;
    let mut bounds = model.variables().clone();
    let mut changes = Vec::new();
    let mut integer = propagate::Domain::new(model, true, feasibility);
    let mut mixed = mixed::Domain::new(model, true, feasibility);
    // The checked LP and tree handle an inconsistent box. This pass
    // supplies only bounds for a consistent root.
    if !integer.apply(&mut bounds, &mut changes, budget)
        || !mixed.apply(model, &mut bounds, &mut changes, budget)
        || budget.stop().is_some()
    {
        return None;
    }
    changes.sort_unstable();
    changes.dedup();
    if changes.is_empty()
        || seed.is_some_and(|point| {
            changes.iter().any(|&j| {
                point[j] < bounds.lower[j] - feasibility || point[j] > bounds.upper[j] + feasibility
            })
        })
    {
        return None;
    }
    let fixed = changes
        .iter()
        .filter(|&&j| {
            model.kinds()[j].is_integral()
                && bounds.lower[j] == bounds.upper[j]
                && model.variables().lower[j] < model.variables().upper[j]
        })
        .count() as u64;
    Some((bounds, changes.len() as u64, fixed))
}

pub(crate) fn reduced_cost_search(
    model: &Model,
    original: &Model,
    point: &[f64],
    reduced_costs: &[f64],
    options: &Options,
    budget: &mut Budget<'_>,
    stats: &mut Stats,
) -> Result<()> {
    let settings = budget.settings;
    let node_cap = settings.root_reduced_cost_submip_nodes;
    let pivot_cap = node_cap.saturating_mul(64);
    let child_seconds = node_cap as f64 / 64.;
    let nodes = settings.node_limit.map_or(node_cap, |cap| {
        cap.saturating_sub(stats.nodes).min(node_cap)
    });
    let pivots = stats
        .heuristic_allowance(budget)
        .map_or(pivot_cap, |cap| cap.min(pivot_cap));
    if settings.heuristic_lp_calls == 0 || nodes == 0 || pivots == 0 || budget.stop().is_some() {
        return Ok(());
    }
    let Some(neighborhood) = submip::reduced_cost_neighborhood(
        model,
        point,
        reduced_costs,
        &options.tolerances,
        settings.dual_tolerance,
    ) else {
        return Ok(());
    };
    let mut child = settings.clone();
    let elapsed = budget.start.elapsed().as_secs_f64();
    let deadline = elapsed
        + settings
            .time_limit_seconds
            .map_or(child_seconds, |t| (0.1 * t).min(child_seconds));
    child.time_limit_seconds = Some(
        settings
            .time_limit_seconds
            .map_or(deadline, |t| t.min(deadline)),
    );
    let mut search = Budget {
        settings: &child,
        ..*budget
    };
    let Some(result) = submip::solve(neighborhood.data, options, &mut search, nodes, Some(pivots))
    else {
        return Ok(());
    };
    budget.pivots = search.pivots;
    stats.nodes += result.nodes;
    stats.heuristic_pivots += result.iterations;
    let mut found = false;
    if let Some(candidate) = result.candidate {
        found = primal::candidate(original, candidate, options, &mut stats.seed, None)?;
    }
    stats.reduced_cost_search.add(submip::ReducedCostStats {
        calls: 1,
        nodes: result.nodes,
        pivots: result.iterations,
        fixed: neighborhood.fixed as u64,
        found: u64::from(found),
    });
    Ok(())
}

fn numerical_cutoff_reached(
    original: &Model,
    model: &Model,
    options: &Options,
    settings: &NativeOptions,
    stats: &Stats,
) -> bool {
    if settings.incumbent_policy != IncumbentPolicy::Numerical
        || (settings.one_sided_mip && one_sided::open_sides(model) > 0)
    {
        return false;
    }
    stats
        .seed
        .as_deref()
        .zip(stats.bound)
        .is_some_and(|(seed, bound)| {
            // The root driver hands this same seed to tree admission.
            check::evaluate(original, seed, &options.tolerances)
                .is_ok_and(|evaluation| evaluation.feasible_candidate)
                && cutoff_policy::qualify(original, model, seed, options, settings)
                    .is_some_and(|cutoff| oriented(model, bound) >= cutoff.upper)
        })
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
    let allowed = stats.heuristic_allowance(budget);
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
    stage4_rows: &[(usize, &'static str)],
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
                family: stage4_rows
                    .binary_search_by_key(&i, |&(row, _)| row)
                    .map_or("root_pool", |index| stage4_rows[index].1),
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stage4_residual_polish_respects_existing_pivot_node_and_cancel_limits() {
        let model = Model::new(lp_ip_craft::ModelData {
            sense: Sense::Minimize,
            objective: vec![1.],
            objective_offset: 0.,
            variables: Bounds::new(vec![0.], vec![2.]),
            kinds: vec![lp_ip_craft::VariableKind::Continuous],
            matrix: lp_ip_craft::CsrMatrix::from_dense(1, 1, &[1.]).unwrap(),
            rows: Bounds::new(vec![1.], vec![f64::INFINITY]),
        })
        .unwrap();
        let options = Options::default();
        let started = Instant::now();
        for (pivots, nodes, cancelled) in [(1, 0, false), (0, 1, false), (0, 0, true)] {
            let settings = NativeOptions {
                iteration_limit: Some(1),
                node_limit: Some(1),
                ..Default::default()
            };
            let cancel = CancellationToken::default();
            if cancelled {
                cancel.cancel();
            }
            let mut budget = Budget {
                start: started,
                settings: &settings,
                cancel: &cancel,
                pivots,
            };
            let mut stats = Stats {
                nodes,
                ..Default::default()
            };
            let mut lp = Lp::new(
                &model,
                &[true],
                &[true],
                controls(&model, &options, &settings),
            )
            .unwrap();
            assert_eq!(polish_stage4(&mut lp, &mut budget, &mut stats), None);
            assert_eq!(budget.pivots, pivots);
            assert_eq!((stats.nodes, stats.stage4_polish_attempts), (nodes, 0));
        }
        let settings = NativeOptions {
            iteration_limit: Some(2),
            ..Default::default()
        };
        let cancel = CancellationToken::default();
        let mut budget = Budget {
            start: started,
            settings: &settings,
            cancel: &cancel,
            pivots: 1,
        };
        let mut stats = Stats::default();
        let mut lp = Lp::new(
            &model,
            &[true],
            &[true],
            controls(&model, &options, &settings),
        )
        .unwrap();
        assert_eq!(
            polish_stage4(&mut lp, &mut budget, &mut stats),
            Some(Status::IterationLimit)
        );
        assert_eq!(budget.pivots, 2);
        assert_eq!(
            (
                stats.nodes,
                stats.stage4_polish_attempts,
                stats.stage4_polish_pivots
            ),
            (1, 1, 1)
        );
    }

    #[test]
    fn numerical_root_stop_requires_an_original_coordinate_seed_and_a_bound() {
        let original = Model::new(lp_ip_craft::ModelData {
            sense: Sense::Maximize,
            objective: vec![2.],
            objective_offset: -3.,
            variables: Bounds::new(vec![0.], vec![1.]),
            kinds: vec![lp_ip_craft::VariableKind::Binary],
            matrix: lp_ip_craft::CsrMatrix::from_dense(1, 1, &[1.]).unwrap(),
            rows: Bounds::new(vec![f64::NEG_INFINITY], vec![0.]),
        })
        .unwrap();
        let mut relaxed = original.data().clone();
        relaxed.rows.upper[0] = 1.;
        let relaxed = Model::new(relaxed).unwrap();
        let settings = NativeOptions {
            incumbent_policy: IncumbentPolicy::Numerical,
            ..Default::default()
        };
        let options = Options::default();
        let mut stats = Stats {
            seed: Some(vec![1.]),
            bound: Some(-1.),
            ..Default::default()
        };
        assert!(!numerical_cutoff_reached(
            &original, &relaxed, &options, &settings, &stats,
        ));
        stats.seed = Some(vec![0.]);
        stats.bound = None;
        assert!(!numerical_cutoff_reached(
            &original, &original, &options, &settings, &stats,
        ));
        stats.bound = Some(-3.);
        assert!(numerical_cutoff_reached(
            &original, &original, &options, &settings, &stats,
        ));
        assert_eq!(stats.bound, Some(-3.));
        assert!(!stats.closed_by_incumbent);
    }

    #[test]
    fn cut_sweep_reserves_work_and_cut_slots_for_later_families() {
        let mut sweep =
            CutSweep::new([true, true, true, true, false, false, false, false]).unwrap();
        assert_eq!(sweep.order, [0, 2, 1, 3]);
        sweep.begin(100);
        assert_eq!(sweep.share(0, 16, false), ([25, 0, 0, 0, 0, 0, 0, 0], 4));
        sweep.work = 10;
        sweep.cuts = 1;
        assert_eq!(sweep.share(1, 16, false), ([0, 0, 30, 0, 0, 0, 0, 0], 5));
        sweep.work = 110;
        assert_eq!(sweep.share(2, 16, false).0, [0; cut_effort::FAMILIES.len()]);

        assert!(CutSweep::new([true, false, false, false, false, false, false, false]).is_none());
    }

    #[test]
    fn cut_sweep_reassigns_aggregate_work_after_its_last_wide_domain_disappears() {
        let mut sweep =
            CutSweep::new([true, true, false, false, false, false, true, true]).unwrap();
        sweep.begin(120);
        assert_eq!(sweep.order, [6, 7, 0, 1]);
        assert_eq!(
            (sweep.share(0, 12, true).0[6], sweep.share(0, 12, true).1),
            (30, 3)
        );
        assert_eq!(
            (sweep.share(0, 12, false).0[6], sweep.share(0, 12, false).1),
            (40, 4)
        );
        sweep.work = 30;
        sweep.cuts = 3;
        assert_eq!(
            sweep.share(1, 12, false),
            ([0; cut_effort::FAMILIES.len()], 0)
        );
        assert_eq!(
            (sweep.share(2, 12, false).0[0], sweep.share(2, 12, false).1),
            (45, 5)
        );
    }

    #[test]
    fn staged_propagation_tightens_a_mixed_root_box_and_preserves_the_seed() {
        let model = Model::new(lp_ip_craft::ModelData {
            sense: Sense::Minimize,
            objective: vec![0.; 3],
            objective_offset: 0.,
            variables: Bounds::new(vec![0.; 3], vec![1., 1., 10.]),
            kinds: vec![
                lp_ip_craft::VariableKind::Binary,
                lp_ip_craft::VariableKind::Binary,
                lp_ip_craft::VariableKind::Continuous,
            ],
            matrix: lp_ip_craft::CsrMatrix::from_dense(2, 3, &[1., 1., 0., -1., 0., 1.]).unwrap(),
            rows: Bounds::new(vec![f64::NEG_INFINITY; 2], vec![0.; 2]),
        })
        .unwrap();
        let settings = NativeOptions::default();
        let options = Options::default();
        let cancel = CancellationToken::default();
        let budget = Budget {
            start: Instant::now(),
            settings: &settings,
            cancel: &cancel,
            pivots: 0,
        };
        let (box_bounds, changes, fixed) =
            propagate_after_cuts(&model, &options, &budget, Some(&[0.; 3])).unwrap();
        assert_eq!((changes, fixed), (3, 2));
        assert_eq!(&box_bounds.upper[..2], [0.; 2]);
        assert!(box_bounds.upper[2] <= 1e-12);
        assert!(propagate_after_cuts(&model, &options, &budget, Some(&[1., 0., 0.])).is_none());
    }
}
