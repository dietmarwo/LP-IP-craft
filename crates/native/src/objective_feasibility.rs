//! Locate a primal point on a verified integer objective level. The child
//! runs on an original-coordinate copy and supplies no bound to its parent.

use crate::{
    Budget, NativeOptions, NativeSolver, cutoff_policy, effective_options, incumbent, oriented,
    safe_dual_bound_with_bounds,
};
use lp_ip_craft::{
    BackendReport, CancellationToken, LpIpSolver, Model, Options, Result, SolveResult, StartStatus,
    Status, VariableKind, WarmStart, check,
};
use std::time::Instant;

const MAX_SECONDS: f64 = 24.;
const MAX_CHILD_SECONDS: f64 = 20.;
const MAX_NODES: u64 = 8_192;
const MAX_PIVOTS: u64 = 100_000;

pub(crate) struct Trial {
    active: Vec<(usize, f64)>,
}

impl Trial {
    pub(crate) fn eligible(model: &Model) -> Option<Self> {
        if model.objective_offset() != 0. || cutoff_policy::objective_lattice(model) != Some(1.) {
            return None;
        }
        let active: Vec<_> = model
            .objective()
            .iter()
            .enumerate()
            .filter_map(|(j, &c)| (c != 0.).then_some((j, oriented(model, c))))
            .collect();
        // Keep the added objective row sparse and its integer coefficients
        // small enough to behave like the other rows in this primal search.
        if active.is_empty()
            || active.len() > model.n() / 4
            || active.iter().any(|&(_, c)| c.abs() > 16.)
        {
            return None;
        }
        Some(Self { active })
    }

    pub(crate) fn has_many_costs(&self) -> bool {
        self.active.len() > 32
    }

    pub(crate) fn has_linked_carrier(&self, model: &Model) -> bool {
        let [(j, _)] = self.active.as_slice() else {
            return false;
        };
        let j = *j;
        if model.variables().upper[j] - model.variables().lower[j] <= 1. {
            return false;
        }
        let matrix = model.matrix();
        let mut found = false;
        for i in 0..model.m() {
            let range = matrix.pattern.indptr[i]..matrix.pattern.indptr[i + 1];
            let Ok(position) = matrix.pattern.indices[range.clone()].binary_search(&j) else {
                continue;
            };
            let rhs = model.rows().upper[i];
            if found
                || !(2..=64).contains(&range.len())
                || rhs != model.rows().lower[i]
                || !incumbent::is_integer(rhs)
                || matrix.values[range.start + position].abs() != 1.
                || !range.clone().all(|k| {
                    model.kinds()[matrix.pattern.indices[k]].is_integral()
                        && incumbent::is_integer(matrix.values[k])
                })
            {
                return false;
            }
            found = true;
        }
        found
    }

    pub(crate) fn has_linked_activations(&self, model: &Model) -> bool {
        if !(2..=32).contains(&self.active.len())
            || self.active.iter().any(|&(j, c)| {
                c != 1. || model.variables().lower[j] != 0. || model.variables().upper[j] != 1.
            })
        {
            return false;
        }
        let mut linked = vec![false; model.n()];
        let a = model.matrix();
        for i in 0..model.m() {
            let row = a.pattern.indptr[i]..a.pattern.indptr[i + 1];
            if row.len() != 2
                || model.rows().lower[i] != 0.
                || model.rows().upper[i] != f64::INFINITY
            {
                continue;
            }
            let k = row.start;
            let (activation, other) = match a.values[k..k + 2] {
                [1., -1.] => (a.pattern.indices[k], a.pattern.indices[k + 1]),
                [-1., 1.] => (a.pattern.indices[k + 1], a.pattern.indices[k]),
                _ => continue,
            };
            if model.objective()[other] == 0.
                && model.kinds()[other].is_integral()
                && model.variables().lower[other] == 0.
                && model.variables().upper[other] == 1.
            {
                linked[activation] = true;
            }
        }
        self.active.iter().all(|&(j, _)| linked[j])
    }

    pub(crate) fn solve_staged(
        self,
        solver: &mut NativeSolver,
        original: &Model,
        options: &Options,
        cancel: &CancellationToken,
    ) -> Result<SolveResult> {
        let Some(limit) = solver.settings.time_limit_seconds.filter(|cap| *cap >= 10.) else {
            return solver.solve_with_column_postsolve(original, options, None, cancel, true);
        };
        let began = Instant::now();
        let first_fraction = if self.active.len() == 1 { 0.5 } else { 0.37 };
        let first_settings = NativeOptions {
            time_limit_seconds: Some(limit * first_fraction),
            ..solver.settings.clone()
        };
        let mut first = NativeSolver::new(first_settings)
            .solve_with_column_postsolve(original, options, None, cancel, true)?;
        if first.status != Status::TimeLimit {
            return Ok(first);
        }
        let mut budget = Budget {
            start: began,
            settings: &solver.settings,
            cancel,
            pivots: first.iterations,
        };
        if let Some(target) = first
            .best_bound
            .and_then(|bound| Self::target(oriented(original, bound)))
        {
            let seconds = limit - began.elapsed().as_secs_f64();
            let point = self.search(original, target, options, &mut budget, &mut first, seconds)?;
            if let Some(point) = point {
                let checked = check::evaluate(original, &point, &options.tolerances)?;
                if checked.feasible_candidate
                    && first.evaluation.as_ref().is_none_or(|old| {
                        oriented(original, checked.objective) <= oriented(original, old.objective)
                    })
                {
                    let proves = incumbent::upper(original, &point) == Some(target);
                    first.evaluation = Some(checked);
                    first.candidate = Some(point);
                    if proves && budget.stop().is_none() {
                        first.status = Status::Optimal;
                        first.best_bound = Some(oriented(original, target));
                        first.message =
                            "Checked feasibility on the verified objective level".into();
                        first.backend.raw_status = Some("optimal".into());
                        first.backend.effective_options.push((
                            "diagnostics.objective_feasibility.closed".into(),
                            "true".into(),
                        ));
                    }
                }
            }
        }
        let elapsed = began.elapsed().as_secs_f64();
        if first.status == Status::Optimal || elapsed >= limit || budget.stop().is_some() {
            if first.status != Status::Optimal {
                if let Some(reason) = budget.stop() {
                    first.status = reason;
                    first.backend.raw_status = Some(reason.as_str().into());
                }
            }
            first.backend.solve_seconds += (elapsed - first.backend.total_seconds).max(0.);
            first.backend.total_seconds = elapsed;
            first.backend.time_budget_exceeded = elapsed > limit;
            first.iterations = budget.pivots;
            return Ok(first);
        }
        // The staged search is inconclusive. Spend the unconsumed allowance
        // on the ordinary solver, sharing the checked incumbent and all limits.
        let mut remaining = solver.settings.clone();
        remaining.time_limit_seconds = Some((limit - elapsed).max(0.));
        remaining.node_limit = remaining
            .node_limit
            .map(|cap| cap.saturating_sub(first.nodes));
        remaining.iteration_limit = remaining
            .iteration_limit
            .map(|cap| cap.saturating_sub(budget.pivots));
        let warm = first.candidate.clone().map(WarmStart::from_primal);
        let mut result = NativeSolver::new(remaining).solve_with_column_postsolve(
            original,
            options,
            warm.as_ref(),
            cancel,
            true,
        )?;
        if matches!(
            result.status,
            Status::TimeLimit | Status::NodeLimit | Status::IterationLimit | Status::Cancelled
        ) {
            result.best_bound = first
                .best_bound
                .into_iter()
                .chain(result.best_bound)
                .reduce(|a, b| {
                    if oriented(original, a) > oriented(original, b) {
                        a
                    } else {
                        b
                    }
                });
            if first.evaluation.as_ref().is_some_and(|old| {
                old.feasible_candidate
                    && result.evaluation.as_ref().is_none_or(|new| {
                        !new.feasible_candidate
                            || oriented(original, old.objective) < oriented(original, new.objective)
                    })
            }) {
                result.candidate = first.candidate;
                result.evaluation = first.evaluation;
            }
        }
        result.nodes += first.nodes;
        result.iterations += budget.pivots;
        result.backend.start_status = StartStatus::NotProvided;
        result.backend.solve_seconds += elapsed;
        result.backend.total_seconds = began.elapsed().as_secs_f64();
        result.backend.time_budget_exceeded = result.backend.total_seconds > limit;
        result.backend.effective_options.extend(
            first
                .backend
                .effective_options
                .into_iter()
                .filter(|(name, _)| name.starts_with("diagnostics.objective_feasibility.")),
        );
        Ok(result)
    }

    pub(crate) fn solve_original(
        self,
        solver: &mut NativeSolver,
        original: &Model,
        options: &Options,
        cancel: &CancellationToken,
    ) -> Result<SolveResult> {
        let began = Instant::now();
        let mut budget = Budget {
            start: began,
            settings: &solver.settings,
            cancel,
            pivots: 0,
        };
        let seconds = solver
            .settings
            .time_limit_seconds
            .map_or(8., |cap| (cap * 0.15).min(8.));
        if seconds <= 0. || budget.stop().is_some() {
            return solver.solve_with_column_postsolve(original, options, None, cancel, true);
        }
        let mut data = original.data().clone();
        data.kinds.fill(VariableKind::Continuous);
        let relaxation = Model::new(data)?;
        let relaxation_settings = NativeOptions {
            time_limit_seconds: Some((seconds - began.elapsed().as_secs_f64()).max(0.)),
            iteration_limit: Some(
                solver
                    .settings
                    .iteration_limit
                    .unwrap_or(u64::MAX)
                    .min(20_000),
            ),
            devex: true,
            lp_singleton_columns: true,
            ..NativeOptions::default()
        };
        let lp =
            NativeSolver::new(relaxation_settings).solve(&relaxation, options, None, cancel)?;
        budget.pivots = lp.iterations;
        let relaxation_seconds = began.elapsed().as_secs_f64();
        let mut report = BackendReport::new("native");
        report.version = Some(env!("CARGO_PKG_VERSION").into());
        report.effective_options = effective_options(&solver.settings);
        report.effective_options.push((
            "diagnostics.objective_feasibility.relaxation".into(),
            format!(
                "{{\"status\":\"{}\",\"pivots\":{},\"seconds\":{}}}",
                lp.status.as_str(),
                lp.iterations,
                relaxation_seconds
            ),
        ));
        let mut result = SolveResult::empty(
            Status::Unknown,
            "Original objective feasibility trial",
            report,
        );
        let mut start = None;
        if let Some(dual) = lp.duals.filter(|_| lp.status == Status::Optimal) {
            let lower =
                safe_dual_bound_with_bounds(original, original.variables(), &dual.row_duals)?.bound;
            if let Some(target) = lower.and_then(|b| Self::target(oriented(original, b))) {
                if let Some(point) =
                    self.seek(original, target, options, &mut budget, &mut result)?
                {
                    let checked_at = Instant::now();
                    let evaluation = check::evaluate(original, &point, &options.tolerances)?;
                    if evaluation.feasible_candidate {
                        if incumbent::upper(original, &point) == Some(target)
                            && budget.stop().is_none()
                        {
                            result.status = Status::Optimal;
                            result.backend.raw_status = Some(Status::Optimal.as_str().into());
                            result
                                .backend
                                .effective_options
                                .retain(|(name, _)| name != "algorithm");
                            result
                                .backend
                                .effective_options
                                .push(("algorithm".into(), "native_objective_feasibility".into()));
                            result.backend.solve_seconds =
                                checked_at.duration_since(began).as_secs_f64();
                            result.backend.check_seconds = checked_at.elapsed().as_secs_f64();
                            result.backend.total_seconds = began.elapsed().as_secs_f64();
                            result.iterations = budget.pivots;
                            result.candidate = Some(point);
                            result.evaluation = Some(evaluation);
                            result.best_bound = Some(oriented(original, target));
                            return Ok(result);
                        }
                        start = Some(WarmStart::from_primal(point));
                    }
                }
            }
        }
        let mut remaining = solver.settings.clone();
        let used_seconds = began.elapsed().as_secs_f64();
        remaining.time_limit_seconds = remaining
            .time_limit_seconds
            .map(|cap| (cap - used_seconds).max(0.));
        remaining.node_limit = remaining
            .node_limit
            .map(|cap| cap.saturating_sub(result.nodes));
        remaining.iteration_limit = remaining
            .iteration_limit
            .map(|cap| cap.saturating_sub(budget.pivots));
        let mut normal = NativeSolver::new(remaining).solve_with_column_postsolve(
            original,
            options,
            start.as_ref(),
            cancel,
            true,
        )?;
        normal.nodes += result.nodes;
        normal.iterations += budget.pivots;
        normal.backend.start_status = StartStatus::NotProvided;
        normal.backend.solve_seconds += used_seconds;
        normal.backend.total_seconds = began.elapsed().as_secs_f64();
        normal.backend.time_budget_exceeded = solver
            .settings
            .time_limit_seconds
            .is_some_and(|cap| normal.backend.total_seconds > cap);
        normal.backend.effective_options.extend(
            result
                .backend
                .effective_options
                .into_iter()
                .filter(|(name, _)| name.starts_with("diagnostics.objective_feasibility.")),
        );
        Ok(normal)
    }

    fn target(bound: f64) -> Option<f64> {
        if !bound.is_finite() {
            return None;
        }
        let target = incumbent::lattice_ceil(bound);
        (target.abs() < (1_u64 << 49) as f64).then_some(target)
    }

    fn seek(
        &self,
        original: &Model,
        target: f64,
        options: &Options,
        parent: &mut Budget<'_>,
        result: &mut SolveResult,
    ) -> Result<Option<Vec<f64>>> {
        let Some(parent_limit) = parent.settings.time_limit_seconds else {
            // With a work-only limit, keep the same certified child pivot cap.
            return self.search(original, target, options, parent, result, MAX_CHILD_SECONDS);
        };
        let total = MAX_SECONDS.min(parent_limit * 0.4);
        let remaining = (total - parent.start.elapsed().as_secs_f64()).min(MAX_CHILD_SECONDS);
        self.search(original, target, options, parent, result, remaining)
    }

    fn search(
        &self,
        original: &Model,
        target: f64,
        options: &Options,
        parent: &mut Budget<'_>,
        result: &mut SolveResult,
        seconds: f64,
    ) -> Result<Option<Vec<f64>>> {
        let nodes = parent.settings.node_limit.map_or(MAX_NODES, |cap| {
            MAX_NODES.min(cap.saturating_sub(result.nodes))
        });
        let pivots = parent.settings.iteration_limit.map_or(MAX_PIVOTS, |cap| {
            MAX_PIVOTS.min(cap.saturating_sub(parent.pivots))
        });
        if seconds <= 0. || nodes == 0 || pivots == 0 || parent.stop().is_some() {
            return Ok(None);
        }
        let began = Instant::now();
        let mut data = original.data().clone();
        // A single nonzero cost is handled as a bound, so its existing row
        // incidence and any presolve implications remain directly available.
        if let [(j, c)] = self.active.as_slice() {
            if *c == 1. {
                data.variables.upper[*j] = data.variables.upper[*j].min(target);
            } else {
                data.variables.lower[*j] = data.variables.lower[*j].max(-target);
            }
            if data.variables.lower[*j] > data.variables.upper[*j] {
                return Ok(None);
            }
        } else {
            data.rows.lower.push(f64::NEG_INFINITY);
            data.rows.upper.push(target);
            data.matrix.pattern.rows += 1;
            for &(j, c) in &self.active {
                data.matrix.pattern.indices.push(j);
                data.matrix.values.push(c);
            }
            data.matrix.pattern.indptr.push(data.matrix.values.len());
        }
        data.objective.fill(0.);
        let child = Model::new(data)?;
        let settings = NativeOptions {
            time_limit_seconds: Some((seconds - began.elapsed().as_secs_f64()).max(0.)),
            node_limit: Some(nodes),
            iteration_limit: Some(pivots),
            one_sided_mip: parent.settings.one_sided_mip,
            mip_presolve: true,
            stage3_presolve: crate::Stage3Presolve::Full,
            root_solution_diving: true,
            feasibility_jump: true,
            feasibility_jump_sweep: true,
            feasibility_jump_steps: 40_000,
            stage6_primal_portfolio: true,
            root_binary_pump: true,
            ..NativeOptions::default()
        };
        #[cfg(feature = "work-budget")]
        let _scope = crate::work_budget::heuristic_scope();
        let child_result = NativeSolver::new(settings).solve(&child, options, None, parent.cancel);
        let solved = match child_result {
            Ok(solved) => solved,
            Err(lp_ip_craft::Error::Unsupported(_)) => return Ok(None),
            Err(err) => return Err(err),
        };
        parent.pivots += solved.iterations;
        result.nodes += solved.nodes;
        result.backend.effective_options.push((
            "diagnostics.objective_feasibility.search".into(),
            format!("{{\"target\":{target},\"status\":\"{}\",\"nodes\":{},\"pivots\":{},\"seconds\":{}}}",
                solved.status.as_str(), solved.nodes, solved.iterations, began.elapsed().as_secs_f64()),
        ));
        // Only the point crosses back. Even an infeasible child says nothing
        // about any branch or bound in the live search.
        Ok(solved.candidate)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use lp_ip_craft::{
        BackendReport, Bounds, CancellationToken, CsrMatrix, ModelData, Sense, Status,
        VariableKind, check,
    };

    #[test]
    fn private_negative_unit_objective_preserves_original_point_and_parent_limits() {
        let model = Model::new(ModelData {
            sense: Sense::Minimize,
            objective_offset: 0.,
            objective: vec![-1., 0., 0., 0.],
            kinds: vec![VariableKind::Binary; 4],
            variables: Bounds::new(vec![0.; 4], vec![1.; 4]),
            rows: Bounds::new(vec![0.], vec![0.]),
            matrix: CsrMatrix::from_dense(1, 4, &[1., -1., 0., 0.]).unwrap(),
        })
        .unwrap();
        let search = Trial::eligible(&model).unwrap();
        let settings = NativeOptions {
            node_limit: Some(3),
            iteration_limit: Some(100),
            ..Default::default()
        };
        let cancel = CancellationToken::default();
        let mut budget = Budget {
            start: Instant::now(),
            settings: &settings,
            cancel: &cancel,
            pivots: 0,
        };
        let mut result = SolveResult::empty(Status::Unknown, "", BackendReport::new("native"));
        let target = Trial::target(-1.00000000001).unwrap();
        let options = Options::default();
        let point = search
            .seek(&model, target, &options, &mut budget, &mut result)
            .unwrap()
            .unwrap();
        let checked = check::evaluate(&model, &point, &options.tolerances).unwrap();
        assert!(checked.feasible_candidate);
        assert_eq!(checked.objective, -1.);
        assert!(result.nodes <= 3 && budget.pivots <= 100);
        assert_eq!(result.best_bound, None);
    }

    #[test]
    fn activation_trial_requires_a_binary_link_per_cost_column() {
        let n = 8;
        let mut matrix = [0.; 16];
        matrix[0] = 1.;
        matrix[2] = -1.;
        matrix[n + 1] = 1.;
        matrix[n + 3] = -1.;
        let model = Model::new(ModelData {
            sense: Sense::Minimize,
            objective_offset: 0.,
            objective: vec![1., 1., 0., 0., 0., 0., 0., 0.],
            kinds: vec![VariableKind::Binary; n],
            variables: Bounds::new(vec![0.; n], vec![1.; n]),
            rows: Bounds::new(vec![0.; 2], vec![f64::INFINITY; 2]),
            matrix: CsrMatrix::from_dense(2, n, &matrix).unwrap(),
        })
        .unwrap();
        let trial = Trial::eligible(&model).unwrap();
        assert!(trial.has_linked_activations(&model));
        let mut altered = model.data().clone();
        altered.rows.lower[1] = -1.;
        assert!(!trial.has_linked_activations(&Model::new(altered).unwrap()));
    }
}
