//! Enumerate short pure-binary rows to find exact fixings and conflicts.
use crate::{Budget, incumbent};
use lp_ip_craft::Model;

const MAX_ASSIGNMENTS: usize = 65_536;

#[derive(Default)]
pub(crate) struct Facts {
    pub fixed: Vec<(usize, f64)>,
    pub conflicts: Vec<(usize, usize)>,
    pub rows: u64,
}

pub(crate) fn extract(model: &Model, feasibility: f64, budget: &Budget<'_>) -> Facts {
    let mut result = Facts::default();
    let mut work = 0;
    let matrix = model.matrix();
    for i in 0..model.m() {
        if work >= MAX_ASSIGNMENTS || budget.stop().is_some() {
            break;
        }
        let range = matrix.pattern.indptr[i]..matrix.pattern.indptr[i + 1];
        if !(2..=8).contains(&range.len()) {
            continue;
        }
        let terms: Vec<_> = range
            .map(|k| (matrix.pattern.indices[k], matrix.values[k]))
            .filter(|&(_, a)| a != 0.)
            .collect();
        if terms.len() < 2
            || terms.iter().any(|&(j, a)| {
                !model.kinds()[j].is_integral()
                    || model.variables().lower[j] != 0.
                    || model.variables().upper[j] != 1.
                    || a.fract() != 0.
                    || a.abs() > 2_147_483_648.
            })
        {
            continue;
        }
        let slack = 4. * feasibility;
        let l = incumbent::add(model.rows().lower[i], -slack).map_or(f64::NEG_INFINITY, |v| v.0);
        let u = incumbent::add(model.rows().upper[i], slack).map_or(f64::INFINITY, |v| v.1);
        let mut possible = 0u16;
        let mut together = [0u16; 16];
        let assignments = 1 << terms.len();
        work += assignments;
        for pattern in 0..assignments {
            let activity: f64 = terms
                .iter()
                .enumerate()
                .filter_map(|(k, &(_, a))| (pattern & (1 << k) != 0).then_some(a))
                .sum();
            // The admitted integer terms and every sum fit exactly in f64.
            if activity < l || activity > u {
                continue;
            }
            let mut mask = 0;
            for k in 0..terms.len() {
                // Clique-table convention is 2j for x and 2j+1 for 1−x.
                let lit = 2 * k + usize::from(pattern & (1 << k) == 0);
                mask |= 1u16 << lit;
            }
            possible |= mask;
            for (lit, row) in together.iter_mut().enumerate().take(2 * terms.len()) {
                if mask & (1 << lit) != 0 {
                    *row |= mask;
                }
            }
        }
        if possible == 0 {
            continue;
        }
        result.rows += 1;
        let map = |lit: usize| 2 * terms[lit / 2].0 + lit % 2;
        for (lit, &partners) in together.iter().enumerate().take(2 * terms.len()) {
            if possible & (1 << lit) == 0 {
                result.fixed.push((map(lit) / 2, (lit % 2) as f64));
                continue;
            }
            for other in (lit + 1)..2 * terms.len() {
                if other / 2 != lit / 2
                    && possible & (1 << other) != 0
                    && partners & (1 << other) == 0
                {
                    result.conflicts.push((map(lit), map(other)));
                }
            }
        }
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{CancellationToken, Instant, NativeOptions, Sense};
    use lp_ip_craft::{Bounds, CsrMatrix, ModelData, VariableKind};
    #[test]
    fn parity_of_short_equality_fixes_literal_and_finds_pairs() {
        let model = Model::new(ModelData {
            sense: Sense::Minimize,
            objective: vec![1.; 3],
            objective_offset: 0.,
            variables: Bounds::new(vec![0.; 3], vec![1.; 3]),
            kinds: vec![VariableKind::Binary; 3],
            matrix: CsrMatrix::from_dense(1, 3, &[1., 2., 2.]).unwrap(),
            rows: Bounds::new(vec![2.], vec![2.]),
        })
        .unwrap();
        let budget = Budget {
            start: Instant::now(),
            settings: &NativeOptions::default(),
            cancel: &CancellationToken::default(),
            pivots: 0,
        };
        let facts = extract(&model, 1e-7, &budget);
        assert_eq!(facts.fixed, vec![(0, 0.)]);
        assert!(facts.conflicts.contains(&(2, 4)));
        assert!(facts.conflicts.contains(&(3, 5)));
    }
}
