//! Sparse exact-one assignment with upper resource capacities.

use crate::arithmetic::upper_sum;
use crate::budget::CHECK_INTERVAL;
use crate::model::allocate;
use crate::normalize::merge_duplicates;
use crate::{Budget, InputError, Kind, Model, PrimitiveResult, StopReason};
use std::cmp::Reverse;
use std::collections::BTreeMap;

// Below this estimated pair count, use the existing richer constructor.
const PAIR_SCAN_LIMIT: usize = 65_536;
const RESOURCE_PRICES: [f64; 7] = [1.0, 0.15, 5.0, 25.0, 125.0, 0.0, 625.0];

pub(crate) fn construct(
    model: &Model,
    budget: &mut Budget<'_>,
) -> Result<PrimitiveResult, StopReason> {
    match prepare(model, budget) {
        Ok(Some(problem)) => problem.construct(budget),
        Ok(None) => crate::assignment::construct(model, budget),
        Err(InputError::Interrupted(reason)) => Err(reason),
        Err(_) => Ok(PrimitiveResult::Unsupported(
            "sparse assignment workspace allocation failed",
        )),
    }
}

struct Problem<'a> {
    model: &'a Model,
    options: Vec<Vec<(usize, f64)>>,
    capacities: Vec<f64>,
    groups: BTreeMap<(usize, Reverse<u64>, usize), Vec<usize>>,
    cost_scale: f64,
}

fn prepare<'a>(
    model: &'a Model,
    budget: &mut Budget<'_>,
) -> Result<Option<Problem<'a>>, InputError> {
    let n = model.kinds.len();
    if n.saturating_mul(model.rows.len()) <= PAIR_SCAN_LIMIT {
        return Ok(None);
    }
    let mut membership = allocate(n, budget)?;
    let mut cost_scale = 1.0_f64;
    for start in (0..n).step_by(CHECK_INTERVAL) {
        let end = start.saturating_add(CHECK_INTERVAL).min(n);
        budget.charge((end - start) as u64)?;
        for column in start..end {
            if model.kinds[column] != Kind::Binary
                || model.lower[column] != 0.0
                || model.upper[column] != 1.0
            {
                return Ok(None);
            }
            cost_scale = cost_scale.max(model.costs[column].abs());
            membership.push(false);
        }
    }

    let mut capacities = Vec::new();
    let mut options = allocate(n, budget)?;
    let mut groups = Vec::new();
    for start in (0..n).step_by(CHECK_INTERVAL) {
        let end = start.saturating_add(CHECK_INTERVAL).min(n);
        budget.charge((end - start) as u64)?;
        options.resize_with(end, Vec::new);
    }
    for row in &model.rows {
        budget.charge(1)?;
        let equality = row.lo == row.hi && row.lo != 0.0;
        let capacity = match (row.lo, row.hi) {
            (lo, hi) if lo == f64::NEG_INFINITY && hi.is_finite() => Some((hi, 1.0)),
            (lo, hi) if hi == f64::INFINITY && lo.is_finite() => Some((-lo, -1.0)),
            _ => None,
        };
        if !equality && capacity.is_none() {
            return Ok(None);
        }
        let Some(terms) = merge_duplicates(&row.terms, budget)? else {
            return Ok(None);
        };
        if equality {
            if terms.is_empty() {
                return Ok(None);
            }
            let mut group = allocate(terms.len(), budget)?;
            for (column, coefficient) in terms {
                budget.charge(1)?;
                if coefficient != row.lo || std::mem::replace(&mut membership[column], true) {
                    return Ok(None);
                }
                group.push(column);
            }
            push(&mut groups, group)?;
        } else if let Some((capacity, sign)) = capacity {
            if capacity < 0.0 {
                return Ok(None);
            }
            let resource = capacities.len();
            for (column, coefficient) in terms {
                budget.charge(1)?;
                let coefficient = sign * coefficient;
                if coefficient < 0.0 {
                    return Ok(None);
                }
                push(&mut options[column], (resource, coefficient))?;
            }
            push(&mut capacities, capacity)?;
        }
    }
    if capacities.is_empty() || n.saturating_mul(groups.len()) <= PAIR_SCAN_LIMIT {
        return Ok(None);
    }
    for chunk in membership.chunks(CHECK_INTERVAL) {
        budget.charge(chunk.len() as u64)?;
        if chunk.contains(&false) {
            return Ok(None);
        }
    }

    let mut problem = Problem {
        model,
        options,
        capacities,
        groups: BTreeMap::new(),
        cost_scale,
    };
    let rank_work = u64::from(usize::BITS - groups.len().leading_zeros());
    for (group_id, group) in groups.into_iter().enumerate() {
        let mut available = 0;
        let mut first = f64::INFINITY;
        let mut second = f64::INFINITY;
        for &column in &group {
            let cost = problem.score(column, &problem.capacities, 0.0, budget)?;
            if !cost.is_finite() {
                continue;
            }
            available += 1;
            if cost < first {
                second = first;
                first = cost;
            } else if cost < second {
                second = cost;
            }
        }
        // Zero remaining alternatives will stop each attempt immediately.
        let regret = if available < 2 {
            0.0
        } else {
            (second - first).abs()
        };
        budget.charge(rank_work)?;
        problem
            .groups
            .insert((available, Reverse(regret.to_bits()), group_id), group);
    }
    Ok(Some(problem))
}

impl Problem<'_> {
    fn cost(&self, column: usize) -> f64 {
        let value = self.model.costs[column] / self.cost_scale;
        if self.model.maximize {
            -value
        } else {
            value
        }
    }

    fn score(
        &self,
        column: usize,
        remaining: &[f64],
        price: f64,
        budget: &mut Budget<'_>,
    ) -> Result<f64, StopReason> {
        budget.charge(1)?;
        let mut score = self.cost(column);
        for chunk in self.options[column].chunks(CHECK_INTERVAL) {
            budget.charge(chunk.len() as u64)?;
            for &(resource, weight) in chunk {
                if weight > remaining[resource] {
                    return Ok(f64::INFINITY);
                }
                if price != 0.0 {
                    let capacity = self.capacities[resource];
                    // Prefer low consumption of resources with little slack.
                    let slack = 0.05 + (remaining[resource] - weight) / capacity;
                    score += price * (weight / capacity) / (slack * slack);
                }
            }
        }
        Ok(score)
    }

    fn construct(&self, budget: &mut Budget<'_>) -> Result<PrimitiveResult, StopReason> {
        let mut remaining = Vec::new();
        let mut selected = Vec::new();
        budget.require((self.capacities.len() as u64).saturating_add(self.groups.len() as u64))?;
        if remaining.try_reserve_exact(self.capacities.len()).is_err()
            || selected.try_reserve_exact(self.groups.len()).is_err()
        {
            return Ok(PrimitiveResult::Unsupported(
                "sparse assignment workspace allocation failed",
            ));
        }
        for price in RESOURCE_PRICES {
            remaining.clear();
            selected.clear();
            for chunk in self.capacities.chunks(CHECK_INTERVAL) {
                budget.charge(chunk.len() as u64)?;
                remaining.extend_from_slice(chunk);
            }
            for group in self.groups.values() {
                let mut best = None;
                let mut best_score = f64::INFINITY;
                for &column in group {
                    let score = self.score(column, &remaining, price, budget)?;
                    if score < best_score {
                        best_score = score;
                        best = Some(column);
                    }
                }
                let Some(column) = best else { break };
                selected.push(column);
                for &(resource, weight) in &self.options[column] {
                    budget.charge(1)?;
                    remaining[resource] = -upper_sum(-remaining[resource], weight);
                }
            }
            if selected.len() == self.groups.len() {
                let mut values = Vec::new();
                budget.require(self.model.kinds.len() as u64)?;
                if values.try_reserve_exact(self.model.kinds.len()).is_err() {
                    return Ok(PrimitiveResult::Unsupported(
                        "sparse assignment point allocation failed",
                    ));
                }
                for chunk in self.model.kinds.chunks(CHECK_INTERVAL) {
                    budget.charge(chunk.len() as u64)?;
                    values.resize(values.len() + chunk.len(), 0.0);
                }
                for column in selected {
                    budget.charge(1)?;
                    values[column] = 1.0;
                }
                return Ok(PrimitiveResult::Candidate(values));
            }
        }
        Ok(PrimitiveResult::Miss(
            "sparse assignment capacities blocked a choice",
        ))
    }
}

fn push<T>(values: &mut Vec<T>, value: T) -> Result<(), InputError> {
    if values.len() == values.capacity() {
        values.try_reserve(1).map_err(|_| InputError::Allocation)?;
    }
    values.push(value);
    Ok(())
}
