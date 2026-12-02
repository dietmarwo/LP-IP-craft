//! Dual presolve of dominated, mutually exclusive binary literals.
//! The exchange case follows the dominated-column rule in HiGHS HPresolve
//! (MIT, 68b9b17) and Gamrath et al., "Progress in presolving for mixed
//! integer programming" (2015).
use crate::{Budget, cliques, oriented};
use lp_ip_craft::{Model, Result};

#[derive(Default)]
pub(crate) struct Stats {
    pub tests: u64,
    pub fixed: u64,
}

fn direction(literal: usize) -> f64 {
    if literal % 2 == 0 { 1. } else { -1. }
}

fn exchange_fits(
    model: &Model,
    columns: &[Vec<(usize, f64)>],
    winner: usize,
    loser: usize,
) -> bool {
    let win = &columns[winner / 2];
    let lose = &columns[loser / 2];
    let at = |column: &[(usize, f64)], i: usize| {
        column
            .binary_search_by_key(&i, |&(row, _)| row)
            .map_or(0., |k| column[k].1)
    };
    let rows = model.rows();
    win.iter().chain(lose).all(|&(i, _)| {
        let left = direction(winner) * at(win, i);
        let right = direction(loser) * at(lose, i);
        // Swapping the literals changes the activity by left - right.
        // Comparing the two products avoids a rounded small difference.
        (!rows.lower[i].is_finite() || left >= right)
            && (!rows.upper[i].is_finite() || left <= right)
    })
}

pub(crate) fn fix(
    model: &mut Model,
    warm: Option<&[f64]>,
    feasibility: f64,
    budget: &Budget<'_>,
) -> Result<Stats> {
    const TEST_LIMIT: u64 = 16_384;
    let table = cliques::Table::extract(model, feasibility, budget);
    let mut stats = Stats::default();
    if table.len() == 0 || budget.stop().is_some() {
        return Ok(stats);
    }
    let a = model.matrix();
    let mut columns = vec![Vec::new(); model.n()];
    for i in 0..model.m() {
        if budget.stop().is_some() {
            return Ok(stats);
        }
        for k in a.pattern.indptr[i]..a.pattern.indptr[i + 1] {
            if a.values[k] != 0. {
                columns[a.pattern.indices[k]].push((i, a.values[k]));
            }
        }
    }
    let mut bounds = model.variables().clone();
    let cost = |lit: usize| direction(lit) * oriented(model, model.objective()[lit / 2]);
    'literals: for loser in 0..2 * model.n() {
        if budget.stop().is_some() || stats.tests >= TEST_LIMIT {
            break;
        }
        let j = loser / 2;
        let fixed = (loser % 2) as f64;
        let free = |j: usize| {
            model.kinds()[j].is_integral() && bounds.lower[j] == 0. && bounds.upper[j] == 1.
        };
        if !free(j) || warm.and_then(|x| x.get(j)).is_some_and(|&x| x != fixed) {
            continue;
        }
        let loser_cost = cost(loser);
        for winner in table.neighbours(loser) {
            if stats.tests >= TEST_LIMIT || budget.stop().is_some() {
                break 'literals;
            }
            if winner / 2 == j || !free(winner / 2) {
                continue;
            }
            stats.tests += 1;
            let winner_cost = cost(winner);
            if (winner_cost < loser_cost || (winner_cost == loser_cost && winner < loser))
                && exchange_fits(model, &columns, winner, loser)
            {
                // The clique ensures the winning literal is false before
                // the swap. The new box retains an optimum and the warm start.
                bounds.lower[j] = fixed;
                bounds.upper[j] = fixed;
                stats.fixed += 1;
                break;
            }
        }
    }
    if stats.fixed > 0 {
        let mut data = model.data().clone();
        data.variables = bounds;
        *model = Model::new(data)?;
    }
    Ok(stats)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{CancellationToken, NativeOptions};
    use lp_ip_craft::{Bounds, CsrMatrix, ModelData, Sense, VariableKind};
    use std::time::Instant;

    #[test]
    fn binary_dominance_checks_every_row_side_and_the_warm_incumbent() {
        let budget = Budget {
            start: Instant::now(),
            settings: &NativeOptions::default(),
            cancel: &CancellationToken::default(),
            pivots: 0,
        };
        let data = ModelData {
            sense: Sense::Minimize,
            objective: vec![1., 3.],
            objective_offset: 0.,
            variables: Bounds::new(vec![0.; 2], vec![1.; 2]),
            kinds: vec![VariableKind::Binary; 2],
            matrix: CsrMatrix::from_dense(2, 2, &[1., 1., 2., 1.]).unwrap(),
            rows: Bounds::new(vec![1., 1.], vec![1., f64::INFINITY]),
        };
        let mut model = Model::new(data.clone()).unwrap();
        assert_eq!(fix(&mut model, None, 1e-7, &budget).unwrap().fixed, 1);
        assert_eq!(model.variables().lower, [1., 0.]);
        let mut model = Model::new(data.clone()).unwrap();
        assert_eq!(
            fix(&mut model, Some(&[0., 1.]), 1e-7, &budget)
                .unwrap()
                .fixed,
            0
        );
        let mut blocked = data;
        blocked.rows.upper[1] = 1.5;
        let mut model = Model::new(blocked).unwrap();
        assert_eq!(fix(&mut model, None, 1e-7, &budget).unwrap().fixed, 0);
    }
}
