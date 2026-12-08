//! Exact column reductions and reconstruction of MIP points.
//! The presolve transformations follow the doubleton and implied-free column
//! rules in HiGHS's HPresolve and HPresolveAggregator (MIT, 68b9b17).
use crate::{
    Budget, IncumbentPolicy, NativeSolver, Stage3Presolve, dyadic::Dy, incumbent, parallel_columns,
    parallel_rows, presolve, root, rootcuts,
};
use lp_ip_craft::{
    Bounds, CancellationToken, CsrMatrix, Model, ModelData, Options, Result, Sense, SolveResult,
    WarmStart, check,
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
    Compact(Compaction),
    Equality(Equality),
    Merge(parallel_columns::Merge),
}

#[derive(Clone, Copy)]
enum Column {
    Retained(usize),
    Alias(usize, bool),
    Fixed(f64),
}

#[derive(Clone, Copy)]
struct Alias {
    parent: usize,
    child: usize,
    complement: bool,
}

struct Compaction {
    columns: Vec<Column>,
    retained: usize,
}

impl Compaction {
    fn project(&self, point: &mut Vec<f64>) {
        *point = self
            .columns
            .iter()
            .zip(point.iter())
            .filter_map(|(column, &value)| matches!(column, Column::Retained(_)).then_some(value))
            .collect();
    }

    fn restore(&self, point: &mut Vec<f64>) -> Option<()> {
        if point.len() != self.retained {
            return None;
        }
        *point = self
            .columns
            .iter()
            .map(|column| match *column {
                Column::Retained(index) | Column::Alias(index, false) => point[index],
                Column::Alias(index, true) => 1. - point[index],
                Column::Fixed(value) => value,
            })
            .collect();
        Some(())
    }
}

impl Reduction {
    fn project(&self, point: &mut Vec<f64>) -> Option<Option<f64>> {
        match self {
            Self::Compact(map) => {
                map.project(point);
                Some(None)
            }
            Self::Equality(eq) => {
                point.remove(eq.column);
                Some(None)
            }
            Self::Merge(merge) => Some(Some(merge.project(point)?)),
        }
    }

    fn restore(&self, point: &mut Vec<f64>, hint: Option<f64>) -> Option<()> {
        match self {
            Self::Compact(map) => map.restore(point),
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

/// Fold fixed columns and certified binary substitutions in one CSR pass.
/// All combined coefficients, shifts and the objective constant are checked
/// before publishing the new model and its inverse map.
fn compact_columns(
    model: &Model,
    aliases: &[Alias],
    fold_fixed: bool,
    budget: &Budget<'_>,
) -> Option<(Model, Compaction, usize)> {
    let mut parents = vec![None; model.n()];
    for &Alias { parent, child, .. } in aliases {
        if parents[child].replace(parent).is_some() {
            return None;
        }
    }
    let last = (0..model.n()).find(|&j| parents[j].is_none())?;
    let fixed = |j: usize| {
        let l = model.variables().lower[j];
        let u = model.variables().upper[j];
        let integral = !model.kinds()[j].is_integral() || l.fract() == 0.;
        (fold_fixed && l.is_finite() && l == u && integral).then_some(l)
    };
    let retain_one = !(0..model.n()).any(|j| parents[j].is_none() && fixed(j).is_none());
    let mut objective = Vec::new();
    let mut variables = Bounds::new(Vec::new(), Vec::new());
    let mut kinds = Vec::new();
    let mut offset = Dy::from_f64(model.objective_offset())?;
    let mut columns = Vec::with_capacity(model.n());
    let mut fixed_count = 0;
    for (j, parent) in parents.iter().enumerate() {
        if parent.is_some() {
            // Alias targets are resolved once their retained indices are known.
            columns.push(Column::Alias(0, false));
        } else if let Some(value) = fixed(j).filter(|_| !retain_one || j != last) {
            let cost = model.objective()[j];
            if cost != 0. && value != 0. {
                offset = offset.add(&Dy::from_f64(cost)?.mul(&Dy::from_f64(value)?)?)?;
            }
            columns.push(Column::Fixed(value));
            fixed_count += 1;
        } else {
            columns.push(Column::Retained(objective.len()));
            objective.push(model.objective()[j]);
            variables.lower.push(model.variables().lower[j]);
            variables.upper.push(model.variables().upper[j]);
            kinds.push(model.kinds()[j]);
        }
    }
    if objective.len() == model.n() {
        return None;
    }
    for &Alias {
        parent,
        child,
        complement,
    } in aliases
    {
        let Column::Retained(index) = columns[parent] else {
            return None;
        };
        columns[child] = Column::Alias(index, complement);
        let cost = model.objective()[child];
        if complement && cost != 0. {
            offset = offset.add(&Dy::from_f64(cost)?)?;
        }
        objective[index] = add_product(objective[index], cost, if complement { -1. } else { 1. })?;
    }
    let matrix = model.matrix();
    let mut rows = Bounds::new(Vec::new(), Vec::new());
    let mut indptr = vec![0];
    let mut indices = Vec::new();
    let mut values = Vec::new();
    let mut terms = BTreeMap::<usize, Dy>::new();
    for i in 0..model.m() {
        if budget.stop().is_some() {
            return None;
        }
        let (lo, hi) = (model.rows().lower[i], model.rows().upper[i]);
        if !lo.is_finite() && !hi.is_finite() {
            continue;
        }
        let mut shift = Dy::zero();
        let range = matrix.pattern.indptr[i]..matrix.pattern.indptr[i + 1];
        #[cfg(feature = "work-budget")]
        if !crate::work_budget::charge(crate::WorkKind::Propagation, 1 + range.len() as u64) {
            return None;
        }
        for k in range {
            let j = matrix.pattern.indices[k];
            let a = matrix.values[k];
            if a == 0. {
                continue;
            }
            match columns[j] {
                Column::Fixed(value) if value != 0. => {
                    shift = shift.add(&Dy::from_f64(a)?.mul(&Dy::from_f64(value)?)?)?;
                }
                Column::Fixed(_) => {}
                Column::Retained(index) | Column::Alias(index, false) => {
                    let entry = terms.entry(index).or_insert_with(Dy::zero);
                    *entry = entry.add(&Dy::from_f64(a)?)?;
                }
                Column::Alias(index, true) => {
                    let a = Dy::from_f64(a)?;
                    shift = shift.add(&a)?;
                    let entry = terms.entry(index).or_insert_with(Dy::zero);
                    *entry = entry.sub(&a)?;
                }
            }
        }
        let translate = |side: f64| {
            if side.is_finite() && !shift.is_zero() {
                exact(&Dy::from_f64(side)?.sub(&shift)?)
            } else {
                Some(side)
            }
        };
        let (lo, hi) = (translate(lo)?, translate(hi)?);
        for (index, a) in std::mem::take(&mut terms) {
            if !a.is_zero() {
                indices.push(index);
                values.push(exact(&a)?);
            }
        }
        if indptr.last() == Some(&values.len()) && lo <= 0. && hi >= 0. {
            continue;
        }
        indptr.push(values.len());
        rows.lower.push(lo);
        rows.upper.push(hi);
    }
    let retained = objective.len();
    let compacted = Model::new(ModelData {
        sense: model.sense(),
        objective,
        objective_offset: exact(&offset)?,
        variables,
        kinds,
        matrix: CsrMatrix::new(rows.len(), retained, indptr, indices, values),
        rows,
    })
    .ok()?;
    Some((compacted, Compaction { columns, retained }, fixed_count))
}

/// Group exact binary equalities around one retained column per component.
/// Opposite parity on two paths leaves the original model for the solver.
fn binary_aliases(model: &Model, budget: &Budget<'_>) -> Option<Vec<Alias>> {
    let matrix = model.matrix();
    let mut edges = vec![Vec::new(); model.n()];
    let binary = |j: usize| {
        model.kinds()[j].is_integral()
            && model.variables().lower[j] == 0.
            && model.variables().upper[j] == 1.
    };
    for i in 0..model.m() {
        if budget.stop().is_some() {
            return None;
        }
        let l = model.rows().lower[i];
        let row = matrix.pattern.indptr[i]..matrix.pattern.indptr[i + 1];
        if l != model.rows().upper[i] || row.len() != 2 {
            continue;
        }
        let j = matrix.pattern.indices[row.start];
        let k = matrix.pattern.indices[row.start + 1];
        let a = matrix.values[row.start];
        let b = matrix.values[row.start + 1];
        if a.abs() != 1. || !binary(j) || !binary(k) {
            continue;
        }
        let complement = match (a * b, a * l) {
            (-1., 0.) => false,
            (1., 1.) => true,
            _ => continue,
        };
        edges[j].push((k, complement));
        edges[k].push((j, complement));
    }

    let mut parity = vec![None; model.n()];
    let mut aliases = Vec::new();
    let mut pending = Vec::new();
    for parent in 0..model.n() {
        if edges[parent].is_empty() || parity[parent].is_some() {
            continue;
        }
        parity[parent] = Some(false);
        pending.push((parent, false));
        while let Some((j, from_parent)) = pending.pop() {
            if budget.stop().is_some() {
                return None;
            }
            for &(child, edge) in &edges[j] {
                let complement = from_parent ^ edge;
                match parity[child] {
                    Some(seen) if seen != complement => return None,
                    Some(_) => (),
                    None => {
                        parity[child] = Some(complement);
                        pending.push((child, complement));
                        aliases.push(Alias {
                            parent,
                            child,
                            complement,
                        });
                    }
                }
            }
        }
    }
    Some(aliases)
}

struct FoldedBinaryColumns {
    model: Model,
    lift: [Compaction; 2],
    fixed: usize,
    aliases: usize,
    merged: u64,
}

fn fold_binary_columns(
    original: &Model,
    budget: &Budget<'_>,
) -> Result<Option<FoldedBinaryColumns>> {
    let singleton = if budget.settings.singleton_presolve {
        root::singleton_model(original)?
    } else {
        None
    };
    let bounded = singleton.as_ref().unwrap_or(original);
    let Some((mut folded, fixed_map, fixed)) = compact_columns(bounded, &[], true, budget) else {
        return Ok(None);
    };
    let active = presolve::active_rows(&folded, folded.variables(), true);
    if active.iter().any(|&keep| !keep) {
        folded = rootcuts::retain_rows(&folded, &active)?;
    }
    let merged = parallel_rows::merge(&mut folded, budget)?;
    let Some(aliases) = binary_aliases(&folded, budget).filter(|aliases| !aliases.is_empty())
    else {
        return Ok(None);
    };
    let Some((model, alias_map, _)) = compact_columns(&folded, &aliases, false, budget) else {
        return Ok(None);
    };
    Ok(Some(FoldedBinaryColumns {
        model,
        lift: [fixed_map, alias_map],
        fixed,
        aliases: aliases.len(),
        merged,
    }))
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
    let mut equality_count = 0;
    let mut merge_count = 0;
    let mut scaled_count = 0;
    let mut fixed_count = 0;
    let mut alias_count = 0;
    let mut folded_binary = None;
    let preserve_layout = requires_original_layout(requested);
    if requested.effective_stage3_presolve() == Stage3Presolve::Full
        && requested.incumbent_policy == IncumbentPolicy::Certified
        && !preserve_layout
        && budget.stop().is_none()
    {
        if let Some(compacted) = fold_binary_columns(original, &budget)? {
            fixed_count = compacted.fixed;
            folded_binary = Some((
                compacted.aliases,
                compacted.merged,
                compacted.model.m(),
                compacted.model.n(),
                compacted.model.nnz(),
            ));
            reduced = std::borrow::Cow::Owned(compacted.model);
            steps.extend(compacted.lift.into_iter().map(Reduction::Compact));
        }
    }
    if requested.effective_stage3_presolve().fold() && original.is_mip() && !preserve_layout {
        let aliases = crate::gate_reduction::pairs(&reduced, &options.tolerances, &budget)
            .into_iter()
            .map(|(parent, child)| Alias {
                parent,
                child,
                complement: false,
            })
            .collect::<Vec<_>>();
        // Numerical cutoff adoption requires a check in original coordinates.
        // In-place row folding preserves those coordinates when only fixed
        // columns can be removed, so it can retain the requested policy.
        let fixed_only_allowed = requested.incumbent_policy != crate::IncumbentPolicy::Numerical;
        let compacted = (!aliases.is_empty())
            .then(|| {
                compact_columns(&reduced, &aliases, true, &budget)
                    .or_else(|| compact_columns(&reduced, &aliases, false, &budget))
            })
            .flatten()
            .or_else(|| {
                fixed_only_allowed
                    .then(|| compact_columns(&reduced, &[], true, &budget))
                    .flatten()
            });
        if let Some((model, map, fixed)) = compacted {
            fixed_count += fixed;
            alias_count = reduced.n() - model.n() - fixed;
            #[cfg(feature = "decision-capture")]
            {
                use crate::decision_capture::{hex, model_record, write_to};
                model_record("LPIP_STAGE3_FILE", "column_compaction_model", &model);
                write_to("LPIP_STAGE3_FILE", || {
                    let mapping = map
                        .columns
                        .iter()
                        .map(|entry| match *entry {
                            Column::Retained(j) => format!("{{\"retained\":{j}}}"),
                            Column::Alias(j, inverted) => {
                                debug_assert!(!inverted);
                                format!("{{\"alias\":{j}}}")
                            }
                            Column::Fixed(v) => format!("{{\"fixed\":{}}}", hex(v)),
                        })
                        .collect::<Vec<_>>()
                        .join(",");
                    format!("{{\"kind\":\"column_compaction\",\"mapping\":[{mapping}]}}")
                });
            }
            reduced = std::borrow::Cow::Owned(model);
            steps.push(Reduction::Compact(map));
        }
    }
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
                    equality_count += 1;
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
        settings.boolean_feasibility = false;
        settings.node_limit = settings.node_limit.map(|n| n.saturating_sub(nodes));
        settings.iteration_limit = settings.iteration_limit.map(|n| n.saturating_sub(pivots));
        settings.time_limit_seconds = settings
            .time_limit_seconds
            .map(|t| (t - began.elapsed().as_secs_f64()).max(0.));
        settings
    };
    let try_boolean = requested.boolean_feasibility
        && start.is_none()
        && !preserve_layout
        && !requested.root_only
        && requested.node_limit != Some(0)
        && options.threads == 1
        && requested.tree_threads == 1
        && budget.stop().is_none();
    let mut trial = None;
    if try_boolean {
        // An internal start would otherwise bypass the cold structural paths.
        // Keep their proof or bound when the model matches one of them.
        let mut subset_bound = None;
        let structural = root::cold_structural_solve(
            &reduced,
            options,
            &budget,
            steps.is_empty(),
            &mut subset_bound,
        )?;
        if structural.is_none() && subset_bound.is_none() {
            trial = Some(crate::boolean_feasibility::find(&reduced, &budget));
        } else if steps.is_empty() {
            if let Some(result) = structural {
                return Ok(result);
            }
        }
    }
    let generated = trial.as_mut().and_then(|trial| {
        let mut point = trial.point.take()?;
        if lift(&mut point, &[]).is_none()
            || incumbent::upper(original, &point).is_none()
            || !check::evaluate(original, &point, &options.tolerances)
                .is_ok_and(|value| value.feasible_candidate)
            || budget.stop().is_some()
        {
            trial.outcome = "rejected";
            return None;
        }
        trial.outcome = "accepted";
        Some(WarmStart::from_primal(point))
    });
    let start = start.or(generated.as_ref());
    let prep = began.elapsed().as_secs_f64();
    let projected = start.and_then(|s| project(&s.primal));
    let mut fallback = false;
    if let Some(original_start) = start {
        let original_evaluation =
            check::evaluate(original, &original_start.primal, &options.tolerances)?;
        if original_evaluation.feasible_candidate {
            if let Some((projected_start, hints)) = &projected {
                let mut restored = projected_start.primal.clone();
                let restored_ok = lift(&mut restored, hints).is_some()
                    && (restored == original_start.primal
                        || (alias_count > 0
                            && folded_binary.is_none()
                            && equality_count == 0
                            && merge_count == 0
                            && check::evaluate(original, &restored, &options.tolerances)
                                .is_ok_and(|e| {
                                    e.feasible_candidate
                                        && e.objective == original_evaluation.objective
                                })));
                fallback = !restored_ok
                    || !check::evaluate(&reduced, &projected_start.primal, &options.tolerances)?
                        .feasible_candidate;
            } else {
                fallback = true;
            }
        }
    }
    let mut result = if fallback || steps.is_empty() {
        NativeSolver::new(spent(0, 0))
            .solve_with_column_postsolve(original, options, start, cancel, false)?
    } else {
        let projected_start = projected.as_ref().map(|(point, _)| point);
        let hints = projected
            .as_ref()
            .map_or(&[][..], |(_, hints)| hints.as_slice());
        // This child cannot check a candidate in original columns before
        // adoption: lifting is performed only after its search returns.
        let mut child = spent(0, 0);
        child.stage6_primal_portfolio = false;
        let certified_fallback = child.incumbent_policy == crate::IncumbentPolicy::Numerical;
        child.incumbent_policy = crate::IncumbentPolicy::Certified;
        let mut solved = NativeSolver::new(child).solve_with_column_postsolve(
            &reduced,
            options,
            projected_start,
            cancel,
            false,
        )?;
        if let Some(point) = &mut solved.candidate {
            let verified = (lift(point, hints).is_some() && point.iter().all(|x| x.is_finite()))
                .then(|| check::evaluate(original, point, &options.tolerances))
                .transpose()?;
            if let Some(evaluation) = verified.filter(|e| e.feasible_candidate) {
                let before = solved
                    .evaluation
                    .as_ref()
                    .map_or(evaluation.objective, |e| e.objective);
                let margin = crate::cutoff_policy::objective_margin(original, options);
                let rounding = root::up(evaluation.objective) - evaluation.objective;
                fallback = (before - evaluation.objective).abs() > margin + rounding
                    || (solved.status == lp_ip_craft::Status::Optimal
                        && crate::parallel_rows::weak_equality_residual(
                            original,
                            point,
                            options.tolerances.feasibility,
                        ));
                solved.best_bound = solved.best_bound.map(|b| match original.sense() {
                    Sense::Minimize => b.min(evaluation.objective),
                    Sense::Maximize => b.max(evaluation.objective),
                });
                solved.evaluation = Some(evaluation);
            } else {
                fallback = true;
            }
        }
        if original.is_mip() {
            solved.duals = None;
        }
        if fallback {
            let mut retry = NativeSolver::new(spent(solved.nodes, solved.iterations))
                .solve_with_column_postsolve(original, options, start, cancel, false)?;
            retry.nodes = retry.nodes.saturating_add(solved.nodes);
            retry.iterations = retry.iterations.saturating_add(solved.iterations);
            retry.backend.conversion_seconds += solved.backend.conversion_seconds;
            retry.backend.solve_seconds += solved.backend.solve_seconds;
            retry.backend.check_seconds += solved.backend.check_seconds;
            retry
        } else {
            if certified_fallback {
                solved.backend.effective_options.extend([
                    (
                        "diagnostics.incumbent.requested_policy".into(),
                        "numerical".into(),
                    ),
                    (
                        "diagnostics.incumbent.policy_fallback".into(),
                        "column_postsolve".into(),
                    ),
                ]);
            }
            solved
        }
    };
    result.backend.conversion_seconds += prep;
    if generated.is_some() {
        result.backend.start_status = lp_ip_craft::StartStatus::NotProvided;
    }
    if requested.boolean_feasibility {
        result
            .backend
            .effective_options
            .retain(|(key, _)| key != "boolean_feasibility");
        result
            .backend
            .effective_options
            .push(("boolean_feasibility".into(), "true".into()));
    }
    if let Some(trial) = trial {
        result.backend.effective_options.extend([
            (
                "diagnostics.boolean_feasibility.outcome".into(),
                trial.outcome.into(),
            ),
            (
                "diagnostics.boolean_feasibility.clauses".into(),
                trial.clauses.to_string(),
            ),
            (
                "diagnostics.boolean_feasibility.decisions".into(),
                trial.decisions.to_string(),
            ),
            (
                "diagnostics.boolean_feasibility.conflicts".into(),
                trial.conflicts.to_string(),
            ),
            (
                "diagnostics.boolean_feasibility.work".into(),
                trial.work.to_string(),
            ),
            (
                "diagnostics.boolean_feasibility.seconds".into(),
                trial.seconds.to_string(),
            ),
        ]);
    }
    if requested.stage6_primal_portfolio && !steps.is_empty() && !fallback {
        result.backend.effective_options.push((
            "diagnostics.stage6_rens.skip".into(),
            "column_postsolve".into(),
        ));
    }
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
            (equality_count - aggregate_count).to_string(),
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
    if requested.effective_stage3_presolve().fold() {
        result.backend.effective_options.extend([
            (
                "diagnostics.stage3_fixed_columns_removed".into(),
                fixed_count.to_string(),
            ),
            (
                "diagnostics.stage3_gate_columns_aliased".into(),
                alias_count.to_string(),
            ),
        ]);
    }
    if let Some((aliases, merged, rows, columns, entries)) = folded_binary {
        result.backend.effective_options.extend([
            (
                "diagnostics.stage3_folded_binary_columns_removed".into(),
                aliases.to_string(),
            ),
            (
                "diagnostics.stage3_folded_parallel_rows_merged".into(),
                merged.to_string(),
            ),
            (
                "diagnostics.stage3_folded_binary_dimensions".into(),
                format!("[{rows},{columns},{entries}]"),
            ),
        ]);
    }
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
    use lp_ip_craft::{LpIpSolver, Status, VariableKind};

    #[test]
    fn folded_rows_expose_equal_and_complementary_binary_columns() {
        let settings = crate::NativeOptions {
            stage3_presolve: Stage3Presolve::Full,
            boolean_feasibility: true,
            decompose: false,
            ..Default::default()
        };
        let options = Options::default();
        for (sense, expected, objective) in [
            (Sense::Minimize, vec![1., 1., 0., 0.], 5.25),
            (Sense::Maximize, vec![0., 0., 1., 0.], 7.25),
        ] {
            // With z=0, the first pair implies x=y and the second y+w=1.
            let model = Model::new(ModelData {
                sense,
                objective: vec![2., 3., 7., 5.],
                objective_offset: 0.25,
                variables: Bounds::new(vec![0.; 4], vec![1.; 4]),
                kinds: vec![VariableKind::Binary; 4],
                matrix: CsrMatrix::from_dense(
                    5,
                    4,
                    &[
                        -1., 1., 0., 1., 1., -1., 0., 1., 0., 1., 1., 1., 0., -1., -1., 1., 0., 0.,
                        0., 1.,
                    ],
                )
                .unwrap(),
                rows: Bounds::new(
                    vec![0., 0., 1., -1., 0.],
                    vec![
                        f64::INFINITY,
                        f64::INFINITY,
                        f64::INFINITY,
                        f64::INFINITY,
                        0.,
                    ],
                ),
            })
            .unwrap();
            let start = WarmStart::from_primal(expected.clone());
            for start in [None, Some(&start)] {
                let result = NativeSolver::new(settings.clone())
                    .solve(&model, &options, start, &CancellationToken::default())
                    .unwrap();
                assert_eq!(result.status, Status::Optimal);
                assert_eq!(result.candidate.as_ref(), Some(&expected));
                assert!((result.best_bound.unwrap() - objective).abs() < 1e-12);
                let point = result.candidate.as_ref().unwrap();
                let audit = check::evaluate(&model, point, &options.tolerances).unwrap();
                assert!(audit.feasible_candidate);
                assert_eq!(audit.objective, objective);
                assert!(result.backend.effective_options.iter().any(|(key, value)| {
                    key == "diagnostics.stage3_folded_binary_columns_removed" && value == "2"
                }));
                assert_eq!(
                    result
                        .backend
                        .effective_options
                        .iter()
                        .find(|(key, _)| key == "diagnostics.boolean_feasibility.outcome")
                        .map(|(_, value)| value.as_str()),
                    start.is_none().then_some("accepted")
                );
            }
        }
    }

    #[test]
    fn compacted_fixed_columns_restore_original_points_and_objectives() {
        let settings = crate::NativeOptions {
            stage3_presolve: crate::Stage3Presolve::Fold,
            decompose: false,
            ..Default::default()
        };
        let options = Options::default();
        for (sense, candidate, objective) in [
            (Sense::Minimize, vec![1., 2., 0.], 11.),
            (Sense::Maximize, vec![1., 2., 3.], 14.),
        ] {
            let model = Model::new(ModelData {
                sense,
                objective: vec![0., 2., 1.],
                objective_offset: 7.,
                variables: Bounds::new(vec![1., 2., 0.], vec![1., 2., f64::INFINITY]),
                kinds: vec![
                    VariableKind::Binary,
                    VariableKind::Integer,
                    VariableKind::Integer,
                ],
                matrix: CsrMatrix::from_dense(2, 3, &[1., 0., 0., -1., 2., 1.]).unwrap(),
                rows: Bounds::new(vec![1., f64::NEG_INFINITY], vec![1., 6.]),
            })
            .unwrap();
            let solved = NativeSolver::new(settings.clone())
                .solve(&model, &options, None, &CancellationToken::default())
                .unwrap();
            assert_eq!(solved.status, Status::Optimal);
            assert_eq!(solved.candidate.as_ref(), Some(&candidate));
            let bound = solved.best_bound.unwrap();
            assert!((bound - objective).abs() < 1e-12);
            assert!(match sense {
                Sense::Minimize => bound <= objective,
                Sense::Maximize => bound >= objective,
            });
            assert_eq!(
                check::evaluate(&model, &candidate, &options.tolerances)
                    .unwrap()
                    .objective,
                objective
            );
            assert!(
                solved
                    .backend
                    .effective_options
                    .iter()
                    .any(|(k, v)| k == "diagnostics.stage3_fixed_columns_removed" && v == "2")
            );
            assert!(
                solved
                    .backend
                    .effective_options
                    .iter()
                    .any(|(k, v)| k == "diagnostics.postsolve_fallback" && v == "false")
            );
        }
    }

    #[test]
    fn fixed_rows_fold_at_original_width_under_numerical_incumbents() {
        let model = Model::new(ModelData {
            sense: Sense::Minimize,
            objective: vec![1., 1., 4.],
            objective_offset: 7.,
            variables: Bounds::new(vec![0., 0., 1.], vec![1., 1., 1.]),
            kinds: vec![VariableKind::Binary; 3],
            matrix: CsrMatrix::from_dense(1, 3, &[1., 1., 3.]).unwrap(),
            rows: Bounds::new(vec![4.], vec![f64::INFINITY]),
        })
        .unwrap();
        let options = Options::default();
        let solved = NativeSolver::new(crate::NativeOptions {
            stage3_presolve: crate::Stage3Presolve::Fold,
            incumbent_policy: crate::IncumbentPolicy::Numerical,
            decompose: false,
            ..Default::default()
        })
        .solve(&model, &options, None, &CancellationToken::default())
        .unwrap();
        assert_eq!(solved.status, Status::Optimal);
        let original = check::evaluate(
            &model,
            solved.candidate.as_ref().unwrap(),
            &options.tolerances,
        )
        .unwrap();
        assert!(original.feasible_candidate);
        assert_eq!(original.objective, 12.);
        let diagnostic = |key: &str| {
            solved
                .backend
                .effective_options
                .iter()
                .find(|(name, _)| name == key)
                .map(|(_, value)| value.as_str())
        };
        assert_eq!(
            diagnostic("diagnostics.stage3_fixed_columns_removed"),
            Some("0")
        );
        assert_eq!(
            diagnostic("diagnostics.mip_presolve_folded_fixed_rows"),
            Some("1")
        );
        assert_eq!(diagnostic("diagnostics.incumbent.policy_fallback"), None);
    }

    #[test]
    fn completely_fixed_model_retains_one_column_and_recovers_the_point() {
        let model = Model::new(ModelData {
            sense: Sense::Maximize,
            objective: vec![2., -3.],
            objective_offset: 17.,
            variables: Bounds::fixed(vec![1., 5.]),
            kinds: vec![VariableKind::Binary, VariableKind::Integer],
            matrix: CsrMatrix::from_dense(1, 2, &[3., 2.]).unwrap(),
            rows: Bounds::fixed(vec![13.]),
        })
        .unwrap();
        let solved = NativeSolver::new(crate::NativeOptions {
            stage3_presolve: crate::Stage3Presolve::Fold,
            decompose: false,
            ..Default::default()
        })
        .solve(
            &model,
            &Options::default(),
            None,
            &CancellationToken::default(),
        )
        .unwrap();
        assert_eq!(solved.status, Status::Optimal);
        assert_eq!(solved.candidate, Some(vec![1., 5.]));
        assert!((4. ..4. + 1e-12).contains(&solved.best_bound.unwrap()));
    }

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
    fn column_postsolve_preserves_reductions_with_a_certified_policy() {
        let model = Model::new(ModelData {
            sense: Sense::Maximize,
            objective: vec![3., 3.],
            objective_offset: 7.,
            variables: Bounds::new(vec![0.; 2], vec![1.; 2]),
            kinds: vec![VariableKind::Binary; 2],
            matrix: CsrMatrix::from_dense(1, 2, &[2., 2.]).unwrap(),
            rows: Bounds::new(vec![f64::NEG_INFINITY], vec![3.]),
        })
        .unwrap();
        let start = WarmStart::from_primal(vec![0., 1.]);
        let options = Options::default();
        let result = NativeSolver::new(crate::NativeOptions {
            incumbent_policy: crate::IncumbentPolicy::Numerical,
            parallel_column_presolve: true,
            decompose: false,
            ..Default::default()
        })
        .solve(
            &model,
            &options,
            Some(&start),
            &CancellationToken::default(),
        )
        .unwrap();
        assert_eq!(result.status, Status::Optimal);
        let point = result.candidate.unwrap();
        let evaluation = check::evaluate(&model, &point, &options.tolerances).unwrap();
        assert!(evaluation.feasible_candidate);
        assert_eq!(evaluation.objective, 10.);
        assert!(result.backend.effective_options.iter().any(|(key, value)| {
            key == "diagnostics.incumbent.policy_fallback" && value == "column_postsolve"
        }));
        assert!(
            result.backend.effective_options.iter().any(|(key, value)| {
                key == "diagnostics.parallel_columns_merged" && value == "1"
            })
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
