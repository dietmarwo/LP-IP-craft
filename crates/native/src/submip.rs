//! Work-limited RINS and RENS neighborhoods. These solves supply candidate
//! points only, following the HiGHS primal heuristic effort policy.
use crate::{Budget, NativeSolver, packing};
use lp_ip_craft::{Bounds, LpIpSolver, Model, ModelData, Options, SolveResult};

pub(crate) fn solve(
    data: ModelData,
    options: &Options,
    budget: &mut Budget<'_>,
    nodes: u64,
    extra_pivots: Option<u64>,
) -> Option<SolveResult> {
    if nodes == 0 || extra_pivots == Some(0) || budget.stop().is_some() {
        return None;
    }
    let model = Model::new(data).ok()?;
    let mut settings = packing::child_settings(budget.settings, budget.start);
    settings.node_limit = Some(nodes);
    let remaining = budget
        .settings
        .iteration_limit
        .map(|cap| cap.saturating_sub(budget.pivots));
    settings.iteration_limit = match (remaining, extra_pivots) {
        (Some(a), Some(b)) => Some(a.min(b)),
        (a, b) => a.or(b),
    };
    settings.mip_trace_limit = 0;
    settings.branch_trace_limit = 0;
    let solved = NativeSolver::new(settings)
        .solve(&model, options, None, budget.cancel)
        .ok()?;
    budget.pivots += solved.iterations;
    Some(solved)
}

pub(crate) struct Neighborhood {
    pub data: ModelData,
    pub fixed: usize,
    pub free: usize,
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

pub(crate) struct Effort {
    // Parts per thousand of the root integer columns still free.
    minimum: usize,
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

    pub fn learn(&mut self, improved: bool) {
        self.minimum = if improved {
            self.minimum.saturating_sub(50).max(350)
        } else {
            (self.minimum + 50).min(850)
        };
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{CancellationToken, NativeOptions};
    use lp_ip_craft::{CsrMatrix, Sense, Status, VariableKind};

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

        let settings = NativeOptions {
            iteration_limit: Some(10),
            ..Default::default()
        };
        let mut budget = Budget {
            start: std::time::Instant::now(),
            settings: &settings,
            cancel: &CancellationToken::default(),
            pivots: 9,
        };
        let r = solve(rens.data, &Options::default(), &mut budget, 1, Some(cap)).unwrap();
        assert!(r.nodes <= 1 && budget.pivots <= 10);
        assert!(matches!(
            r.status,
            Status::Optimal | Status::NodeLimit | Status::IterationLimit
        ));
    }
}
