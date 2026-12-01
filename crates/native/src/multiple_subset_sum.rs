//! Exact fill bounds for complete binary multiple subset sum assignments.
//!
//! Each item can be placed in any bin at most once, and its objective
//! contribution equals its capacity use in every bin. Items of equal weight
//! are interchangeable. A checked packing that attains the sum of the
//! independently reachable bin fills closes the original model.

use crate::{Budget, effective_options, incumbent};
use lp_ip_craft::{BackendReport, Model, Options, Result, Sense, SolveResult, Status, check};
use std::{collections::BTreeMap, time::Instant};

// Bound presolve work and stack depth before attempting the generic search.
const MAX_COLUMNS: usize = 32_768;
const MAX_BINS: usize = 32;
const MAX_TYPES: usize = 24;
const MAX_CAPACITY: usize = 512;
const MAX_WEIGHT: usize = 4096;
const MAX_STATES: u64 = 50_000;

struct ItemType {
    weight: usize,
    // Original column indices of each interchangeable item, indexed by bin.
    columns: Vec<Vec<usize>>,
}

struct Assignment {
    capacities: Vec<usize>,
    items: Vec<ItemType>,
}

impl Assignment {
    fn recognize(model: &Model, budget: &Budget<'_>) -> Option<Self> {
        if model.objective_offset().abs() > (1u64 << 49) as f64
            || !incumbent::is_integer(model.objective_offset())
            || (0..model.n()).any(|j| {
                !model.kinds()[j].is_integral()
                    || model.variables().lower[j] != 0.
                    || model.variables().upper[j] != 1.
            })
        {
            return None;
        }
        let matrix = model.matrix();
        let terms = |i: usize| {
            (matrix.pattern.indptr[i]..matrix.pattern.indptr[i + 1])
                .filter(|&k| matrix.values[k] != 0.)
                .map(|k| (matrix.pattern.indices[k], matrix.values[k]))
        };
        let mut capacities = Vec::new();
        let mut item_rows = Vec::new();
        let mut column_bin = vec![usize::MAX; model.n()];
        for i in 0..model.m() {
            if i % 32 == 0 && budget.stop().is_some() {
                return None;
            }
            let capacity = model.rows().upper[i];
            if model.rows().lower[i] > 0.
                || !(0. ..=MAX_CAPACITY as f64).contains(&capacity)
                || !incumbent::is_integer(capacity)
                || terms(i).next().is_none()
            {
                return None;
            }
            if capacity == 1. && terms(i).all(|(_, coefficient)| coefficient == 1.) {
                item_rows.push(i);
                continue;
            }
            if capacities.len() == MAX_BINS {
                return None;
            }
            for (j, coefficient) in terms(i) {
                if column_bin[j] != usize::MAX
                    || coefficient != model.objective()[j]
                    || !(1. ..=MAX_WEIGHT as f64).contains(&coefficient)
                    || !incumbent::is_integer(coefficient)
                {
                    return None;
                }
                column_bin[j] = capacities.len();
            }
            capacities.push(capacity as usize);
        }
        if capacities.is_empty() || item_rows.len().checked_mul(capacities.len())? != model.n() {
            return None;
        }
        let mut used = vec![false; model.n()];
        let mut items_by_weight = BTreeMap::<usize, Vec<Vec<usize>>>::new();
        for (index, i) in item_rows.into_iter().enumerate() {
            if index % 32 == 0 && budget.stop().is_some() {
                return None;
            }
            let mut columns = vec![usize::MAX; capacities.len()];
            let weight = model.objective()[terms(i).next()?.0];
            for (j, _) in terms(i) {
                let bin = column_bin[j];
                if used[j]
                    || bin == usize::MAX
                    || columns[bin] != usize::MAX
                    || model.objective()[j] != weight
                {
                    return None;
                }
                used[j] = true;
                columns[bin] = j;
            }
            if columns.contains(&usize::MAX) {
                return None;
            }
            items_by_weight
                .entry(weight as usize)
                .or_default()
                .push(columns);
        }
        if items_by_weight.len() > MAX_TYPES {
            return None;
        }
        let mut items: Vec<_> = items_by_weight
            .into_iter()
            .map(|(weight, columns)| ItemType { weight, columns })
            .collect();
        // Try omitting scarce types first, leaving them for later bins.
        items.sort_unstable_by_key(|t| (t.columns.len(), t.weight));
        Some(Self { capacities, items })
    }

    // Number of different type-count vectors, saturated at u16::MAX. A
    // positive entry is an exact reachability check. Counts order bins by
    // how many distinct ways they can attain their best standalone fill.
    fn suffix_ways(&self, budget: &Budget<'_>) -> Option<Vec<Vec<u16>>> {
        let capacity = *self.capacities.iter().max()?;
        let mut ways = vec![vec![0u16; capacity + 1]; self.items.len() + 1];
        ways[self.items.len()][0] = 1;
        for (k, item) in self.items.iter().enumerate().rev() {
            if budget.stop().is_some() {
                return None;
            }
            let (rows, suffix) = ways.split_at_mut(k + 1);
            for (fill, ways) in rows[k].iter_mut().enumerate() {
                let most = item.columns.len().min(fill / item.weight);
                *ways = (0..=most).fold(0u16, |total, take| {
                    total.saturating_add(suffix[0][fill - take * item.weight])
                });
            }
        }
        Some(ways)
    }

    fn point(&self, n: usize, assigned: &[Vec<usize>]) -> Vec<f64> {
        let mut point = vec![0.; n];
        let mut used = vec![0; self.items.len()];
        for (bin, quantities) in assigned.iter().enumerate() {
            for (kind, &quantity) in quantities.iter().enumerate() {
                let next = used[kind] + quantity;
                for columns in &self.items[kind].columns[used[kind]..next] {
                    point[columns[bin]] = 1.;
                }
                used[kind] = next;
            }
        }
        point
    }
}

struct Fill<'a, 'b> {
    items: &'a [ItemType],
    // Entries are (bin, fill), from fewest to most allowed compositions.
    goals: Vec<(usize, usize)>,
    ways: Vec<Vec<u16>>,
    assigned: Vec<Vec<usize>>,
    available: Vec<usize>,
    budget: &'a Budget<'b>,
    states: u64,
    stopped: bool,
}

impl Fill<'_, '_> {
    fn search(&mut self, depth: usize, kind: usize, missing: usize) -> bool {
        self.states += 1;
        if self.states >= MAX_STATES || (self.states % 128 == 0 && self.budget.stop().is_some()) {
            self.stopped = true;
            return false;
        }
        if missing == 0 {
            return self
                .goals
                .get(depth + 1)
                .copied()
                .is_none_or(|(_, goal)| self.search(depth + 1, 0, goal));
        }
        let Some(item) = self.items.get(kind) else {
            return false;
        };
        let bin = self.goals[depth].0;
        let most = self.available[kind].min(missing / item.weight);
        for take in 0..=most {
            let residual = missing - take * item.weight;
            if self.ways[kind + 1][residual] == 0 {
                continue;
            }
            self.assigned[bin][kind] = take;
            self.available[kind] -= take;
            if self.search(depth, kind + 1, residual) {
                return true;
            }
            self.available[kind] += take;
            self.assigned[bin][kind] = 0;
            if self.stopped {
                break;
            }
        }
        false
    }
}

fn report(
    budget: &Budget<'_>,
    status: Status,
    search_started: Instant,
    check_started: Instant,
    states: u64,
) -> BackendReport {
    let mut report = BackendReport::new("native");
    report.version = Some(env!("CARGO_PKG_VERSION").into());
    report.raw_status = Some(status.as_str().into());
    report.effective_options = effective_options(budget.settings);
    report
        .effective_options
        .retain(|(name, _)| name != "algorithm");
    let algorithm = if status == Status::Infeasible {
        "native_nonnegative_row_bound"
    } else {
        "native_multiple_subset_sum"
    };
    report.effective_options.extend([
        ("algorithm".into(), algorithm.into()),
        ("diagnostics.subset_sum_states".into(), states.to_string()),
    ]);
    report.conversion_seconds = search_started.duration_since(budget.start).as_secs_f64();
    report.solve_seconds = check_started.duration_since(search_started).as_secs_f64();
    report.check_seconds = check_started.elapsed().as_secs_f64();
    report.total_seconds = budget.start.elapsed().as_secs_f64();
    report.time_budget_exceeded = budget
        .settings
        .time_limit_seconds
        .is_some_and(|cap| report.total_seconds > cap);
    report
}

pub(crate) fn solve(
    model: &Model,
    options: &Options,
    budget: &Budget<'_>,
    fallback_bound: &mut Option<f64>,
) -> Result<Option<SolveResult>> {
    if model.sense() != Sense::Maximize
        || !model.is_mip()
        || model.n() == 0
        || model.n() > MAX_COLUMNS
        || model.nnz() < 2 * model.n()
        || budget.stop().is_some()
    {
        return Ok(None);
    }
    // Loose lower activity 0 is enough to prove infeasibility before
    // building the assignment map, including when the row is empty.
    let matrix = model.matrix();
    let impossible = model.rows().upper.iter().enumerate().any(|(row, &upper)| {
        upper < -options.tolerances.feasibility
            && (matrix.pattern.indptr[row]..matrix.pattern.indptr[row + 1]).all(|k| {
                let coefficient = matrix.values[k];
                coefficient == 0.
                    || (coefficient > 0.
                        && model.variables().lower[matrix.pattern.indices[k]] >= 0.)
            })
    });
    if impossible && budget.stop().is_none() {
        let now = Instant::now();
        return Ok(Some(SolveResult::empty(
            Status::Infeasible,
            "A row upper bound excludes all nonnegative activity",
            report(budget, Status::Infeasible, now, now, 0),
        )));
    }
    let Some(assignment) = Assignment::recognize(model, budget) else {
        return Ok(None);
    };
    let Some(ways) = assignment.suffix_ways(budget) else {
        return Ok(None);
    };
    let mut goals: Vec<_> = assignment
        .capacities
        .iter()
        .enumerate()
        .map(|(bin, &cap)| {
            // The empty bin is always feasible, so this lookup succeeds.
            let fill = ways[0][..=cap].iter().rposition(|&n| n != 0).unwrap_or(0);
            (bin, fill)
        })
        .collect();
    let total_fill: usize = goals.iter().map(|&(_, fill)| fill).sum();
    let inventory: usize = assignment
        .items
        .iter()
        .map(|t| t.weight * t.columns.len())
        .sum();
    let bound = model.objective_offset() + total_fill.min(inventory) as f64;
    *fallback_bound = Some(bound);
    if total_fill > inventory {
        return Ok(None);
    }
    goals.sort_unstable_by_key(|&(bin, fill)| (ways[0][fill], fill, bin));
    let first = goals[0].1;
    let mut fill = Fill {
        items: &assignment.items,
        available: assignment.items.iter().map(|t| t.columns.len()).collect(),
        assigned: vec![vec![0; assignment.items.len()]; goals.len()],
        goals,
        ways,
        budget,
        states: 0,
        stopped: false,
    };
    let search_started = Instant::now();
    if !fill.search(0, 0, first) || budget.stop().is_some() {
        return Ok(None);
    }
    let point = assignment.point(model.n(), &fill.assigned);
    let check_started = Instant::now();
    let evaluation = check::evaluate(model, &point, &options.tolerances)?;
    if !evaluation.feasible_candidate
        || evaluation.objective != bound
        || incumbent::upper(model, &point) != Some(-bound)
        || budget.stop().is_some()
    {
        return Ok(None);
    }
    let mut result = SolveResult::empty(
        Status::Optimal,
        "Native multiple subset sum assignment attains the per-bin fill bound",
        report(
            budget,
            Status::Optimal,
            search_started,
            check_started,
            fill.states,
        ),
    );
    result.candidate = Some(point);
    result.evaluation = Some(evaluation);
    result.best_bound = Some(bound);
    Ok(Some(result))
}

/// Keep the exact fill upper bound on a valid generic fallback result. The
/// empty assignment is feasible whenever the fill bound has been computed.
pub(crate) fn keep_bound(
    model: &Model,
    options: &Options,
    bound: f64,
    result: &mut SolveResult,
) -> Result<()> {
    if matches!(
        result.status,
        Status::Infeasible | Status::Unbounded | Status::InfeasibleOrUnbounded
    ) {
        return Ok(());
    }
    result
        .backend
        .effective_options
        .push(("diagnostics.subset_sum_upper".into(), bound.to_string()));
    if result
        .evaluation
        .as_ref()
        .is_none_or(|e| e.objective <= bound)
    {
        result.best_bound = Some(result.best_bound.map_or(bound, |old| old.min(bound)));
    }
    if result.candidate.is_none()
        && matches!(
            result.status,
            Status::TimeLimit | Status::NodeLimit | Status::IterationLimit | Status::Cancelled
        )
    {
        let point = vec![0.; model.n()];
        let evaluation = check::evaluate(model, &point, &options.tolerances)?;
        if evaluation.feasible_candidate {
            result.candidate = Some(point);
            result.evaluation = Some(evaluation);
        }
    }
    Ok(())
}
