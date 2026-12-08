//! Work-limited primal neighborhoods. The restricted solves supply candidate
//! points only.
use crate::{Budget, NativeSolver, packing};
use lp_ip_craft::{Bounds, LpIpSolver, Model, ModelData, Options, Result, SolveResult};

#[derive(Clone, Copy, Default)]
pub(crate) struct WorkCredit {
    pub lp_pivots: u64,
    pub heuristic_pivots: u64,
}

impl WorkCredit {
    pub fn remaining(self, fraction: f64) -> u64 {
        ((fraction * self.lp_pivots as f64) as u64).saturating_sub(self.heuristic_pivots)
    }
}

pub(crate) fn solve(
    data: ModelData,
    options: &Options,
    budget: &mut Budget<'_>,
    nodes: u64,
    extra_pivots: Option<u64>,
) -> Option<SolveResult> {
    solve_restricted(data, options, budget, nodes, extra_pivots, None)
        .ok()
        .flatten()
}

pub(crate) fn solve_primal_portfolio(
    data: ModelData,
    options: &Options,
    budget: &mut Budget<'_>,
    nodes: u64,
    parent_open: usize,
) -> Result<Option<SolveResult>> {
    solve_restricted(data, options, budget, nodes, None, Some(parent_open))
}

fn solve_restricted(
    data: ModelData,
    options: &Options,
    budget: &mut Budget<'_>,
    nodes: u64,
    extra_pivots: Option<u64>,
    parent_open: Option<usize>,
) -> Result<Option<SolveResult>> {
    if nodes == 0 || extra_pivots == Some(0) || budget.stop().is_some() {
        return Ok(None);
    }
    let Ok(model) = Model::new(data) else {
        return Ok(None);
    };
    let mut settings = packing::child_settings(budget.settings, budget.start);
    let primal_portfolio = parent_open.is_some();
    settings.node_limit = Some(nodes);
    let remaining = budget
        .settings
        .iteration_limit
        .map(|cap| cap.saturating_sub(budget.pivots));
    settings.iteration_limit = match (remaining, extra_pivots) {
        (Some(a), Some(b)) => Some(a.min(b)),
        (a, b) => a.or(b),
    };
    if !primal_portfolio
        && budget.settings.heuristic_shared_work
        && budget.settings.heuristic_effort > 0.
    {
        const CHILD_SECONDS: f64 = 0.5;
        settings.time_limit_seconds = Some(
            settings
                .time_limit_seconds
                .map_or(CHILD_SECONDS, |cap| cap.min(CHILD_SECONDS)),
        );
    }
    if (budget.settings.full_heuristic_submip || primal_portfolio) && model.is_mip() {
        const CHILD_SECONDS: f64 = 0.5;
        const CHILD_PIVOTS: u64 = 4096;
        settings.presolve = true;
        settings.singleton_presolve = true;
        settings.mip_presolve = true;
        settings.mip_probe_patience = 32;
        settings.mip_probe_time_share = 0.15;
        settings.gmi_cuts = true;
        settings.mir_cuts = true;
        settings.mip_cut_rounds = settings.mip_cut_rounds.min(2);
        settings.mip_cut_limit = settings.mip_cut_limit.min(16);
        settings.cut_exact_work = settings.cut_exact_work.min(200_000);
        settings.root_cut_time_share = 0.4;
        settings.preroot_jump_effort = 0;
        settings.fix_propagate_effort = 0;
        if !primal_portfolio {
            settings.time_limit_seconds = Some(
                settings
                    .time_limit_seconds
                    .map_or(CHILD_SECONDS, |cap| cap.min(CHILD_SECONDS)),
            );
            settings.iteration_limit = Some(
                settings
                    .iteration_limit
                    .map_or(CHILD_PIVOTS, |cap| cap.min(CHILD_PIVOTS)),
            );
        }
    }
    settings.full_heuristic_submip = false;
    settings.mip_trace_limit = 0;
    settings.branch_trace_limit = 0;
    let portfolio_scope = parent_open.map(crate::stage6_primal::ChildScope::enter);
    settings.stage6_primal_portfolio = portfolio_scope
        .as_ref()
        .is_some_and(|scope| scope.may_search());
    #[cfg(feature = "work-budget")]
    let _scope = crate::work_budget::heuristic_scope();
    let solved = NativeSolver::new(settings).solve(&model, options, None, budget.cancel)?;
    #[cfg(test)]
    if primal_portfolio && solved.iterations > 0 {
        let injected = AFTER_WORK_FAILURE.with(|fault| {
            if fault.get() != Some((0, 0)) {
                return false;
            }
            fault.set(Some((solved.nodes, solved.iterations)));
            true
        });
        if injected {
            return Err(lp_ip_craft::Error::Backend(
                "injected child error after work".into(),
            ));
        }
    }
    budget.pivots += solved.iterations;
    Ok(Some(solved))
}

#[cfg(test)]
thread_local! {
    pub(crate) static AFTER_WORK_FAILURE: std::cell::Cell<Option<(u64, u64)>> = const {
        std::cell::Cell::new(None)
    };
}

pub(crate) struct Neighborhood {
    pub data: ModelData,
    pub fixed: usize,
    pub free: usize,
}

/// Keep integer coordinates outside the violated row support at the sweep
/// point. Coordinates invalidated by later propagation remain free.
pub(crate) fn repair_neighborhood(
    model: &Model,
    root: &Bounds,
    near: &crate::jump_sweep::NearPoint,
    tolerance: f64,
    expand: bool,
) -> Option<Neighborhood> {
    let point = &near.point;
    if point.len() != model.n() {
        return None;
    }
    let a = model.matrix();
    let mut involved = vec![false; model.n()];
    let mut violated = 0;
    for i in 0..model.m() {
        let row = a.pattern.indptr[i]..a.pattern.indptr[i + 1];
        let activity: f64 = row
            .clone()
            .map(|k| a.values[k] * point[a.pattern.indices[k]])
            .sum();
        if !activity.is_finite() {
            return None;
        }
        if activity < model.rows().lower[i] - tolerance
            || activity > model.rows().upper[i] + tolerance
        {
            violated += 1;
            if violated > 16 {
                return None;
            }
            for k in row {
                involved[a.pattern.indices[k]] |= a.values[k] != 0.;
            }
        }
    }
    if violated == 0 {
        return None;
    }
    if expand {
        let original = involved.clone();
        let mut extra = 0;
        const EXPANSION_LIMIT: usize = 128;
        for i in 0..model.m() {
            let row = a.pattern.indptr[i]..a.pattern.indptr[i + 1];
            if !row
                .clone()
                .any(|k| a.values[k] != 0. && original[a.pattern.indices[k]])
            {
                continue;
            }
            for k in row {
                let j = a.pattern.indices[k];
                if a.values[k] != 0.
                    && !involved[j]
                    && model.kinds()[j].is_integral()
                    && root.lower[j] < root.upper[j]
                {
                    involved[j] = true;
                    extra += 1;
                    if extra == EXPANSION_LIMIT {
                        break;
                    }
                }
            }
            if extra == EXPANSION_LIMIT {
                break;
            }
        }
        if extra == 0 {
            return None;
        }
    }
    let mut data = model.data().clone();
    data.variables = root.clone();
    let (mut fixed, mut free) = (0, 0);
    for (j, &involved) in involved.iter().enumerate() {
        if !model.kinds()[j].is_integral() || root.lower[j] == root.upper[j] {
            continue;
        }
        let value = point[j].round();
        if !involved && root.lower[j] <= value && value <= root.upper[j] {
            data.variables.lower[j] = value;
            data.variables.upper[j] = value;
            fixed += 1;
        } else {
            free += 1;
        }
    }
    (fixed > 0 && free <= fixed).then_some(Neighborhood { data, fixed, free })
}

pub(crate) fn neighborhood(
    model: &Model,
    root: &Bounds,
    x: &[f64],
    incumbent: Option<&[f64]>,
) -> Neighborhood {
    let mut data = model.data().clone();
    data.variables = root.clone();
    let (mut free, mut fixed) = (0, 0);
    for j in 0..model.n() {
        if !model.kinds()[j].is_integral() || root.lower[j] == root.upper[j] {
            continue;
        }
        let v = incumbent.map_or(x[j], |point| point[j]).round();
        if (x[j] - v).abs() <= 1e-6 && root.lower[j] <= v && v <= root.upper[j] {
            data.variables.lower[j] = v;
            data.variables.upper[j] = v;
            fixed += 1;
        } else {
            free += 1;
            if incumbent.is_none() {
                data.variables.lower[j] = root.lower[j].max(x[j].floor());
                data.variables.upper[j] = root.upper[j].min(x[j].ceil());
            }
        }
    }
    Neighborhood { data, fixed, free }
}

/// Rank active integer endpoints by the loss estimated for moving one step
/// away. Keep fractional columns and weakly priced endpoints free in the
/// child. These bounds restrict the heuristic neighborhood only.
pub(crate) fn reduced_cost_neighborhood(
    model: &Model,
    point: &[f64],
    reduced_costs: &[f64],
    tolerances: &lp_ip_craft::Tolerances,
    dual_tolerance: f64,
) -> Option<Neighborhood> {
    let bounds = model.variables();
    let mut ranked = Vec::new();
    let mut open: usize = 0;
    let mut fractional = false;
    for (j, (&value, &cost)) in point.iter().zip(reduced_costs).enumerate() {
        if !model.kinds()[j].is_integral() || bounds.lower[j] == bounds.upper[j] {
            continue;
        }
        open += 1;
        let integer = value.round();
        if (value - integer).abs() > tolerances.integrality {
            fractional = true;
            continue;
        }
        let cost = crate::oriented(model, cost);
        let loss = if integer == bounds.lower[j] {
            cost
        } else if integer == bounds.upper[j] {
            -cost
        } else {
            continue;
        };
        if loss.is_finite() && loss > dual_tolerance {
            ranked.push((loss, j, integer));
        }
    }
    let fixed = ranked.len().min(open.saturating_mul(2) / 3);
    if !fractional || fixed == 0 || fixed.saturating_mul(3) < open {
        return None;
    }
    ranked.sort_unstable_by(|a, b| b.0.total_cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
    let mut data = model.data().clone();
    for &(_, j, value) in ranked.iter().take(fixed) {
        data.variables.lower[j] = value;
        data.variables.upper[j] = value;
    }
    Some(Neighborhood {
        data,
        fixed,
        free: open - fixed,
    })
}

#[derive(Default)]
pub(crate) struct ReducedCostStats {
    pub calls: u64,
    pub nodes: u64,
    pub pivots: u64,
    pub fixed: u64,
    pub found: u64,
}

impl ReducedCostStats {
    pub fn add(&mut self, other: Self) {
        self.calls += other.calls;
        self.nodes += other.nodes;
        self.pivots += other.pivots;
        self.fixed += other.fixed;
        self.found += other.found;
    }
}

pub(crate) struct Effort {
    // Parts per thousand of the root integer columns still free.
    minimum: usize,
    consecutive_misses: u8,
    pub next_node: u64,
    pub pivots: u64,
    pub calls: u64,
    pub nodes: u64,
    pub found: u64,
    pub rens_calls: u64,
}

impl Default for Effort {
    fn default() -> Self {
        Self {
            minimum: 500,
            consecutive_misses: 0,
            next_node: 0,
            pivots: 0,
            calls: 0,
            nodes: 0,
            found: 0,
            rens_calls: 0,
        }
    }
}

impl Effort {
    pub fn allowance(&self, fraction: f64, node_lp_pivots: u64) -> u64 {
        let total = (fraction * node_lp_pivots.saturating_add(4096) as f64) as u64;
        total.saturating_sub(self.pivots).min(4096)
    }

    pub fn permits(&self, neighborhood: &Neighborhood) -> bool {
        let total = neighborhood.fixed + neighborhood.free;
        neighborhood.free != 0 && 1000 * neighborhood.fixed >= self.minimum * total
    }

    pub fn learn(&mut self, improved: bool, backoff_interval: Option<u64>) {
        self.minimum = if improved {
            self.minimum.saturating_sub(50).max(350)
        } else {
            (self.minimum + 50).min(850)
        };
        if let Some(interval) = backoff_interval {
            self.consecutive_misses = if improved {
                0
            } else {
                self.consecutive_misses.saturating_add(1)
            };
            let extra_intervals = (1_u64 << self.consecutive_misses.saturating_sub(1).min(5)) - 1;
            self.next_node = self
                .next_node
                .saturating_add(interval.saturating_mul(extra_intervals));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{CancellationToken, NativeOptions};
    use lp_ip_craft::{CsrMatrix, Sense, Status, VariableKind};

    #[test]
    fn sweep_repair_fixes_only_columns_outside_violated_rows() {
        let model = Model::new(ModelData {
            sense: Sense::Minimize,
            objective: vec![1.; 5],
            objective_offset: 0.,
            variables: Bounds::new(vec![0.; 5], vec![1.; 5]),
            kinds: vec![VariableKind::Binary; 5],
            matrix: CsrMatrix::from_dense(2, 5, &[1., 1., 0., 0., 0., 0., 0., 1., 1., 1.]).unwrap(),
            rows: Bounds::new(vec![1., 0.], vec![f64::INFINITY, 2.]),
        })
        .unwrap();
        let near = crate::jump_sweep::NearPoint {
            point: vec![0., 0., 1., 0., 1.],
            violated: 1,
        };
        let restricted =
            repair_neighborhood(&model, model.variables(), &near, 1e-9, false).unwrap();
        assert_eq!(restricted.free, 2);
        assert_eq!(restricted.fixed, 3);
        assert_eq!(restricted.data.variables.lower, vec![0., 0., 1., 0., 1.]);
        assert_eq!(restricted.data.variables.upper, vec![1., 1., 1., 0., 1.]);
    }

    #[test]
    fn shared_allowance_charges_root_and_tree_work_without_bootstrap_credit() {
        let mut work = WorkCredit::default();
        assert_eq!(work.remaining(0.05), 0);
        work.lp_pivots = 2000;
        work.heuristic_pivots = 80;
        assert_eq!(work.remaining(0.05), 20);
        work.lp_pivots += 1000;
        work.heuristic_pivots += 50;
        assert_eq!(work.remaining(0.05), 20);
        work.heuristic_pivots += 30;
        assert_eq!(work.remaining(0.05), 0);
    }
    #[test]
    fn unsuccessful_submips_back_off_without_refunding_work() {
        let mut effort = Effort {
            pivots: 100,
            ..Default::default()
        };
        let initial = effort.allowance(0.05, 2_000);
        effort.next_node = 16;
        effort.learn(false, Some(16));
        assert_eq!(effort.next_node, 16);
        effort.next_node = 32;
        effort.learn(false, Some(16));
        assert_eq!(effort.next_node, 48);
        effort.next_node = 64;
        effort.learn(false, Some(16));
        assert_eq!(effort.next_node, 112);
        assert_eq!(effort.allowance(0.05, 2_000), initial);
        effort.next_node = 128;
        effort.learn(true, Some(16));
        assert_eq!(effort.next_node, 128);
        effort.next_node = 144;
        effort.learn(false, Some(16));
        assert_eq!(effort.next_node, 144);
    }

    #[test]
    fn reduced_cost_neighborhood_leaves_weak_endpoints_and_fractional_columns_free() {
        for sense in [Sense::Minimize, Sense::Maximize] {
            let model = Model::new(ModelData {
                sense,
                objective: vec![0.; 8],
                objective_offset: 0.,
                variables: Bounds::new(vec![0.; 8], vec![1., 3., 1., 1., 1., 1., 10., 1.]),
                kinds: vec![
                    VariableKind::Binary,
                    VariableKind::Integer,
                    VariableKind::Binary,
                    VariableKind::Binary,
                    VariableKind::Binary,
                    VariableKind::Binary,
                    VariableKind::Continuous,
                    VariableKind::Binary,
                ],
                matrix: CsrMatrix::from_dense(1, 8, &[0.; 8]).unwrap(),
                rows: Bounds::new(vec![f64::NEG_INFINITY], vec![0.]),
            })
            .unwrap();
            let point = [0., 3., 0., 0.5, 1., 1., 0., 0.];
            let costs = [5., -4., -10., 0., -3., -2., 100., 1.].map(|c| crate::oriented(&model, c));
            let neighborhood = reduced_cost_neighborhood(
                &model,
                &point,
                &costs,
                &lp_ip_craft::Tolerances::default(),
                1e-8,
            )
            .unwrap();
            assert_eq!((neighborhood.fixed, neighborhood.free), (4, 3));
            assert_eq!(
                neighborhood.data.variables.lower,
                [0., 3., 0., 0., 1., 1., 0., 0.]
            );
            assert_eq!(
                neighborhood.data.variables.upper,
                [0., 3., 1., 1., 1., 1., 10., 1.]
            );
            assert_eq!(model.variables().upper, [1., 3., 1., 1., 1., 1., 10., 1.]);
        }
    }

    #[test]
    fn neighborhood_budgets_cover_parent_node_and_pivot_limits() {
        let model = Model::new(ModelData {
            sense: Sense::Maximize,
            objective: vec![5., 4., 1.],
            objective_offset: 0.,
            variables: Bounds::new(vec![0.; 3], vec![1.; 3]),
            kinds: vec![VariableKind::Binary; 3],
            matrix: CsrMatrix::from_dense(1, 3, &[3., 3., 0.]).unwrap(),
            rows: Bounds::new(vec![f64::NEG_INFINITY], vec![4.]),
        })
        .unwrap();
        let root = model.variables();
        let relaxation = [1., 1. / 3., 1.];
        let rens = neighborhood(&model, root, &relaxation, None);
        assert_eq!((rens.fixed, rens.free), (2, 1));
        let rins = neighborhood(&model, root, &relaxation, Some(&[0., 1., 1.]));
        assert_eq!((rins.fixed, rins.free), (1, 2));
        let mut effort = Effort::default();
        assert!(effort.permits(&rens));
        assert!(!effort.permits(&rins));
        let cap = effort.allowance(0.05, 512);
        effort.pivots = cap;
        assert_eq!(effort.allowance(0.05, 512), 0);

        for full in [false, true] {
            let settings = NativeOptions {
                full_heuristic_submip: full,
                iteration_limit: Some(10),
                ..Default::default()
            };
            let mut budget = Budget {
                start: std::time::Instant::now(),
                settings: &settings,
                cancel: &CancellationToken::default(),
                pivots: 9,
            };
            let r = solve(
                rens.data.clone(),
                &Options::default(),
                &mut budget,
                1,
                Some(cap),
            )
            .unwrap();
            assert!(r.nodes <= 1 && budget.pivots <= 10);
            assert!(matches!(
                r.status,
                Status::Optimal | Status::NodeLimit | Status::IterationLimit
            ));
        }
    }
}
