use std::cmp::Ordering;
use std::collections::{BinaryHeap, HashMap, HashSet};

use lp_ip_craft::{
    Bounds, CsrMatrix, LpIpSolver, Model, ModelData, Options, Sense, Status, VariableKind,
    WarmStart,
};

use crate::heuristic_program::RepairMethod;
use crate::{NativeOptions, NativeSolver};

use super::view::{CheckedCover, View};
use super::{Budget, PartitionDiagnostics, Run, Stop};

pub(super) struct Trial {
    pub(super) fixed: Vec<usize>,
    pub(super) removed: Vec<usize>,
    pub(super) free: Vec<usize>,
    pub(super) preferred: Option<usize>,
    pub(super) candidate: Option<Vec<usize>>,
    pub(super) operation: &'static str,
}

impl Trial {
    pub(super) fn new(
        view: &View<'_>,
        incumbent: &CheckedCover,
        removed: Vec<usize>,
        preferred: Option<usize>,
        operation: &'static str,
        budget: &mut Budget<'_>,
    ) -> Run<Self> {
        budget.tick((incumbent.columns.len() + removed.len()) as u64)?;
        let removed_set: HashSet<_> = removed.iter().copied().collect();
        let fixed = incumbent
            .columns
            .iter()
            .copied()
            .filter(|column| !removed_set.contains(column))
            .collect();
        let mut free = Vec::new();
        for &column in &removed {
            let rows = view.rows(column);
            budget.tick(rows.len() as u64)?;
            free.extend(rows);
        }
        free.sort_unstable();
        Ok(Self {
            fixed,
            removed,
            free,
            preferred,
            candidate: None,
            operation,
        })
    }
}

#[derive(Clone, Copy)]
struct Ranked {
    column: usize,
    priority: f64,
    id: u64,
}

impl PartialEq for Ranked {
    fn eq(&self, other: &Self) -> bool {
        self.cmp(other).is_eq()
    }
}
impl Eq for Ranked {}
impl PartialOrd for Ranked {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}
impl Ord for Ranked {
    fn cmp(&self, other: &Self) -> Ordering {
        self.priority
            .total_cmp(&other.priority)
            .then(self.id.cmp(&other.id))
    }
}

struct Neighborhood {
    columns: Vec<usize>,
    by_row: Vec<Vec<usize>>,
    start: Option<Vec<f64>>,
    preferred: Option<usize>,
}

fn neighborhood(
    view: &View<'_>,
    trial: &Trial,
    max_columns: usize,
    budget: &mut Budget<'_>,
    diagnostics: &mut PartitionDiagnostics,
) -> Run<Option<Neighborhood>> {
    let max_columns = max_columns.min(budget.limits.max_residual_columns);
    if trial.removed.is_empty()
        || trial.free.len() > budget.limits.max_residual_rows
        || trial.removed.len() + usize::from(trial.preferred.is_some()) > max_columns
    {
        diagnostics.truncated_repairs += 1;
        if trial.free.len() > budget.limits.max_residual_rows {
            diagnostics.truncated_row_cap += 1;
        } else {
            diagnostics.truncated_column_cap += 1;
        }
        return Ok(None);
    }
    // Every removed incumbent column stays in the capped pool. Ejection also
    // reserves its proposed insertion before alternatives are ranked.
    budget.tick(trial.free.len() as u64)?;
    let original_rows: HashMap<_, _> = trial
        .free
        .iter()
        .enumerate()
        .map(|(index, &row)| (row, index))
        .collect();
    let mut required = trial.removed.clone();
    required.extend(trial.preferred);
    let mut seen: HashSet<_> = required.iter().copied().collect();
    let capacity = max_columns - required.len();
    let mut ranked: BinaryHeap<Ranked> = BinaryHeap::new();
    let mut truncated = false;
    for &row in &trial.free {
        budget.tick(view.adjacency[row].len() as u64)?;
        for &column in &view.adjacency[row] {
            if !seen.insert(column) {
                continue;
            }
            let rows = view.rows(column);
            budget.tick(rows.len() as u64)?;
            if rows.iter().any(|row| !original_rows.contains_key(row)) {
                continue;
            }
            let candidate = Ranked {
                column,
                priority: view.cost(column) / rows.len() as f64,
                id: view.id(column),
            };
            if ranked.len() < capacity {
                ranked.push(candidate);
            } else {
                truncated = true;
                if let Some(mut worst) = ranked.peek_mut() {
                    if candidate < *worst {
                        *worst = candidate;
                    }
                }
            }
        }
    }
    diagnostics.truncated_repairs += u64::from(truncated);
    diagnostics.truncated_column_cap += u64::from(truncated);
    let mut columns = required;
    columns.extend(ranked.into_iter().map(|candidate| candidate.column));
    columns.sort_unstable_by_key(|&column| view.id(column));
    let mut by_row = vec![Vec::new(); trial.free.len()];
    let removed: HashSet<_> = trial.removed.iter().copied().collect();
    let mut start = Vec::with_capacity(columns.len());
    let mut preferred = None;
    for (index, &column) in columns.iter().enumerate() {
        let rows = view.rows(column);
        budget.tick(rows.len() as u64)?;
        for row in rows {
            by_row[original_rows[row]].push(index);
        }
        start.push(if removed.contains(&column) { 1.0 } else { 0.0 });
        if trial.preferred == Some(column) {
            preferred = Some(index);
        }
    }
    Ok(Some(Neighborhood {
        columns,
        by_row,
        start: preferred.is_none().then_some(start),
        preferred,
    }))
}

/// The cheaper of two residual solutions in neighbourhood columns.
fn cheaper(view: &View<'_>, a: Option<Vec<usize>>, b: Option<Vec<usize>>) -> Option<Vec<usize>> {
    let cost = |columns: &[usize]| columns.iter().map(|&c| view.cost(c)).sum::<f64>();
    match (a, b) {
        (Some(a), Some(b)) => Some(if cost(&b) < cost(&a) { b } else { a }),
        (a, b) => a.or(b),
    }
}

pub(super) fn repair(
    view: &View<'_>,
    trial: &Trial,
    method: RepairMethod,
    max_columns: usize,
    budget: &mut Budget<'_>,
    diagnostics: &mut PartitionDiagnostics,
) -> Run<Option<Vec<usize>>> {
    if diagnostics.repair_calls >= budget.limits.max_residual_calls
        || budget.limits.residual_node_limit == 0
    {
        diagnostics.truncated_repairs += 1;
        diagnostics.truncated_call_cap += 1;
        return Ok(None);
    }
    diagnostics.repair_calls += 1;
    let Some(neighborhood) = neighborhood(view, trial, max_columns, budget, diagnostics)? else {
        return Ok(None);
    };
    diagnostics.max_residual_rows = diagnostics.max_residual_rows.max(neighborhood.by_row.len());
    diagnostics.max_residual_columns = diagnostics
        .max_residual_columns
        .max(neighborhood.columns.len());
    let fallback = budget.limits.residual_fallback;
    let solution = match method {
        RepairMethod::ExactCover if neighborhood.by_row.len() <= 64 => {
            let truncated = diagnostics.truncated_node_limit;
            let found = exact(view, &neighborhood, budget, diagnostics)?;
            if fallback && diagnostics.truncated_node_limit > truncated {
                diagnostics.residual_fallbacks += 1;
                let mip = native(view, &neighborhood, budget, diagnostics)?;
                cheaper(view, found, mip)
            } else {
                found
            }
        }
        RepairMethod::ExactCover => {
            diagnostics.truncated_repairs += 1;
            diagnostics.truncated_row_cap += 1;
            if fallback {
                diagnostics.residual_fallbacks += 1;
                native(view, &neighborhood, budget, diagnostics)?
            } else {
                None
            }
        }
        RepairMethod::ResidualMip => native(view, &neighborhood, budget, diagnostics)?,
    };
    Ok(solution.map(|columns| trial.fixed.iter().copied().chain(columns).collect()))
}

struct Enumeration<'a> {
    neighborhood: &'a Neighborhood,
    masks: Vec<u64>,
    costs: Vec<f64>,
    chosen: Vec<usize>,
    best: Option<(f64, Vec<usize>)>,
    nodes: u64,
    limited: bool,
}

impl Enumeration<'_> {
    fn visit(&mut self, free: u64, cost: f64, budget: &mut Budget<'_>) -> Run<()> {
        budget.tick(1)?;
        if self.nodes >= budget.limits.residual_node_limit {
            self.limited = true;
            return Ok(());
        }
        self.nodes += 1;
        if free == 0 {
            if cost.is_finite() && self.best.as_ref().is_none_or(|(best, _)| cost < *best) {
                self.best = Some((cost, self.chosen.clone()));
            }
            return Ok(());
        }
        let mut unvisited_rows = free;
        let mut best_row = 0;
        let mut best_count = usize::MAX;
        while unvisited_rows != 0 {
            let row = unvisited_rows.trailing_zeros() as usize;
            unvisited_rows &= unvisited_rows - 1;
            let incident = &self.neighborhood.by_row[row];
            budget.tick(incident.len() as u64)?;
            let count = incident
                .iter()
                .filter(|&&column| self.masks[column] & free == self.masks[column])
                .count();
            if count == 0 {
                return Ok(());
            }
            if count < best_count {
                best_row = row;
                best_count = count;
            }
            if count == 1 {
                break;
            }
        }
        for &column in &self.neighborhood.by_row[best_row] {
            budget.tick(1)?;
            let mask = self.masks[column];
            if mask & free != mask {
                continue;
            }
            self.chosen.push(column);
            self.visit(free ^ mask, cost + self.costs[column], budget)?;
            self.chosen.pop();
            if self.limited {
                break;
            }
        }
        Ok(())
    }
}

fn exact(
    view: &View<'_>,
    neighborhood: &Neighborhood,
    budget: &mut Budget<'_>,
    diagnostics: &mut PartitionDiagnostics,
) -> Run<Option<Vec<usize>>> {
    let mut masks = vec![0; neighborhood.columns.len()];
    let mut free = 0;
    for (row, in_row) in neighborhood.by_row.iter().enumerate() {
        budget.tick(in_row.len() as u64)?;
        let mask = 1_u64 << row;
        free |= mask;
        for &column in in_row {
            masks[column] |= mask;
        }
    }
    let costs: Vec<_> = neighborhood
        .columns
        .iter()
        .map(|&column| view.cost(column))
        .collect();
    let mut enumeration = Enumeration {
        neighborhood,
        masks,
        costs,
        chosen: Vec::new(),
        best: None,
        nodes: 0,
        limited: false,
    };
    let mut cost = 0.0;
    if let Some(preferred) = neighborhood.preferred {
        enumeration.chosen.push(preferred);
        free ^= enumeration.masks[preferred];
        cost = enumeration.costs[preferred];
    } else if let Some(start) = &neighborhood.start {
        let chosen: Vec<_> = (0..start.len())
            .filter(|&index| start[index] == 1.0)
            .collect();
        let objective: f64 = chosen.iter().map(|&column| enumeration.costs[column]).sum();
        if objective.is_finite() {
            enumeration.best = Some((objective, chosen));
        }
    }
    let result = enumeration.visit(free, cost, budget);
    diagnostics.residual_nodes += enumeration.nodes;
    diagnostics.truncated_repairs += u64::from(enumeration.limited);
    diagnostics.truncated_node_limit += u64::from(enumeration.limited);
    result?;
    Ok(enumeration.best.map(|(_, chosen)| {
        chosen
            .into_iter()
            .map(|column| neighborhood.columns[column])
            .collect()
    }))
}

fn native(
    view: &View<'_>,
    neighborhood: &Neighborhood,
    budget: &mut Budget<'_>,
    diagnostics: &mut PartitionDiagnostics,
) -> Run<Option<Vec<usize>>> {
    let rows = neighborhood.by_row.len();
    let columns = neighborhood.columns.len();
    if columns == 0 || budget.limits.residual_iteration_limit == 0 {
        diagnostics.truncated_repairs += 1;
        return Ok(None);
    }
    let mut indptr = Vec::with_capacity(rows + 1);
    let mut indices = Vec::new();
    indptr.push(0);
    for in_row in &neighborhood.by_row {
        budget.tick(in_row.len() as u64)?;
        indices.extend(in_row);
        indptr.push(indices.len());
    }
    let values = vec![1.0; indices.len()];
    let matrix = CsrMatrix::new(rows, columns, indptr, indices, values);
    let mut lower = vec![0.0; columns];
    if let Some(preferred) = neighborhood.preferred {
        lower[preferred] = 1.0;
    }
    let Ok(model) = Model::new(ModelData {
        sense: Sense::Minimize,
        objective: neighborhood
            .columns
            .iter()
            .map(|&column| view.cost(column))
            .collect(),
        objective_offset: 0.0,
        variables: Bounds::new(lower, vec![1.0; columns]),
        kinds: vec![VariableKind::Binary; columns],
        matrix,
        rows: Bounds::fixed(vec![1.0; rows]),
    }) else {
        return Ok(None);
    };
    budget.tick(1)?;
    let remaining = (budget.limits.max_work - budget.work) / 2;
    if remaining == 0 {
        return Err(Stop::WorkLimit);
    }
    let settings = NativeOptions {
        node_limit: Some(remaining.min(budget.limits.residual_node_limit)),
        iteration_limit: Some(remaining.min(budget.limits.residual_iteration_limit)),
        time_limit_seconds: budget.seconds_left(),
        max_factor_entries: 250_000,
        incumbent_heuristic: false,
        repair_integral_leaves: false,
        root_incumbent_restart: false,
        root_incumbent_fixing: false,
        rational_certification: false,
        decompose: false,
        ..NativeOptions::default()
    };
    let start = neighborhood.start.clone().map(WarmStart::from_primal);
    let result = NativeSolver::new(settings).solve(
        &model,
        &Options::default(),
        start.as_ref(),
        &budget.limits.cancellation,
    );
    budget.poll()?;
    let Ok(result) = result else {
        diagnostics.truncated_repairs += 1;
        return Ok(None);
    };
    diagnostics.residual_nodes += result.nodes;
    diagnostics.residual_iterations += result.iterations;
    budget.tick(result.nodes.saturating_add(result.iterations))?;
    let limited = !matches!(result.status, Status::Optimal | Status::Infeasible);
    diagnostics.truncated_repairs += u64::from(limited);
    diagnostics.truncated_node_limit += u64::from(limited);
    Ok(result.candidate.map(|point| {
        neighborhood
            .columns
            .iter()
            .zip(point)
            .filter_map(|(&column, value)| (value > 0.5).then_some(column))
            .collect()
    }))
}
