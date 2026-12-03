//! Exact column reductions and reconstruction of MIP points.
//! The presolve transformations follow the doubleton and implied-free column
//! rules in HiGHS's HPresolve and HPresolveAggregator (MIT, 68b9b17).
use crate::{Budget, NativeSolver, dyadic::Dy, incumbent, parallel_columns, root};
use lp_ip_craft::{
    Bounds, CancellationToken, CsrMatrix, LpIpSolver, Model, ModelData, Options, Result, Sense,
    SolveResult, WarmStart, check,
};
use std::{collections::BTreeMap, time::Instant};

const MAX_ATTEMPTS: usize = 24;
const MAX_FILL: usize = 10;

struct Equality {
    column: usize,
    intercept: f64,
    terms: Vec<(usize, f64)>,
}

enum Reduction {
    Equality(Equality),
    Merge(parallel_columns::Merge),
}

impl Reduction {
    fn project(&self, point: &mut Vec<f64>) -> Option<Option<f64>> {
        match self {
            Self::Equality(eq) => {
                point.remove(eq.column);
                Some(None)
            }
            Self::Merge(merge) => Some(Some(merge.project(point)?)),
        }
    }

    fn restore(&self, point: &mut Vec<f64>, hint: Option<f64>) -> Option<()> {
        match self {
            Self::Equality(eq) => {
                eq.restore(point);
                Some(())
            }
            Self::Merge(merge) => merge.restore(point, hint),
        }
    }
}

fn exact(value: &Dy) -> Option<f64> {
    let (lo, hi) = value.bracket()?;
    (lo == hi).then_some(lo)
}

pub(crate) fn add_product(value: f64, left: f64, right: f64) -> Option<f64> {
    exact(&Dy::from_f64(value)?.add(&Dy::from_f64(left)?.mul(&Dy::from_f64(right)?)?)?)
}

fn translated(value: f64, coefficient: f64, intercept: f64) -> Option<f64> {
    if value.is_finite() {
        add_product(value, -coefficient, intercept)
    } else {
        Some(value)
    }
}

impl Equality {
    fn restore(&self, point: &mut Vec<f64>) {
        point.insert(self.column, 0.);
        point[self.column] = self
            .terms
            .iter()
            .fold(self.intercept, |value, &(j, c)| c.mul_add(point[j], value));
    }

    fn implied_free(&self, bounds: &Bounds) -> bool {
        let low = self.terms.iter().map(|&(j, c)| {
            (
                c,
                if c > 0. {
                    bounds.lower[j]
                } else {
                    bounds.upper[j]
                },
            )
        });
        let high = self.terms.iter().map(|&(j, c)| {
            (
                c,
                if c > 0. {
                    bounds.upper[j]
                } else {
                    bounds.lower[j]
                },
            )
        });
        incumbent::dot(low, self.intercept).is_some_and(|(l, _)| l >= bounds.lower[self.column])
            && incumbent::dot(high, self.intercept)
                .is_some_and(|(_, u)| u <= bounds.upper[self.column])
    }

    fn transform(&self, model: &Model, equation: usize, implied_free: bool) -> Option<Model> {
        let data = model.data();
        let pivot = self.column;
        let objective_coefficient = data.objective[pivot];
        let objective_offset =
            add_product(data.objective_offset, objective_coefficient, self.intercept)?;
        let mut objective = data.objective.clone();
        for &(j, c) in &self.terms {
            objective[j] = add_product(objective[j], objective_coefficient, c)?;
        }
        objective.remove(pivot);
        let mut variables = data.variables.clone();
        variables.lower.remove(pivot);
        variables.upper.remove(pivot);
        let mut kinds = data.kinds.clone();
        kinds.remove(pivot);

        let matrix = model.matrix();
        let mut ptr = vec![0];
        let mut indices = Vec::new();
        let mut values = Vec::new();
        let mut rows = Bounds::new(Vec::new(), Vec::new());
        let mut append = |row: &[(usize, f64)], lo: f64, hi: f64| {
            for &(j, c) in row {
                if c != 0. {
                    indices.push(j - usize::from(j > pivot));
                    values.push(c);
                }
            }
            ptr.push(values.len());
            rows.lower.push(lo);
            rows.upper.push(hi);
        };
        let mut fill = 0;
        for i in 0..model.m() {
            if i == equation {
                continue;
            }
            let range = matrix.pattern.indptr[i]..matrix.pattern.indptr[i + 1];
            let columns = &matrix.pattern.indices[range.clone()];
            let coefficients = &matrix.values[range];
            let lo = data.rows.lower[i];
            let hi = data.rows.upper[i];
            let mut row: Vec<_> = columns
                .iter()
                .copied()
                .zip(coefficients.iter().copied())
                .filter(|&(j, c)| j != pivot && c != 0.)
                .collect();
            if let Ok(at) = columns.binary_search(&pivot) {
                let c = coefficients[at];
                if c != 0. {
                    let mut merged: BTreeMap<_, _> = row.into_iter().collect();
                    let before = merged.len() + 1;
                    for &(j, b) in &self.terms {
                        let value = add_product(merged.get(&j).copied().unwrap_or(0.), c, b)?;
                        if value == 0. {
                            merged.remove(&j);
                        } else {
                            merged.insert(j, value);
                        }
                    }
                    fill += merged.len().saturating_sub(before);
                    if fill > MAX_FILL {
                        return None;
                    }
                    row = merged.into_iter().collect();
                    append(
                        &row,
                        translated(lo, c, self.intercept)?,
                        translated(hi, c, self.intercept)?,
                    );
                    continue;
                }
            }
            append(&row, lo, hi);
        }
        if !implied_free {
            append(
                &self.terms,
                translated(data.variables.lower[pivot], 1., self.intercept)?,
                translated(data.variables.upper[pivot], 1., self.intercept)?,
            );
        }
        Model::new(ModelData {
            sense: data.sense,
            objective,
            objective_offset,
            variables,
            kinds,
            matrix: CsrMatrix::new(rows.len(), model.n() - 1, ptr, indices, values),
            rows,
        })
        .ok()
    }

    fn from_equation(
        model: &Model,
        row: usize,
        terms: &[(usize, f64)],
        pivot: usize,
    ) -> Option<Self> {
        let (column, c) = terms[pivot];
        let divisor = Dy::from_f64(c)?;
        let quotient = |v| exact(&Dy::from_f64(v)?.div_exact(&divisor)?);
        let intercept = quotient(model.rows().lower[row])?;
        let terms = terms
            .iter()
            .enumerate()
            .filter(|(i, _)| *i != pivot)
            .map(|(_, &(j, v))| Some((j, quotient(-v)?)))
            .collect::<Option<Vec<_>>>()?;
        if model.kinds()[column].is_integral()
            && (intercept.fract() != 0.
                || terms.iter().any(|&(j, c)| {
                    c.fract() != 0.
                        || !model.kinds()[j].is_integral()
                        || c.abs() > 9_007_199_254_740_991.
                }))
        {
            return None;
        }
        Some(Self {
            column,
            intercept,
            terms,
        })
    }
}

fn reduce_equality(model: &Model, budget: &Budget<'_>) -> Option<(Model, Equality, bool)> {
    let matrix = model.matrix();
    let mut incidences = vec![0; model.n()];
    for (&j, &c) in matrix.pattern.indices.iter().zip(&matrix.values) {
        incidences[j] += usize::from(c != 0.);
    }
    let mut examined = 0;
    for i in 0..model.m() {
        if examined >= MAX_ATTEMPTS || budget.stop().is_some() {
            break;
        }
        let l = model.rows().lower[i];
        if !l.is_finite() || l != model.rows().upper[i] {
            continue;
        }
        let range = matrix.pattern.indptr[i]..matrix.pattern.indptr[i + 1];
        let mut terms: Vec<_> = range
            .filter_map(|k| {
                let c = matrix.values[k];
                (c != 0.).then_some((matrix.pattern.indices[k], c))
            })
            .take(7)
            .collect();
        let aggregate = terms.len() > 2;
        if terms.len() < 2
            || terms.len() > 6
            || (aggregate && !budget.settings.equality_aggregation)
            || (!aggregate && !budget.settings.doubleton_presolve)
        {
            continue;
        }
        terms.sort_unstable_by_key(|&(j, _)| (incidences[j], j));
        for pivot in 0..terms.len() {
            let j = terms[pivot].0;
            if incidences[j] > if aggregate { 16 } else { 64 } {
                continue;
            }
            examined += 1;
            let Some(mut rule) = Equality::from_equation(model, i, &terms, pivot) else {
                continue;
            };
            rule.terms.sort_unstable_by_key(|&(j, _)| j);
            let implied_free = rule.implied_free(model.variables());
            if (aggregate && !implied_free) || budget.stop().is_some() {
                continue;
            }
            if let Some(reduced) = rule.transform(model, i, implied_free) {
                return Some((reduced, rule, aggregate));
            }
        }
    }
    None
}

/// Structural separators recognize the original CSR and column kinds.
pub(crate) fn requires_original_layout(settings: &crate::NativeOptions) -> bool {
    settings.packing_root
        || settings.packing_cuts
        || settings.packing_neighborhoods > 0
        || settings.weighted_stock_search
        || settings.integral_slack_reduction
        || settings.balance_chain_cuts != crate::BalanceChainCuts::Off
        || settings.balance_chain_heuristic
        || settings.lot_sizing_cut_rounds > 0
        || settings.block_symmetry_bits > 0
        || settings.choice_order_presolve
        || settings.choice_mass_rounds > 0
        || settings.choice_route_passes > 0
        || settings.choice_pair_depth > 0
        || settings.choice_local_depth > 0
        || settings.choice_route_depth > 0
        || settings.choice_tree_cut_limit > 0
        || settings.ordered_group_cuts
        || settings.group_conflict_cuts
}

pub(crate) fn solve(
    solver: &NativeSolver,
    original: &Model,
    options: &Options,
    start: Option<&WarmStart>,
    cancel: &CancellationToken,
    began: Instant,
) -> Result<SolveResult> {
    let requested = &solver.settings;
    let budget = Budget {
        start: began,
        settings: requested,
        cancel,
        pivots: 0,
    };
    let mut reduced = std::borrow::Cow::Borrowed(original);
    let mut steps = Vec::new();
    let mut aggregate_count = 0;
    let mut merge_count = 0;
    let mut scaled_count = 0;
    let preserve_layout = requires_original_layout(requested);
    if !preserve_layout && !root::needs_finite_bounds(original) {
        for _ in 0..requested.postsolve_reduction_limit {
            if budget.stop().is_some() {
                break;
            }
            if requested.parallel_column_presolve || requested.scaled_parallel_columns {
                if let Some((model, rule)) = parallel_columns::reduce_one(&reduced, &budget) {
                    reduced = std::borrow::Cow::Owned(model);
                    scaled_count += usize::from(rule.scaled());
                    steps.push(Reduction::Merge(rule));
                    merge_count += 1;
                    continue;
                }
            }
            if requested.doubleton_presolve || requested.equality_aggregation {
                if let Some((model, rule, aggregate)) = reduce_equality(&reduced, &budget) {
                    reduced = std::borrow::Cow::Owned(model);
                    steps.push(Reduction::Equality(rule));
                    aggregate_count += usize::from(aggregate);
                    continue;
                }
            }
            break;
        }
    }
    let project = |x: &[f64]| {
        let mut point = x.to_vec();
        let hints = steps
            .iter()
            .map(|step| step.project(&mut point))
            .collect::<Option<Vec<_>>>()?;
        Some((WarmStart::from_primal(point), hints))
    };
    let lift = |x: &mut Vec<f64>, hints: &[Option<f64>]| {
        for (i, step) in steps.iter().enumerate().rev() {
            step.restore(x, hints.get(i).copied().flatten())?;
        }
        Some(())
    };
    let spent = |nodes: u64, pivots: u64| {
        let mut settings = requested.clone();
        settings.doubleton_presolve = false;
        settings.equality_aggregation = false;
        settings.parallel_column_presolve = false;
        settings.scaled_parallel_columns = false;
        settings.node_limit = settings.node_limit.map(|n| n.saturating_sub(nodes));
        settings.iteration_limit = settings.iteration_limit.map(|n| n.saturating_sub(pivots));
        settings.time_limit_seconds = settings
            .time_limit_seconds
            .map(|t| (t - began.elapsed().as_secs_f64()).max(0.));
        settings
    };
    let prep = began.elapsed().as_secs_f64();
    let projected = start.and_then(|s| project(&s.primal));
    let mut fallback = false;
    if let Some(original_start) = start {
        let original_evaluation =
            check::evaluate(original, &original_start.primal, &options.tolerances)?;
        if original_evaluation.feasible_candidate {
            if let Some((projected_start, hints)) = &projected {
                let mut restored = projected_start.primal.clone();
                fallback = lift(&mut restored, hints).is_none()
                    || restored != original_start.primal
                    || !check::evaluate(&reduced, &projected_start.primal, &options.tolerances)?
                        .feasible_candidate;
            } else {
                fallback = true;
            }
        }
    }
    let mut result = if fallback || steps.is_empty() {
        NativeSolver::new(spent(0, 0)).solve(original, options, start, cancel)?
    } else {
        let projected_start = projected.as_ref().map(|(point, _)| point);
        let hints = projected
            .as_ref()
            .map_or(&[][..], |(_, hints)| hints.as_slice());
        let mut solved =
            NativeSolver::new(spent(0, 0)).solve(&reduced, options, projected_start, cancel)?;
        if let Some(point) = &mut solved.candidate {
            let verified = (lift(point, hints).is_some() && point.iter().all(|x| x.is_finite()))
                .then(|| check::evaluate(original, point, &options.tolerances))
                .transpose()?;
            if let Some(evaluation) = verified.filter(|e| e.feasible_candidate) {
                let before = solved
                    .evaluation
                    .as_ref()
                    .map_or(evaluation.objective, |e| e.objective);
                fallback = (before - evaluation.objective).abs()
                    > options.tolerances.feasibility * (1. + evaluation.objective.abs());
                solved.best_bound = solved.best_bound.map(|b| match original.sense() {
                    Sense::Minimize => b.min(evaluation.objective),
                    Sense::Maximize => b.max(evaluation.objective),
                });
                solved.evaluation = Some(evaluation);
            } else {
                fallback = true;
            }
        }
        if fallback {
            let mut retry = NativeSolver::new(spent(solved.nodes, solved.iterations))
                .solve(original, options, start, cancel)?;
            retry.nodes = retry.nodes.saturating_add(solved.nodes);
            retry.iterations = retry.iterations.saturating_add(solved.iterations);
            retry.backend.conversion_seconds += solved.backend.conversion_seconds;
            retry.backend.solve_seconds += solved.backend.solve_seconds;
            retry.backend.check_seconds += solved.backend.check_seconds;
            retry
        } else {
            solved
        }
    };
    result.backend.conversion_seconds += prep;
    result.backend.total_seconds = began.elapsed().as_secs_f64();
    result.backend.time_budget_exceeded = requested
        .time_limit_seconds
        .is_some_and(|cap| result.backend.total_seconds > cap);
    result.backend.effective_options.extend([
        (
            "doubleton_presolve".into(),
            requested.doubleton_presolve.to_string(),
        ),
        (
            "equality_aggregation".into(),
            requested.equality_aggregation.to_string(),
        ),
        (
            "diagnostics.doubletons".into(),
            (steps.len() - aggregate_count - merge_count).to_string(),
        ),
        (
            "diagnostics.aggregations".into(),
            aggregate_count.to_string(),
        ),
        (
            "diagnostics.postsolve_fallback".into(),
            fallback.to_string(),
        ),
        (
            "diagnostics.postsolve_preserved_layout".into(),
            preserve_layout.to_string(),
        ),
    ]);
    if requested.parallel_column_presolve || requested.scaled_parallel_columns {
        result.backend.effective_options.extend([
            ("parallel_column_presolve".into(), "true".into()),
            (
                "diagnostics.parallel_columns_merged".into(),
                merge_count.to_string(),
            ),
        ]);
    }
    if requested.scaled_parallel_columns {
        result.backend.effective_options.extend([
            ("scaled_parallel_columns".into(), "true".into()),
            (
                "diagnostics.parallel_columns_scaled".into(),
                scaled_count.to_string(),
            ),
        ]);
    }
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;
    use lp_ip_craft::{Status, VariableKind};

    #[test]
    fn parallel_column_presolve_preserves_a_checked_warm_split() {
        let m = Model::new(ModelData {
            sense: Sense::Maximize,
            objective: vec![3., 3.],
            objective_offset: 0.,
            variables: Bounds::new(vec![0.; 2], vec![1.; 2]),
            kinds: vec![VariableKind::Binary; 2],
            matrix: CsrMatrix::from_dense(1, 2, &[2., 2.]).unwrap(),
            rows: Bounds::new(vec![f64::NEG_INFINITY], vec![3.]),
        })
        .unwrap();
        let start = WarmStart::from_primal(vec![0., 1.]);
        let r = NativeSolver::new(crate::NativeOptions {
            parallel_column_presolve: true,
            decompose: false,
            ..Default::default()
        })
        .solve(
            &m,
            &Options::default(),
            Some(&start),
            &CancellationToken::default(),
        )
        .unwrap();
        assert_eq!(r.status, Status::Optimal);
        assert_eq!(r.candidate.as_deref(), Some(&[0., 1.][..]));
        assert_eq!(r.evaluation.unwrap().objective, 3.);
        assert!(
            r.backend
                .effective_options
                .iter()
                .any(|(k, v)| k == "diagnostics.parallel_columns_merged" && v == "1")
        );
    }

    #[test]
    fn reconstructs_doubleton_and_aggregation_points_in_original_coordinates() {
        for width in [2, 3] {
            let model = Model::new(ModelData {
                sense: Sense::Maximize,
                objective: vec![2., 1., 3.],
                objective_offset: 5.,
                kinds: vec![
                    VariableKind::Continuous,
                    VariableKind::Binary,
                    VariableKind::Binary,
                ],
                variables: Bounds::new(vec![0.; 3], vec![8., 1., 1.]),
                matrix: CsrMatrix::from_dense(1, 3, &[1., 2., if width == 2 { 0. } else { 3. }])
                    .unwrap(),
                rows: Bounds::new(vec![6.], vec![6.]),
            })
            .unwrap();
            let settings = crate::NativeOptions {
                doubleton_presolve: width == 2,
                equality_aggregation: width > 2,
                ..Default::default()
            };
            let warm = WarmStart::from_primal(vec![6., 0., 0.]);
            let result = NativeSolver::new(settings)
                .solve(
                    &model,
                    &Options::default(),
                    Some(&warm),
                    &CancellationToken::default(),
                )
                .unwrap();
            assert_eq!(result.status, Status::Optimal);
            assert_eq!(
                result.candidate.as_deref(),
                Some(if width == 2 {
                    &[6., 0., 1.][..]
                } else {
                    &[6., 0., 0.][..]
                })
            );
            assert_eq!(
                result.evaluation.unwrap().objective,
                if width == 2 { 20. } else { 17. }
            );
            let metric = if width == 2 {
                "diagnostics.doubletons"
            } else {
                "diagnostics.aggregations"
            };
            assert!(
                result
                    .backend
                    .effective_options
                    .contains(&(metric.into(), "1".into()))
            );
        }
    }
    #[test]
    fn longer_postsolve_stack_restores_the_original_optimum_and_start() {
        const ROWS: usize = 16;
        const COLS: usize = ROWS + 1;
        let mut matrix = vec![0.; ROWS * COLS];
        for i in 0..ROWS {
            matrix[i * COLS + i] = 1.;
            matrix[i * COLS + ROWS] = 1.;
        }
        let mut kinds = vec![VariableKind::Continuous; COLS];
        kinds[ROWS] = VariableKind::Binary;
        let mut objective = vec![1.; COLS];
        objective[ROWS] = 0.;
        let model = Model::new(ModelData {
            sense: Sense::Minimize,
            objective,
            objective_offset: 0.,
            variables: Bounds::new(vec![0.; COLS], vec![1.; COLS]),
            kinds,
            matrix: CsrMatrix::from_dense(ROWS, COLS, &matrix).unwrap(),
            rows: Bounds::new(vec![1.; ROWS], vec![1.; ROWS]),
        })
        .unwrap();
        let mut start = vec![1.; COLS];
        start[ROWS] = 0.;
        let start = WarmStart::from_primal(start);
        let options = Options::default();
        let cancel = CancellationToken::default();
        for (limit, reductions) in [(0, 0), (8, 8), (32, ROWS)] {
            let mut solver = NativeSolver::new(crate::NativeOptions {
                decompose: false,
                doubleton_presolve: true,
                postsolve_reduction_limit: limit,
                ..Default::default()
            });
            let result = solver
                .solve(&model, &options, Some(&start), &cancel)
                .unwrap();
            assert_eq!(result.status, Status::Optimal);
            let candidate = result.candidate.unwrap();
            assert_eq!(candidate.len(), COLS);
            let checked = check::evaluate(&model, &candidate, &options.tolerances).unwrap();
            assert!(checked.feasible_candidate);
            assert_eq!(checked.objective, 0.);
            assert!(
                result
                    .backend
                    .effective_options
                    .iter()
                    .any(|(key, value)| key == "diagnostics.doubletons"
                        && value == &reductions.to_string())
            );
        }
    }
}
