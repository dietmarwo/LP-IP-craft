//! Private feasibility search for cold, finite, constant-cost integer models.
use crate::highs_layers::{
    HiGhsLp, MipProbing, MipRowPrefix, Orientation, SweepOptions, SweepSolution,
    mip_initial_row_prefix,
};
use crate::{IncumbentPolicy, NativeOptions, NativeSolver, effective_options, incumbent};
use lp_ip_craft::{
    BackendReport, Bounds, CancellationToken, CsrMatrix, LpIpSolver, Model, ModelData, Options,
    Result, SolveResult, Status, evaluate,
};
use std::time::Instant;

fn prepare(
    original: &HiGhsLp,
    integral: &[bool],
    options: SweepOptions,
    mut stop: impl FnMut() -> bool,
) -> Option<MipRowPrefix> {
    let mut prefix = mip_initial_row_prefix(original.clone(), integral, options).ok()?;
    if stop()
        || prefix.pending_row.is_some()
        || prefix.scan_columns(integral, options).is_some()
        || stop()
    {
        return None;
    }
    prefix.fast_scan(integral, options, |_, _| {}).ok()?;
    if stop() {
        return None;
    }
    prefix.merge_parallel_rows(options);
    for pass in 0..2 {
        if stop() {
            return None;
        }
        let probing =
            MipProbing::new(&prefix, integral, options).run(0, &prefix, options, |_| !stop());
        if stop() || !prefix.apply_probing(&probing, options) {
            return None;
        }
        if pass == 0 {
            prefix.fast_scan(integral, options, |_, _| {}).ok()?;
            if stop() {
                return None;
            }
            prefix.merge_parallel_rows(options);
            prefix.fast_scan(integral, options, |_, _| {}).ok()?;
            if stop() {
                return None;
            }
            prefix.strengthen_inequalities(integral, options).ok()?;
            prefix.fast_scan(integral, options, |_, _| {}).ok()?;
            if stop() {
                return None;
            }
            prefix.substitute_binary_edges(integral, options);
        }
    }
    Some(prefix)
}

fn reduced_model(prefix: &MipRowPrefix, model: &Model) -> Option<Model> {
    let lp = prefix.state.reduced.as_ref()?;
    let mut matrix = lp.matrix.clone();
    matrix.set_orientation(Orientation::Rowwise);
    Model::new(ModelData {
        sense: lp.sense,
        objective: lp.cost.clone(),
        objective_offset: lp.offset,
        variables: Bounds::new(lp.column_lower.clone(), lp.column_upper.clone()),
        kinds: prefix
            .state
            .columns
            .iter()
            .map(|&j| model.kinds()[j])
            .collect(),
        matrix: CsrMatrix::new(
            matrix.rows,
            matrix.columns,
            matrix.start,
            matrix.index,
            matrix.value,
        ),
        rows: Bounds::new(lp.row_lower.clone(), lp.row_upper.clone()),
    })
    .ok()
}

pub(super) fn try_solve(
    settings: &NativeOptions,
    model: &Model,
    options: &Options,
    cancel: &CancellationToken,
) -> Result<Option<SolveResult>> {
    if !settings.presolve
        || settings.incumbent_policy != IncumbentPolicy::Certified
        || settings.root_only
        || settings.node_limit == Some(0)
        || settings.iteration_limit == Some(0)
        || options.threads != 1
        || settings.tree_threads != 1
        || settings.packing_root
        || settings.packing_neighborhoods != 0
        || settings.packing_cuts
        || settings.weighted_stock_search
        || cancel.is_cancelled()
        || !model.kinds().iter().all(|kind| kind.is_integral())
        || model.objective().iter().any(|&cost| cost != 0.)
        || model
            .variables()
            .lower
            .iter()
            .chain(&model.variables().upper)
            .any(|bound| !bound.is_finite())
    {
        return Ok(None);
    }
    #[cfg(feature = "work-budget")]
    if crate::work_budget::active() {
        return Ok(None);
    }
    options.validate()?;
    settings.validate()?;
    let began = Instant::now();
    let trial_seconds = settings
        .time_limit_seconds
        .map_or(8., |cap| (cap / 3.).min(8.));
    let stop = || cancel.is_cancelled() || began.elapsed().as_secs_f64() >= trial_seconds;
    let sweep = SweepOptions {
        primal_tolerance: options.tolerances.feasibility,
        ..SweepOptions::default()
    };
    let original = HiGhsLp::from(model);
    let integral = vec![true; model.n()];
    let mut nodes = 0;
    let mut iterations = 0;
    let mut result = None;
    let mut child_error = false;
    let attempt = (!stop())
        .then(|| prepare(&original, &integral, sweep, stop))
        .flatten()
        .and_then(|prefix| {
            let reduced = reduced_model(&prefix, model)?;
            (!stop()).then_some((prefix, reduced))
        });
    if let Some((prefix, reduced)) = attempt {
        let private = NativeOptions {
            decompose: false,
            stage6_primal_portfolio: true,
            stage6_endpoint_learning: true,
            local_mip_effort: 30_000_000,
            max_factor_entries: settings.max_factor_entries,
            incumbent_policy: settings.incumbent_policy,
            node_limit: Some(settings.node_limit.unwrap_or(u64::MAX).min(30)),
            iteration_limit: settings.iteration_limit,
            time_limit_seconds: Some((trial_seconds - began.elapsed().as_secs_f64()).max(0.)),
            ..NativeOptions::foundation()
        };
        let reserved_nodes = private.node_limit.unwrap_or(0);
        let reserved_pivots = private.iteration_limit;
        if let Ok(child) = NativeSolver::new(private).solve(&reduced, options, None, cancel) {
            nodes = child.nodes;
            iterations = child.iterations;
            if let Some(point) = child.candidate {
                let point = prefix
                    .state
                    .restore(
                        &original,
                        SweepSolution {
                            point,
                            reduced_cost: vec![0.; reduced.n()],
                            prices: vec![0.; reduced.m()],
                            column_basis: vec![0; reduced.n()],
                            row_basis: vec![1; reduced.m()],
                        },
                        sweep,
                    )
                    .point;
                let certified =
                    incumbent::near_integer_point(&point, options.tolerances.integrality)
                        .filter(|point| incumbent::upper(model, point).is_some());
                let accepted = certified.and_then(|point| {
                    let evaluation = evaluate(model, &point, &options.tolerances).ok()?;
                    (evaluation.feasible_candidate
                        && !cancel.is_cancelled()
                        && settings
                            .time_limit_seconds
                            .is_none_or(|cap| began.elapsed().as_secs_f64() <= cap))
                    .then_some((point, evaluation))
                });
                if let Some((point, evaluation)) = accepted {
                    let mut backend = BackendReport::new("native");
                    backend.version = Some(env!("CARGO_PKG_VERSION").into());
                    backend.effective_options = effective_options(settings);
                    let mut solved = SolveResult::empty(
                        Status::Optimal,
                        "Certified original feasibility with a constant objective",
                        backend,
                    );
                    solved.candidate = Some(point);
                    solved.evaluation = Some(evaluation);
                    solved.best_bound = Some(model.objective_offset());
                    result = Some(solved);
                }
            }
        } else {
            // A failed private solve has no work counters. Reserve the entire
            // admitted share of any limited work before the ordinary solve.
            nodes = reserved_nodes;
            iterations = reserved_pivots.unwrap_or(0);
            child_error = true;
        }
    }
    let certified = result.is_some();
    let mut result = match result {
        Some(result) => result,
        None => {
            let mut fallback = settings.clone();
            fallback.time_limit_seconds = fallback
                .time_limit_seconds
                .map(|seconds| (seconds - began.elapsed().as_secs_f64()).max(0.));
            fallback.iteration_limit = fallback
                .iteration_limit
                .map(|cap| cap.saturating_sub(iterations));
            fallback.node_limit = fallback.node_limit.map(|cap| cap.saturating_sub(nodes));
            fallback.early_mip_feasibility = false;
            NativeSolver::new(fallback).solve(model, options, None, cancel)?
        }
    };
    result.nodes += nodes;
    result.iterations += iterations;
    result.backend.total_seconds = began.elapsed().as_secs_f64();
    result.backend.time_budget_exceeded = settings
        .time_limit_seconds
        .is_some_and(|cap| result.backend.total_seconds > cap);
    result.backend.effective_options.extend([
        (
            "diagnostics.early_mip_feasibility".into(),
            if certified {
                "certified"
            } else if child_error {
                "child_error_reserved"
            } else {
                "fallback"
            }
            .into(),
        ),
        ("diagnostics.early_mip_nodes".into(), nodes.to_string()),
        (
            "diagnostics.early_mip_pivots".into(),
            iterations.to_string(),
        ),
    ]);
    Ok(Some(result))
}
