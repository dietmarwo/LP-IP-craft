//! Root transformations. Matrix shape is frozen before the numerical engine.
use crate::*;
use lp_ip_craft::CsrMatrix;

#[derive(Clone, Copy, Debug, PartialEq)]
enum Side {
    Lower,
    Upper,
}
#[derive(Clone, Copy, Debug)]
struct BoundOwner {
    row: usize,
    col: usize,
    a: f64,
    side: Side,
}
struct Reduction {
    model: Model,
    rows: Vec<usize>,
    owners: Vec<BoundOwner>,
}

// Prove a*q=b in real arithmetic, including subnormal operands. Multiplication
// of two 53-bit significands fits u128; no rounded-product equality shortcut.
pub(crate) fn exact_product(a: f64, q: f64, b: f64) -> bool {
    fn parts(v: f64) -> (bool, u128, i32) {
        let bits = v.to_bits();
        let e = ((bits >> 52) & 2047) as i32;
        let mant = (bits & ((1u64 << 52) - 1)) | if e == 0 { 0 } else { 1u64 << 52 };
        (
            bits >> 63 != 0,
            mant as u128,
            if e == 0 { -1074 } else { e - 1075 },
        )
    }
    if !a.is_finite() || !q.is_finite() || !b.is_finite() {
        return false;
    }
    if a == 0. || q == 0. {
        return b == 0.;
    }
    if b == 0. {
        return false;
    }
    let (sa, ma, ea) = parts(a);
    let (sq, mq, eq) = parts(q);
    let (sb, mb, eb) = parts(b);
    let product = ma * mq;
    let shift = product.trailing_zeros();
    let bs = mb.trailing_zeros();
    sa ^ sq == sb && product >> shift == mb >> bs && ea + eq + shift as i32 == eb + bs as i32
}

fn singleton(model: &Model) -> Result<Option<Reduction>> {
    let mut bounds = model.variables().clone();
    let mut rows = Vec::with_capacity(model.m());
    let mut owners = Vec::new();
    let mut removed = 0;
    let a = model.matrix();
    for i in 0..model.m() {
        let mut entries =
            (a.pattern.indptr[i]..a.pattern.indptr[i + 1]).filter(|&k| a.values[k] != 0.);
        let k = entries.next();
        let single = k.is_some() && entries.next().is_none();
        if !single {
            rows.push(i);
            continue;
        }
        let k = k.unwrap();
        let c = a.values[k];
        let j = a.pattern.indices[k];
        let l = model.rows().lower[i];
        let u = model.rows().upper[i];
        if [l, u]
            .iter()
            .any(|&b| b.is_finite() && !exact_product(c, b / c, b))
        {
            rows.push(i);
            continue;
        }
        let (lo, hi) = if c > 0. {
            (l / c, u / c)
        } else {
            (u / c, l / c)
        };
        if lo > bounds.upper[j] || hi < bounds.lower[j] {
            return Ok(None);
        }
        if lo > bounds.lower[j] {
            bounds.lower[j] = lo;
            owners.push(BoundOwner {
                row: i,
                col: j,
                a: c,
                side: Side::Lower,
            });
        }
        if hi < bounds.upper[j] {
            bounds.upper[j] = hi;
            owners.push(BoundOwner {
                row: i,
                col: j,
                a: c,
                side: Side::Upper,
            });
        }
        removed += 1;
    }
    if removed == 0 {
        return Ok(None);
    }
    let mut data = model.data().clone();
    data.variables = bounds;
    let mut ptr = vec![0];
    let mut indices = Vec::new();
    let mut values = Vec::new();
    for &i in &rows {
        let r = a.pattern.indptr[i]..a.pattern.indptr[i + 1];
        indices.extend_from_slice(&a.pattern.indices[r.clone()]);
        values.extend_from_slice(&a.values[r]);
        ptr.push(indices.len());
    }
    data.matrix = CsrMatrix::new(rows.len(), model.n(), ptr, indices, values);
    data.rows = Bounds::new(
        rows.iter().map(|&i| model.rows().lower[i]).collect(),
        rows.iter().map(|&i| model.rows().upper[i]).collect(),
    );
    Ok(Some(Reduction {
        model: Model::new(data)?,
        rows,
        owners,
    }))
}

pub(crate) fn singleton_model(model: &Model) -> Result<Option<Model>> {
    Ok(singleton(model)?.map(|reduction| reduction.model))
}

fn restore(original: &Model, reduced: &Reduction, duals: &mut Duals) {
    let mut y = vec![0.; original.m()];
    for (&i, &v) in reduced.rows.iter().zip(&duals.row_duals) {
        if let Some(slot) = y.get_mut(i) {
            *slot = v;
        }
    }
    let mut z = duals.reduced_costs.clone();
    for h in reduced.owners.iter().rev() {
        let s = oriented(original, z[h.col]);
        if (s > 0. && h.side == Side::Lower) || (s < 0. && h.side == Side::Upper) {
            y[h.row] += z[h.col] / h.a;
            z[h.col] = 0.;
        }
    }
    original.matrix().multiply_transpose(&y, &mut z);
    for (v, &c) in z.iter_mut().zip(original.objective()) {
        *v = c - *v;
    }
    duals.row_duals = y;
    duals.reduced_costs = z;
}

fn record_chain(
    result: &mut SolveResult,
    mode: BalanceChainCuts,
    chain: &balance_chain::Analysis,
    seconds: f64,
    rows: usize,
) {
    if mode == BalanceChainCuts::Off {
        return;
    }
    for (name, value) in [
        ("balance_chain_cuts", mode.as_str().into()),
        ("diagnostics.balance_chain_rows", rows.to_string()),
        (
            "diagnostics.balance_chain_balances",
            chain.balances.to_string(),
        ),
        (
            "diagnostics.balance_chain_intervals",
            chain.intervals.to_string(),
        ),
        ("diagnostics.balance_chain_work", chain.work.to_string()),
        (
            "diagnostics.balance_chain_count",
            chain.disjoint_count.to_string(),
        ),
        (
            "diagnostics.balance_chain_attempts",
            chain.attempts.to_string(),
        ),
        ("diagnostics.balance_chain_seconds", seconds.to_string()),
    ] {
        if let Some((_, v)) = result
            .backend
            .effective_options
            .iter_mut()
            .find(|(k, _)| k == name)
        {
            *v = value;
        } else {
            result.backend.effective_options.push((name.into(), value));
        }
    }
    if !chain.derivations.is_empty() {
        result.backend.effective_options.push((
            "diagnostics.balance_chain_derivations".into(),
            chain.derivations.clone(),
        ));
    }
}

/// What the balance-chain pass found, applied to every result the root
/// returns after it.
struct ChainPass<'a> {
    mode: BalanceChainCuts,
    analysis: &'a balance_chain::Analysis,
    seconds: f64,
    applied: usize,
    bound: Option<f64>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum OriginalObjectiveIssue {
    Candidate,
    BoundConflict,
}

/// Distinguish an ordinary tolerance-feasible point from one that can
/// support a final objective conclusion after MIP root rewriting.
fn original_objective_issue(
    model: &Model,
    options: &Options,
    result: &SolveResult,
) -> Result<Option<OriginalObjectiveIssue>> {
    if !model.is_mip() || !matches!(result.status, Status::Optimal | Status::NumericalFailure) {
        return Ok(None);
    }
    let Some(point) = &result.candidate else {
        return Ok(None);
    };
    let evaluation = check::evaluate(model, point, &options.tolerances)?;
    let margin = cutoff_policy::objective_margin(model, options);
    let objective = oriented(model, evaluation.objective);
    // Reported objectives can lose a representable step at a large offset.
    // That step does not permit tolerance scaled by the size of the offset.
    let rounding = up(objective) - objective;
    let contradicted = result
        .best_bound
        .is_some_and(|bound| oriented(model, bound) - objective > margin + rounding);
    if contradicted {
        return Ok(Some(OriginalObjectiveIssue::BoundConflict));
    }
    Ok(
        original_residual_issue(model, point, &evaluation, options, margin)
            .then_some(OriginalObjectiveIssue::Candidate),
    )
}

/// A tolerance-feasible point still needs a check for amplified residuals
/// before it can be used for a final objective conclusion.
pub(crate) fn original_residual_issue(
    model: &Model,
    point: &[f64],
    evaluation: &lp_ip_craft::Evaluation,
    options: &Options,
    margin: f64,
) -> bool {
    if parallel_rows::weak_equality_residual(model, point, options.tolerances.feasibility) {
        return true;
    }
    if evaluation.primal_violation == 0. {
        return false;
    }
    // Keep the existing tolerance contract for ordinary row residuals. An
    // ill-scaled violated row is a reason to check original coordinates
    // more closely, including when its own columns carry no objective cost.
    let scale = model
        .objective()
        .iter()
        .fold(0.0_f64, |s, c| s.max(c.abs()));
    let matrix = model.matrix();
    let amplified = evaluation
        .row_activity
        .iter()
        .enumerate()
        .any(|(i, &activity)| {
            let violation =
                (model.rows().lower[i] - activity).max(activity - model.rows().upper[i]);
            if violation <= 0. {
                return false;
            }
            let smallest = matrix.values[matrix.pattern.indptr[i]..matrix.pattern.indptr[i + 1]]
                .iter()
                .map(|coefficient| coefficient.abs())
                .filter(|&coefficient| coefficient > 0.)
                .fold(f64::INFINITY, f64::min);
            violation * (scale / smallest) > margin
        });
    amplified && cutoff_policy::guarded_rows(model, point, margin).is_none()
}

/// Mark a root answer as a numerical failure at `site`.
fn reject(result: &mut SolveResult, message: &str, site: &str) {
    result.status = Status::NumericalFailure;
    result.message = message.into();
    result.best_bound = None;
    result
        .backend
        .effective_options
        .retain(|(k, _)| k != "diagnostics.failure_site");
    result
        .backend
        .effective_options
        .push(("diagnostics.failure_site".into(), site.into()));
}

impl ChainPass<'_> {
    /// An optimal answer below the structural bound contradicts one of them.
    fn contradicts(&self, result: &SolveResult, options: &Options) -> bool {
        result.status == Status::Optimal
            && self.bound.is_some_and(|bound| {
                result
                    .evaluation
                    .as_ref()
                    .is_some_and(|e| e.objective + options.tolerances.feasibility < bound)
            })
    }

    fn finish(&self, result: &mut SolveResult, options: &Options) {
        if self.contradicts(result, options) {
            reject(
                result,
                "optimal objective below the balance-chain bound",
                "balance_chain_bound_above_incumbent",
            );
        }
        record_chain(result, self.mode, self.analysis, self.seconds, self.applied);
        // The structural bound holds for every feasible point; it says nothing
        // about an infeasible or unbounded answer.
        if let Some(bound) = self.bound.filter(|_| {
            !matches!(
                result.status,
                Status::Infeasible | Status::Unbounded | Status::InfeasibleOrUnbounded
            )
        }) {
            result.best_bound = Some(result.best_bound.map_or(bound, |old| old.max(bound)));
        }
    }
}

/// An independent structural lower bound and a feasible witness of the same
/// cost suffice to conclude the solve without constructing an LP.
fn chain_optimum(
    model: &Model,
    options: &Options,
    budget: &Budget<'_>,
    candidate: &[f64],
    bound: f64,
    caller_start: bool,
) -> Result<Option<SolveResult>> {
    if needs_finite_bounds(model) || budget.stop().is_some() {
        return Ok(None);
    }
    let began = Instant::now();
    let evaluation = check::evaluate(model, candidate, &options.tolerances)?;
    if !evaluation.feasible_candidate
        || (evaluation.objective - bound).abs() > options.tolerances.feasibility
    {
        return Ok(None);
    }
    let direct = incumbent::upper(model, candidate).is_some_and(|upper| upper == bound);
    let point = if direct {
        candidate.to_vec()
    } else if budget.settings.rational_certification {
        match witness::upper(model, candidate, budget, witness::ATTEMPT_WORK).0 {
            Some(w) if w.upper == bound => w.point,
            _ => return Ok(None),
        }
    } else {
        return Ok(None);
    };
    let e = check::evaluate(model, &point, &options.tolerances)?;
    if !e.feasible_candidate
        || (e.objective - bound).abs() > options.tolerances.feasibility
        || budget.stop().is_some()
    {
        return Ok(None);
    }
    let time = budget.start.elapsed().as_secs_f64();
    let mut report = BackendReport::new("native");
    report.version = Some(env!("CARGO_PKG_VERSION").into());
    report.raw_status = Some(Status::Optimal.as_str().into());
    report.effective_options = effective_options(budget.settings);
    report.effective_options.retain(|(k, _)| k != "algorithm");
    report
        .effective_options
        .push(("algorithm".into(), "native_balance_chain_bound".into()));
    report.effective_options.push((
        "diagnostics.balance_chain_witness".into(),
        if direct { "dyadic" } else { "rational" }.into(),
    ));
    if budget.settings.mip_diagnostics {
        report.effective_options.push(("diagnostics.mip_search".into(), format!(
            "{{\"scope\":\"balance_chain_bound\",\"events\":[{{\"kind\":\"certified_incumbent\",\"elapsed_seconds\":{time},\"nodes\":0,\"global_bound\":{bound},\"objective\":{bound}}}]}}"
        )));
    }
    report.start_status = if caller_start {
        StartStatus::Evaluated
    } else {
        StartStatus::NotProvided
    };
    report.total_seconds = time;
    report.check_seconds = began.elapsed().as_secs_f64();
    report.conversion_seconds = (time - report.check_seconds).max(0.);
    let mut result = SolveResult::empty(
        Status::Optimal,
        "Native numerical solve with matched structural bound",
        report,
    );
    result.candidate = Some(point);
    result.evaluation = Some(e);
    result.best_bound = Some(bound);
    Ok(Some(result))
}

fn slack_optimum(
    model: &Model,
    options: &Options,
    budget: &Budget<'_>,
) -> Result<Option<SolveResult>> {
    let Some(proof) = crate::integral_slack::prove(model, budget) else {
        return Ok(None);
    };
    let checked_at = Instant::now();
    let evaluation = check::evaluate(model, &proof.point, &options.tolerances)?;
    if !evaluation.feasible_candidate
        || evaluation.objective != proof.value
        || budget.stop().is_some()
    {
        return Ok(None);
    }
    let mut report = BackendReport::new("native");
    report.version = Some(env!("CARGO_PKG_VERSION").into());
    report.raw_status = Some(Status::Optimal.as_str().into());
    report.effective_options = effective_options(budget.settings);
    report
        .effective_options
        .retain(|(name, _)| name != "algorithm");
    report.effective_options.extend([
        ("algorithm".into(), "native_integral_slack_reduction".into()),
        (
            "diagnostics.integral_slack_local_rows".into(),
            proof.local_rows.to_string(),
        ),
        (
            "diagnostics.integral_slack_fixed_integers".into(),
            proof.fixed_integers.to_string(),
        ),
        (
            "diagnostics.integral_slack_aggregate_values".into(),
            proof.aggregate_values.to_string(),
        ),
    ]);
    report.total_seconds = budget.start.elapsed().as_secs_f64();
    report.solve_seconds = checked_at.duration_since(budget.start).as_secs_f64();
    report.check_seconds = checked_at.elapsed().as_secs_f64();
    report.time_budget_exceeded = budget
        .settings
        .time_limit_seconds
        .is_some_and(|limit| report.total_seconds > limit);
    let mut result = SolveResult::empty(Status::Optimal, "Exact integer local-value proof", report);
    result.candidate = Some(proof.point);
    result.evaluation = Some(evaluation);
    result.best_bound = Some(proof.value);
    Ok(Some(result))
}

fn jump_anchor(model: &Model) -> Vec<f64> {
    let bounds = model.variables();
    (0..model.n())
        .map(|j| {
            let prefer = if oriented(model, model.objective()[j]) < 0. {
                bounds.upper[j]
            } else {
                bounds.lower[j]
            };
            if prefer.is_finite() {
                prefer
            } else {
                0.0_f64.clamp(bounds.lower[j], bounds.upper[j])
            }
        })
        .collect()
}

pub(crate) fn solve(
    solver: &mut NativeSolver,
    model: &Model,
    options: &Options,
    start: Option<&WarmStart>,
    cancel: &CancellationToken,
) -> Result<SolveResult> {
    solve_observed(solver, model, options, start, cancel, None)
}

pub(crate) fn cold_structural_solve(
    model: &Model,
    options: &Options,
    budget: &Budget<'_>,
    allow_portfolio: bool,
    subset_bound: &mut Option<f64>,
) -> Result<Option<SolveResult>> {
    if allow_portfolio && budget.settings.stage6_primal_portfolio && options.threads == 1 {
        if let Some(result) = edge_coloring::solve(model, options, budget)? {
            return Ok(Some(result));
        }
    }
    multiple_subset_sum::solve(model, options, budget, subset_bound)
}

pub(crate) fn solve_observed(
    solver: &mut NativeSolver,
    model: &Model,
    options: &Options,
    start: Option<&WarmStart>,
    cancel: &CancellationToken,
    mut pilot: Option<&mut local_mip_bench::Trace<'_>>,
) -> Result<SolveResult> {
    options.validate()?;
    solver.settings.validate()?;
    if let Some(s) = start {
        if s.primal.len() != model.n() || s.primal.iter().any(|v| !v.is_finite()) {
            return Err(Error::InvalidInput(
                "start must contain n finite values".into(),
            ));
        }
    }
    if solver.settings.presolve
        && solver.settings.lp_singleton_columns
        && !model.is_mip()
        && start.is_none()
        && pilot.is_none()
        && presolve::supported_arithmetic()
    {
        return crate::lp_postsolve::solve(solver, model, options, cancel);
    }
    if !presolve::supported_arithmetic()
        || !solver.settings.presolve
        || (!solver.settings.singleton_presolve
            && !solver.settings.root_propagation
            && !solver.settings.root_cuts
            && !solver.settings.root_separation
            && !solver.settings.mip_presolve
            && !solver.settings.mip_compact_free_rows
            && !solver.settings.mip_fold_fixed_singletons
            && !solver.settings.integer_equality_presolve
            && !solver.settings.integral_slack_reduction
            && solver.settings.balance_chain_cuts == crate::BalanceChainCuts::Off
            && !solver.settings.adaptive_root
            && !solver.settings.coefficient_tightening
            && !solver.settings.dual_presolve
            && !solver.settings.parallel_row_presolve
            && !solver.settings.implied_integer_presolve
            && !solver.settings.monotone_dual_fixing
            && !solver.settings.gmi_cuts
            && !solver.settings.mir_cuts
            && !solver.settings.flow_cover_cuts
            && !solver.settings.mixed_integer_cover_cuts
            && !solver.settings.single_row_cover_cuts
            && !solver.settings.source_binary_cover_cuts
            && (!solver.settings.aggregated_cover_cuts
                || !mixed_cover::aggregate_eligible(model, options.tolerances.feasibility))
            && !solver.settings.path_cuts
            && solver.settings.block_symmetry_bits == 0
            && solver.settings.lot_sizing_cut_rounds == 0
            && !solver.settings.root_heuristics
            && !solver.settings.root_reduced_cost_submip
            && solver.settings.preroot_jump_effort == 0
            && !solver.settings.preroot_trivial_points
            && !solver.settings.stage6_primal_portfolio
            && !(solver.settings.feasibility_jump && solver.settings.feasibility_jump_sweep)
            && !solver.settings.grouped_heuristics
            && !solver.settings.ordered_group_cuts
            && !solver.settings.group_conflict_cuts
            && !solver.settings.clique_cuts
            && !solver.settings.zero_half_cuts
            && solver.settings.choice_mass_rounds == 0
            && !solver.settings.choice_order_presolve
            && solver.settings.choice_route_passes == 0
            && solver.settings.mixed_root_rounds == 0)
        || cancel.is_cancelled()
        || solver.settings.time_limit_seconds == Some(0.)
        || solver.settings.iteration_limit == Some(0)
        || solver.settings.node_limit == Some(0)
    {
        return solver.solve_internal(model, options, start, cancel, model, pilot);
    }
    let began = Instant::now();
    #[cfg(feature = "structure-trace")]
    cvrp_trace::emit(cvrp_trace::Event::PresolveStart {
        columns: model.n(),
        rows: model.m(),
        nonzeros: model.nnz(),
    });
    let mode = solver.settings.balance_chain_cuts;
    let budget = Budget {
        start: began,
        settings: &solver.settings,
        cancel,
        pivots: 0,
    };
    if solver.settings.component_root_loop
        && solver.settings.decompose
        && model.is_mip()
        && model.n() >= solver.settings.decomposition_min_variables
        && model.nnz() > 0
        && pilot.is_none()
        && !solver.settings.has_gap_limit()
        && !solver.settings.node_separation
        && !solver.settings.implied_bound_cuts
        && !postsolve::requires_original_layout(&solver.settings)
        && !needs_finite_bounds(model)
        && budget.stop().is_none()
    {
        if let Some(mut result) = components::solve_if_separable(
            &solver.settings,
            model,
            model,
            options,
            start,
            cancel,
            began,
        )? {
            result
                .backend
                .effective_options
                .push(("diagnostics.component_root_loop".into(), "true".into()));
            return Ok(result);
        }
    }
    if solver.settings.integral_slack_reduction
        && options.threads == 1
        && start.is_none()
        && pilot.is_none()
    {
        if let Some(result) = slack_optimum(model, options, &budget)? {
            return Ok(result);
        }
    }
    // Cold structural presolve on the original domains. A caller's start and
    // an observed pilot still go through their existing admission paths.
    let mut subset_bound = None;
    if start.is_none() && pilot.is_none() {
        if let Some(result) =
            cold_structural_solve(model, options, &budget, true, &mut subset_bound)?
        {
            return Ok(result);
        }
    }
    let mut chain = balance_chain::Analysis::default();
    let mut chain_seconds = 0.;
    let mut chain_bound = None;
    if !matches!(mode, BalanceChainCuts::Off | BalanceChainCuts::Presolved) {
        let pass = Instant::now();
        chain = balance_chain::analyze(
            model,
            mode,
            start.is_none() && solver.settings.balance_chain_heuristic,
            &budget,
        );
        chain_seconds = pass.elapsed().as_secs_f64();
        if mode == BalanceChainCuts::Bound {
            chain_bound = chain
                .objective_count
                .and_then(|k| incumbent::add(model.objective_offset(), k as f64).map(|p| p.0));
            if let Some(bound) = chain_bound.filter(|_| pilot.is_none()) {
                let point = start
                    .map(|s| s.primal.as_slice())
                    .or(chain.candidate.as_deref());
                if let Some(x) = point {
                    if let Some(mut result) =
                        chain_optimum(model, options, &budget, x, bound, start.is_some())?
                    {
                        record_chain(&mut result, mode, &chain, chain_seconds, 0);
                        return Ok(result);
                    }
                }
            }
        }
    }
    let reduction = if solver.settings.singleton_presolve {
        singleton(model)?
    } else {
        None
    };
    if reduction.is_none() && !model.is_mip() {
        return original_after_preprocessing(
            solver,
            model,
            options,
            start,
            cancel,
            began,
            pilot,
            &ChainPass {
                mode,
                analysis: &chain,
                seconds: chain_seconds,
                applied: 0,
                bound: chain_bound,
            },
        );
    }
    let mut reduced = reduction.unwrap_or_else(|| Reduction {
        model: model.clone(),
        rows: (0..model.m()).collect(),
        owners: Vec::new(),
    });
    let removed_rows = model.m() - reduced.model.m();
    let symmetry_rows =
        if solver.settings.block_symmetry_bits > 0 && model.is_mip() && start.is_none() {
            let cuts = crate::block_symmetry::order(
                &reduced.model,
                solver.settings.block_symmetry_bits,
                &budget,
            );
            if !cuts.is_empty() {
                certified_cuts::append(&mut reduced.model, &cuts)?;
            }
            cuts.len()
        } else {
            0
        };
    let mut inferred = if solver.settings.root_propagation && model.is_mip() {
        infer_bounds(
            &mut reduced.model,
            options.tolerances.feasibility,
            cancel,
            began,
            solver.settings.time_limit_seconds,
        )?
    } else {
        0
    };
    let cutoff_attempt = solver.settings.objective_cutoff_bounds
        && solver.settings.root_propagation
        && model.is_mip()
        && needs_finite_bounds(&reduced.model)
        && !cancel.is_cancelled()
        && !solver
            .settings
            .time_limit_seconds
            .is_some_and(|t| began.elapsed().as_secs_f64() >= t);
    // Only a point that passes the exact check can supply the caps. A caller
    // start that fails it does not block the fixed-setup LP.
    let certified =
        start.filter(|s| cutoff_attempt && incumbent::upper(model, &s.primal).is_some());
    let admission = if cutoff_attempt && certified.is_none() {
        admission_start(&reduced.model, options, &solver.settings, cancel, began)?
    } else {
        None
    };
    let mut admission_work = admission.as_ref().map_or((0, 0), |r| (1, r.iterations));
    let generated = admission
        .and_then(|r| r.candidate)
        .map(WarmStart::from_primal);
    let caller_supplied_start = start.is_some();
    let caps_from = certified.or(generated.as_ref());
    let mut start = start.or(generated.as_ref());
    let mut replaced_start = false;
    let mut cutoff_sides = 0;
    if cutoff_attempt {
        if let Some(s) = caps_from {
            if let Some(upper) = incumbent::upper(model, &s.primal) {
                let mut bounded = reduced.model.clone();
                let sides = cutoff_bounds(&mut bounded, upper)?;
                if sides > 0 {
                    let extra = infer_bounds(
                        &mut bounded,
                        options.tolerances.feasibility,
                        cancel,
                        began,
                        solver.settings.time_limit_seconds,
                    )?;
                    if !needs_finite_bounds(&bounded)
                        && check::evaluate(&bounded, &s.primal, &options.tolerances)?
                            .feasible_candidate
                    {
                        // The caller's point stays the start while it lies
                        // in the capped model. Otherwise the certified point
                        // replaces it, so a limited run keeps an incumbent.
                        if let Some(given) = start {
                            if !std::ptr::eq(given, s)
                                && !check::evaluate(&bounded, &given.primal, &options.tolerances)?
                                    .feasible_candidate
                            {
                                start = Some(s);
                                replaced_start = true;
                            }
                        }
                        reduced.model = bounded;
                        cutoff_sides = sides;
                        inferred += extra;
                    }
                }
            }
        }
    }
    // Check open domains before running optional root transformations. The
    // legacy finite route may still close every side in regular MIP presolve.
    let mut dominance_caps = 0;
    let mut saturated_start = None;
    let one_sided = if solver.settings.one_sided_mip {
        match one_sided::admitted(&reduced.model, &solver.settings) {
            Ok(admitted) => admitted,
            Err(error) => {
                let stopped = Budget {
                    pivots: admission_work.1,
                    ..budget
                };
                let retry = cap_monotone_upper_bounds(&reduced.model, &stopped, false)?.and_then(
                    |(bounded, count)| {
                        let admitted = one_sided::admitted(&bounded, &solver.settings).ok()?;
                        Some((bounded, count, admitted))
                    },
                );
                let Some((bounded, count, admitted)) = retry else {
                    let mut result = stopped.admission_failure(error, model, options, start)?;
                    result.nodes = admission_work.0;
                    result.backend.conversion_seconds = result.backend.total_seconds;
                    return Ok(result);
                };
                if let Some(given) = start {
                    let mut point = given.primal.clone();
                    for (j, value) in point.iter_mut().enumerate() {
                        let old = reduced.model.variables().upper[j];
                        let cap = bounded.variables().upper[j];
                        if cap < old {
                            *value = value.min(cap);
                        }
                    }
                    if point != given.primal {
                        saturated_start = Some(WarmStart::from_primal(point));
                    }
                }
                reduced.model = bounded;
                dominance_caps = count;
                admitted
            }
        }
    } else {
        false
    };
    start = saturated_start.as_ref().or(start);
    let compact_pump = (start.is_none()
        && solver.settings.root_heuristics
        && solver.settings.root_binary_pump
        && solver.settings.heuristic_lp_calls != 0
        && !solver.settings.root_only
        && model.is_mip()
        && model
            .kinds()
            .iter()
            .zip(&model.variables().lower)
            .zip(&model.variables().upper)
            .all(|((kind, &lo), &hi)| {
                kind.is_integral() && matches!((lo, hi), (0., 0.) | (0., 1.) | (1., 1.))
            })
        && budget.stop().is_none())
    .then(|| primal::compact_binary_pump(model, options, &budget));
    let compact_pump_start = if let Some((point, _, nodes, pivots)) = &compact_pump {
        admission_work.0 += nodes;
        admission_work.1 += pivots;
        point.as_ref().and_then(|point| {
            (incumbent::upper(model, point).is_some()
                && check::evaluate(model, point, &options.tolerances)
                    .is_ok_and(|value| value.feasible_candidate))
            .then(|| WarmStart::from_primal(point.clone()))
        })
    } else {
        None
    };
    let compact_pump_pivots = compact_pump.as_ref().map_or(0, |(_, _, _, pivots)| *pivots);
    start = start.or(compact_pump_start.as_ref());
    let capped = (cutoff_sides > 0 || dominance_caps > 0).then(|| reduced.model.clone());
    let stage3 = solver.settings.effective_stage3_presolve();
    let prelude_exhausted = stage3 != crate::Stage3Presolve::Off
        && (solver
            .settings
            .node_limit
            .is_some_and(|n| admission_work.0 >= n)
            || solver
                .settings
                .iteration_limit
                .is_some_and(|p| admission_work.1 >= p));
    let mut presolve_stats = if model.is_mip()
        && !prelude_exhausted
        && (solver.settings.mip_presolve
            || solver.settings.coefficient_tightening
            || solver.settings.dual_presolve
            || solver.settings.parallel_row_presolve
            || solver.settings.implied_integer_presolve
            || solver.settings.monotone_dual_fixing)
    {
        mip_presolve::run(
            &mut reduced.model,
            &reduced.rows,
            &solver.settings,
            options,
            cancel,
            began,
        )?
    } else {
        mip_presolve::Stats::default()
    };
    if let (Some(capped), Some(start)) = (&capped, start) {
        if !check::evaluate(&reduced.model, &start.primal, &options.tolerances)?.feasible_candidate
        {
            reduced.model = capped.clone();
            presolve_stats = mip_presolve::Stats::default();
        }
    }
    let dominance = if model.is_mip()
        && solver.settings.dual_presolve
        && solver.settings.dominated_column_presolve
        && !postsolve::requires_original_layout(&solver.settings)
    {
        dominated::fix(
            &mut reduced.model,
            start.map(|s| s.primal.as_slice()),
            options.tolerances.feasibility,
            &Budget {
                pivots: admission_work.1,
                ..budget
            },
        )?
    } else {
        dominated::Stats::default()
    };
    presolve_stats
        .changes
        .record(domain::Reason::Dual, dominance.fixed);
    // Certified presolve rows and symmetry rows have no original row index.
    reduced.rows.resize(reduced.model.m(), usize::MAX);
    let mut folded_singletons = if model.is_mip()
        && solver.settings.mip_fold_fixed_singletons
        && !postsolve::requires_original_layout(&solver.settings)
        && budget.stop().is_none()
    {
        mip_presolve::fold_fixed_singletons(&mut reduced.model, &budget)?
    } else {
        0
    };
    let mut compacted_rows = 0;
    if model.is_mip()
        && solver.settings.mip_compact_free_rows
        && !postsolve::requires_original_layout(&solver.settings)
        && budget.stop().is_none()
    {
        let rows = reduced.model.rows();
        let keep: Vec<_> = rows
            .lower
            .iter()
            .zip(&rows.upper)
            .map(|(&l, &u)| l != f64::NEG_INFINITY || u != f64::INFINITY)
            .collect();
        compacted_rows = keep.iter().filter(|&&kept| !kept).count();
        if compacted_rows > 0 {
            reduced.model = rootcuts::retain_rows(&reduced.model, &keep)?;
            let mut i = 0;
            reduced.rows.retain(|_| {
                let kept = keep[i];
                i += 1;
                kept
            });
        }
    }
    if !presolve_stats.probe_clique_cuts.is_empty() && budget.stop().is_none() {
        certified_cuts::append(
            &mut reduced.model,
            &std::mem::take(&mut presolve_stats.probe_clique_cuts),
        )?;
    }
    #[cfg(feature = "structure-trace")]
    cvrp_trace::emit(cvrp_trace::Event::PresolveEnd {
        columns: reduced.model.n(),
        rows: reduced.model.m(),
        nonzeros: reduced.model.nnz(),
    });
    // A cut family may solve LPs before generic separation starts. Search on
    // the presolved budget here so this attempt precedes those relaxations too.
    let mut trivial_stats = None;
    let trivial_start = if model.is_mip()
        && start.is_none()
        && solver.settings.preroot_trivial_points
        && budget.stop().is_none()
    {
        let checked =
            crate::primal_points::trivial(&reduced.model, model, &options.tolerances, &budget);
        trivial_stats = Some((checked.attempts, checked.source, checked.first_checked_at));
        checked.point.map(WarmStart::from_primal)
    } else {
        None
    };
    let mut preroot_sweep = None;
    let mut preroot_near = None;
    let sweep_start = if model.is_mip()
        && start.is_none()
        && solver.settings.feasibility_jump
        && solver.settings.feasibility_jump_sweep
        && budget.stop().is_none()
    {
        let target = &reduced.model;
        let bounds = target.variables();
        let mut meter = crate::jump_sweep::meter(&budget, target);
        let anchor = jump_anchor(target);
        let (candidate, stats) = crate::jump_sweep::search_near(
            target,
            bounds,
            &anchor,
            &options.tolerances,
            solver.settings.feasibility_jump_steps,
            &mut meter,
            solver
                .settings
                .sweep_neighborhood_repair
                .then_some(&mut preroot_near),
        );
        let point = candidate.and_then(|x| {
            if meter.valid_point(target, model, &x, &options.tolerances)? {
                Ok(x)
            } else {
                Err(heuristic_budget::Stop::Numerical)
            }
        });
        let stop = point
            .as_ref()
            .err()
            .copied()
            .unwrap_or(heuristic_budget::Stop::Feasible);
        preroot_sweep = Some((
            meter.seconds(),
            stats,
            point.is_ok().then(|| began.elapsed().as_secs_f64()),
            stop,
            meter.violation_progress(),
        ));
        point.ok().map(WarmStart::from_primal)
    } else {
        None
    };
    let cut_phase = solver
        .settings
        .time_limit_seconds
        .filter(|_| model.is_mip() && solver.settings.root_cut_time_share > 0.)
        .map(|total| {
            let start = began.elapsed().as_secs_f64();
            (
                start,
                total.min(start + total * solver.settings.root_cut_time_share),
            )
        });
    let root_deadline = cut_phase.map(|(_, end)| end);
    let early_cut_settings = cut_phase.map(|(_, end)| {
        let mut settings = solver.settings.clone();
        settings.time_limit_seconds = Some(end);
        settings
    });
    let early_cut_settings = early_cut_settings.as_ref().unwrap_or(&solver.settings);
    let ordered = if solver.settings.ordered_group_cuts && model.is_mip() {
        let budget = Budget {
            start: began,
            settings: early_cut_settings,
            cancel,
            pivots: 0,
        };
        let mut cuts =
            grouped::ordered_cuts(&reduced.model, options.tolerances.feasibility, &budget);
        // Supplied timing rows may already be these cliques.
        let duplicates = group_conflicts::Existing::new(&reduced.model).retain_new(&mut cuts);
        certified_cuts::append(&mut reduced.model, &cuts)?;
        (cuts.len(), duplicates)
    } else {
        (0, 0)
    };
    let conflicts = if solver.settings.group_conflict_cuts && model.is_mip() {
        group_conflicts::run(
            &mut reduced.model,
            options,
            early_cut_settings,
            cancel,
            began,
        )?
    } else {
        group_conflicts::Stats::default()
    };
    let clique_stats = if solver.settings.clique_cuts && model.is_mip() {
        cliques::run(
            &mut reduced.model,
            options,
            early_cut_settings,
            cancel,
            began,
        )?
    } else {
        cliques::Stats::default()
    };
    let early_cut_seconds = cut_phase.map(|(start, _)| began.elapsed().as_secs_f64() - start);
    if mode == BalanceChainCuts::Presolved {
        let pass = Instant::now();
        chain = balance_chain::analyze(&reduced.model, mode, false, &budget);
        chain_seconds = pass.elapsed().as_secs_f64();
    }
    let mut chain_applied = 0;
    if !chain.cuts.is_empty() {
        let preserve_start = if let Some(start) = start {
            check::evaluate(model, &start.primal, &options.tolerances)?.feasible_candidate
                && chain.cuts.iter().any(|c| {
                    c.terms
                        .iter()
                        .map(|&(j, a)| a * start.primal[j])
                        .sum::<f64>()
                        > c.rhs + options.tolerances.feasibility
                })
        } else {
            false
        };
        if !preserve_start {
            certified_cuts::append(&mut reduced.model, &chain.cuts)?;
            chain_applied = chain.cuts.len();
        }
    }
    let policy = root_policy::Policy::choose(&reduced.model, &solver.settings);
    let lot_sizing = if solver.settings.lot_sizing_cut_rounds > 0 && model.is_mip() {
        lot_sizing::Separator::new(model, &budget)
    } else {
        None
    };
    let advanced = policy.is_some()
        || lot_sizing.is_some()
        || solver.settings.gmi_cuts
        || solver.settings.mir_cuts
        || solver.settings.flow_cover_cuts
        || solver.settings.mixed_integer_cover_cuts
        || solver.settings.single_row_cover_cuts
        || solver.settings.source_binary_cover_cuts
        || (solver.settings.aggregated_cover_cuts
            && mixed_cover::aggregate_eligible(&reduced.model, options.tolerances.feasibility))
        || solver.settings.path_cuts
        || solver.settings.zero_half_cuts
        || solver.settings.root_heuristics
        || solver.settings.root_reduced_cost_submip
        || solver.settings.grouped_heuristics
        || solver.settings.choice_mass_rounds > 0
        || solver.settings.choice_order_presolve
        || solver.settings.choice_route_passes > 0
        || solver.settings.mixed_root_rounds > 0
        || solver.settings.root_probe_limit > 0;
    let presolved_dimensions = solver.settings.mip_diagnostics.then(|| {
        [
            reduced.model.m(),
            reduced.model.n(),
            reduced.model.nnz(),
            reduced
                .model
                .variables()
                .lower
                .iter()
                .zip(&reduced.model.variables().upper)
                .filter(|(l, u)| l == u)
                .count(),
        ]
    });
    let mut jump_seconds = None;
    let mut jump_work = 0;
    let jump = if model.is_mip()
        && start.is_none()
        && trivial_start.is_none()
        && !(solver.settings.feasibility_jump && solver.settings.feasibility_jump_sweep)
        && solver.settings.preroot_jump_effort > 0
        && budget.stop().is_none()
    {
        let started = Instant::now();
        let mut meter =
            crate::heuristic_budget::Meter::new(&budget, solver.settings.preroot_jump_effort, 0);
        let target = &reduced.model;
        let bounds = target.variables();
        let anchor = jump_anchor(target);
        let (candidate, _) = crate::jump::search_metered(
            target,
            bounds,
            &anchor,
            &budget,
            solver.settings.feasibility_jump_steps,
            &mut meter,
        );
        let point = candidate.ok().filter(|x| {
            meter
                .valid_point(target, model, x, &options.tolerances)
                .unwrap_or(false)
        });
        jump_seconds = Some(started.elapsed().as_secs_f64());
        jump_work = meter.used();
        point.map(WarmStart::from_primal)
    } else {
        None
    };
    let pre_root = trivial_start.iter().chain(&sweep_start).min_by(|a, b| {
        let objective = |seed: &WarmStart| {
            check::evaluate(model, &seed.primal, &options.tolerances)
                .map_or(f64::INFINITY, |r| oriented(model, r.objective))
        };
        objective(a).total_cmp(&objective(b))
    });
    let advanced_start = start.or(pre_root).or(jump.as_ref());
    let cuts = if solver.settings.root_cuts && model.is_mip() {
        cover_cuts(&mut reduced.model)?
    } else {
        0
    };
    let (mut separation_nodes, mut separation_pivots) = admission_work;
    separation_nodes += conflicts.nodes + clique_stats.nodes;
    separation_pivots += conflicts.pivots + clique_stats.pivots;
    let mut directed_cuts = 0usize;
    let mut lifted_cuts = 0usize;
    let mut cut_work = 0usize;
    let mut initial_bound = None;
    let mut initial_objective = None;
    if solver.settings.root_separation && model.is_mip() && start.is_none() && !advanced {
        for _ in 0..solver.settings.root_cut_rounds {
            if cancel.is_cancelled()
                || solver
                    .settings
                    .node_limit
                    .is_some_and(|n| separation_nodes >= n)
            {
                break;
            }
            let mut controls = early_cut_settings.clone();
            controls.decompose = false;
            controls.root_separation = false;
            if let Some(t) = &mut controls.time_limit_seconds {
                *t = (*t - began.elapsed().as_secs_f64()).max(0.);
            }
            if let Some(p) = &mut controls.iteration_limit {
                *p = p.saturating_sub(separation_pivots);
            }
            if controls.time_limit_seconds == Some(0.) || controls.iteration_limit == Some(0) {
                break;
            }
            let mut data = reduced.model.data().clone();
            data.kinds.fill(lp_ip_craft::VariableKind::Continuous);
            let relaxation = Model::new(data)?;
            let probe = NativeSolver::new(controls).solve_internal(
                &relaxation,
                options,
                None,
                cancel,
                &relaxation,
                None,
            )?;
            separation_pivots += probe.iterations;
            separation_nodes += 1;
            if initial_bound.is_none() {
                initial_bound = probe.best_bound;
                initial_objective = probe.evaluation.as_ref().map(|e| e.objective);
            }
            if probe.status != Status::Optimal {
                break;
            }
            let Some(x) = probe.candidate else {
                break;
            };
            let separated = cuts::separate(
                &mut reduced.model,
                &x,
                solver.settings.cover_lifting,
                options.tolerances.feasibility,
                cancel,
            )?;
            directed_cuts += separated.added;
            lifted_cuts += separated.lifted;
            cut_work += separated.work;
            if separated.added == 0 {
                break;
            }
        }
    }
    if policy.is_some() {
        if let Some(s) = start {
            if check::evaluate(model, &s.primal, &options.tolerances)?.feasible_candidate
                && !check::evaluate(&reduced.model, &s.primal, &options.tolerances)?
                    .feasible_candidate
            {
                return original_after_preprocessing(
                    solver,
                    model,
                    options,
                    start,
                    cancel,
                    began,
                    pilot,
                    &ChainPass {
                        mode,
                        analysis: &chain,
                        seconds: chain_seconds,
                        applied: 0,
                        bound: chain_bound,
                    },
                );
            }
        }
    }
    let before_cuts = ((one_sided
        || policy.is_some()
        || capped.is_some()
        || solver.settings.choice_order_presolve)
        && start.is_some())
    .then(|| reduced.model.clone());
    let integer_fixed = |m: &Model| {
        (0..m.n())
            .filter(|&j| {
                m.kinds()[j].is_integral() && m.variables().lower[j] == m.variables().upper[j]
            })
            .count()
    };
    let fixed_before_root = integer_fixed(&reduced.model);
    let free_before_root = (0..reduced.model.n())
        .filter(|&j| reduced.model.kinds()[j].is_integral())
        .count()
        - fixed_before_root;
    let mut restart = None::<(usize, mip_presolve::Stats)>;
    let mut advanced_stats = if advanced && model.is_mip() {
        let remaining;
        let cut_settings = if admission_work.0 > 0 {
            let mut controls = solver.settings.clone();
            controls.node_limit = controls
                .node_limit
                .map(|n| n.saturating_sub(admission_work.0));
            controls.iteration_limit = controls
                .iteration_limit
                .map(|n| n.saturating_sub(admission_work.1));
            controls.root_heuristic_pivot_limit = controls
                .root_heuristic_pivot_limit
                .map(|n| n.saturating_sub(compact_pump_pivots));
            remaining = controls;
            &remaining
        } else {
            &solver.settings
        };
        let mut first = rootcuts::run(
            &mut reduced.model,
            model,
            options,
            cut_settings,
            advanced_start,
            cancel,
            began,
            root_deadline,
            policy.as_ref(),
            lot_sizing,
            submip::WorkCredit {
                lp_pivots: 0,
                heuristic_pivots: compact_pump_pivots,
            },
            pilot.as_deref_mut(),
        )?;
        // Root restart (HiGHS `performRestart`): once the root stage has
        // fixed enough integer columns, presolve the fixed model again and
        // run the root stage on it once more. Fixings keep the seed (the
        // root stage checks it), so the second stage starts from it.
        let newly = integer_fixed(&reduced.model).saturating_sub(fixed_before_root);
        if solver.settings.restart_fixing_rate > 0.
            && !first.closed_by_incumbent
            && !first.numerical_cutoff_ready
            && free_before_root > 0
            && newly as f64 >= solver.settings.restart_fixing_rate * free_before_root as f64
            && !cancel.is_cancelled()
            && root_deadline.is_none_or(|end| began.elapsed().as_secs_f64() < end)
            && (stage3 == crate::Stage3Presolve::Off
                || (cut_settings.node_limit.is_none_or(|n| first.nodes < n)
                    && cut_settings
                        .iteration_limit
                        .is_none_or(|n| first.pivots < n)))
        {
            let mut restart_settings = solver.settings.clone();
            if let Some(end) = root_deadline {
                restart_settings.time_limit_seconds = Some(end);
            }
            let mut presolved = mip_presolve::run(
                &mut reduced.model,
                &reduced.rows,
                &restart_settings,
                options,
                cancel,
                began,
            )?;
            if restart_settings.mip_fold_fixed_singletons
                && !postsolve::requires_original_layout(&restart_settings)
            {
                folded_singletons += mip_presolve::fold_fixed_singletons(
                    &mut reduced.model,
                    &Budget {
                        settings: &restart_settings,
                        pivots: first.pivots,
                        ..budget
                    },
                )?;
            }
            if !presolved.probe_clique_cuts.is_empty() && budget.stop().is_none() {
                certified_cuts::append(
                    &mut reduced.model,
                    &std::mem::take(&mut presolved.probe_clique_cuts),
                )?;
            }
            let seed = first.seed.clone().map(WarmStart::from_primal);
            let mut controls = cut_settings.clone();
            controls.node_limit = controls.node_limit.map(|n| n.saturating_sub(first.nodes));
            controls.iteration_limit = controls
                .iteration_limit
                .map(|n| n.saturating_sub(first.pivots));
            controls.root_heuristic_pivot_limit = controls
                .root_heuristic_pivot_limit
                .map(|cap| cap.saturating_sub(first.heuristic_pivots));
            let second = rootcuts::run(
                &mut reduced.model,
                model,
                options,
                &controls,
                seed.as_ref().or(start),
                cancel,
                began,
                root_deadline,
                policy.as_ref(),
                None,
                first.heuristic_work(first.pivots),
                pilot.as_deref_mut(),
            )?;
            first.nodes += second.nodes;
            first.pivots += second.pivots;
            first.gmi += second.gmi;
            first.affine_gmi_rows += second.affine_gmi_rows;
            first.affine_gmi_slacks += second.affine_gmi_slacks;
            first.probe_affine_calls += second.probe_affine_calls;
            first.probe_affine_trials += second.probe_affine_trials;
            first.probe_affine_patience_stops += second.probe_affine_patience_stops;
            first.probe_affine_seconds += second.probe_affine_seconds;
            first.probe_affine_links += second.probe_affine_links;
            first.probe_affine_selected += second.probe_affine_selected;
            first.cut_seconds += second.cut_seconds;
            first.selection_seconds += second.selection_seconds;
            first.tableau_solves += second.tableau_solves;
            first.heuristic_pivots += second.heuristic_pivots;
            first.reduced_cost_search.add(second.reduced_cost_search);
            first.mir += second.mir;
            first.flow_covers += second.flow_covers;
            first.mixed_covers += second.mixed_covers;
            first.mixed_cover_work += second.mixed_cover_work;
            first.path += second.path;
            first.path_work.add(&second.path_work);
            first.staged_cut_sweeps += second.staged_cut_sweeps;
            first.staged_cut_resolves += second.staged_cut_resolves;
            first.staged_propagation_calls += second.staged_propagation_calls;
            first.staged_propagated_bounds += second.staged_propagated_bounds;
            first.staged_propagated_fixings += second.staged_propagated_fixings;
            for i in 0..cut_effort::FAMILIES.len() {
                first.family_yield[i].add(second.family_yield[i]);
                first.family_selected[i] += second.family_selected[i];
                first.family_checked[i] += second.family_checked[i];
                first.family_tight[i] += second.family_tight[i];
                first.family_priced[i] += second.family_priced[i];
            }
            for (work, additional) in first.stage4_work.iter_mut().zip(second.stage4_work) {
                *work += additional;
            }
            first.stage4_polish_attempts += second.stage4_polish_attempts;
            first.stage4_polish_accepted += second.stage4_polish_accepted;
            first.stage4_polish_pivots += second.stage4_polish_pivots;
            first.covers += second.covers;
            first.lifted += second.lifted;
            first.added_generic_rows += second.added_generic_rows;
            first.pruned += second.pruned;
            first.zero_half_cuts += second.zero_half_cuts;
            first.zero_half_work += second.zero_half_work;
            first.zero_half_attempts += second.zero_half_attempts;
            first.zero_half_generated += second.zero_half_generated;
            let previous_pool = std::mem::replace(&mut first.cut_pool, second.cut_pool);
            first.cut_pool.carry_root_cuts(previous_pool);
            first.mixed_root.applied += second.mixed_root.applied;
            first.closed_by_incumbent |= second.closed_by_incumbent;
            first.numerical_cutoff_ready |= second.numerical_cutoff_ready;
            if let Some(b) = second.bound {
                first.bound = Some(first.bound.map_or(b, |old| {
                    if model.sense() == Sense::Minimize {
                        old.max(b)
                    } else {
                        old.min(b)
                    }
                }));
            }
            if second.seed.is_some() {
                first.seed = second.seed;
            }
            first.stages.extend(second.stages);
            restart = Some((newly, presolved));
        }
        first
    } else {
        rootcuts::Stats::default()
    };
    let cut_phase_seconds = cut_phase.map(|(start, _)| began.elapsed().as_secs_f64() - start);
    separation_nodes += advanced_stats.nodes;
    separation_pivots += advanced_stats.pivots;
    let heuristic_start = advanced_stats
        .seed
        .as_ref()
        .map(|x| WarmStart::from_primal(x.clone()));
    // The reduced model's tightened rows can accept, within tolerance, a
    // start that violates the user's model; such a point could never be
    // returned and would block better incumbents, so it is not passed on.
    let passes = |s: &&WarmStart| {
        check::evaluate(model, &s.primal, &options.tolerances).is_ok_and(|e| e.feasible_candidate)
    };
    let dropped_start = start.is_some_and(|s| !passes(&s));
    let child_start = heuristic_start
        .as_ref()
        .filter(passes)
        .or(advanced_start.filter(passes));
    if reduced.model == *model
        && separation_nodes == 0
        && !advanced
        && jump.is_none()
        && trivial_start.is_none()
        && sweep_start.is_none()
        && preroot_near.is_none()
        && !solver.settings.mip_presolve
        && !solver.settings.coefficient_tightening
        && !solver.settings.dual_presolve
    {
        return original_after_preprocessing(
            solver,
            model,
            options,
            start,
            cancel,
            began,
            pilot,
            &ChainPass {
                mode,
                analysis: &chain,
                seconds: chain_seconds,
                applied: 0,
                bound: chain_bound,
            },
        );
    }

    #[cfg(feature = "decision-capture")]
    if let Some(s) = start.filter(|_| dropped_start) {
        crate::decision_capture::rejected_start(model, &s.primal, options);
    }

    // An improving-domain reduction intentionally excludes a worse original
    // start. Its certified replacement has already been checked on all rows.
    let replacement_in_domain = advanced_stats.mixed_root.applied > 0
        && child_start.is_some_and(|s| {
            check::evaluate(model, &s.primal, &options.tolerances)
                .is_ok_and(|e| e.feasible_candidate)
                && check::evaluate(&reduced.model, &s.primal, &options.tolerances)
                    .is_ok_and(|e| e.feasible_candidate)
        });
    if let Some(s) = start.filter(|_| !replacement_in_domain) {
        if check::evaluate(model, &s.primal, &options.tolerances)?.feasible_candidate
            && !check::evaluate(&reduced.model, &s.primal, &options.tolerances)?.feasible_candidate
        {
            if let Some(before) = before_cuts
                .filter(|before| {
                    check::evaluate(before, &s.primal, &options.tolerances)
                        .is_ok_and(|e| e.feasible_candidate)
                })
                .or(capped)
            {
                reduced.model = before;
                advanced_stats.bound = None;
                advanced_stats.numerical_cutoff_ready = false;
                advanced_stats.stop = "preserve_start";
                advanced_stats.cut_pool = cutpool::Pool::default();
            } else {
                return original_after_preprocessing(
                    solver,
                    model,
                    options,
                    start,
                    cancel,
                    began,
                    pilot,
                    &ChainPass {
                        mode,
                        analysis: &chain,
                        seconds: chain_seconds,
                        applied: 0,
                        bound: chain_bound,
                    },
                );
            }
        }
    }
    let conversion = began.elapsed().as_secs_f64();
    let mut settings = solver.settings.clone();
    settings.singleton_presolve = false;
    settings.root_propagation = false;
    settings.root_cuts = false;
    settings.root_separation = false;
    settings.mip_presolve = false;
    settings.adaptive_root = false;
    settings.balance_chain_cuts = crate::BalanceChainCuts::Off;
    settings.coefficient_tightening = false;
    settings.dual_presolve = false;
    settings.parallel_row_presolve = false;
    settings.implied_integer_presolve = false;
    settings.monotone_dual_fixing = false;
    settings.gmi_cuts = false;
    settings.mir_cuts = false;
    settings.flow_cover_cuts = false;
    settings.mixed_integer_cover_cuts = false;
    settings.single_row_cover_cuts = false;
    // The bounded tree uses these flags to identify and report root-pool
    // reuse. It does not call the root cover separators.
    settings.path_cuts = false;
    settings.zero_half_cuts = false;
    settings.lot_sizing_cut_rounds = 0;
    settings.root_heuristics = false;
    settings.root_reduced_cost_submip &= settings.root_incumbent_rounds > 0;
    settings.grouped_heuristics = false;
    settings.ordered_group_cuts = false;
    settings.group_conflict_cuts = false;
    settings.clique_cuts = false;
    settings.choice_mass_rounds = 0;
    settings.choice_order_presolve = false;
    settings.choice_route_passes = 0;
    settings.mixed_root_rounds = 0;
    settings.root_probe_limit = 0;
    if let Some(n) = &mut settings.node_limit {
        *n = n.saturating_sub(separation_nodes);
    }
    if let Some(p) = &mut settings.iteration_limit {
        *p = p.saturating_sub(separation_pivots);
    }
    if let Some(t) = &mut settings.time_limit_seconds {
        *t = (*t - conversion).max(0.);
    }
    if let Some(trace) = &mut pilot {
        trace.prefix = (separation_nodes, separation_pivots);
    }
    // The reductions keep the columns and the objective, so the structural
    // bound of the user model also bounds the reduced one.
    let separated =
        if one_sided || advanced_stats.closed_by_incumbent || advanced_stats.numerical_cutoff_ready
        {
            advanced_stats.bound.map(|b| oriented(model, b))
        } else {
            None
        };
    let known_bound = [
        chain_bound,
        separated,
        subset_bound.map(|b| oriented(model, b)),
    ]
    .into_iter()
    .flatten()
    .reduce(f64::max);
    let mut result = NativeSolver::new(settings).solve_bounded(
        &reduced.model,
        options,
        child_start,
        cancel,
        model,
        pilot,
        known_bound,
        preroot_near,
        advanced_stats.heuristic_work(advanced_stats.pivots),
        std::mem::take(&mut advanced_stats.cut_pool),
    )?;
    if let Some(issue) = original_objective_issue(model, options, &result)? {
        let mut retry = solver.settings.clone();
        retry.presolve = false;
        retry.decompose = false;
        retry.stage6_primal_portfolio = false;
        retry.node_limit = retry
            .node_limit
            .map(|n| n.saturating_sub(separation_nodes.saturating_add(result.nodes)));
        retry.iteration_limit = retry
            .iteration_limit
            .map(|n| n.saturating_sub(separation_pivots.saturating_add(result.iterations)));
        retry.time_limit_seconds = retry
            .time_limit_seconds
            .map(|t| (t - began.elapsed().as_secs_f64()).max(0.));
        let exhausted = Budget {
            start: began,
            settings: &solver.settings,
            cancel,
            pivots: separation_pivots.saturating_add(result.iterations),
        }
        .stop()
        .or_else(|| (retry.node_limit == Some(0)).then_some(Status::NodeLimit));
        let previous_bound = if issue == OriginalObjectiveIssue::Candidate {
            result.best_bound
        } else {
            result.best_bound = None;
            advanced_stats.bound = None;
            None
        };
        let retried = !needs_finite_bounds(model) && exhausted.is_none();
        if retried {
            let checked_start = start.filter(|s| incumbent::upper(model, &s.primal).is_some());
            let mut recovered = NativeSolver::new(retry).solve_internal(
                model,
                options,
                checked_start,
                cancel,
                model,
                None,
            )?;
            if !matches!(
                recovered.status,
                Status::Optimal | Status::Infeasible | Status::Unbounded
            ) {
                // Interrupted recovery still reports the best original-checked
                // point. It does not adopt that point for any cutoff.
                if let Some(point) = &result.candidate {
                    let evaluation = check::evaluate(model, point, &options.tolerances)?;
                    if evaluation.feasible_candidate
                        && recovered.evaluation.as_ref().is_none_or(|old| {
                            oriented(model, evaluation.objective) < oriented(model, old.objective)
                        })
                    {
                        recovered.candidate = result.candidate.take();
                        recovered.evaluation = Some(evaluation);
                    }
                }
                recovered.best_bound = recovered
                    .best_bound
                    .into_iter()
                    .chain(previous_bound)
                    .reduce(|a, b| oriented(model, oriented(model, a).max(oriented(model, b))));
            }
            recovered.nodes += result.nodes;
            recovered.iterations += result.iterations;
            recovered.backend.conversion_seconds += result.backend.conversion_seconds;
            recovered.backend.solve_seconds += result.backend.solve_seconds;
            recovered.backend.check_seconds += result.backend.check_seconds;
            recovered.backend.start_status = result.backend.start_status;
            if solver.settings.stage6_primal_portfolio {
                recovered
                    .backend
                    .effective_options
                    .retain(|(key, _)| key != "stage6_primal_portfolio");
                recovered.backend.effective_options.extend(
                    result
                        .backend
                        .effective_options
                        .drain(..)
                        .filter(|(key, _)| {
                            key == "stage6_primal_portfolio"
                                || key.starts_with("diagnostics.stage6_rens.")
                        }),
                );
            }
            recovered.backend.effective_options.push((
                "diagnostics.original_root_recovery".into(),
                "unreduced_search".into(),
            ));
            result = recovered;
            advanced_stats.bound = None;
        }
        advanced_stats.closed_by_incumbent = false;
        advanced_stats.numerical_cutoff_ready = false;
        let remaining_issue = original_objective_issue(model, options, &result)?;
        if !retried || remaining_issue.is_some() {
            if remaining_issue == Some(OriginalObjectiveIssue::BoundConflict) {
                result.best_bound = None;
            }
            let status = exhausted.unwrap_or(Status::NumericalFailure);
            result.status = status;
            result.backend.raw_status = Some(status.as_str().into());
            result.message = if exhausted.is_some() {
                format!(
                    "Original-model objective recovery stopped at {}",
                    status.as_str()
                )
            } else {
                "Original-model objective inconsistent with the root result".into()
            };
            result.backend.effective_options.retain(|(key, _)| {
                key != "diagnostics.failure_site" && key != "diagnostics.incumbent.close_reason"
            });
            result.backend.effective_options.push((
                "diagnostics.failure_site".into(),
                "original_root_objective_check".into(),
            ));
        }
    }
    for (key, value) in [
        (
            "lot_sizing_cut_rounds",
            solver.settings.lot_sizing_cut_rounds.to_string(),
        ),
        (
            "root_reduced_cost_submip",
            solver.settings.root_reduced_cost_submip.to_string(),
        ),
        (
            "mixed_integer_cover_cuts",
            solver.settings.mixed_integer_cover_cuts.to_string(),
        ),
    ] {
        if let Some((_, recorded)) = result
            .backend
            .effective_options
            .iter_mut()
            .find(|(k, _)| k == key)
        {
            *recorded = value;
        }
    }
    if solver.settings.block_symmetry_bits > 0 {
        result.backend.effective_options.push((
            "diagnostics.block_symmetry_rows".into(),
            symmetry_rows.to_string(),
        ));
    }
    ChainPass {
        mode,
        analysis: &chain,
        seconds: chain_seconds,
        applied: chain_applied,
        bound: chain_bound,
    }
    .finish(&mut result, options);
    if let Some(bound) = subset_bound {
        multiple_subset_sum::keep_bound(model, options, bound, &mut result)?;
    }
    // A checked root bound of the cut model also bounds every limited or
    // failed child search; it says nothing about an infeasible or unbounded one.
    if let Some(b) = advanced_stats.bound.filter(|_| {
        !matches!(
            result.status,
            Status::Infeasible | Status::Unbounded | Status::InfeasibleOrUnbounded
        )
    }) {
        result.best_bound = Some(result.best_bound.map_or(b, |old| {
            if model.sense() == Sense::Minimize {
                old.max(b)
            } else {
                old.min(b)
            }
        }));
    }
    result.nodes += separation_nodes;
    result.iterations += separation_pivots;
    if let Some(seconds) = jump_seconds {
        result.backend.effective_options.extend([
            (
                "diagnostics.preroot_jump_seconds".into(),
                seconds.to_string(),
            ),
            (
                "diagnostics.preroot_jump_work".into(),
                jump_work.to_string(),
            ),
            (
                "diagnostics.preroot_jump_found".into(),
                u64::from(jump.is_some()).to_string(),
            ),
        ]);
    }
    if let Some((seconds, stats, found, stop, violations)) = preroot_sweep {
        let metadata = &mut result.backend.effective_options;
        metadata.extend([
            (
                "diagnostics.preroot_sweep_seconds".into(),
                seconds.to_string(),
            ),
            (
                "diagnostics.preroot_sweep_moves".into(),
                stats.steps.to_string(),
            ),
            (
                "diagnostics.preroot_sweep_work".into(),
                stats.work.to_string(),
            ),
            (
                "diagnostics.preroot_sweep_found".into(),
                u64::from(found.is_some()).to_string(),
            ),
            ("diagnostics.preroot_sweep_stop".into(), stop.name().into()),
        ]);
        if let Some((initial, best)) = violations {
            metadata.extend([
                (
                    "diagnostics.preroot_sweep_initial_violations".into(),
                    initial.to_string(),
                ),
                (
                    "diagnostics.preroot_sweep_best_violations".into(),
                    best.to_string(),
                ),
            ]);
        }
        if let Some(seconds) = found {
            metadata.push((
                "diagnostics.preroot_sweep_found_at".into(),
                seconds.to_string(),
            ));
        }
    }
    if let Some((attempts, source, found)) = trivial_stats {
        let metadata = &mut result.backend.effective_options;
        metadata.push((
            "diagnostics.preroot_trivial_attempts".into(),
            attempts.to_string(),
        ));
        if let Some(seconds) = found {
            metadata.extend([
                ("diagnostics.preroot_trivial_source".into(), source.into()),
                (
                    "diagnostics.preroot_trivial_found_at".into(),
                    seconds.to_string(),
                ),
            ]);
        }
    }
    if solver.settings.mip_diagnostics {
        result.backend.effective_options.push((
            "diagnostics.mip_presolve_probe_seconds".into(),
            presolve_stats.probe_seconds.to_string(),
        ));
        if let Some(seconds) = cut_phase_seconds {
            result.backend.effective_options.push((
                "diagnostics.root_cut_phase_seconds".into(),
                seconds.to_string(),
            ));
        }
        if let Some(seconds) = early_cut_seconds {
            result.backend.effective_options.push((
                "diagnostics.root_cut_early_seconds".into(),
                seconds.to_string(),
            ));
        }
    }
    if solver.settings.mip_compact_free_rows {
        result.backend.effective_options.push((
            "diagnostics.mip_presolve_compacted_free_rows".into(),
            compacted_rows.to_string(),
        ));
    }
    if solver.settings.mip_fold_fixed_singletons {
        result.backend.effective_options.push((
            "diagnostics.mip_presolve_folded_singletons".into(),
            folded_singletons.to_string(),
        ));
    }
    if solver.settings.fixed_column_row_folding || stage3.fold() {
        result.backend.effective_options.push((
            "diagnostics.mip_presolve_folded_fixed_rows".into(),
            presolve_stats.folded_fixed_rows.to_string(),
        ));
    }
    if solver.settings.root_binary_pump {
        result.backend.effective_options.push((
            "diagnostics.root_heuristic_binary_projections".into(),
            advanced_stats.primal.binary_projections.to_string(),
        ));
    }
    if let Some((_, stats, _, pivots)) = compact_pump {
        if compact_pump_start.is_some() {
            result.backend.start_status = lp_ip_craft::StartStatus::NotProvided;
        }
        for (key, value) in [
            ("calls", stats.calls),
            ("cycles", stats.cycles),
            ("pivots", pivots),
            ("accepted", u64::from(compact_pump_start.is_some())),
        ] {
            result.backend.effective_options.push((
                format!("diagnostics.compact_binary_pump.{key}"),
                value.to_string(),
            ));
        }
        if let Some(repair) = stats.repair {
            result.backend.effective_options.push((
                "diagnostics.compact_binary_pump.repair".into(),
                format!(
                    "{} clauses={} decisions={} conflicts={} work={} seconds={}",
                    repair.outcome,
                    repair.clauses,
                    repair.decisions,
                    repair.conflicts,
                    repair.work,
                    repair.seconds
                ),
            ));
        }
    }
    if solver.settings.propagated_row_enumeration || stage3.enumeration() {
        for (name, value) in [
            ("enumeration_monotone_caps", presolve_stats.monotone_capped),
            ("enumerated_rows", presolve_stats.enumeration.rows),
            (
                "enumerated_assignments",
                presolve_stats.enumeration.assignments,
            ),
            (
                "enumeration_bounds",
                presolve_stats.enumeration.bound_changes,
            ),
            (
                "enumeration_relationships",
                presolve_stats.enumeration.relationships,
            ),
            (
                "enumeration_cardinality",
                presolve_stats.enumeration.cardinality,
            ),
        ] {
            result.backend.effective_options.push((
                format!("diagnostics.mip_presolve_{name}"),
                value.to_string(),
            ));
        }
    }
    if stage3.probe() {
        let probe = &presolve_stats.probe_cliques;
        for (key, value) in [
            ("probe_clique_trials", probe.trials),
            ("probe_clique_edges", probe.edges),
            ("probe_clique_rows", probe.rows),
            ("probe_clique_terms", probe.terms),
            ("probe_linked_rows", probe.linked_rows),
            ("row_clique_fixed", presolve_stats.row_clique_fixed),
        ] {
            result
                .backend
                .effective_options
                .push((format!("diagnostics.mip_presolve_{key}"), value.to_string()));
        }
    }
    for (key, value) in [
        ("mip_presolve_rounds", presolve_stats.rounds),
        ("mip_presolve_bounds", presolve_stats.bounds),
        ("mip_presolve_redundant", presolve_stats.redundant),
        ("mip_presolve_forcing", presolve_stats.forcing),
        ("mip_presolve_coefficients", presolve_stats.coefficients),
        ("mip_presolve_dual_fixed", presolve_stats.dual_fixed),
        ("mip_presolve_exact_work", presolve_stats.work),
        ("mip_presolve_conflicts", presolve_stats.conflicts),
        ("mip_presolve_probed", presolve_stats.probed),
        ("mip_presolve_probe_fixed", presolve_stats.probe_fixed),
        ("mip_presolve_probe_terms", presolve_stats.probe_terms),
        (
            "mip_presolve_probe_term_limit",
            presolve_stats.probe_term_limit,
        ),
        (
            "mip_presolve_probe_no_fixing_limit",
            presolve_stats.probe_no_fixing_limit,
        ),
        (
            "mip_presolve_probe_tightened",
            presolve_stats.probe_tightened,
        ),
        ("gmi_cuts", advanced_stats.gmi),
        ("root_small_gap_skips", advanced_stats.small_gap_skips),
        ("mir_cuts", advanced_stats.mir),
        ("flow_cover_cuts", advanced_stats.flow_covers),
        ("lot_sizing_cuts", advanced_stats.lot_sizing_cuts),
        ("lot_sizing_pivots", advanced_stats.lot_sizing_pivots),
        ("choice_mass_cuts", advanced_stats.choice_mass),
        (
            "choice_precedence_rows",
            advanced_stats.choice_precedence_rows,
        ),
        (
            "choice_precedence_signs",
            advanced_stats.choice_precedence_signs,
        ),
        (
            "choice_route_improvements",
            advanced_stats.route_improvements,
        ),
        ("choice_route_work", advanced_stats.route_work as u64),
        ("mixed_root_tests", advanced_stats.mixed_root.tests),
        ("root_probe_tests", advanced_stats.root_probe.tests),
        ("root_probe_fixed", advanced_stats.root_probe.fixed),
        ("root_probe_pivots", advanced_stats.root_probe.pivots),
        ("mixed_root_certified", advanced_stats.mixed_root.certified),
        ("mixed_root_implied", advanced_stats.mixed_root.implied),
        ("mixed_root_rounds", advanced_stats.mixed_root.applied),
        ("root_basis_reuses", advanced_stats.basis_reuses),
        ("root_cuts_pruned", advanced_stats.pruned),
        ("cut_exact_work", advanced_stats.exact_work),
        ("cut_candidates", advanced_stats.candidates),
        ("cut_rejected", advanced_stats.rejected),
        ("mir_vubs", advanced_stats.vubs),
        ("root_heuristic_lp_calls", advanced_stats.primal.calls),
        (
            "root_heuristic_candidates",
            advanced_stats.primal.candidates,
        ),
        ("root_heuristic_cycles", advanced_stats.primal.cycles),
        ("root_heuristic_failures", advanced_stats.primal.failures),
        ("root_rens_nodes", advanced_stats.rens_nodes),
        ("root_rens_candidates", advanced_stats.rens_found),
        (
            "grouped_heuristic_attempts",
            advanced_stats.grouped.attempts,
        ),
        ("grouped_heuristic_nodes", advanced_stats.grouped.nodes),
        (
            "grouped_heuristic_improvements",
            advanced_stats.grouped.improvements,
        ),
    ] {
        result
            .backend
            .effective_options
            .push((format!("diagnostics.{key}"), value.to_string()));
    }
    if solver.settings.zero_half_cuts {
        for (name, value) in [
            ("zero_half_cuts", advanced_stats.zero_half_cuts),
            ("zero_half_work", advanced_stats.zero_half_work),
            ("zero_half_attempts", advanced_stats.zero_half_attempts),
            ("zero_half_generated", advanced_stats.zero_half_generated),
        ] {
            result
                .backend
                .effective_options
                .push((format!("diagnostics.{name}"), value.to_string()));
        }
    }
    if advanced_stats.closed_by_incumbent {
        result
            .backend
            .effective_options
            .push(("diagnostics.certified_gap_at_root".into(), "true".into()));
    }
    if advanced_stats.numerical_cutoff_ready {
        result
            .backend
            .effective_options
            .push(("diagnostics.numerical_cutoff_at_root".into(), "true".into()));
    }
    let staged = solver.settings.root_cut_reoptimize;
    let staged_propagation = (staged || solver.settings.root_cut_smooth_progress)
        && solver.settings.root_cut_propagation;
    let mixed_covers = solver.settings.mixed_integer_cover_cuts;
    let reduced_cost_search = solver.settings.root_reduced_cost_submip;
    for (key, value, enabled) in [
        (
            "mixed_cover_cuts",
            advanced_stats.mixed_covers,
            mixed_covers,
        ),
        (
            "mixed_cover_exact_work",
            advanced_stats.mixed_cover_work,
            mixed_covers,
        ),
        (
            "root_staged_cut_sweeps",
            advanced_stats.staged_cut_sweeps,
            staged,
        ),
        (
            "root_staged_cut_resolves",
            advanced_stats.staged_cut_resolves,
            staged,
        ),
        (
            "root_staged_propagation_calls",
            advanced_stats.staged_propagation_calls,
            staged_propagation,
        ),
        (
            "root_staged_propagated_bounds",
            advanced_stats.staged_propagated_bounds,
            staged_propagation,
        ),
        (
            "root_staged_propagated_fixings",
            advanced_stats.staged_propagated_fixings,
            staged_propagation,
        ),
        (
            "root_reduced_cost_submip_calls",
            advanced_stats.reduced_cost_search.calls,
            reduced_cost_search,
        ),
        (
            "root_reduced_cost_submip_nodes",
            advanced_stats.reduced_cost_search.nodes,
            reduced_cost_search,
        ),
        (
            "root_reduced_cost_submip_pivots",
            advanced_stats.reduced_cost_search.pivots,
            reduced_cost_search,
        ),
        (
            "root_reduced_cost_submip_fixed",
            advanced_stats.reduced_cost_search.fixed,
            reduced_cost_search,
        ),
        (
            "root_reduced_cost_submip_found",
            advanced_stats.reduced_cost_search.found,
            reduced_cost_search,
        ),
    ] {
        if enabled || value != 0 {
            result
                .backend
                .effective_options
                .push((format!("diagnostics.{key}"), value.to_string()));
        }
    }
    result.backend.effective_options.push((
        "diagnostics.root_stages".into(),
        format!("[{}]", advanced_stats.stages.join(",")),
    ));
    if dominance_caps != 0 {
        result.backend.effective_options.push((
            "diagnostics.monotone_open_integer_caps".into(),
            dominance_caps.to_string(),
        ));
    }
    let number = |v: Option<f64>| v.map_or_else(|| "none".to_string(), |v| v.to_string());
    for (key, value) in [
        ("directed_root_cuts", directed_cuts.to_string()),
        ("lifted_root_cuts", lifted_cuts.to_string()),
        ("root_cut_work", cut_work.to_string()),
        ("root_separation_nodes", separation_nodes.to_string()),
        ("root_separation_pivots", separation_pivots.to_string()),
        ("root_separation_initial_bound", number(initial_bound)),
        (
            "root_separation_initial_objective",
            number(initial_objective),
        ),
    ] {
        result
            .backend
            .effective_options
            .push((format!("diagnostics.{key}"), value));
    }
    if solver.settings.mip_diagnostics || solver.settings.root_heuristic_pivot_limit.is_some() {
        result.backend.effective_options.push((
            "diagnostics.root_heuristic_pivots".into(),
            advanced_stats.heuristic_pivots.to_string(),
        ));
    }
    if let Some(policy) = policy {
        result.backend.effective_options.push((
            "diagnostics.adaptive_root_family".into(),
            policy.family.into(),
        ));
        result.backend.effective_options.push((
            "diagnostics.adaptive_root_stop".into(),
            advanced_stats.stop.into(),
        ));
    }
    if solver.settings.mip_diagnostics {
        result.backend.effective_options.extend([
            (
                "diagnostics.root_cut_stop".into(),
                advanced_stats.stop.into(),
            ),
            (
                "diagnostics.root_cut_rows_added".into(),
                advanced_stats.added_generic_rows.to_string(),
            ),
        ]);
    }
    if let Some([rows, columns, nnz, fixed]) = presolved_dimensions.filter(|_| model.is_mip()) {
        for (i, family) in cut_effort::FAMILIES.iter().enumerate() {
            let counts = advanced_stats.family_yield[i];
            for (name, value) in [
                ("attempts", counts.attempts),
                ("offered", counts.offered),
                (
                    "selected",
                    if i < 6 {
                        advanced_stats.family_selected[i]
                    } else {
                        0
                    },
                ),
                ("enclosure_calls", counts.enclosure_calls),
                ("enclosure_rejections", counts.enclosure_rejections),
                ("work_limit_hits", counts.work_limit_hits),
                ("conditioning_triggers", counts.conditioning_triggers),
                ("conditioning_recoveries", counts.conditioning_recoveries),
                ("support_compensations", counts.support_compensations),
                ("checked", advanced_stats.family_checked[i]),
                ("tight", advanced_stats.family_tight[i]),
                ("priced", advanced_stats.family_priced[i]),
            ] {
                if value > 0 {
                    result.backend.effective_options.push((
                        format!("diagnostics.root_cut_yield.{family}.{name}"),
                        value.to_string(),
                    ));
                }
            }
            for (reason, count) in counts.rejection_reasons() {
                if count > 0 {
                    result.backend.effective_options.push((
                        format!("diagnostics.root_cut_yield.{family}.rejected_{reason}"),
                        count.to_string(),
                    ));
                }
            }
        }
        result.backend.effective_options.extend([
            (
                "diagnostics.root_cut_seconds".into(),
                advanced_stats.cut_seconds.to_string(),
            ),
            (
                "diagnostics.root_cut_selection_seconds".into(),
                advanced_stats.selection_seconds.to_string(),
            ),
            (
                "diagnostics.root_cut_tableau_solves".into(),
                advanced_stats.tableau_solves.to_string(),
            ),
        ]);
        for (family, work) in [
            ("gmi", advanced_stats.gmi_work),
            (
                "mir",
                advanced_stats.exact_work - advanced_stats.gmi_work - advanced_stats.flow_work,
            ),
            ("flow_cover", advanced_stats.flow_work),
        ] {
            result
                .backend
                .effective_options
                .push((format!("diagnostics.{family}_exact_work"), work.to_string()));
        }
        result.backend.effective_options.push((
            "diagnostics.presolved_dimensions".into(),
            format!("[{rows},{columns},{nnz},{fixed}]"),
        ));
        result.backend.effective_options.push((
            "diagnostics.mip_search.preprocessing_seconds".into(),
            conversion.to_string(),
        ));
    }
    let checks = Instant::now();
    result
        .backend
        .effective_options
        .push(("root_cover_cuts".into(), cuts.to_string()));
    result
        .backend
        .effective_options
        .push(("root_inferred_bounds".into(), inferred.to_string()));
    if (generated.is_some() || jump.is_some()) && !caller_supplied_start {
        result.backend.start_status = StartStatus::NotProvided;
    }
    if replaced_start || dropped_start {
        result.backend.start_status = StartStatus::Rejected;
    }
    if admission_work.0 > 0 {
        result.backend.effective_options.push((
            "diagnostics.objective_cutoff_start_pivots".into(),
            admission_work.1.to_string(),
        ));
    }
    if cutoff_sides > 0 {
        result.backend.effective_options.push((
            "diagnostics.objective_cutoff_sides".into(),
            cutoff_sides.to_string(),
        ));
    }
    if let Some(x) = &result.candidate {
        result.evaluation = Some(check::evaluate(model, x, &options.tolerances)?);
        let evaluation = result.evaluation.as_ref().unwrap();
        let mut valid = evaluation.feasible_candidate;
        if let Some(d) = &mut result.duals {
            restore(model, &reduced, d);
            valid &= accepted(model, model.variables(), x, d, options, &solver.settings);
            result.best_bound =
                safe_dual_bound_with_bounds(model, model.variables(), &d.row_duals)?.bound;
        }
        if !valid {
            reject(
                &mut result,
                "root postsolve rejected by original-model checks",
                "root_postsolve_rejected",
            );
        } else if (ChainPass {
            mode,
            analysis: &chain,
            seconds: chain_seconds,
            applied: chain_applied,
            bound: chain_bound,
        })
        .contradicts(&result, options)
        {
            reject(
                &mut result,
                "optimal objective below the balance-chain bound",
                "balance_chain_bound_above_incumbent",
            );
        }
        if solver.settings.mip_diagnostics && model.is_mip() {
            result.backend.effective_options.push((
                "diagnostics.mip_search.final_original_check".into(),
                valid.to_string(),
            ));
        }
    }
    if solver.settings.ordered_group_cuts {
        for (key, value) in [
            ("ordered_group_cuts", ordered.0),
            ("ordered_group_duplicates", ordered.1),
        ] {
            result
                .backend
                .effective_options
                .push((format!("diagnostics.{key}"), value.to_string()));
        }
    }
    if solver.settings.group_conflict_cuts && model.is_mip() {
        for (key, value) in [
            ("group_conflict_rows", conflicts.rows),
            ("group_conflict_candidates", conflicts.candidates),
            ("group_conflict_separation_rounds", conflicts.rounds),
            ("group_conflict_cuts", conflicts.added),
            ("group_conflict_duplicates", conflicts.duplicates),
            ("group_conflict_pivots", conflicts.pivots),
        ] {
            result
                .backend
                .effective_options
                .push((format!("diagnostics.{key}"), value.to_string()));
        }
    }
    if solver.settings.restart_fixing_rate > 0. && model.is_mip() {
        let (fixed, presolved) = restart.unwrap_or_default();
        for (key, value) in [
            ("restarts", u64::from(fixed > 0)),
            ("restart_fixed_columns", fixed as u64),
            ("restart_free_columns", free_before_root as u64),
            ("restart_presolve_bounds", presolved.bounds),
            ("restart_presolve_redundant", presolved.redundant),
        ] {
            result
                .backend
                .effective_options
                .push((format!("diagnostics.{key}"), value.to_string()));
        }
    }
    if solver.settings.implied_integer_presolve && model.is_mip() {
        result
            .backend
            .effective_options
            .push(("implied_integer_presolve".into(), "true".into()));
        result.backend.effective_options.push((
            "diagnostics.implied_integers".into(),
            presolve_stats.implied_integers.to_string(),
        ));
    }
    if solver.settings.parallel_row_presolve && model.is_mip() {
        result
            .backend
            .effective_options
            .push(("parallel_row_presolve".into(), "true".into()));
        result.backend.effective_options.push((
            "diagnostics.parallel_rows_merged".into(),
            presolve_stats.parallel_rows.to_string(),
        ));
    }
    if solver.settings.monotone_dual_fixing && model.is_mip() {
        result
            .backend
            .effective_options
            .push(("monotone_dual_fixing".into(), "true".into()));
        result.backend.effective_options.push((
            "diagnostics.monotone_columns_fixed".into(),
            presolve_stats.monotone_fixed.to_string(),
        ));
    }
    if solver.settings.dominated_column_presolve && model.is_mip() {
        for (key, value) in [
            ("dominated_column_tests", dominance.tests),
            ("dominated_columns_fixed", dominance.fixed),
        ] {
            result
                .backend
                .effective_options
                .push((format!("diagnostics.{key}"), value.to_string()));
        }
    }
    if (solver.settings.mip_implications || solver.settings.monotone_dual_fixing) && model.is_mip()
    {
        result.backend.effective_options.extend([
            (
                "diagnostics.global_presolve_primal_changes".into(),
                presolve_stats.changes.primal.to_string(),
            ),
            (
                "diagnostics.global_presolve_dual_changes".into(),
                presolve_stats.changes.dual.to_string(),
            ),
        ]);
    }
    if model.is_mip()
        && (solver.settings.source_binary_cover_cuts || solver.settings.aggregated_cover_cuts)
    {
        for (name, value) in [
            ("attempts", advanced_stats.stage4_polish_attempts),
            ("accepted", advanced_stats.stage4_polish_accepted),
            ("pivots", advanced_stats.stage4_polish_pivots),
        ] {
            result.backend.effective_options.push((
                format!("diagnostics.stage4_polish.{name}"),
                value.to_string(),
            ));
        }
    }
    if model.is_mip() {
        for (index, enabled) in [
            solver.settings.source_binary_cover_cuts,
            solver.settings.aggregated_cover_cuts,
        ]
        .into_iter()
        .enumerate()
        {
            if enabled {
                let family = cut_effort::STAGE4[index];
                result.backend.effective_options.extend([
                    (
                        format!("diagnostics.root_cut_yield.{family}.exact_work"),
                        advanced_stats.stage4_work[index].to_string(),
                    ),
                    (
                        format!("diagnostics.root_cut_yield.{family}.selected"),
                        advanced_stats.family_selected[6 + index].to_string(),
                    ),
                ]);
            }
        }
    }
    if solver.settings.single_row_cover_cuts && model.is_mip() {
        result.backend.effective_options.push((
            "diagnostics.single_row_cover_cuts".into(),
            advanced_stats.family_selected[5].to_string(),
        ));
    }
    if solver.settings.path_cuts && model.is_mip() {
        result.backend.effective_options.push((
            "diagnostics.path_cuts".into(),
            advanced_stats.path.to_string(),
        ));
        if solver.settings.path_cut_strategy == "transformed" {
            for (key, value) in [
                ("path_aggregates", advanced_stats.path_work.aggregates),
                ("path_affine_slacks", advanced_stats.path_work.affine_slacks),
                ("path_complements", advanced_stats.path_work.complements),
                (
                    "path_cover_candidates",
                    advanced_stats.path_work.cover_candidates,
                ),
                ("path_exact_work", advanced_stats.path_work.work),
            ] {
                result
                    .backend
                    .effective_options
                    .push((format!("diagnostics.{key}"), value.to_string()));
            }
        }
    }
    if solver.settings.gmi_affine_bounds && model.is_mip() {
        for (key, value) in [
            ("gmi_affine_rows", advanced_stats.affine_gmi_rows),
            ("gmi_affine_slacks", advanced_stats.affine_gmi_slacks),
        ] {
            result
                .backend
                .effective_options
                .push((format!("diagnostics.{key}"), value.to_string()));
        }
    }
    if solver.settings.probing_affine_bounds && model.is_mip() {
        for (key, value) in [
            ("probe_affine_trials", advanced_stats.probe_affine_trials),
            (
                "probe_affine_patience_stops",
                advanced_stats.probe_affine_patience_stops,
            ),
        ] {
            result
                .backend
                .effective_options
                .push((format!("diagnostics.{key}"), value.to_string()));
        }
        for (key, value) in [
            ("probe_affine_calls", advanced_stats.probe_affine_calls),
            ("probe_affine_links", advanced_stats.probe_affine_links),
            (
                "probe_affine_selected",
                advanced_stats.probe_affine_selected,
            ),
        ] {
            result
                .backend
                .effective_options
                .push((format!("diagnostics.{key}"), value.to_string()));
        }
        if solver.settings.mip_diagnostics {
            result.backend.effective_options.push((
                "diagnostics.root_probe_affine_seconds".into(),
                advanced_stats.probe_affine_seconds.to_string(),
            ));
        }
    }
    if solver.settings.clique_cuts && model.is_mip() {
        for (key, value) in [
            ("clique_table_cliques", clique_stats.cliques),
            ("clique_table_entries", clique_stats.entries),
            ("clique_separation_rounds", clique_stats.rounds),
            ("clique_cuts", clique_stats.added),
            ("clique_duplicates", clique_stats.duplicates),
            ("clique_probe_pairs", clique_stats.probe_pairs),
            ("clique_pivots", clique_stats.pivots),
        ] {
            result
                .backend
                .effective_options
                .push((format!("diagnostics.{key}"), value.to_string()));
        }
    }
    for (key, value) in effective_options(&solver.settings) {
        if key == "incumbent_policy" {
            continue;
        }
        if let Some(v) = result
            .backend
            .effective_options
            .iter_mut()
            .find(|(k, _)| k == &key)
        {
            v.1 = if key == "decompose"
                && model.is_mip()
                && (solver.settings.has_gap_limit()
                    || (one_sided && needs_finite_bounds(&reduced.model)))
            {
                "false".into()
            } else {
                value
            };
        }
    }
    result
        .backend
        .effective_options
        .push(("singleton_removed_rows".into(), removed_rows.to_string()));
    result.backend.conversion_seconds += conversion;
    result.backend.check_seconds += checks.elapsed().as_secs_f64();
    result.backend.total_seconds = began.elapsed().as_secs_f64();
    result.backend.time_budget_exceeded = solver
        .settings
        .time_limit_seconds
        .is_some_and(|t| result.backend.total_seconds > t);
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_trivial_incumbent_does_not_suppress_a_better_preroot_sweep() {
        let model = Model::new(ModelData {
            sense: Sense::Minimize,
            objective: vec![-2., -1., 0.],
            objective_offset: 0.,
            variables: Bounds::new(vec![0.; 3], vec![1.; 3]),
            kinds: vec![
                VariableKind::Binary,
                VariableKind::Binary,
                VariableKind::Continuous,
            ],
            matrix: CsrMatrix::from_dense(1, 3, &[1., 1., 0.5]).unwrap(),
            rows: Bounds::new(vec![f64::NEG_INFINITY], vec![1.5]),
        })
        .unwrap();
        let mut solver = NativeSolver::new(NativeOptions {
            preroot_trivial_points: true,
            feasibility_jump: true,
            feasibility_jump_sweep: true,
            mip_presolve: false,
            root_propagation: false,
            ..Default::default()
        });
        let out = solver
            .solve(
                &model,
                &Options::default(),
                None,
                &CancellationToken::default(),
            )
            .unwrap();
        assert_eq!(out.status, Status::Optimal);
        assert_eq!(out.evaluation.unwrap().objective, -2.);
        for key in [
            "diagnostics.preroot_sweep_found",
            "diagnostics.preroot_trivial_found_at",
        ] {
            assert!(
                out.backend
                    .effective_options
                    .iter()
                    .any(|(name, _)| name == key),
                "{key}"
            );
        }
    }

    #[test]
    fn checked_dual_presolve_keeps_open_continuous_columns_admitted() {
        let m = Model::new(ModelData {
            sense: Sense::Minimize,
            objective: vec![1., 2., 3.],
            objective_offset: 0.,
            variables: Bounds::new(vec![0.; 3], vec![1., f64::INFINITY, f64::INFINITY]),
            kinds: vec![
                VariableKind::Binary,
                VariableKind::Continuous,
                VariableKind::Continuous,
            ],
            matrix: CsrMatrix::from_dense(1, 3, &[1., 1., 0.]).unwrap(),
            rows: Bounds::new(vec![1.], vec![f64::INFINITY]),
        })
        .unwrap();
        let settings = NativeOptions {
            one_sided_mip: true,
            dual_presolve: true,
            mip_presolve: false,
            ..Default::default()
        };
        let result = NativeSolver::new(settings)
            .solve(&m, &Options::default(), None, &CancellationToken::default())
            .unwrap();
        assert_eq!(result.status, Status::Optimal);
        let checked = check::evaluate(
            &m,
            result.candidate.as_ref().unwrap(),
            &Options::default().tolerances,
        )
        .unwrap();
        assert!(checked.feasible_candidate);
        assert_eq!(checked.objective, 1.);
        assert_eq!(result.candidate.unwrap()[2], 0.);
    }
    use lp_ip_craft::{ModelData, VariableKind};
    #[test]
    fn product_proof_includes_subnormal_and_rejects_rounded_equality() {
        for (a, q, b) in [
            (2., 0.5, 1.),
            (-4., 0.25, -1.),
            (f64::from_bits(1), 2., f64::from_bits(2)),
            (1e200, 1e-200, 1.),
        ] {
            if a == 1e200 {
                assert!(!exact_product(a, q, b));
            } else {
                assert!(exact_product(a, q, b));
            }
        }
        assert_eq!(3. * (1. / 3.), 1.);
        assert!(!exact_product(3., 1. / 3., 1.));
        assert!(!exact_product(f64::MAX, 2., f64::INFINITY));
        assert!(!exact_product(f64::from_bits(1), 0.5, 0.));
    }
    fn fixture(sense: Sense, integral: bool) -> Model {
        Model::new(ModelData {
            sense,
            objective: vec![if sense == Sense::Minimize { -1. } else { 1. }, 0.25],
            objective_offset: 3.,
            variables: Bounds::new(vec![0., 0.], vec![10., 10.]),
            kinds: vec![
                if integral {
                    VariableKind::Integer
                } else {
                    VariableKind::Continuous
                };
                2
            ],
            matrix: CsrMatrix::from_dense(5, 2, &[2., 0., -4., 0., 1., 0., 0., -2., 1., 1.])
                .unwrap(),
            rows: Bounds::new(
                vec![f64::NEG_INFINITY, -16., 1., -4., f64::NEG_INFINITY],
                vec![6., f64::INFINITY, 3., 0., 4.],
            ),
        })
        .unwrap()
    }
    #[test]
    fn singleton_postsolve_restores_both_senses_and_bound_owners() {
        for sense in [Sense::Minimize, Sense::Maximize] {
            for integer in [false, true] {
                let m = fixture(sense, integer);
                let red = singleton(&m).unwrap().unwrap();
                assert_eq!(red.model.m(), 1);
                let r = NativeSolver::default()
                    .solve(&m, &Options::default(), None, &CancellationToken::default())
                    .unwrap();
                assert_eq!(r.status, Status::Optimal, "{r:?}");
                assert!(r.evaluation.as_ref().unwrap().feasible_candidate);
                if !integer {
                    assert!(
                        check::lp_residuals(
                            &m,
                            r.candidate.as_ref().unwrap(),
                            r.duals.as_ref().unwrap()
                        )
                        .unwrap()
                        .max()
                            < 1e-7
                    );
                }
            }
        }
    }
    #[test]
    fn inexact_singleton_is_kept_and_zero_budgets_bypass() {
        let mut d = fixture(Sense::Minimize, false).into_data();
        d.matrix.values[0] = 3.;
        d.rows.upper[0] = 1.;
        let m = Model::new(d).unwrap();
        let red = singleton(&m).unwrap().unwrap();
        assert!(red.rows.contains(&0));
        let r = NativeSolver::new(NativeOptions {
            iteration_limit: Some(0),
            ..Default::default()
        })
        .solve(&m, &Options::default(), None, &CancellationToken::default())
        .unwrap();
        assert_eq!(r.status, Status::IterationLimit);
        assert!(
            !r.backend
                .effective_options
                .iter()
                .any(|(k, _)| k == "singleton_removed_rows")
        );
    }
}

// Even an unproductive presolve scan consumes the whole-call wall budget.
#[allow(clippy::too_many_arguments)]
fn original_after_preprocessing(
    solver: &NativeSolver,
    model: &Model,
    options: &Options,
    start: Option<&WarmStart>,
    cancel: &CancellationToken,
    began: Instant,
    pilot: Option<&mut local_mip_bench::Trace<'_>>,
    chain: &ChainPass<'_>,
) -> Result<SolveResult> {
    let conversion = began.elapsed().as_secs_f64();
    let mut settings = solver.settings.clone();
    if let Some(t) = &mut settings.time_limit_seconds {
        *t = (*t - conversion).max(0.);
    }
    let mut r = NativeSolver::new(settings).solve_bounded(
        model,
        options,
        start,
        cancel,
        model,
        pilot,
        chain.bound,
        None,
        submip::WorkCredit::default(),
        cutpool::Pool::default(),
    )?;
    if solver.settings.mip_diagnostics && model.is_mip() {
        r.backend.effective_options.push((
            "diagnostics.mip_search.preprocessing_seconds".into(),
            conversion.to_string(),
        ));
    }
    let serial = model.is_mip()
        && (solver.settings.has_gap_limit()
            || (solver.settings.one_sided_mip && needs_finite_bounds(model)));
    for (k, v) in effective_options(&solver.settings) {
        if let Some(p) = r.backend.effective_options.iter_mut().find(|p| p.0 == k) {
            if k != "incumbent_policy" && (k != "decompose" || !serial) {
                p.1 = v;
            }
        }
    }
    chain.finish(&mut r, options);
    r.backend.conversion_seconds += conversion;
    r.backend.total_seconds = began.elapsed().as_secs_f64();
    r.backend.time_budget_exceeded = solver
        .settings
        .time_limit_seconds
        .is_some_and(|t| r.backend.total_seconds > t);
    Ok(r)
}

pub(crate) fn down(v: f64) -> f64 {
    if v == 0. {
        -f64::from_bits(1)
    } else if v > 0. {
        f64::from_bits(v.to_bits() - 1)
    } else {
        f64::from_bits(v.to_bits() + 1)
    }
}
pub(crate) fn up(v: f64) -> f64 {
    -down(-v)
}
pub(crate) fn quotient(a: f64, b: f64, lower: bool) -> Option<f64> {
    let q = b / a;
    if !q.is_finite() {
        return None;
    }
    let v = if exact_product(a, q, b) {
        q
    } else if lower {
        down(q)
    } else {
        up(q)
    };
    v.is_finite().then_some(v)
}
pub(crate) fn needs_finite_bounds(model: &Model) -> bool {
    model
        .variables()
        .lower
        .iter()
        .chain(&model.variables().upper)
        .any(|v| !v.is_finite() || v.abs() > one_sided::MAX_FINITE_BOUND)
}

/// Try one fixed-setup LP on small nonnegative-cost on/off models.
fn admission_start(
    model: &Model,
    options: &Options,
    settings: &NativeOptions,
    cancel: &CancellationToken,
    began: Instant,
) -> Result<Option<SolveResult>> {
    let bounds = model.variables();
    if model.n() > 1_024
        || model.m() > 8_192
        || model.nnz() > 65_536
        || !(0..model.n()).any(|j| {
            !model.kinds()[j].is_integral()
                && !bounds.upper[j].is_finite()
                && oriented(model, model.objective()[j]) > 0.
        })
        || (0..model.n()).any(|j| {
            !bounds.lower[j].is_finite()
                || bounds.lower[j] < 0.
                || oriented(model, model.objective()[j]) < 0.
                || (model.kinds()[j].is_integral()
                    && !(bounds.lower[j] == bounds.upper[j]
                        && incumbent::is_integer(bounds.lower[j]))
                    && (bounds.lower[j] != 0. || bounds.upper[j] != 1.))
        })
    {
        return Ok(None);
    }

    let mut data = model.data().clone();
    for (j, kind) in data.kinds.iter_mut().enumerate() {
        if kind.is_integral() {
            data.variables.lower[j] = data.variables.upper[j];
            *kind = lp_ip_craft::VariableKind::Continuous;
        }
    }
    let lp = Model::new(data)?;
    let mut remaining = settings.clone();
    remaining.iteration_limit = Some(settings.iteration_limit.unwrap_or(512).min(512));
    remaining.time_limit_seconds = settings
        .time_limit_seconds
        .map(|t| (t - began.elapsed().as_secs_f64()).max(0.));
    remaining.decompose = false;
    // Only an original-model certified candidate can be used for admission.
    NativeSolver::new(remaining)
        .solve_internal(&lp, options, None, cancel, &lp, None)
        .map(Some)
}

/// Derive missing sides for the sublevel set of a certified objective.
fn cutoff_bounds(model: &mut Model, upper: f64) -> Result<usize> {
    let mut bounds = model.variables().clone();
    let sign = oriented(model, 1.);
    let costs = model.objective().iter().map(|&c| c * sign);
    let mut activity = oriented(model, model.objective_offset());
    let mut contributions = Vec::with_capacity(model.n());
    let mut infinite = None;
    for (j, c) in costs.clone().enumerate() {
        let bound = if c < 0. {
            bounds.upper[j]
        } else {
            bounds.lower[j]
        };
        let term = if c == 0. {
            0.
        } else if !bound.is_finite() {
            if infinite.replace(j).is_some() {
                return Ok(0);
            }
            0.
        } else if let Some((lo, _)) = incumbent::product(c, bound) {
            lo
        } else {
            return Ok(0);
        };
        let Some((lo, _)) = incumbent::add(activity, term) else {
            return Ok(0);
        };
        activity = lo;
        contributions.push(term);
    }
    let mut sides = 0;
    for (j, c) in costs.enumerate() {
        if infinite.is_some_and(|k| k != j) {
            continue;
        }
        let lower = c < 0.;
        let target = if lower {
            &mut bounds.lower[j]
        } else {
            &mut bounds.upper[j]
        };
        if c == 0. || target.is_finite() {
            continue;
        }
        let Some((rest, _)) = incumbent::add(activity, -contributions[j]) else {
            continue;
        };
        let Some((_, rhs)) = incumbent::add(upper, -rest) else {
            continue;
        };
        let Some(mut cap) = quotient(c, rhs, lower) else {
            continue;
        };
        if model.kinds()[j].is_integral() {
            cap = if lower { cap.ceil() } else { cap.floor() };
        }
        *target = cap;
        sides += 1;
    }
    if sides > 0 {
        if bounds.lower.iter().zip(&bounds.upper).any(|(l, u)| l > u) {
            return Ok(0);
        }
        let mut data = model.data().clone();
        data.variables = bounds;
        *model = Model::new(data)?;
    }
    Ok(sides)
}

/// For a nonnegative-cost column that only helps row feasibility as it
/// increases, cap it at a value that satisfies every incident row side
/// even when all other variables are at their most adverse box endpoints.
/// Clamping all such columns simultaneously preserves feasibility and
/// cannot worsen the objective.
pub(crate) fn cap_monotone_upper_bounds(
    model: &Model,
    budget: &Budget<'_>,
    allow_continuous: bool,
) -> Result<Option<(Model, usize)>> {
    if !presolve::supported_arithmetic() {
        return Ok(None);
    }
    let current = model.variables();
    let mut caps: Vec<_> = (0..model.n())
        .map(|j| {
            let lower = if model.kinds()[j].is_integral() {
                current.lower[j].ceil()
            } else {
                current.lower[j]
            };
            ((allow_continuous || model.kinds()[j].is_integral())
                && !current.upper[j].is_finite()
                && lower.abs() <= one_sided::MAX_FINITE_BOUND
                && oriented(model, model.objective()[j]) >= 0.)
                .then_some(lower)
        })
        .collect();
    if caps.iter().all(Option::is_none) {
        return Ok(None);
    }
    let a = model.matrix();
    for i in 0..model.m() {
        if budget.stop().is_some() {
            return Ok(None);
        }
        let lo = model.rows().lower[i];
        let hi = model.rows().upper[i];
        if !lo.is_finite() && !hi.is_finite() {
            continue;
        }
        let row = || a.pattern.indptr[i]..a.pattern.indptr[i + 1];
        let mut worst = None;
        for p in row() {
            let j = a.pattern.indices[p];
            let coefficient = a.values[p];
            if caps[j].is_none() || coefficient == 0. {
                continue;
            }
            let grows = coefficient > 0.;
            if (grows && hi.is_finite()) || (!grows && lo.is_finite()) {
                caps[j] = None;
                continue;
            }
            // All surviving candidates in this row have the same sign.
            // Their adverse endpoint is always the finite lower bound.
            let total = *worst.get_or_insert_with(|| {
                incumbent::dot(
                    row().filter_map(|k| {
                        let value = a.values[k];
                        (value != 0.).then(|| {
                            let col = a.pattern.indices[k];
                            let endpoint = if (value > 0.) == grows {
                                current.lower[col]
                            } else {
                                current.upper[col]
                            };
                            (value, endpoint)
                        })
                    }),
                    0.,
                )
            });
            caps[j] = (|| {
                let (total_lo, total_hi) = total?;
                let (term_lo, term_hi) = incumbent::product(coefficient, current.lower[j])?;
                let needed = if grows {
                    let rest = incumbent::add(total_lo, -term_hi)?.0;
                    incumbent::add(lo, -rest)?.1
                } else {
                    let rest = incumbent::add(total_hi, -term_lo)?.1;
                    incumbent::add(hi, -rest)?.0
                };
                let necessary = quotient(coefficient, needed, false)?;
                let necessary = if model.kinds()[j].is_integral() {
                    necessary.ceil()
                } else {
                    necessary
                };
                let cap = caps[j]?.max(necessary);
                (cap.abs() <= one_sided::MAX_FINITE_BOUND).then_some(cap)
            })();
        }
    }
    let mut data = model.data().clone();
    let mut count = 0;
    for (j, cap) in caps.into_iter().enumerate() {
        if let Some(cap) = cap {
            data.variables.upper[j] = cap;
            count += 1;
        }
    }
    if count == 0 {
        Ok(None)
    } else {
        Ok(Some((Model::new(data)?, count)))
    }
}

type RowTerms = Vec<(Option<(f64, f64)>, Option<(f64, f64)>)>;

// Totals are from a wider snapshot of the row box, so subsequent tightenings
// within one row cannot invalidate another inference. Integer bounds are
// rounded with the feasibility tolerance, as in `mixed`: with decimal
// coefficients an integer point can satisfy a row only up to rounding of the
// data, and the result check accepts it.
fn infer_row(
    model: &Model,
    i: usize,
    feasibility: f64,
    bounds: &mut Bounds,
    terms: &mut RowTerms,
    mut changed: impl FnMut(usize),
) -> bool {
    let a = model.matrix();
    let range = a.pattern.indptr[i]..a.pattern.indptr[i + 1];
    // Existing exact node propagation already covers finite pure integer rows.
    if range.clone().all(|k| {
        let j = a.pattern.indices[k];
        model.kinds()[j].is_integral()
            && a.values[k].fract() == 0.
            && bounds.lower[j].is_finite()
            && bounds.upper[j].is_finite()
    }) {
        return true;
    }
    terms.clear();
    let (mut ni, mut xi) = (0, 0);
    let mut unsafe_row = false;
    for k in range.clone() {
        let j = a.pattern.indices[k];
        let c = a.values[k];
        if c == 0. {
            terms.push((Some((0., 0.)), Some((0., 0.))));
            continue;
        }
        let (l, u) = if c > 0. {
            (bounds.lower[j], bounds.upper[j])
        } else {
            (bounds.upper[j], bounds.lower[j])
        };
        let min = if l.is_finite() {
            incumbent::dot(std::iter::once((c, l)), 0.)
        } else {
            ni += 1;
            None
        };
        let max = if u.is_finite() {
            incumbent::dot(std::iter::once((c, u)), 0.)
        } else {
            xi += 1;
            None
        };
        unsafe_row |= (l.is_finite() && min.is_none()) || (u.is_finite() && max.is_none());
        terms.push((min, max));
    }
    if unsafe_row {
        return true;
    }
    let totalmin = incumbent::dot(terms.iter().filter_map(|t| t.0.map(|v| (1., v.0))), 0.);
    let totalmax = incumbent::dot(terms.iter().filter_map(|t| t.1.map(|v| (1., v.1))), 0.);
    let (Some(totalmin), Some(totalmax)) = (totalmin, totalmax) else {
        return true;
    };
    for (pos, k) in range.enumerate() {
        let c = a.values[k];
        if c == 0. {
            continue;
        }
        let j = a.pattern.indices[k];
        let (mn, mx) = terms[pos];
        let restmin = if ni == 1 && mn.is_none() {
            Some(totalmin.0)
        } else if ni == 0 {
            incumbent::dot(std::iter::once((-1., mn.unwrap().1)), totalmin.0).map(|v| v.0)
        } else {
            None
        };
        let restmax = if xi == 1 && mx.is_none() {
            Some(totalmax.1)
        } else if xi == 0 {
            incumbent::dot(std::iter::once((-1., mx.unwrap().0)), totalmax.1).map(|v| v.1)
        } else {
            None
        };
        let mut lo = bounds.lower[j];
        let mut hi = bounds.upper[j];
        if let Some(rest) = restmin {
            let b = model.rows().upper[i];
            if b.is_finite() {
                if let Some((_, rhs)) = incumbent::dot(std::iter::once((-1., rest)), b) {
                    if let Some(v) = quotient(c, rhs, c < 0.) {
                        if c > 0. {
                            hi = hi.min(v);
                        } else {
                            lo = lo.max(v);
                        }
                    }
                }
            }
        }
        if let Some(rest) = restmax {
            let b = model.rows().lower[i];
            if b.is_finite() {
                if let Some((rhs, _)) = incumbent::dot(std::iter::once((-1., rest)), b) {
                    if let Some(v) = quotient(c, rhs, c > 0.) {
                        if c > 0. {
                            lo = lo.max(v);
                        } else {
                            hi = hi.min(v);
                        }
                    }
                }
            }
        }
        if model.kinds()[j].is_integral() {
            let slack = feasibility / c.abs();
            lo = bounds.lower[j].max((lo - slack).ceil());
            hi = bounds.upper[j].min((hi + slack).floor());
        }
        if lo > hi {
            return false;
        } // leave infeasibility classification to the engine
        if lo > bounds.lower[j] {
            bounds.lower[j] = lo;
            changed(j);
        }
        if hi < bounds.upper[j] {
            bounds.upper[j] = hi;
            changed(j);
        }
    }
    true
}

pub(crate) fn infer_bounds(
    model: &mut Model,
    feasibility: f64,
    cancel: &CancellationToken,
    began: Instant,
    limit: Option<f64>,
) -> Result<usize> {
    let mut bounds = model.variables().clone();
    let mut changed = 0usize;
    let mut terms = RowTerms::new();
    let stopped = || {
        #[cfg(feature = "work-budget")]
        if crate::work_budget::active() {
            return cancel.is_cancelled() || crate::work_budget::stop().is_some();
        }
        cancel.is_cancelled() || limit.is_some_and(|t| began.elapsed().as_secs_f64() >= t)
    };
    #[cfg(feature = "work-budget")]
    let row_allowed = |i: usize| {
        let ptr = &model.matrix().pattern.indptr;
        crate::work_budget::charge(
            crate::WorkKind::Propagation,
            1 + (ptr[i + 1] - ptr[i]) as u64,
        )
    };
    if bounds
        .lower
        .iter()
        .chain(&bounds.upper)
        .any(|v| !v.is_finite())
    {
        let a = model.matrix();
        let mut incident = vec![Vec::new(); model.n()];
        for i in 0..model.m() {
            if i % 128 == 0 && stopped() {
                return Ok(0);
            }
            for k in a.pattern.indptr[i]..a.pattern.indptr[i + 1] {
                if a.values[k] != 0. {
                    incident[a.pattern.indices[k]].push(i);
                }
            }
        }
        let mut pending = vec![true; model.m()];
        let mut queue: std::collections::VecDeque<_> = (0..model.m()).collect();
        for visit in 0..model.m().saturating_mul(4) {
            if visit % 128 == 0 && stopped() {
                break;
            }
            let Some(i) = queue.pop_front() else {
                break;
            };
            #[cfg(feature = "work-budget")]
            if !row_allowed(i) {
                break;
            }
            pending[i] = false;
            if !infer_row(model, i, feasibility, &mut bounds, &mut terms, |j| {
                changed += 1;
                for &neighbor in &incident[j] {
                    if !pending[neighbor] {
                        pending[neighbor] = true;
                        queue.push_back(neighbor);
                    }
                }
            }) {
                return Ok(0);
            }
        }
    } else {
        'sweeps: for _ in 0..4 {
            let before = changed;
            for i in 0..model.m() {
                if i % 128 == 0 && stopped() {
                    break 'sweeps;
                }
                #[cfg(feature = "work-budget")]
                if !row_allowed(i) {
                    break 'sweeps;
                }
                if !infer_row(model, i, feasibility, &mut bounds, &mut terms, |_| {
                    changed += 1
                }) {
                    return Ok(0);
                }
            }
            if changed == before {
                break;
            }
        }
    }
    if changed > 0 {
        let mut data = model.data().clone();
        data.variables = bounds;
        *model = Model::new(data)?;
    }
    Ok(changed)
}

#[cfg(test)]
mod propagation_tests {
    use super::*;
    use lp_ip_craft::{ModelData, VariableKind};
    #[test]
    fn exhausted_budget_on_open_input_keeps_checked_start() {
        let model = Model::new(ModelData {
            sense: Sense::Minimize,
            objective: vec![1., 1.],
            objective_offset: 0.,
            variables: Bounds::new(vec![f64::NEG_INFINITY, 0.], vec![f64::INFINITY, 1.]),
            kinds: vec![VariableKind::Continuous, VariableKind::Binary],
            matrix: CsrMatrix::from_dense(1, 2, &[1., 1.]).unwrap(),
            rows: Bounds::fixed(vec![1.]),
        })
        .unwrap();
        let start = WarmStart::from_primal(vec![0., 1.]);
        let settings = NativeOptions {
            one_sided_mip: true,
            time_limit_seconds: Some(0.),
            ..NativeOptions::default()
        };
        let result = NativeSolver::new(settings)
            .solve(
                &model,
                &Options::default(),
                Some(&start),
                &CancellationToken::default(),
            )
            .unwrap();
        assert_eq!(result.status, Status::TimeLimit);
        assert_eq!(result.candidate, Some(start.primal));
        assert_eq!(result.best_bound, None);
    }

    #[test]
    fn decimal_rows_keep_the_integer_point_the_check_accepts() {
        let m = Model::new(ModelData {
            sense: Sense::Minimize,
            objective: vec![0.; 2],
            objective_offset: 0.,
            variables: Bounds::new(vec![-6., 0.], vec![-5., 4.]),
            kinds: vec![VariableKind::Integer; 2],
            matrix: CsrMatrix::from_dense(1, 2, &[15., -1.4]).unwrap(),
            rows: Bounds::new(vec![-77.8], vec![-77.8]),
        })
        .unwrap();
        let infer = |feasibility| {
            let mut copy = m.clone();
            let changed = infer_bounds(
                &mut copy,
                feasibility,
                &CancellationToken::default(),
                Instant::now(),
                None,
            )
            .unwrap();
            (changed, copy)
        };
        let (changed, inferred) = infer(1e-7);
        assert!(changed > 0);
        assert_eq!(inferred.variables().lower, vec![-5., 2.]);
        assert_eq!(inferred.variables().upper, vec![-5., 2.]);
        // Read exactly, the bounds cross and the inference gives up.
        assert_eq!(infer(0.).0, 0);
    }
    #[test]
    fn mixed_infinite_root_domains_are_inferred_before_admission() {
        for sense in [Sense::Minimize, Sense::Maximize] {
            let m = Model::new(ModelData {
                sense,
                objective: vec![1., 0.5],
                objective_offset: 0.,
                variables: Bounds::new(vec![f64::NEG_INFINITY, 0.], vec![f64::INFINITY; 2]),
                kinds: vec![VariableKind::Integer, VariableKind::Continuous],
                matrix: CsrMatrix::from_dense(3, 2, &[1., 1., -1., 1., 1., -1.]).unwrap(),
                rows: Bounds::new(
                    vec![f64::NEG_INFINITY, f64::NEG_INFINITY, -2.],
                    vec![5., 3., f64::INFINITY],
                ),
            })
            .unwrap();
            let mut inferred = m.clone();
            assert!(
                infer_bounds(
                    &mut inferred,
                    1e-7,
                    &CancellationToken::default(),
                    Instant::now(),
                    None
                )
                .unwrap()
                    > 0
            );
            assert!(
                inferred
                    .variables()
                    .lower
                    .iter()
                    .chain(&inferred.variables().upper)
                    .all(|v| v.is_finite())
            );
            let r = NativeSolver::default()
                .solve(&m, &Options::default(), None, &CancellationToken::default())
                .unwrap();
            assert_eq!(r.status, Status::Optimal, "{r:?}");
            assert!(r.evaluation.unwrap().feasible_candidate);
            assert!(
                NativeSolver::new(NativeOptions {
                    root_propagation: false,
                    ..Default::default()
                })
                .solve(&m, &Options::default(), None, &CancellationToken::default())
                .is_err()
            );
        }
    }
    #[test]
    fn outward_inferences_preserve_exhaustive_dyadic_points() {
        for seed in 1..80usize {
            let c = (seed % 7 + 1) as f64 / 4.;
            let d = -((seed % 5 + 1) as f64) / 8.;
            let m = Model::new(ModelData {
                sense: Sense::Minimize,
                objective: vec![1., 0.],
                objective_offset: 0.,
                variables: Bounds::new(vec![-4.; 2], vec![4.; 2]),
                kinds: vec![VariableKind::Integer, VariableKind::Continuous],
                matrix: CsrMatrix::from_dense(1, 2, &[c, d]).unwrap(),
                rows: Bounds::new(vec![-1.25], vec![2.75]),
            })
            .unwrap();
            let mut inferred = m.clone();
            infer_bounds(
                &mut inferred,
                1e-7,
                &CancellationToken::default(),
                Instant::now(),
                None,
            )
            .unwrap();
            for x in -4..=4 {
                for yi in -32..=32 {
                    let y = yi as f64 / 8.;
                    let activity = c * x as f64 + d * y;
                    if (-1.25..=2.75).contains(&activity) {
                        assert!(
                            inferred.variables().lower[0] <= x as f64
                                && inferred.variables().upper[0] >= x as f64
                        );
                        assert!(
                            inferred.variables().lower[1] <= y
                                && inferred.variables().upper[1] >= y
                        );
                    }
                }
            }
        }
    }
    #[test]
    fn unresolved_free_domains_and_overflow_do_not_get_invented_bounds() {
        let m = Model::new(ModelData {
            sense: Sense::Minimize,
            objective: vec![1.; 2],
            objective_offset: 0.,
            variables: Bounds::free(2),
            kinds: vec![VariableKind::Integer; 2],
            matrix: CsrMatrix::from_dense(1, 2, &[1., -1.]).unwrap(),
            rows: Bounds::fixed(vec![0.]),
        })
        .unwrap();
        let mut copy = m.clone();
        assert_eq!(
            infer_bounds(
                &mut copy,
                1e-7,
                &CancellationToken::default(),
                Instant::now(),
                None
            )
            .unwrap(),
            0
        );
        assert_eq!(m, copy);
        assert!(quotient(1e-300, 1e300, true).is_none());
    }

    fn chain(rows: Vec<(Vec<(usize, f64)>, f64)>, n: usize, upper: Vec<f64>) -> Model {
        let mut dense = Vec::new();
        for (terms, _) in &rows {
            let mut row = vec![0.; n];
            for &(j, v) in terms {
                row[j] = v;
            }
            dense.extend(row);
        }
        let mut kinds = vec![VariableKind::Continuous; n];
        kinds[0] = VariableKind::Integer;
        let mut objective = vec![0.; n];
        objective[0] = -1.;
        Model::new(ModelData {
            sense: Sense::Minimize,
            objective,
            objective_offset: 0.,
            variables: Bounds::new(vec![0.; n], upper),
            kinds,
            matrix: CsrMatrix::from_dense(rows.len(), n, &dense).unwrap(),
            rows: Bounds::new(
                vec![f64::NEG_INFINITY; rows.len()],
                rows.iter().map(|r| r.1).collect(),
            ),
        })
        .unwrap()
    }

    // Row i needs the bound that row i + 1 infers, so one pass in row order
    // resolves one column. The queue follows the dependency instead. The
    // ladder needs a second wave: x waits for y, and y for its own chain.
    #[test]
    fn bounds_follow_chains_against_the_row_order() {
        let k = 96;
        let mut upper = vec![f64::INFINITY; k + 1];
        upper[k] = 3.;
        let reversed = chain(
            (0..k).map(|i| (vec![(i, 1.), (i + 1, -1.)], 1.)).collect(),
            k + 1,
            upper,
        );
        let n = 2 * (k + 1);
        let mut upper = vec![f64::INFINITY; n];
        upper[k] = 3.;
        upper[n - 1] = 2.;
        let ladder = chain(
            (0..k)
                .map(|i| (vec![(i, 1.), (i + 1, -1.), (k + 1 + i, -1.)], 0.))
                .chain((0..k).map(|i| (vec![(k + 1 + i, 1.), (k + 2 + i, -1.)], 1.)))
                .collect(),
            n,
            upper,
        );
        for (m, first) in [(&reversed, 3. + k as f64), (&ladder, f64::NAN)] {
            let mut inferred = m.clone();
            let changes = infer_bounds(
                &mut inferred,
                1e-7,
                &CancellationToken::default(),
                Instant::now(),
                None,
            )
            .unwrap();
            assert!(changes >= m.n() - 2 && !needs_finite_bounds(&inferred));
            if first.is_finite() {
                // x_i <= x_k + (k - i), exactly, in small integers.
                for i in 0..=k {
                    assert_eq!(inferred.variables().upper[i], 3. + (k - i) as f64);
                }
            }
            let r = NativeSolver::default()
                .solve(m, &Options::default(), None, &CancellationToken::default())
                .unwrap();
            assert_eq!(r.status, Status::Optimal, "{:?}", r.status);
            let x = r.candidate.unwrap();
            if first.is_finite() {
                assert_eq!(x[0], first);
            } else {
                // y_i <= 2 + (k - i) and x_0 <= 3 + the sum of all y_i.
                let total: f64 = (0..k).map(|i| 2. + (k - i) as f64).sum();
                assert_eq!(x[0], 3. + total);
            }
        }
    }

    // A stopped clock leaves the model as it was. The run that follows
    // reports the limit, or the missing bounds, through the usual path.
    #[test]
    fn stopped_inference_changes_nothing() {
        let k = 300;
        let mut upper = vec![f64::INFINITY; k + 1];
        upper[k] = 3.;
        let m = chain(
            (0..k).map(|i| (vec![(i, 1.), (i + 1, -1.)], 1.)).collect(),
            k + 1,
            upper,
        );
        let cancel = CancellationToken::default();
        cancel.cancel();
        let mut stopped = m.clone();
        assert_eq!(
            infer_bounds(&mut stopped, 1e-7, &cancel, Instant::now(), None).unwrap(),
            0
        );
        assert_eq!(stopped.variables(), m.variables());
        let mut timed = m.clone();
        infer_bounds(
            &mut timed,
            1e-7,
            &CancellationToken::default(),
            Instant::now(),
            Some(0.),
        )
        .unwrap();
        for j in 0..=k {
            assert!(timed.variables().upper[j] >= 3. + (k - j) as f64);
        }
    }

    // The cap of a column is the certified objective less the least value of
    // every other term, divided by its cost and rounded away from the box.
    #[test]
    fn objective_caps_keep_every_point_that_is_no_worse() {
        for sense in [Sense::Minimize, Sense::Maximize] {
            let sign = if sense == Sense::Minimize { 1. } else { -1. };
            let build = |lower: Vec<f64>, upper: Vec<f64>| {
                Model::new(ModelData {
                    sense,
                    objective: vec![3. * sign, 2. * sign, -0.7 * sign],
                    objective_offset: sign,
                    variables: Bounds::new(lower, upper),
                    kinds: vec![
                        VariableKind::Continuous,
                        VariableKind::Integer,
                        VariableKind::Continuous,
                    ],
                    matrix: CsrMatrix::from_dense(1, 3, &[1., 1., 1.]).unwrap(),
                    rows: Bounds::new(vec![1.], vec![f64::INFINITY]),
                })
                .unwrap()
            };
            let inf = f64::INFINITY;
            let mut m = build(vec![0., 1., 0.], vec![inf, inf, 2.]);
            // 3 x + 2 y - 0.7 z + 1 <= 10 with y >= 1 and z <= 2.
            assert_eq!(cutoff_bounds(&mut m, 10.).unwrap(), 2);
            let up = &m.variables().upper;
            let exact = (10. - 1. - 2. + 1.4) / 3.;
            assert!(up[0] >= exact && up[0] <= exact * (1. + 1e-15), "{up:?}");
            assert_eq!(up[1], 5.); // floor of (10 - 1 + 1.4) / 2
            // Any point of the old box with a value of at most 10 is kept.
            for (x, y, z) in [(exact, 1., 2.), (0., 5., 2.), (2., 1., 0.3)] {
                if 3. * x + 2. * y - 0.7 * z + 1. <= 10. {
                    assert!(x <= up[0] && y <= up[1]);
                }
            }
            // A column that can improve without limit leaves the others open.
            let mut open = build(vec![0., 1., 0.], vec![inf, inf, inf]);
            assert_eq!(cutoff_bounds(&mut open, 10.).unwrap(), 0);
            assert_eq!(open.variables().upper, vec![inf, inf, inf]);
            // A cap below a lower bound means the value was not attainable.
            let mut empty = build(vec![0., 1., 0.], vec![inf, inf, 2.]);
            assert_eq!(cutoff_bounds(&mut empty, 1.).unwrap(), 0);
            assert_eq!(empty.variables().upper[0], inf);
        }
    }
}

#[derive(Clone, Debug)]
struct Cover {
    row: usize,
    cols: Vec<usize>,
}
fn verify_cover(m: &Model, cover: &Cover) -> bool {
    if cover.row >= m.m() || cover.cols.len() < 2 || cover.cols.windows(2).any(|p| p[0] >= p[1]) {
        return false;
    }
    let b = m.rows().upper[cover.row];
    if !b.is_finite() || !(0. ..=2_147_483_647.).contains(&b) {
        return false;
    }
    let a = m.matrix();
    let mut sum = 0i128;
    let mut found = 0;
    for k in a.pattern.indptr[cover.row]..a.pattern.indptr[cover.row + 1] {
        let c = a.values[k];
        let j = a.pattern.indices[k];
        if c == 0. {
            continue;
        }
        if !m.kinds()[j].is_integral()
            || m.variables().lower[j] < 0.
            || m.variables().upper[j] > 1.
            || c.fract() != 0.
            || !(1. ..=2_147_483_647.).contains(&c)
        {
            return false;
        }
        if cover.cols.binary_search(&j).is_ok() {
            sum += c as i128;
            found += 1;
        }
    }
    found == cover.cols.len() && sum > b.floor() as i128
}
fn cover_cuts(model: &mut Model) -> Result<usize> {
    let a = model.matrix();
    let mut covers = Vec::<Cover>::new();
    let mut seen = std::collections::BTreeSet::new();
    let mut work = 0;
    for i in 0..model.m() {
        let range = a.pattern.indptr[i]..a.pattern.indptr[i + 1];
        if !(3..=512).contains(&range.len()) {
            continue;
        }
        work += range.len();
        if work > 100_000 || covers.len() >= 8 {
            break;
        }
        let all: Vec<_> = range
            .clone()
            .filter(|&k| a.values[k] != 0.)
            .map(|k| a.pattern.indices[k])
            .collect();
        if !verify_cover(model, &Cover { row: i, cols: all }) {
            continue;
        }
        let weights: Vec<_> = range
            .filter(|&k| a.values[k] != 0.)
            .map(|k| (a.pattern.indices[k], a.values[k] as i128))
            .collect();
        for order in 0..3 {
            let mut sorted = weights.clone();
            sorted.sort_by(|&(j, w), &(k, v)| match order {
                0 => (oriented(model, model.objective()[j]) / w as f64)
                    .total_cmp(&(oriented(model, model.objective()[k]) / v as f64))
                    .then(j.cmp(&k)),
                1 => v.cmp(&w).then(j.cmp(&k)),
                _ => w.cmp(&v).then(j.cmp(&k)),
            });
            let capacity = model.rows().upper[i].floor() as i128;
            let mut sum = 0i128;
            let mut chosen = Vec::new();
            for pair in sorted {
                sum += pair.1;
                chosen.push(pair);
                if sum > capacity {
                    break;
                }
            }
            for pos in (0..chosen.len()).rev() {
                if sum - chosen[pos].1 > capacity {
                    sum -= chosen.remove(pos).1;
                }
            }
            let mut cols: Vec<_> = chosen.iter().map(|t| t.0).collect();
            cols.sort_unstable();
            let witness = Cover { row: i, cols };
            if verify_cover(model, &witness) && seen.insert(witness.cols.clone()) {
                covers.push(witness);
            }
            if covers.len() >= 8 {
                break;
            }
        }
    }
    if covers.is_empty() {
        return Ok(0);
    }
    let mut data = model.data().clone();
    for c in &covers {
        data.matrix.pattern.indices.extend_from_slice(&c.cols);
        data.matrix
            .values
            .extend(std::iter::repeat_n(1., c.cols.len()));
        data.matrix.pattern.indptr.push(data.matrix.values.len());
        data.matrix.pattern.rows += 1;
        data.rows.lower.push(f64::NEG_INFINITY);
        data.rows.upper.push((c.cols.len() - 1) as f64);
    }
    *model = Model::new(data)?;
    Ok(covers.len())
}

#[cfg(test)]
mod cut_tests {
    use super::*;
    use lp_ip_craft::{ModelData, VariableKind};
    #[test]
    fn exact_cover_witnesses_and_exhaustive_both_sense_optima() {
        for seed in 0..24 {
            for sense in [Sense::Minimize, Sense::Maximize] {
                let n = 8;
                let coeff: Vec<_> = (0..n)
                    .map(|j| ((j * 7 + seed * 3) % 13 + 2) as f64)
                    .collect();
                let cap = coeff.iter().sum::<f64>() * 0.5;
                let m = Model::new(ModelData {
                    sense,
                    objective: (0..n)
                        .map(|j| {
                            ((j * 11 + seed) % 17 + 1) as f64
                                * if sense == Sense::Minimize { -1. } else { 1. }
                        })
                        .collect(),
                    objective_offset: 2.,
                    variables: Bounds::new(vec![0.; n], vec![1.; n]),
                    kinds: vec![VariableKind::Binary; n],
                    matrix: CsrMatrix::from_dense(1, n, &coeff).unwrap(),
                    rows: Bounds::new(vec![f64::NEG_INFINITY], vec![cap]),
                })
                .unwrap();
                let mut cut = m.clone();
                assert!(cover_cuts(&mut cut).unwrap() > 0);
                let mut best = f64::INFINITY;
                for mask in 0..1usize << n {
                    let x: Vec<_> = (0..n).map(|j| ((mask >> j) & 1) as f64).collect();
                    if check::evaluate(&m, &x, &Options::default().tolerances)
                        .unwrap()
                        .feasible_candidate
                    {
                        assert!(
                            check::evaluate(&cut, &x, &Options::default().tolerances)
                                .unwrap()
                                .feasible_candidate
                        );
                        let obj = m.objective_offset()
                            + m.objective()
                                .iter()
                                .zip(&x)
                                .map(|(a, b)| a * b)
                                .sum::<f64>();
                        best = best.min(oriented(&m, obj));
                    }
                }
                let r = NativeSolver::new(NativeOptions {
                    root_cuts: true,
                    ..Default::default()
                })
                .solve(&m, &Options::default(), None, &CancellationToken::default())
                .unwrap();
                assert_eq!(r.status, Status::Optimal, "{r:?}");
                assert!((oriented(&m, r.evaluation.unwrap().objective) - best).abs() < 1e-7);
                assert!(!verify_cover(
                    &m,
                    &Cover {
                        row: 0,
                        cols: vec![0, 0]
                    }
                ));
                assert!(!verify_cover(
                    &m,
                    &Cover {
                        row: 0,
                        cols: vec![0, 999]
                    }
                ));
            }
        }
    }
}
