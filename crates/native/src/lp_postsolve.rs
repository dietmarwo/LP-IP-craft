//! Exact continuous singleton substitution and checked LP postsolve.
use crate::{
    Budget, NativeOptions, NativeSolver, accepted, incumbent, postsolve::add_product, root,
};
use lp_ip_craft::{
    Bounds, CancellationToken, CsrMatrix, Duals, Model, ModelData, Options, Result, SolveResult,
    Status, check, safe_dual_bound_with_bounds,
};
use std::time::Instant;

struct Singleton {
    row: usize,
    column: usize,
    coefficient: f64,
    rhs: f64,
    cost_ratio: f64,
    lower: f64,
    upper: f64,
}

struct Reduction {
    model: Model,
    columns: Vec<usize>,
    rows: Vec<usize>,
    singletons: Vec<Singleton>,
}

fn row_terms(model: &Model, row: usize) -> impl Iterator<Item = (usize, f64)> + '_ {
    let matrix = model.matrix();
    (matrix.pattern.indptr[row]..matrix.pattern.indptr[row + 1]).filter_map(|position| {
        let coefficient = matrix.values[position];
        (coefficient != 0.).then_some((matrix.pattern.indices[position], coefficient))
    })
}

fn implied_side(terms: &[(usize, f64)], bounds: &Bounds, side: f64, lower: bool) -> bool {
    if !side.is_finite() {
        return true;
    }
    let enclosure = incumbent::dot(
        terms.iter().map(|&(column, coefficient)| {
            let end = if (coefficient > 0.) == lower {
                bounds.lower[column]
            } else {
                bounds.upper[column]
            };
            (coefficient, end)
        }),
        0.,
    );
    enclosure.is_some_and(|(lo, hi)| if lower { lo >= side } else { hi <= side })
}

fn substitute(
    model: &Model,
    row: usize,
    terms: &[(usize, f64)],
    (column, coefficient): (usize, f64),
    cost: &mut [f64],
    offset: &mut f64,
) -> Option<Singleton> {
    let rhs = model.rows().lower[row];
    let cost_ratio = cost[column] / coefficient;
    if add_product(-cost[column], cost_ratio, coefficient)? != 0. {
        return None;
    }
    let bounds = model.variables();
    let (lo, hi) = if coefficient > 0. {
        (bounds.upper[column], bounds.lower[column])
    } else {
        (bounds.lower[column], bounds.upper[column])
    };
    let mut lower = if lo.is_finite() {
        add_product(rhs, -coefficient, lo)?
    } else {
        f64::NEG_INFINITY
    };
    let mut upper = if hi.is_finite() {
        add_product(rhs, -coefficient, hi)?
    } else {
        f64::INFINITY
    };
    let remaining: Vec<_> = terms
        .iter()
        .copied()
        .filter(|&(j, _)| j != column)
        .collect();
    if implied_side(&remaining, bounds, lower, true) {
        lower = f64::NEG_INFINITY;
    }
    if implied_side(&remaining, bounds, upper, false) {
        upper = f64::INFINITY;
    }
    if cost_ratio != 0. {
        let new_offset = add_product(*offset, cost_ratio, rhs)?;
        let updates = remaining
            .iter()
            .map(|&(j, a)| add_product(cost[j], -cost_ratio, a).map(|v| (j, v)))
            .collect::<Option<Vec<_>>>()?;
        for (j, value) in updates {
            cost[j] = value;
        }
        *offset = new_offset;
    }
    Some(Singleton {
        row,
        column,
        coefficient,
        rhs,
        cost_ratio,
        lower,
        upper,
    })
}

impl Reduction {
    fn build(model: &Model, budget: &Budget<'_>) -> Result<Option<Self>> {
        let matrix = model.matrix();
        let mut counts = vec![0_u8; model.n()];
        for (&j, &value) in matrix.pattern.indices.iter().zip(&matrix.values) {
            if value != 0. {
                counts[j] = counts[j].saturating_add(1);
            }
        }
        let bounds = model.variables();
        let mut cost = model.objective().to_vec();
        let mut offset = model.objective_offset();
        let mut singletons = Vec::new();
        let mut removed = vec![false; model.n()];
        for i in 0..model.m() {
            if budget.stop().is_some() {
                return Ok(None);
            }
            let rhs = model.rows().lower[i];
            if !rhs.is_finite() || rhs != model.rows().upper[i] {
                continue;
            }
            let terms: Vec<_> = row_terms(model, i).collect();
            if terms.len() < 2 {
                continue;
            }
            let mut choices: Vec<_> = terms
                .iter()
                .copied()
                .filter(|&(j, _)| counts[j] == 1 && bounds.lower[j] != bounds.upper[j])
                .collect();
            choices.sort_by(|&(a, _), &(b, _)| {
                let finite_sides = |j: usize| {
                    u8::from(bounds.lower[j].is_finite()) + u8::from(bounds.upper[j].is_finite())
                };
                finite_sides(a)
                    .cmp(&finite_sides(b))
                    .then_with(|| cost[a].abs().total_cmp(&cost[b].abs()))
            });
            if let Some(step) = choices
                .into_iter()
                .find_map(|pivot| substitute(model, i, &terms, pivot, &mut cost, &mut offset))
            {
                removed[step.column] = true;
                singletons.push(step);
            }
        }
        if singletons.is_empty() {
            return Ok(None);
        }
        let columns: Vec<_> = (0..model.n()).filter(|&j| !removed[j]).collect();
        let mut remap = vec![0; model.n()];
        for (new, &old) in columns.iter().enumerate() {
            remap[old] = new;
        }
        let mut rows = Vec::with_capacity(model.m());
        let mut row_bounds =
            Bounds::new(Vec::with_capacity(model.m()), Vec::with_capacity(model.m()));
        let mut ptr = vec![0];
        let mut indices = Vec::new();
        let mut values = Vec::new();
        let mut steps = singletons.iter().peekable();
        for i in 0..model.m() {
            if budget.stop().is_some() {
                return Ok(None);
            }
            let (lo, hi) = if steps.peek().is_some_and(|step| step.row == i) {
                let step = steps.next().expect("matched singleton row");
                if !step.lower.is_finite() && !step.upper.is_finite() {
                    continue;
                }
                (step.lower, step.upper)
            } else {
                (model.rows().lower[i], model.rows().upper[i])
            };
            for (column, coefficient) in row_terms(model, i) {
                if !removed[column] {
                    indices.push(remap[column]);
                    values.push(coefficient);
                }
            }
            ptr.push(values.len());
            rows.push(i);
            row_bounds.lower.push(lo);
            row_bounds.upper.push(hi);
        }
        let select = |values: &[f64]| columns.iter().map(|&j| values[j]).collect();
        let reduced = Model::new(ModelData {
            sense: model.sense(),
            objective: select(&cost),
            objective_offset: offset,
            variables: Bounds::new(select(&bounds.lower), select(&bounds.upper)),
            kinds: columns.iter().map(|&j| model.kinds()[j]).collect(),
            matrix: CsrMatrix::new(rows.len(), columns.len(), ptr, indices, values),
            rows: row_bounds,
        })?;
        Ok(Some(Self {
            model: reduced,
            columns,
            rows,
            singletons,
        }))
    }

    fn restore(
        &self,
        original: &Model,
        reduced_point: &[f64],
        reduced_duals: &Duals,
    ) -> (Vec<f64>, Duals) {
        let mut point = vec![0.; original.n()];
        let mut duals = Duals {
            row_duals: vec![0.; original.m()],
            reduced_costs: vec![0.; original.n()],
        };
        for (new, &old) in self.columns.iter().enumerate() {
            point[old] = reduced_point[new];
            duals.reduced_costs[old] = reduced_duals.reduced_costs[new];
        }
        for (new, &old) in self.rows.iter().enumerate() {
            duals.row_duals[old] = reduced_duals.row_duals[new];
        }
        for step in &self.singletons {
            let remainder = row_terms(original, step.row)
                .filter(|&(j, _)| j != step.column)
                .fold(step.rhs, |rest, (j, a)| (-a).mul_add(point[j], rest));
            point[step.column] = remainder / step.coefficient;
            let replacement_price = duals.row_duals[step.row];
            duals.row_duals[step.row] = replacement_price + step.cost_ratio;
            duals.reduced_costs[step.column] = -step.coefficient * replacement_price;
        }
        (point, duals)
    }
}

fn remaining(
    settings: &NativeOptions,
    began: Instant,
    iterations: u64,
    nodes: u64,
) -> NativeOptions {
    NativeOptions {
        lp_singleton_columns: false,
        time_limit_seconds: settings
            .time_limit_seconds
            .map(|limit| (limit - began.elapsed().as_secs_f64()).max(0.)),
        iteration_limit: settings
            .iteration_limit
            .map(|limit| limit.saturating_sub(iterations)),
        node_limit: settings.node_limit.map(|limit| limit.saturating_sub(nodes)),
        ..settings.clone()
    }
}

pub(crate) fn solve(
    solver: &NativeSolver,
    model: &Model,
    options: &Options,
    cancel: &CancellationToken,
) -> Result<SolveResult> {
    let began = Instant::now();
    let settings = &solver.settings;
    let budget = Budget {
        start: began,
        settings,
        cancel,
        pivots: 0,
    };
    let reduction = if budget.stop().is_none() && settings.node_limit != Some(0) {
        Reduction::build(model, &budget)?
    } else {
        None
    };
    let conversion = began.elapsed().as_secs_f64();
    let mut child = NativeSolver::new(remaining(settings, began, 0, 0));
    let Some(reduction) = reduction else {
        let mut result = root::solve(&mut child, model, options, None, cancel)?;
        record(&mut result, settings, began, conversion, 0, false);
        return Ok(result);
    };
    let mut trial = root::solve(&mut child, &reduction.model, options, None, cancel)?;
    let checks = Instant::now();
    if trial.status == Status::Optimal {
        if let Some((point, duals)) = trial.candidate.as_deref().zip(trial.duals.as_ref()) {
            let (point, duals) = reduction.restore(model, point, duals);
            if accepted(model, model.variables(), &point, &duals, options, settings) {
                let evaluated = check::evaluate(model, &point, &options.tolerances)?;
                if evaluated.feasible_candidate {
                    let bound =
                        safe_dual_bound_with_bounds(model, model.variables(), &duals.row_duals)?
                            .bound;
                    trial.candidate = Some(point);
                    trial.duals = Some(duals);
                    trial.evaluation = Some(evaluated);
                    trial.best_bound = bound;
                    trial.backend.check_seconds += checks.elapsed().as_secs_f64();
                    record(
                        &mut trial,
                        settings,
                        began,
                        conversion,
                        reduction.singletons.len(),
                        false,
                    );
                    return Ok(trial);
                }
            }
        }
    }
    // Non-optimal reduced outcomes and rejected duals keep the original
    // classification path. Charge the trial to the same limits.
    let postsolve_seconds = checks.elapsed().as_secs_f64();
    let mut child = NativeSolver::new(remaining(settings, began, trial.iterations, trial.nodes));
    let mut result = root::solve(&mut child, model, options, None, cancel)?;
    result.iterations = result.iterations.saturating_add(trial.iterations);
    result.nodes = result.nodes.saturating_add(trial.nodes);
    result.backend.solve_seconds += trial.backend.solve_seconds;
    result.backend.check_seconds += trial.backend.check_seconds + postsolve_seconds;
    result.backend.conversion_seconds += trial.backend.conversion_seconds;
    record(
        &mut result,
        settings,
        began,
        conversion,
        reduction.singletons.len(),
        true,
    );
    Ok(result)
}

fn record(
    result: &mut SolveResult,
    settings: &NativeOptions,
    began: Instant,
    conversion: f64,
    count: usize,
    fallback: bool,
) {
    result.backend.conversion_seconds += conversion;
    result.backend.total_seconds = began.elapsed().as_secs_f64();
    result.backend.time_budget_exceeded = settings
        .time_limit_seconds
        .is_some_and(|limit| result.backend.total_seconds > limit);
    result.backend.effective_options.extend([
        ("lp_singleton_columns".into(), "true".into()),
        ("diagnostics.lp_singleton_columns".into(), count.to_string()),
        (
            "diagnostics.lp_singleton_fallback".into(),
            fallback.to_string(),
        ),
    ]);
}
