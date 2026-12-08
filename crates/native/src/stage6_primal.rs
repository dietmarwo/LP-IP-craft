//! Propagation-guided relaxation neighborhoods. All dive and child bounds
//! are local to this heuristic, which returns only checked primal points.
use crate::{Budget, Lp, accepted, cliques, mixed, oriented, primal_points, propagate, submip};
use lp_ip_craft::{Bounds, Model, Options, SolveResult, Status};
use std::cell::Cell;

pub(crate) const SOURCE: &str = "stage6_rens";
const MAX_ATTEMPTS: u64 = 2;
const MAX_CHILDREN: usize = 4;
const MAX_DIVE_LPS: u64 = 24;
const MAX_CHILD_NODES: u64 = 200;
const MAX_PIVOTS: u64 = 125_000;
const MAX_SECONDS: f64 = 22.;
const MAX_DEPTH: u8 = 4;

fn checked_candidate(model: &Model, original: &Model, point: &[f64], options: &Options) -> bool {
    primal_points::checked(model, original, point, &options.tolerances).is_some()
}

fn finish_candidate(
    model: &Model,
    original: &Model,
    point: &[f64],
    options: &Options,
    budget: &mut Budget<'_>,
    repairs: &mut u8,
) -> Option<Vec<f64>> {
    if checked_candidate(model, original, point, options) {
        return Some(point.to_vec());
    }
    if *repairs >= 2
        || !budget.settings.repair_integral_leaves
        || std::ptr::eq(model, original)
        || budget.stop().is_some()
        || original.kinds().iter().all(|kind| kind.is_integral())
        || !lp_ip_craft::check::evaluate(model, point, &options.tolerances)
            .ok()?
            .feasible_candidate
    {
        return None;
    }
    *repairs += 1;
    let mut point = point.to_vec();
    for (value, kind) in point.iter_mut().zip(original.kinds()) {
        if kind.is_integral() {
            *value = value.round();
        }
    }
    // Only the integer assignment comes from the child. Finish its
    // continuous coordinates against the user's full rows and bounds.
    let completed = crate::solve_fixed_assignment(
        original,
        original.variables(),
        &point,
        &vec![true; original.m()],
        options,
        budget,
    )
    .ok()
    .flatten()?;
    lp_ip_craft::check::evaluate(original, &completed, &options.tolerances)
        .ok()?
        .feasible_candidate
        .then_some(completed)
}

#[derive(Clone, Copy)]
struct Nesting {
    depth: u8,
    max_open: usize,
}

thread_local! {
    static NESTING: Cell<Nesting> = const { Cell::new(Nesting { depth: 0, max_open: usize::MAX }) };
}

/// The restricted child inherits its parent's remaining solve budget.
pub(crate) struct ChildScope(Nesting);

impl ChildScope {
    pub fn enter(open: usize) -> Self {
        Self(NESTING.with(|nesting| {
            let parent = nesting.get();
            nesting.set(Nesting {
                depth: parent.depth + 1,
                max_open: open,
            });
            parent
        }))
    }

    pub fn may_search(&self) -> bool {
        NESTING.with(|nesting| nesting.get().depth <= MAX_DEPTH)
    }
}

impl Drop for ChildScope {
    fn drop(&mut self) {
        NESTING.with(|nesting| nesting.set(self.0));
    }
}

#[derive(Default)]
pub(crate) struct Schedule {
    attempts: u64,
    nodes: u64,
    pivots: u64,
    next_node: u64,
}

pub(crate) struct Attempt {
    pub candidate: Option<Vec<f64>>,
    pub details: Vec<String>,
    pub stop: &'static str,
    pub actual_work_unknown: bool,
    endpoint_proofs: u64,
}

impl Schedule {
    pub fn due(&self, result: &SolveResult, root: bool, budget: &Budget<'_>) -> bool {
        let nested = NESTING.with(|scope| scope.get().depth > 0);
        let scheduled = if nested {
            root && self.attempts == 0
        } else {
            self.attempts < MAX_ATTEMPTS
        };
        budget.settings.stage6_primal_portfolio
            && scheduled
            && self.pivots < MAX_PIVOTS
            && (root || result.nodes.saturating_sub(self.nodes) >= self.next_node)
            && result.candidate.is_none()
            && budget.stop().is_none()
            && budget.settings.node_limit.is_none_or(|n| result.nodes < n)
    }

    #[allow(clippy::too_many_arguments)]
    pub fn run(
        &mut self,
        model: &Model,
        original: &Model,
        parent_lp: &Lp,
        bounds: &Bounds,
        point: &[f64],
        options: &Options,
        budget: &mut Budget<'_>,
        result: &mut SolveResult,
        clique_table: Option<&cliques::Table>,
    ) -> Attempt {
        self.attempts += 1;
        self.next_node = result.nodes.saturating_sub(self.nodes).saturating_add(32);
        let start_pivots = budget.pivots;
        let mut local = budget.settings.clone();
        let pivot_end = start_pivots.saturating_add(MAX_PIVOTS - self.pivots);
        local.iteration_limit = Some(
            local
                .iteration_limit
                .map_or(pivot_end, |cap| cap.min(pivot_end)),
        );
        let depth = NESTING.with(|scope| scope.get().depth);
        if depth == 0 {
            let elapsed = budget.start.elapsed().as_secs_f64();
            let until = elapsed
                + local
                    .time_limit_seconds
                    .map_or(MAX_SECONDS, |cap| (0.35 * cap).min(MAX_SECONDS));
            local.time_limit_seconds =
                Some(local.time_limit_seconds.map_or(until, |cap| cap.min(until)));
        }
        let mut search = Budget {
            settings: &local,
            ..*budget
        };
        let mut nodes = 0;
        let node_cap = local.node_limit.map_or(
            MAX_DIVE_LPS + MAX_CHILD_NODES * MAX_CHILDREN as u64,
            |cap| cap.saturating_sub(result.nodes),
        );
        #[cfg(feature = "work-budget")]
        let _scope = crate::work_budget::heuristic_scope();
        let attempt = dive(
            model,
            original,
            parent_lp,
            bounds,
            point,
            options,
            &mut search,
            &mut nodes,
            node_cap,
            clique_table,
        );
        budget.pivots = search.pivots;
        self.nodes += nodes;
        self.pivots += budget.pivots - start_pivots;
        result.nodes += nodes;
        const PREFIX: &str = "diagnostics.stage6_rens.";
        let metadata = &mut result.backend.effective_options;
        metadata.retain(|(key, _)| {
            !key.strip_prefix(PREFIX)
                .is_some_and(|name| matches!(name, "attempts" | "nodes" | "pivots"))
        });
        if attempt.actual_work_unknown
            && !metadata
                .iter()
                .any(|(key, _)| key == "diagnostics.stage6_rens.actual_work_unknown")
        {
            metadata.push((format!("{PREFIX}actual_work_unknown"), "true".into()));
        }
        metadata.extend([
            (format!("{PREFIX}attempts"), self.attempts.to_string()),
            (format!("{PREFIX}nodes"), self.nodes.to_string()),
            (format!("{PREFIX}pivots"), self.pivots.to_string()),
            (
                format!("{PREFIX}attempt_{}.endpoint_proofs", self.attempts),
                attempt.endpoint_proofs.to_string(),
            ),
            (
                format!("{PREFIX}attempt_{}.stop", self.attempts),
                attempt.stop.into(),
            ),
            (
                format!("{PREFIX}attempt_{}.children", self.attempts),
                format!("[{}]", attempt.details.join(",")),
            ),
        ]);
        attempt
    }
}

pub(crate) fn open_integers(model: &Model, bounds: &Bounds, budget: &Budget<'_>) -> Vec<usize> {
    let mut locks = vec![[0_u32; 2]; model.n()];
    let matrix = model.matrix();
    for row in 0..model.m() {
        for k in matrix.pattern.indptr[row]..matrix.pattern.indptr[row + 1] {
            if k % 4096 == 0 && budget.stop().is_some() {
                return Vec::new();
            }
            let value = matrix.values[k];
            let Some(up) = (value != 0.).then_some(usize::from(value > 0.)) else {
                continue;
            };
            let count = &mut locks[matrix.pattern.indices[k]];
            count[up] += u32::from(model.rows().upper[row].is_finite());
            count[1 - up] += u32::from(model.rows().lower[row].is_finite());
        }
    }
    let mut columns: Vec<_> = (0..model.n())
        .filter(|&j| model.kinds()[j].is_integral() && bounds.lower[j] < bounds.upper[j])
        .collect();
    columns.sort_unstable_by_key(|&j| {
        let [down, up] = locks[j].map(|n| f64::from(n) + 1e-6);
        (std::cmp::Reverse((down * up).to_bits()), j)
    });
    columns
}

fn fixed_count(box_bounds: &Bounds, columns: &[usize]) -> usize {
    columns
        .iter()
        .filter(|&&j| box_bounds.lower[j] == box_bounds.upper[j])
        .count()
}

fn narrow(bounds: &mut Bounds, j: usize, lower: f64, upper: f64, changed: &mut Vec<usize>) {
    let lo = bounds.lower[j].max(lower);
    let hi = bounds.upper[j].min(upper);
    if lo <= hi && (lo != bounds.lower[j] || hi != bounds.upper[j]) {
        bounds.lower[j] = lo;
        bounds.upper[j] = hi;
        changed.push(j);
    }
}

fn fixing_value(current: f64, root: f64, cost: f64) -> f64 {
    if current - root >= 0.4 {
        current.ceil()
    } else if current - root <= -0.4 {
        current.floor()
    } else if cost > 0. {
        current.ceil()
    } else if cost < 0. {
        current.floor()
    } else {
        (current + 0.5).floor()
    }
}

/// Look one integer value beyond the retained end of a small interval.
/// A proof is scoped to the current model, including any local rows.
pub(crate) struct EndpointProbe {
    replay: crate::propagation_conflicts::Replay,
    anchors: Vec<(usize, f64)>,
    pub(crate) proofs: u64,
}

impl EndpointProbe {
    pub(crate) fn new(model: &Model, feasibility: f64) -> Self {
        Self {
            replay: crate::propagation_conflicts::Replay::new(model, feasibility),
            anchors: Vec::new(),
            proofs: 0,
        }
    }

    pub(crate) fn remember(&mut self, model: &Model, bounds: &Bounds, j: usize) {
        if self.anchors.len() < 4
            && model.variables().upper[j] - model.variables().lower[j] > 1.
            && bounds.lower[j] == bounds.upper[j]
            && !self.anchors.iter().any(|&(k, _)| j == k)
        {
            self.anchors.push((j, bounds.lower[j]));
        }
    }

    pub(crate) fn excludes_upper(
        &mut self,
        model: &Model,
        bounds: &Bounds,
        j: usize,
        upper: f64,
        budget: &Budget<'_>,
    ) -> Option<(usize, f64)> {
        if self.replay.attempts >= 64
            || model.variables().upper[j] - model.variables().lower[j] <= 1.
            || upper <= bounds.lower[j]
            || upper > bounds.upper[j]
            || upper - bounds.lower[j] > 1.
        {
            return None;
        }
        let anchor = self.anchors.iter().copied().find(|&(k, value)| {
            k != j
                && bounds.lower[k] == value
                && bounds.upper[k] == value
                && self
                    .replay
                    .incompatible_values(model, (k, value), (j, upper), budget)
        })?;
        self.proofs += 1;
        Some(anchor)
    }
}

struct Propagation<'a> {
    clique_table: Option<&'a cliques::Table>,
    exact: propagate::Domain,
    mixed: mixed::Domain,
}

impl Propagation<'_> {
    fn apply(
        &mut self,
        model: &Model,
        bounds: &mut Bounds,
        changed: &mut Vec<usize>,
        budget: &Budget<'_>,
    ) -> bool {
        self.exact.apply_integral_box(bounds, changed, budget)
            && self
                .clique_table
                .is_none_or(|table| table.propagate_counted(bounds, changed, budget, true).0)
            && self.mixed.apply(model, bounds, changed, budget)
            && self.exact.apply_integral_box(bounds, changed, budget)
    }

    fn trial(
        &mut self,
        model: &Model,
        bounds: &mut Bounds,
        saved: &mut Bounds,
        restriction: (usize, f64, f64),
        budget: &Budget<'_>,
    ) -> usize {
        saved.clone_from(bounds);
        let (j, lower, upper) = restriction;
        let mut changed = Vec::new();
        narrow(bounds, j, lower, upper, &mut changed);
        if changed.is_empty() {
            return 0;
        }
        if self.apply(model, bounds, &mut changed, budget) {
            return changed.len();
        }
        bounds.clone_from(saved);
        // Mixed propagation rebuilds row activities from the current box
        // and reschedules columns touched by the preceding attempt.
        self.exact.reset(bounds, &changed);
        0
    }
}

#[allow(clippy::too_many_arguments)]
fn restrict_batch(
    model: &Model,
    columns: &[usize],
    bounds: &mut Bounds,
    point: &[f64],
    root_point: &[f64],
    fixed_target: usize,
    tolerance: f64,
    propagation: &mut Propagation<'_>,
    budget: &Budget<'_>,
    max_trials: usize,
    mut endpoint_probe: Option<&mut EndpointProbe>,
) -> usize {
    let mut saved = bounds.clone();
    let mut successes = 0;
    let mut trials = 0;
    let mut possible_fixed = fixed_count(bounds, columns);
    for &j in columns {
        let lower = (point[j] + tolerance).floor();
        let upper = (point[j] - tolerance).ceil();
        if lower > bounds.upper[j]
            || upper < bounds.lower[j]
            || (lower <= bounds.lower[j] && upper >= bounds.upper[j])
        {
            continue;
        }
        if trials == max_trials || budget.stop().is_some() {
            break;
        }
        trials += 1;
        // A propagation step can move the other endpoint beyond this LP
        // value. Keep an accepted side if the opposite restriction fails.
        let lower_changed =
            propagation.trial(model, bounds, &mut saved, (j, lower, f64::INFINITY), budget);
        let upper = if endpoint_probe.as_mut().is_some_and(|probe| {
            probe
                .excludes_upper(model, bounds, j, upper, budget)
                .is_some()
        }) {
            upper - 1.
        } else {
            upper
        };
        let upper_changed = propagation.trial(
            model,
            bounds,
            &mut saved,
            (j, f64::NEG_INFINITY, upper),
            budget,
        );
        if let Some(probe) = &mut endpoint_probe {
            probe.remember(model, bounds, j);
        }
        let changes = lower_changed + upper_changed;
        if changes > 0 {
            successes += 1;
            // The recorded changes overcount new fixings. Rescan only
            // when reaching the target is possible.
            possible_fixed = possible_fixed.saturating_add(changes);
            if possible_fixed >= fixed_target {
                possible_fixed = fixed_count(bounds, columns);
                if possible_fixed >= fixed_target {
                    break;
                }
            }
        }
    }
    if successes == 0 && budget.stop().is_none() {
        let direction = |j: usize| {
            fixing_value(
                point[j],
                root_point[j],
                oriented(model, model.objective()[j]),
            )
            .clamp(bounds.lower[j], bounds.upper[j])
        };
        let mut fractional: Vec<_> = columns
            .iter()
            .copied()
            .filter(|&j| {
                bounds.lower[j] < bounds.upper[j] && (point[j] - point[j].round()).abs() > tolerance
            })
            .map(|j| (j, direction(j)))
            .collect();
        fractional.sort_unstable_by(|&(a, a_value), &(b, b_value)| {
            (a_value - point[a])
                .abs()
                .total_cmp(&(b_value - point[b]).abs())
                .then_with(|| a.cmp(&b))
        });
        for (j, target) in fractional.into_iter().take(max_trials.min(10)) {
            let opposite = if target > point[j] {
                point[j].floor()
            } else {
                point[j].ceil()
            };
            for value in [target, opposite] {
                if budget.stop().is_some() {
                    return 0;
                }
                if propagation.trial(model, bounds, &mut saved, (j, value, value), budget) != 0 {
                    return 1;
                }
            }
        }
    }
    successes
}

fn local_propagation<'a>(
    model: &Model,
    bounds: &mut Bounds,
    options: &Options,
    budget: &Budget<'_>,
    clique_table: Option<&'a cliques::Table>,
) -> Option<Propagation<'a>> {
    let feasibility = options.tolerances.feasibility;
    let mut propagation = Propagation {
        clique_table,
        exact: propagate::Domain::new(model, true, feasibility),
        mixed: mixed::Domain::new(model, true, feasibility),
    };
    let mut changed: Vec<_> = (0..model.n())
        .filter(|&j| {
            bounds.lower[j] != model.variables().lower[j]
                || bounds.upper[j] != model.variables().upper[j]
        })
        .collect();
    propagation
        .apply(model, bounds, &mut changed, budget)
        .then_some(propagation)
}

#[allow(clippy::too_many_arguments)]
fn dive(
    model: &Model,
    original: &Model,
    parent_lp: &Lp,
    bounds: &Bounds,
    root_point: &[f64],
    options: &Options,
    budget: &mut Budget<'_>,
    nodes: &mut u64,
    node_cap: u64,
    clique_table: Option<&cliques::Table>,
) -> Attempt {
    let mut out = Attempt {
        candidate: None,
        details: Vec::new(),
        stop: "no_candidate",
        actual_work_unknown: false,
        endpoint_proofs: 0,
    };
    let mut original_repairs = 0;
    let columns = open_integers(model, bounds, budget);
    let within_parent = NESTING.with(|scope| columns.len() < scope.get().max_open);
    if columns.is_empty() || !within_parent || node_cap == 0 || budget.stop().is_some() {
        out.stop = "ineligible_or_limited";
        return out;
    }
    let discovered_table = (budget.settings.stage6_endpoint_learning && clique_table.is_none())
        .then(|| cliques::Table::extract(model, options.tolerances.feasibility, budget));
    let clique_table = clique_table
        .or(discovered_table.as_ref())
        .filter(|table| table.len() > 0);
    let tolerance = options.tolerances.integrality;
    let mut targets = columns.len().saturating_mul(3).div_ceil(5);
    let minimum = columns.len().div_ceil(10);
    let mut lp_calls = 0;
    let Ok(mut lp) = parent_lp.extend_rows(model, model.m()) else {
        out.stop = "lp_setup";
        return out;
    };
    let mut checkpoints = vec![(bounds.clone(), root_point.to_vec(), 0, lp.snapshot())];
    let mut last_child_box = None;
    let mut endpoint_probe = budget
        .settings
        .stage6_endpoint_learning
        .then(|| EndpointProbe::new(model, options.tolerances.feasibility));
    for child_index in 0..MAX_CHILDREN {
        if budget.stop().is_some() || *nodes >= node_cap {
            break;
        }
        while checkpoints.len() > 1
            && checkpoints
                .last()
                .is_some_and(|(_, _, fixed, _)| *fixed > targets)
        {
            checkpoints.pop();
        }
        let (last_bounds, last_point, last_fixed, basis) = checkpoints.last().unwrap();
        let (mut box_bounds, mut point, mut fixed) =
            (last_bounds.clone(), last_point.clone(), *last_fixed);
        if lp.set_bounds(&box_bounds.lower, &box_bounds.upper).is_err() {
            out.stop = "restore_bounds";
            break;
        }
        lp.restore(basis);
        let Some(mut propagation) =
            local_propagation(model, &mut box_bounds, options, budget, clique_table)
        else {
            out.stop = "base_propagation_conflict";
            break;
        };
        let mut max_trials = columns.len();
        while fixed < targets
            && lp_calls < MAX_DIVE_LPS
            && *nodes < node_cap
            && budget.stop().is_none()
        {
            let batch = (fixed + (columns.len() - fixed).div_ceil(10)).min(targets);
            let decisions = restrict_batch(
                model,
                &columns,
                &mut box_bounds,
                &point,
                root_point,
                batch,
                tolerance,
                &mut propagation,
                budget,
                max_trials,
                endpoint_probe.as_mut(),
            );
            out.endpoint_proofs = endpoint_probe.as_ref().map_or(0, |probe| probe.proofs);
            if decisions == 0 && box_bounds == checkpoints.last().unwrap().0 {
                out.stop = "no_compatible_fixing";
                break;
            }
            if budget.stop().is_some()
                || lp.set_bounds(&box_bounds.lower, &box_bounds.upper).is_err()
            {
                out.stop = "dive_bounds";
                break;
            }
            lp_calls += 1;
            *nodes += 1;
            let status = lp.solve(budget, false).unwrap_or(Status::NumericalFailure);
            if status != Status::Optimal {
                out.stop = status.as_str();
                if decisions < 2 || budget.stop().is_some() {
                    break;
                }
                max_trials = decisions.div_ceil(2);
                let (last_bounds, _, _, basis) = checkpoints.last().unwrap();
                box_bounds.clone_from(last_bounds);
                if lp.set_bounds(&box_bounds.lower, &box_bounds.upper).is_err() {
                    out.stop = "restore_bounds";
                    break;
                }
                lp.restore(basis);
                let Some(rebuilt) =
                    local_propagation(model, &mut box_bounds, options, budget, clique_table)
                else {
                    out.stop = "base_propagation_conflict";
                    break;
                };
                propagation = rebuilt;
                continue;
            }
            max_trials = columns.len();
            point = lp.point();
            if !accepted(
                model,
                &box_bounds,
                &point,
                &lp.duals(model),
                options,
                budget.settings,
            ) {
                break;
            }
            if let Some(point) = finish_candidate(
                model,
                original,
                &point,
                options,
                budget,
                &mut original_repairs,
            ) {
                out.stop = "dive_candidate";
                out.candidate = Some(point);
                return out;
            }
            fixed = fixed_count(&box_bounds, &columns);
            checkpoints.push((box_bounds.clone(), point.clone(), fixed, lp.snapshot()));
        }
        let (box_bounds, _, fixed, _) = checkpoints.last().unwrap();
        if *fixed < minimum || NESTING.with(|scope| scope.get().depth >= MAX_DEPTH) {
            break;
        }
        if last_child_box.as_ref() == Some(box_bounds) {
            out.stop = "repeated_neighborhood";
            break;
        }
        last_child_box = Some(box_bounds.clone());
        let mut data = model.data().clone();
        data.variables = box_bounds.clone();
        let (max_nodes, reserve_pivots) = match child_index {
            0 => (32, 8_000),
            1 => (64, 16_000),
            _ => (MAX_CHILD_NODES, MAX_PIVOTS),
        };
        let child_nodes = node_cap.saturating_sub(*nodes).min(max_nodes);
        let mut child_settings = budget.settings.clone();
        if child_index < 2 {
            // A narrow child often fails immediately. Reserve work for
            // relaxing its fixings if native detection takes longer.
            let elapsed = budget.start.elapsed().as_secs_f64();
            child_settings.time_limit_seconds = child_settings.time_limit_seconds.map(|end| {
                let available = (end - elapsed).max(0.);
                elapsed + (0.4 * available).min(4.)
            });
            child_settings.iteration_limit = child_settings.iteration_limit.map(|end| {
                let available = end.saturating_sub(budget.pivots);
                budget.pivots + (available / 2).min(reserve_pivots)
            });
        }
        let mut child_budget = Budget {
            settings: &child_settings,
            ..*budget
        };
        let child = match submip::solve_primal_portfolio(
            data,
            options,
            &mut child_budget,
            child_nodes,
            columns.len(),
        ) {
            Ok(Some(child)) => child,
            Ok(None) => break,
            Err(_) => {
                // The child returned no counters. Debit its full bounded
                // allowance so no later tree work can reuse these limits.
                let end = child_settings
                    .iteration_limit
                    .expect("portfolio pivot ceiling");
                let charged_pivots = end.saturating_sub(budget.pivots);
                budget.pivots += charged_pivots;
                *nodes += child_nodes;
                out.actual_work_unknown = true;
                out.stop = "child_error";
                out.details.push(format!(
                    "{{\"fixed\":{fixed},\"open\":{},\"nodes\":{child_nodes},\"pivots\":{charged_pivots},\"actual_work_unknown\":true,\"status\":\"child_error\"}}",
                    columns.len() - fixed,
                ));
                break;
            }
        };
        out.actual_work_unknown |= child.backend.effective_options.iter().any(|(key, value)| {
            key == "diagnostics.stage6_rens.actual_work_unknown" && value == "true"
        });
        budget.pivots = child_budget.pivots;
        *nodes += child.nodes;
        let nested = child
            .backend
            .effective_options
            .iter()
            .find(|(key, _)| key == "diagnostics.stage6_rens.attempts")
            .map_or("0", |(_, value)| value.as_str());
        out.details.push(format!(
            "{{\"fixed\":{fixed},\"open\":{},\"nodes\":{},\"pivots\":{},\"nested_attempts\":{nested},\"status\":\"{}\"}}",
            columns.len() - fixed,
            child.nodes,
            child.iterations,
            child.status.as_str()
        ));
        if let Some(candidate) = child.candidate.and_then(|candidate| {
            finish_candidate(
                model,
                original,
                &candidate,
                options,
                budget,
                &mut original_repairs,
            )
        }) {
            out.stop = "submip_candidate";
            out.candidate = Some(candidate);
            return out;
        }
        if targets == minimum || *fixed <= minimum {
            break;
        }
        targets = (*fixed / 2).max(minimum);
    }
    if let Some(status) = budget.stop() {
        out.stop = status.as_str();
    } else if *nodes >= node_cap {
        out.stop = Status::NodeLimit.as_str();
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{CancellationToken, NativeOptions, NativeSolver, incumbent};
    use lp_ip_craft::{CsrMatrix, LpIpSolver, ModelData, Sense, VariableKind, check};

    fn problem(original_upper: f64) -> Model {
        Model::new(ModelData {
            sense: Sense::Minimize,
            objective: vec![1., 0., 0.],
            objective_offset: -7.,
            variables: Bounds::new(vec![0.; 3], vec![1.; 3]),
            rows: Bounds::new(
                vec![1., f64::NEG_INFINITY],
                vec![f64::INFINITY, original_upper],
            ),
            matrix: CsrMatrix::from_dense(2, 3, &[2., 0., 0., 1., 0., 0.]).unwrap(),
            kinds: vec![VariableKind::Binary; 3],
        })
        .unwrap()
    }

    fn settings(enabled: bool, nodes: u64) -> NativeOptions {
        NativeOptions {
            stage6_primal_portfolio: enabled,
            incumbent_heuristic: false,
            strong_branching: false,
            presolve: false,
            node_limit: Some(nodes),
            mip_diagnostics: true,
            ..NativeOptions::default()
        }
    }

    fn run(enabled: bool, nodes: u64, original: &Model, cancel: &CancellationToken) -> SolveResult {
        NativeSolver::new(settings(enabled, nodes))
            .solve_bounded(
                &problem(1.),
                &Options::default(),
                None,
                cancel,
                original,
                None,
                None,
                None,
                submip::WorkCredit::default(),
                crate::cutpool::Pool::default(),
            )
            .unwrap()
    }

    fn report<'a>(solved: &'a SolveResult, name: &str) -> Option<&'a str> {
        solved
            .backend
            .effective_options
            .iter()
            .find(|(key, _)| key == &format!("diagnostics.stage6_rens.{name}"))
            .map(|(_, value)| value.as_str())
    }

    #[test]
    fn private_assignment_repairs_the_continuous_part_on_original_rows() {
        let original = Model::new(ModelData {
            sense: Sense::Minimize,
            objective: vec![1., 0.],
            objective_offset: 0.,
            variables: Bounds::new(vec![0.; 2], vec![1.; 2]),
            rows: Bounds::new(vec![1.], vec![1.]),
            matrix: CsrMatrix::from_dense(1, 2, &[0., 1.]).unwrap(),
            kinds: vec![VariableKind::Binary, VariableKind::Continuous],
        })
        .unwrap();
        let mut data = original.data().clone();
        data.rows.lower[0] = 0.;
        let reduced = Model::new(data).unwrap();
        let settings = NativeOptions::default();
        let cancel = CancellationToken::default();
        let mut budget = Budget {
            start: std::time::Instant::now(),
            settings: &settings,
            cancel: &cancel,
            pivots: 0,
        };
        let options = Options::default();
        let mut repairs = 0;
        assert!(!checked_candidate(&reduced, &original, &[0., 0.], &options));
        let point = finish_candidate(
            &reduced,
            &original,
            &[0., 0.],
            &options,
            &mut budget,
            &mut repairs,
        )
        .unwrap();
        assert_eq!(point, vec![0., 1.]);
        assert_eq!(repairs, 1);
        assert!(
            check::evaluate(&original, &point, &options.tolerances)
                .unwrap()
                .feasible_candidate
        );
    }

    #[test]
    fn opt_in_candidate_is_checked_and_charged_before_branching() {
        let original = problem(1.);
        let stopped = CancellationToken::default();
        let off = run(false, 2, &original, &stopped);
        let on = run(true, 2, &original, &stopped);
        assert_eq!(report(&off, "attempts"), None);
        assert_eq!(report(&on, "attempt_1.stop"), Some("dive_candidate"));
        assert_eq!(report(&on, "nodes"), Some("1"));
        assert_eq!(on.nodes, 2);
        let point = on.candidate.unwrap();
        assert!(
            check::evaluate(&original, &point, &Options::default().tolerances)
                .unwrap()
                .feasible_candidate
        );
        assert_eq!(on.evaluation.unwrap().objective, -6.);
        assert_eq!(report(&run(true, 1, &original, &stopped), "attempts"), None);
        stopped.cancel();
        assert_eq!(report(&run(true, 2, &original, &stopped), "attempts"), None);
    }

    #[test]
    fn stage6_closure_returns_an_original_checked_certified_display() {
        let model = |lower, upper| {
            Model::new(ModelData {
                sense: Sense::Minimize,
                objective: vec![1., 1., 64_000.],
                objective_offset: 0.,
                variables: Bounds::new(vec![0.; 3], vec![1., upper, 0.]),
                rows: Bounds::new(vec![1., lower], vec![f64::INFINITY; 2]),
                matrix: CsrMatrix::from_dense(2, 3, &[2., 0., 0., 0., 1., 0.]).unwrap(),
                kinds: vec![
                    VariableKind::Binary,
                    VariableKind::Continuous,
                    VariableKind::Continuous,
                ],
            })
            .unwrap()
        };
        let original = model(1., 2.);
        let working = model(1. - 1e-11, 2.);
        let options = Options::default();
        let expected = [1., 1., 0.];
        let raw = [1., 1. - 1e-11, 0.];
        let guard = |point: &[f64]| {
            let eval = check::evaluate(&original, point, &options.tolerances).unwrap();
            assert!(eval.feasible_candidate);
            crate::root::original_residual_issue(
                &original,
                point,
                &eval,
                &options,
                crate::cutoff_policy::objective_margin(&original, &options),
            )
        };
        assert!(guard(&raw));
        assert!(!guard(&expected));
        let solve = |original| {
            NativeSolver::new(settings(true, 100))
                .solve_bounded(
                    &working,
                    &options,
                    None,
                    &CancellationToken::default(),
                    original,
                    None,
                    None,
                    None,
                    submip::WorkCredit::default(),
                    crate::cutpool::Pool::default(),
                )
                .unwrap()
        };
        let result = solve(&original);
        assert_eq!(result.status, Status::Optimal, "{result:?}");
        assert_eq!(
            report(&result, "returned_certified_incumbent"),
            Some("true")
        );
        assert_eq!(result.candidate.as_deref(), Some(expected.as_slice()));
        assert!(
            result
                .best_bound
                .is_some_and(|b| (2. - 1e-7..=2.).contains(&b))
        );

        // A tolerance-feasible display point cannot supply an exact witness
        // when the original row and variable bound conflict.
        let incompatible = model(1., 1. - 5e-12);
        let result = solve(&incompatible);
        assert_eq!(report(&result, "returned_certified_incumbent"), None);
        assert!(
            result
                .candidate
                .as_ref()
                .is_none_or(|point| { incumbent::upper(&incompatible, point).is_none() })
        );
    }

    #[test]
    fn reduced_candidate_cannot_install_an_unchecked_original_cutoff() {
        let rejected = run(true, 2, &problem(0.), &CancellationToken::default());
        assert!(report(&rejected, "attempts").is_some());
        assert!(rejected.candidate.is_none());
        let original = problem(1. - 1e-8);
        let reported = run(true, 2, &original, &CancellationToken::default());
        let point = reported.candidate.as_ref().unwrap();
        assert!(
            check::evaluate(&original, point, &Options::default().tolerances)
                .unwrap()
                .feasible_candidate
        );
        assert!(incumbent::upper(&original, point).is_none());
        let (_, trace) = reported
            .backend
            .effective_options
            .iter()
            .find(|(k, _)| k == "diagnostics.mip_search")
            .unwrap();
        assert!(trace.contains("\"first_certified_incumbent\":null"));
        assert_ne!(reported.status, Status::Optimal);
    }

    #[test]
    fn restricted_child_cannot_reenter_the_portfolio() {
        let child = crate::packing::child_settings(&settings(true, 2), std::time::Instant::now());
        assert!(!child.stage6_primal_portfolio);
    }

    #[test]
    fn a_failed_local_fixing_preserves_the_other_side_and_parent_box() {
        let model = Model::new(ModelData {
            sense: Sense::Minimize,
            objective: vec![1., 0., 0.],
            objective_offset: 0.,
            variables: Bounds::new(vec![0.; 3], vec![1.; 3]),
            rows: Bounds::new(
                vec![1., 1., f64::NEG_INFINITY],
                vec![f64::INFINITY, f64::INFINITY, 1.],
            ),
            matrix: CsrMatrix::from_dense(3, 3, &[1., 1., 0., 1., 0., 1., 0., 1., 1.]).unwrap(),
            kinds: vec![VariableKind::Binary; 3],
        })
        .unwrap();
        let settings = settings(true, 20);
        let cancel = CancellationToken::default();
        let options = Options::default();
        let mut budget = Budget {
            start: std::time::Instant::now(),
            settings: &settings,
            cancel: &cancel,
            pivots: 0,
        };
        let mut bounds = model.variables().clone();
        let mut propagation =
            local_propagation(&model, &mut bounds, &options, &budget, None).unwrap();
        let mut saved = bounds.clone();
        assert_eq!(
            propagation.trial(&model, &mut bounds, &mut saved, (0, 0., 0.), &budget),
            0
        );
        assert_eq!(&bounds, model.variables());
        assert!(propagation.trial(&model, &mut bounds, &mut saved, (0, 1., 1.), &budget) > 0);
        let mut data = model.data().clone();
        data.variables = bounds;
        let sub = submip::solve_primal_portfolio(data, &options, &mut budget, 20, 3)
            .unwrap()
            .unwrap();
        assert!(checked_candidate(
            &model,
            &model,
            sub.candidate.as_ref().unwrap(),
            &options
        ));
        assert_eq!(model.variables().lower, vec![0.; 3]);
    }

    #[test]
    fn propagation_between_two_sides_preserves_the_direction_that_survived() {
        let model = Model::new(ModelData {
            sense: Sense::Minimize,
            objective: vec![1., 0.],
            objective_offset: 0.,
            variables: Bounds::new(vec![3., 0.], vec![7., 1.]),
            rows: Bounds::new(vec![f64::NEG_INFINITY, 6.], vec![7., f64::INFINITY]),
            matrix: CsrMatrix::from_dense(2, 2, &[1., 3., 1., 2.]).unwrap(),
            kinds: vec![VariableKind::Integer, VariableKind::Binary],
        })
        .unwrap();
        let settings = settings(true, 20);
        let options = Options::default();
        let budget = Budget {
            start: std::time::Instant::now(),
            settings: &settings,
            cancel: &CancellationToken::default(),
            pivots: 0,
        };
        let mut bounds = model.variables().clone();
        let mut propagation =
            local_propagation(&model, &mut bounds, &options, &budget, None).unwrap();
        let point = [5., 0.5];
        assert_eq!(
            restrict_batch(
                &model,
                &[0, 1],
                &mut bounds,
                &point,
                &point,
                1,
                options.tolerances.integrality,
                &mut propagation,
                &budget,
                2,
                None,
            ),
            1,
        );
        assert_eq!(bounds.lower, [6., 0.]);
        assert_eq!(bounds.upper, [7., 0.]);
    }

    #[test]
    fn child_error_reserves_work_without_publishing_a_restricted_proof() {
        for (sense, sign) in [(Sense::Minimize, 1.), (Sense::Maximize, -1.)] {
            let mut matrix = vec![0.; 4 * 10];
            for (row, a, b, coefficient) in
                [(0, 0, 1, 0.5), (1, 2, 3, 1.), (2, 2, 4, 1.), (3, 3, 4, 1.)]
            {
                matrix[row * 10 + a] = 1.;
                matrix[row * 10 + b] = coefficient;
            }
            let mut objective = vec![sign; 10];
            objective[1] = 0.75 * sign;
            let model = Model::new(ModelData {
                sense,
                objective,
                objective_offset: -65. / 8.,
                variables: Bounds::new(vec![0.; 10], vec![1.; 10]),
                rows: Bounds::new(vec![0.5, 1., 1., 1.], vec![f64::INFINITY; 4]),
                matrix: CsrMatrix::from_dense(4, 10, &matrix).unwrap(),
                kinds: vec![VariableKind::Binary; 10],
            })
            .unwrap();
            let options = Options::default();
            let cancel = CancellationToken::default();
            let solve = |nodes, pivots, enabled| {
                NativeSolver::new(NativeOptions {
                    stage6_primal_portfolio: enabled,
                    presolve: false,
                    mip_presolve: false,
                    decompose: false,
                    root_propagation: false,
                    incumbent_heuristic: false,
                    mip_diagnostics: true,
                    mip_absolute_gap: Some(0.),
                    mip_relative_gap: Some(0.),
                    node_limit: nodes,
                    iteration_limit: pivots,
                    ..NativeOptions::default()
                })
                .solve(&model, &options, None, &cancel)
                .unwrap()
            };
            let optimum = -65. / 8. + sign * 2.75;
            let normal = solve(None, None, true);
            let disabled = solve(None, None, false);
            assert_eq!(normal.status, Status::Optimal);
            assert_eq!(normal.status, disabled.status);
            assert_eq!(normal.evaluation.as_ref().unwrap().objective, optimum);
            assert_eq!(disabled.evaluation.unwrap().objective, optimum);
            assert_eq!(report(&normal, "actual_work_unknown"), None);

            for (nodes, pivots) in [(Some(8), None), (None, Some(8))] {
                submip::AFTER_WORK_FAILURE.with(|fault| fault.set(Some((0, 0))));
                let failed = solve(nodes, pivots, true);
                let (actual_child_nodes, actual_child_pivots) = submip::AFTER_WORK_FAILURE
                    .with(|fault| fault.take())
                    .unwrap();
                assert!(actual_child_nodes > 0 && actual_child_pivots > 0);
                assert_eq!(report(&failed, "actual_work_unknown"), Some("true"));
                let details = report(&failed, "attempt_1.children").unwrap();
                assert!(details.contains("\"actual_work_unknown\":true"));
                assert!(details.contains("\"status\":\"child_error\""));
                let charge = |kind: &str| {
                    details
                        .split_once(&format!("\"{kind}\":"))
                        .unwrap()
                        .1
                        .split([',', '}'])
                        .next()
                        .unwrap()
                        .parse::<u64>()
                        .unwrap()
                };
                let charged_nodes = charge("nodes");
                let charged_pivots = charge("pivots");
                assert!(
                    charged_nodes >= actual_child_nodes && charged_pivots >= actual_child_pivots
                );
                assert!(nodes.is_none_or(|cap| {
                    failed.nodes <= cap && failed.nodes - charged_nodes + actual_child_nodes <= cap
                }));
                assert!(pivots.is_none_or(|cap| {
                    failed.iterations <= cap
                        && failed.iterations - charged_pivots + actual_child_pivots <= cap
                }));
                assert!(
                    failed
                        .best_bound
                        .is_some_and(|bound| sign * (bound - optimum) <= 1e-10)
                );
                assert_ne!(failed.status, Status::Optimal);
                assert_ne!(failed.status, Status::Infeasible);
                assert!(failed.candidate.is_none());
            }
        }
    }

    #[cfg(feature = "work-budget")]
    #[test]
    fn deterministic_work_limit_charges_the_dive_lp() {
        use crate::work_budget::{WorkKind, WorkLimits};
        let (solved, report) = NativeSolver::new(settings(true, 10))
            .solve_with_work_limits(
                &problem(1.),
                &Options::default(),
                None,
                &CancellationToken::default(),
                WorkLimits {
                    heuristic: 0,
                    ..WorkLimits::default()
                },
            )
            .unwrap();
        assert_eq!(report.exhausted, Some(WorkKind::Heuristic));
        assert_eq!(report.consumed.heuristic, 0);
        assert!(solved.candidate.is_none());
    }
}
