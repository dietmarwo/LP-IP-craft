//! Split independent restricted-row components; each is solved with private numerical state.
use crate::{NativeOptions, NativeSolver, accepted, incumbent, oriented};
use lp_ip_craft::*;
use std::time::Instant;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ComponentProgress {
    #[default]
    Off,
    SmallFirst,
    Dominant,
}

impl ComponentProgress {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::SmallFirst => "small_first",
            Self::Dominant => "dominant",
        }
    }
}

struct Part {
    columns: Vec<usize>,
    rows: Vec<usize>,
    model: Model,
    start: Option<WarmStart>,
}
pub(super) fn root(parent: &mut [usize], mut j: usize) -> usize {
    while parent[j] != j {
        parent[j] = parent[parent[j]];
        j = parent[j];
    }
    j
}
fn split(
    model: &Model,
    start: Option<&WarmStart>,
    cancel: &CancellationToken,
    avoid_dominant: bool,
    group_fixed_singletons: bool,
) -> Result<Option<Vec<Part>>> {
    let mut parent: Vec<_> = (0..model.n()).collect();
    let mut ranks = vec![0; model.n()];
    let mut groups = model.n();
    let matrix = model.matrix();
    let restricted =
        |i: usize| model.rows().lower[i].is_finite() || model.rows().upper[i].is_finite();
    for i in 0..model.m() {
        if i % 256 == 0 && cancel.is_cancelled() {
            return Ok(None);
        }
        if !restricted(i) {
            continue;
        }
        let mut first = None;
        for k in matrix.pattern.indptr[i]..matrix.pattern.indptr[i + 1] {
            if matrix.values[k] == 0. {
                continue;
            }
            let j = matrix.pattern.indices[k];
            if let Some(a) = first {
                let (mut a, mut b) = (root(&mut parent, a), root(&mut parent, j));
                if a != b {
                    if ranks[a] < ranks[b] {
                        std::mem::swap(&mut a, &mut b);
                    }
                    parent[b] = a;
                    groups -= 1;
                    if groups == 1 {
                        return Ok(None);
                    }
                    if ranks[a] == ranks[b] {
                        ranks[a] += 1;
                    }
                }
            } else {
                first = Some(j);
            }
        }
        if first.is_none() && !(model.rows().lower[i] <= 0. && model.rows().upper[i] >= 0.) {
            return Ok(None);
        }
    }
    let mut index = vec![usize::MAX; model.n()];
    let mut columns: Vec<Vec<usize>> = Vec::new();
    let mut owner = vec![0; model.n()];
    let mut local = vec![0; model.n()];
    let mut fixed_part = None;
    for j in 0..model.n() {
        let r = root(&mut parent, j);
        let mut new_part = || {
            let part = columns.len();
            columns.push(Vec::new());
            part
        };
        // Folding can leave many isolated fixed columns. Their values and
        // objective contributions are independent, so one component can
        // hold all of them without one backend report per column.
        let p = if group_fixed_singletons
            && ranks[r] == 0
            && model.variables().lower[j] == model.variables().upper[j]
        {
            *fixed_part.get_or_insert_with(new_part)
        } else {
            if index[r] == usize::MAX {
                index[r] = new_part();
            }
            index[r]
        };
        owner[j] = p;
        local[j] = columns[p].len();
        columns[p].push(j);
    }
    if columns.len() < 2 || columns.iter().all(|c| c.len() == 1) {
        return Ok(None);
    }
    if avoid_dominant
        && model.n() >= 512
        && columns
            .iter()
            .any(|c| c.len().saturating_mul(10) >= model.n().saturating_mul(9))
    {
        return Ok(None);
    }
    let mut rows = vec![Vec::new(); columns.len()];
    for i in 0..model.m() {
        if !restricted(i) {
            continue;
        }
        if let Some(k) = (matrix.pattern.indptr[i]..matrix.pattern.indptr[i + 1])
            .find(|&k| matrix.values[k] != 0.)
        {
            rows[owner[matrix.pattern.indices[k]]].push(i);
        }
    }
    let mut parts = Vec::with_capacity(columns.len());
    for (columns, rows) in columns.into_iter().zip(rows) {
        if cancel.is_cancelled() {
            return Ok(None);
        }
        let mut indptr = vec![0];
        let mut indices = Vec::new();
        let mut values = Vec::new();
        for &i in &rows {
            for k in matrix.pattern.indptr[i]..matrix.pattern.indptr[i + 1] {
                if matrix.values[k] != 0. {
                    indices.push(local[matrix.pattern.indices[k]]);
                    values.push(matrix.values[k]);
                }
            }
            indptr.push(indices.len());
        }
        let child = Model::new(ModelData {
            sense: model.sense(),
            objective: columns.iter().map(|&j| model.objective()[j]).collect(),
            objective_offset: 0.,
            variables: Bounds::new(
                columns
                    .iter()
                    .map(|&j| model.variables().lower[j])
                    .collect(),
                columns
                    .iter()
                    .map(|&j| model.variables().upper[j])
                    .collect(),
            ),
            kinds: columns.iter().map(|&j| model.kinds()[j]).collect(),
            matrix: CsrMatrix::new(rows.len(), columns.len(), indptr, indices, values),
            rows: Bounds::new(
                rows.iter().map(|&i| model.rows().lower[i]).collect(),
                rows.iter().map(|&i| model.rows().upper[i]).collect(),
            ),
        })?;
        let warm =
            start.map(|s| WarmStart::from_primal(columns.iter().map(|&j| s.primal[j]).collect()));
        parts.push(Part {
            columns,
            rows,
            model: child,
            start: warm,
        });
    }
    Ok(Some(parts))
}

fn quota(limit: Option<u64>, index: usize, count: usize) -> Option<u64> {
    limit.map(|n| n / count as u64 + u64::from((index as u64) < n % count as u64))
}
fn controls(settings: &NativeOptions, started: Instant) -> NativeOptions {
    let mut c = settings.clone();
    crate::primal_points::disable_in_child(&mut c);
    // Component root stages are attached individually to root-only results.
    c.mip_diagnostics =
        (settings.root_only || settings.component_root_loop) && settings.mip_diagnostics;
    c.mip_trace_limit = c.mip_trace_limit.min(8);
    c.local_mip_effort = 0;
    c.decompose = false;
    // Component points are checked in the original model only after the
    // workers return and cannot justify each worker's numerical cutoff.
    c.incumbent_policy = crate::IncumbentPolicy::Certified;
    c.packing_workers = 1;
    c.tree_threads = 1;
    c.time_limit_seconds = settings
        .time_limit_seconds
        .map(|t| (t - started.elapsed().as_secs_f64()).max(0.));
    c
}
fn worker_count(parts: &[Part], settings: &NativeOptions) -> usize {
    let size = parts
        .iter()
        .map(|p| p.model.nnz() + p.model.n() + p.model.m())
        .fold(0usize, usize::saturating_add);
    if size / parts.len() < settings.component_parallel_min_entries {
        1
    } else {
        settings.component_threads.min(parts.len())
    }
}
fn component_can_continue(settings: &NativeOptions, status: Status) -> bool {
    matches!(status, Status::Optimal | Status::Unbounded)
        || (settings.root_only && status == Status::NodeLimit)
}
fn run_parts(
    parts: &[Part],
    settings: &NativeOptions,
    options: &Options,
    cancel: &CancellationToken,
    started: Instant,
) -> Result<(Vec<Option<SolveResult>>, usize)> {
    let workers = worker_count(parts, settings);
    if workers == 1 {
        let mut slots = vec![None; parts.len()];
        let (mut nodes, mut pivots) = (0u64, 0u64);
        let mut small_first = Vec::new();
        if settings.component_progress == ComponentProgress::SmallFirst {
            small_first.extend(0..parts.len());
            small_first.sort_by_key(|&i| (parts[i].model.nnz(), parts[i].model.n()));
        }
        for position in 0..parts.len() {
            let i = small_first.get(position).copied().unwrap_or(position);
            let part = &parts[i];
            let mut c = controls(settings, started);
            c.node_limit = settings.node_limit.map(|n| n.saturating_sub(nodes));
            c.iteration_limit = settings.iteration_limit.map(|n| n.saturating_sub(pivots));
            let r =
                NativeSolver::new(c).solve(&part.model, options, part.start.as_ref(), cancel)?;
            nodes += r.nodes;
            pivots += r.iterations;
            let status = r.status;
            slots[i] = Some(r);
            if !component_can_continue(settings, status)
                || (settings.root_only && settings.node_limit.is_some_and(|limit| nodes >= limit))
            {
                break;
            }
        }
        return Ok((slots, workers));
    }
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    let mut order: Vec<_> = (0..parts.len()).collect();
    // Work reservations remain tied to the original part, never queue order.
    if settings.node_limit.is_none() && settings.iteration_limit.is_none() {
        order.sort_by_key(|&i| {
            std::cmp::Reverse(
                parts[i]
                    .model
                    .nnz()
                    .saturating_add(parts[i].model.n())
                    .saturating_add(parts[i].model.m()),
            )
        });
    }
    let next = AtomicUsize::new(0);
    let stop = AtomicBool::new(false);
    let results = std::thread::scope(|scope| -> Result<Vec<_>> {
        let mut handles = Vec::new();
        for _ in 0..workers {
            let handle = std::thread::Builder::new()
                .spawn_scoped(scope, || {
                    let mut out = Vec::with_capacity(parts.len() / workers);
                    loop {
                        if stop.load(Ordering::Relaxed) {
                            break;
                        }
                        let i = next.fetch_add(1, Ordering::Relaxed);
                        if i >= parts.len() {
                            break;
                        }
                        let i = order[i];
                        let part = &parts[i];
                        let mut c = controls(settings, started);
                        c.node_limit = quota(settings.node_limit, i, parts.len());
                        c.iteration_limit = quota(settings.iteration_limit, i, parts.len());
                        let r = NativeSolver::new(c).solve(
                            &part.model,
                            options,
                            part.start.as_ref(),
                            cancel,
                        );
                        if !r
                            .as_ref()
                            .is_ok_and(|r| component_can_continue(settings, r.status))
                        {
                            stop.store(true, Ordering::Relaxed);
                        }
                        out.push((i, r));
                    }
                    out
                })
                .map_err(|e| Error::Backend(format!("component worker creation failed: {e}")))?;
            handles.push(handle);
        }
        let mut out = Vec::with_capacity(parts.len());
        for h in handles {
            out.extend(
                h.join()
                    .map_err(|_| Error::Backend("component worker panicked".into()))?,
            );
        }
        Ok(out)
    })?;
    let mut slots: Vec<_> = (0..parts.len()).map(|_| None).collect();
    for (i, result) in results {
        slots[i] = Some(result);
    }
    let slots = slots
        .into_iter()
        .map(|r| r.transpose())
        .collect::<Result<Vec<_>>>()?;
    Ok((slots, workers))
}

/// Outward sum of the components' own bounds; a component without one (not
/// run, or stopped without a bound) contributes its trivial box bound.
fn partial_bound(
    model: &Model,
    parts: &[Part],
    slots: &[Option<SolveResult>],
) -> Result<Option<f64>> {
    if !crate::presolve::supported_arithmetic() {
        return Ok(safe_dual_bound(model, &vec![0.; model.m()])?.bound);
    }
    let mut terms = Vec::with_capacity(parts.len());
    for (part, slot) in parts.iter().zip(slots) {
        let bound = match slot.as_ref().and_then(|r| r.best_bound) {
            Some(b) => Some(b),
            None => safe_dual_bound(&part.model, &vec![0.; part.model.m()])?.bound,
        };
        let Some(b) = bound else {
            return Ok(None);
        };
        terms.push((oriented(model, b), 1.));
    }
    Ok(
        incumbent::dot(terms.into_iter(), oriented(model, model.objective_offset()))
            .map(|v| oriented(model, v.0)),
    )
}

fn box_point(model: &Model) -> Option<Vec<f64>> {
    if model.m() != 0 {
        return None;
    }
    (0..model.n())
        .map(|j| {
            let (mut lo, mut hi) = (model.variables().lower[j], model.variables().upper[j]);
            if model.kinds()[j].is_integral() {
                lo = lo.ceil();
                hi = hi.floor();
            }
            if lo > hi || !lo.is_finite() || !hi.is_finite() {
                return None;
            }
            let cost = oriented(model, model.objective()[j]);
            Some(if cost > 0. {
                lo
            } else if cost < 0. {
                hi
            } else {
                0_f64.clamp(lo, hi)
            })
        })
        .collect()
}

fn partial_mip(
    model: &Model,
    original: &Model,
    parts: &[Part],
    slots: &[Option<SolveResult>],
    options: &Options,
    out: &mut SolveResult,
) -> Result<()> {
    let mut oriented_bounds = Vec::with_capacity(parts.len());
    let mut x = vec![0.; model.n()];
    let mut full = true;
    for (part, slot) in parts.iter().zip(slots) {
        let child = &part.model;
        let known = slot
            .as_ref()
            .and_then(|r| r.best_bound)
            .filter(|b| b.is_finite());
        let box_bound = safe_dual_bound(child, &vec![0.; child.m()])?.bound;
        oriented_bounds.push(match (known, box_bound) {
            (Some(k), Some(b)) => Some(oriented(child, k).max(oriented(child, b))),
            (k, b) => k.or(b).map(|v| oriented(child, v)),
        });
        if full {
            let boxed;
            let from_result = slot.as_ref().and_then(|r| r.candidate.as_ref());
            let from_start = part.start.as_ref().map(|s| &s.primal);
            let best = [from_result, from_start]
                .into_iter()
                .flatten()
                .filter_map(|p| {
                    check::evaluate(child, p, &options.tolerances)
                        .ok()
                        .filter(|e| e.feasible_candidate)
                        .map(|e| (oriented(child, e.objective), p))
                })
                .min_by(|a, b| a.0.total_cmp(&b.0))
                .map(|(_, p)| p);
            let point = if let Some(best) = best {
                Some(best)
            } else {
                boxed = box_point(child);
                boxed.as_ref()
            };
            if let Some(point) = point {
                for (&j, &v) in part.columns.iter().zip(point) {
                    x[j] = v;
                }
            } else {
                full = false;
            }
        }
    }
    if oriented_bounds.iter().all(Option::is_some) {
        if let Some((value, _)) = incumbent::dot(
            oriented_bounds.into_iter().map(|v| (1., v.unwrap())),
            oriented(model, model.objective_offset()),
        ) {
            let bound = out
                .best_bound
                .map_or(value, |b| value.max(oriented(model, b)));
            out.best_bound = Some(oriented(model, bound));
        }
    }
    if full {
        let e = check::evaluate(model, &x, &options.tolerances)?;
        if e.feasible_candidate
            && out
                .evaluation
                .as_ref()
                .is_none_or(|old| oriented(model, e.objective) < oriented(model, old.objective))
            && check::evaluate(original, &x, &options.tolerances)?.feasible_candidate
        {
            out.candidate = Some(x);
            out.evaluation = Some(e);
        }
    }
    Ok(())
}

fn describe(parts: &[Part], slots: &[Option<SolveResult>], settings: &NativeOptions) -> String {
    let mut order = (0..parts.len()).collect::<Vec<_>>();
    if settings.component_progress == ComponentProgress::SmallFirst {
        order.sort_by_key(|&i| (parts[i].model.nnz(), parts[i].model.n()));
    }
    let mut position = vec![0; parts.len()];
    for (rank, i) in order.into_iter().enumerate() {
        position[i] = rank;
    }
    let entries = parts.iter().zip(slots).take(256).enumerate().map(|(i,(p,s))| {
        let rank = position[i];
        let o = p.model.objective();
        let b = p.model.variables();
        let fixed = b.lower.iter().zip(&b.upper).filter(|(l,u)| l==u).count();
        let paid = o.iter().zip(p.model.kinds()).filter(|&(c,k)| *c!=0. && k.is_integral()).count();
        let active = o.iter().enumerate().filter(|&(j,c)| *c!=0. && p.model.kinds()[j].is_integral() && b.lower[j]<b.upper[j]).count();
        let number = |v: Option<f64>| v.filter(|v| v.is_finite()).map_or("null".to_owned(),|v| v.to_string());
        let stages = if settings.root_only || settings.component_root_loop {
            let stages = s.as_ref().and_then(|result| result.backend.effective_options.iter().find(|(key, _)| key == "diagnostics.root_stages"))
                .map_or("[]", |(_, value)| value.as_str());
            format!(",\"root_stages\":{stages}")
        } else {
            String::new()
        };
        format!(
            "{{\"part\":{i},\"visit_rank\":{rank},\"rows\":{},\"columns\":{},\"nnz\":{},\"fixed\":{fixed},\"paid_integer\":{paid},\"active_paid_integer\":{active},\"status\":\"{}\",\"bound\":{},\"objective\":{},\"seconds\":{},\"nodes\":{},\"pivots\":{}{stages}}}",
            p.model.m(), p.model.n(), p.model.nnz(),
            s.as_ref().map_or("unvisited", |r| r.status.as_str()),
            number(s.as_ref().and_then(|r| r.best_bound)),
            number(s.as_ref().and_then(|r| r.evaluation.as_ref().map(|e| e.objective))),
            number(s.as_ref().map(|r| r.backend.total_seconds)),
            s.as_ref().map_or(0, |r| r.nodes),
            s.as_ref().map_or(0, |r| r.iterations),
        )
    }).collect::<Vec<_>>().join(",");
    format!("[{entries}]")
}

pub(crate) fn solve_if_separable(
    settings: &NativeOptions,
    model: &Model,
    original: &Model,
    options: &Options,
    start: Option<&WarmStart>,
    cancel: &CancellationToken,
    started: Instant,
) -> Result<Option<SolveResult>> {
    let Some(parts) = split(
        model,
        start,
        cancel,
        settings.avoid_dominant_components,
        settings.fixed_column_row_folding,
    )?
    else {
        return Ok(None);
    };
    if settings.component_progress == ComponentProgress::Dominant
        && parts.iter().filter(|p| p.model.nnz() != 0).count() == 1
    {
        return Ok(None);
    }
    let conversion = started.elapsed().as_secs_f64();
    let (slots, workers) = run_parts(&parts, settings, options, cancel, started)?;
    let results: Vec<_> = slots.iter().flatten().collect();
    let complete = results.len() == parts.len();
    let nodes = results.iter().map(|r| r.nodes).sum();
    let pivots = results.iter().map(|r| r.iterations).sum();
    // One infeasible component proves the whole model infeasible, whatever
    // limits stopped the others.
    let mut status = results
        .iter()
        .find(|r| r.status == Status::Infeasible)
        .or_else(|| {
            results
                .iter()
                .find(|r| !matches!(r.status, Status::Optimal | Status::Unbounded))
        })
        .map_or(Status::Optimal, |r| r.status);
    if complete
        && status == Status::Optimal
        && results.iter().any(|r| r.status == Status::Unbounded)
    {
        status = Status::Unbounded;
    }
    if !complete && status == Status::Optimal {
        status = Status::Unknown;
    }
    // A component's own failure is named by its own diagnostics; these are
    // the checks of the combined point.
    let mut failure_site: Option<&'static str> = None;
    let mut report = BackendReport::new("native");
    report.version = Some(env!("CARGO_PKG_VERSION").into());
    report.start_status = if start.is_none() {
        StartStatus::NotProvided
    } else if model.is_mip() {
        StartStatus::Evaluated
    } else {
        StartStatus::Rejected
    };
    if let Some(r) = results.first() {
        report.effective_options = r
            .backend
            .effective_options
            .iter()
            .filter(|(k, _)| !k.starts_with("diagnostics."))
            .cloned()
            .collect();
    }
    if model.is_mip() && settings.incumbent_policy == crate::IncumbentPolicy::Numerical {
        report
            .effective_options
            .retain(|(key, _)| key != "incumbent_policy");
        report.effective_options.extend([
            ("incumbent_policy".into(), "certified".into()),
            (
                "diagnostics.incumbent.requested_policy".into(),
                "numerical".into(),
            ),
            (
                "diagnostics.incumbent.policy_fallback".into(),
                "component_decomposition".into(),
            ),
        ]);
    }
    for (k, v) in &mut report.effective_options {
        if k == "decompose" {
            *v = "true".into();
        }
    }
    report.effective_options.retain(|(k, _)| k != "algorithm");
    report
        .effective_options
        .push(("algorithm".into(), "native_component_decomposition".into()));
    for (key, value) in [
        ("node_limit", format!("{:?}", settings.node_limit)),
        ("iteration_limit", format!("{:?}", settings.iteration_limit)),
        (
            "time_limit_seconds",
            format!("{:?}", settings.time_limit_seconds),
        ),
    ] {
        if let Some((_, v)) = report.effective_options.iter_mut().find(|(k, _)| k == key) {
            *v = value;
        }
    }
    report.effective_options.push((
        "component_budget_mode".into(),
        if workers == 1 {
            "sequential_shared"
        } else {
            "parallel_reserved"
        }
        .into(),
    ));
    report.effective_options.push((
        "component_timing_mode".into(),
        "worker_duration_sums".into(),
    ));
    let mut counters = std::collections::BTreeMap::<String, u64>::new();
    for r in &results {
        report.conversion_seconds += r.backend.conversion_seconds;
        report.solve_seconds += r.backend.solve_seconds;
        report.check_seconds += r.backend.check_seconds;
        for (k, v) in &r.backend.effective_options {
            if k.starts_with("diagnostics.")
                && k != "diagnostics.component_count"
                && k != "diagnostics.component_workers"
            {
                if let Ok(v) = v.parse::<u64>() {
                    *counters.entry(k.clone()).or_default() += v;
                }
            }
        }
    }
    report.conversion_seconds += conversion;
    report
        .effective_options
        .extend(counters.into_iter().map(|(k, v)| (k, v.to_string())));
    report.effective_options.extend([
        (
            "diagnostics.component_count".into(),
            parts.len().to_string(),
        ),
        ("diagnostics.component_workers".into(), workers.to_string()),
        (
            "diagnostics.objective_lattice".into(),
            (settings.objective_lattice && incumbent::integer_lattice(model)).to_string(),
        ),
    ]);
    if settings.mip_diagnostics && model.is_mip() {
        for (key, value) in &mut report.effective_options {
            if key == "mip_diagnostics" {
                *value = "true".into();
            }
        }
        report.effective_options.push(("diagnostics.mip_search".into(),
            format!("{{\"schema_version\":1,\"scope\":\"component_aggregate\",\"components\":{},\"workers\":{},\"events\":[],\"note\":\"no global serial search trace; use decompose=false for diagnosis\"}}", parts.len(), workers)));
    }
    if settings.mip_diagnostics && model.is_mip() {
        report.effective_options.push((
            "diagnostics.components".into(),
            describe(&parts, &slots, settings),
        ));
        if settings.root_only {
            let root_complete = complete
                && results.iter().all(|r| {
                    r.status == Status::Optimal
                        || (r.status == Status::NodeLimit && r.nodes > 0 && r.best_bound.is_some())
                });
            report.effective_options.push((
                "diagnostics.component_roots_complete".into(),
                root_complete.to_string(),
            ));
        }
    }
    let mut out = SolveResult::empty(status, "", report);
    out.nodes = nodes;
    out.iterations = pivots;
    let checks = Instant::now();
    if complete && status == Status::Optimal {
        let mut x = vec![0.; model.n()];
        let mut y = vec![0.; model.m()];
        for (part, result) in parts.iter().zip(&results) {
            let Some(point) = &result.candidate else {
                return Err(Error::Backend("optimal component has no candidate".into()));
            };
            for (&j, &v) in part.columns.iter().zip(point) {
                x[j] = v;
            }
            if let Some(duals) = &result.duals {
                for (&i, &v) in part.rows.iter().zip(&duals.row_duals) {
                    y[i] = v;
                }
            }
        }
        let evaluation = check::evaluate(model, &x, &options.tolerances)?;
        if !evaluation.feasible_candidate {
            status = Status::NumericalFailure;
            failure_site = Some("component_point_rejected");
        }
        if !model.is_mip() {
            let mut at = vec![0.; model.n()];
            model.matrix().multiply_transpose(&y, &mut at);
            let duals = Duals {
                row_duals: y,
                reduced_costs: model
                    .objective()
                    .iter()
                    .zip(at)
                    .map(|(&c, a)| c - a)
                    .collect(),
            };
            if !accepted(model, model.variables(), &x, &duals, options, settings) {
                status = Status::NumericalFailure;
                failure_site = Some("component_duals_rejected");
            }
            out.best_bound = safe_dual_bound(model, &duals.row_duals)?.bound;
            out.duals = Some(duals);
        } else if crate::presolve::supported_arithmetic()
            && results.iter().all(|r| r.best_bound.is_some())
        {
            out.best_bound = incumbent::dot(
                results
                    .iter()
                    .map(|r| (oriented(model, r.best_bound.unwrap()), 1.)),
                oriented(model, model.objective_offset()),
            )
            .map(|v| oriented(model, v.0));
        }
        out.candidate = Some(x);
        out.evaluation = Some(evaluation);
    } else if model.is_mip() && status != Status::Infeasible {
        // When every component has a point, together they form one.
        let mut combined = None;
        if slots
            .iter()
            .all(|r| r.as_ref().is_some_and(|r| r.candidate.is_some()))
        {
            let mut x = vec![0.; model.n()];
            for (part, result) in parts.iter().zip(&slots) {
                let point = result
                    .as_ref()
                    .and_then(|r| r.candidate.as_ref())
                    .expect("checked");
                for (&j, &v) in part.columns.iter().zip(point) {
                    x[j] = v;
                }
            }
            let e = check::evaluate(model, &x, &options.tolerances)?;
            if e.feasible_candidate {
                combined = Some((x, e));
            }
        }
        if let Some(s) = start {
            let e = check::evaluate(model, &s.primal, &options.tolerances)?;
            let better = combined
                .as_ref()
                .is_none_or(|(_, c)| oriented(model, e.objective) < oriented(model, c.objective));
            if e.feasible_candidate && better {
                combined = Some((s.primal.clone(), e));
            }
        }
        if let Some((x, e)) = combined {
            out.candidate = Some(x);
            out.evaluation = Some(e);
        }
        out.best_bound = partial_bound(model, &parts, &slots)?;
        // Components without a result still contribute a checked point when
        // their split start or (for row-less parts) their best box corner is
        // feasible, and every bound is at least the component's box bound.
        if crate::presolve::supported_arithmetic() {
            partial_mip(model, original, &parts, &slots, options, &mut out)?;
        }
    }
    if status == Status::Optimal {
        if let (Some(e), Some(b)) = (&out.evaluation, out.best_bound) {
            if oriented(model, e.objective) - oriented(model, b)
                < -settings.dual_tolerance * (1. + e.objective.abs())
            {
                status = Status::NumericalFailure;
                failure_site = Some("component_incumbent_below_bound");
            }
        }
    }
    if settings.root_only && status == Status::NodeLimit && complete {
        // Separately bounded component roots can already prove the composed
        // feasible point. The sum and incumbent are independently enclosed.
        if let Some((bound, point)) = out.best_bound.zip(out.candidate.as_deref()) {
            if incumbent::upper(original, point).is_some_and(|u| u == oriented(model, bound)) {
                status = Status::Optimal;
            }
        }
    }
    out.status = status;
    out.message = format!(
        "Native {}-component numerical solve: {} (not an exact certificate)",
        parts.len(),
        status.as_str()
    );
    if let Some(site) = failure_site.filter(|_| status == Status::NumericalFailure) {
        out.message.push_str(&format!("; failed check: {site}"));
        out.backend
            .effective_options
            .push(("diagnostics.failure_site".into(), site.into()));
    }
    out.backend.raw_status = Some(status.as_str().into());
    out.backend.check_seconds += checks.elapsed().as_secs_f64();
    out.backend.total_seconds = started.elapsed().as_secs_f64();
    out.backend.time_budget_exceeded = settings
        .time_limit_seconds
        .is_some_and(|t| out.backend.total_seconds > t);
    Ok(Some(out))
}

#[cfg(test)]
mod tests {
    #[test]
    fn folded_fixed_singletons_share_a_component_without_losing_their_rows() {
        let model = Model::new(ModelData {
            sense: Sense::Minimize,
            objective: vec![1.; 5],
            objective_offset: 0.,
            variables: Bounds::new(vec![0., 0., 1., 2., 3.], vec![1., 1., 1., 2., 3.]),
            kinds: vec![VariableKind::Integer; 5],
            matrix: CsrMatrix::from_dense(2, 5, &[1., 1., 0., 0., 0., 0., 0., 0., 1., 0.]).unwrap(),
            rows: Bounds::new(vec![1., 2.], vec![1., 2.]),
        })
        .unwrap();
        let cancel = CancellationToken::default();
        let separated = split(&model, None, &cancel, false, false).unwrap().unwrap();
        let grouped = split(&model, None, &cancel, false, true).unwrap().unwrap();
        assert_eq!(separated.len(), 4);
        assert_eq!(grouped.len(), 2);
        assert_eq!(grouped[0].columns, [0, 1]);
        assert_eq!(grouped[1].columns, [2, 3, 4]);
        assert_eq!(grouped[1].rows, [1]);
        assert_eq!(grouped[1].model.variables().lower, [1., 2., 3.]);
    }

    use super::*;
    #[test]
    fn component_solves_do_not_start_the_root_local_search() {
        let settings = NativeOptions {
            local_mip_effort: 1000,
            ..NativeOptions::default()
        };
        assert_eq!(controls(&settings, Instant::now()).local_mip_effort, 0);
    }
    #[test]
    fn reservations_never_exceed_the_global_budget() {
        for count in 1..=16 {
            for limit in [0, 1, 17, u64::MAX] {
                let values: Vec<_> = (0..count)
                    .map(|i| quota(Some(limit), i, count).unwrap())
                    .collect();
                assert_eq!(values.iter().copied().sum::<u64>(), limit);
                assert!(values.iter().max().unwrap() - values.iter().min().unwrap() <= 1);
            }
        }
    }
}
