//! Learn short binary clauses only after replaying exact propagation from
//! the stable root box. The discovery node merely proposes assumptions.
use crate::{Budget, propagate};
use lp_ip_craft::{Bounds, Model};

const MAX_LITERALS: usize = 8;
const MAX_REPLAYS: u64 = 256;

pub(crate) struct Replay {
    domain: propagate::Domain,
    pub attempts: u64,
}

impl Replay {
    pub fn new(model: &Model, feasibility: f64) -> Self {
        Self {
            domain: propagate::Domain::new(model, true, feasibility),
            attempts: 0,
        }
    }

    fn infeasible(&mut self, root: &Bounds, clause: &[(usize, bool)], budget: &Budget<'_>) -> bool {
        if self.attempts >= MAX_REPLAYS || budget.stop().is_some() {
            return false;
        }
        self.attempts += 1;
        let mut bounds = root.clone();
        let mut changed = Vec::new();
        for &(j, one) in clause {
            let value = f64::from(one);
            bounds.lower[j] = value;
            bounds.upper[j] = value;
            changed.push(j);
        }
        let feasible = self.domain.apply(&mut bounds, &mut changed, budget);
        self.domain.reset(root, &changed);
        !feasible
    }

    pub fn learn(
        &mut self,
        model: &Model,
        path: &[(usize, f64, f64)],
        budget: &Budget<'_>,
    ) -> Option<Vec<(usize, bool)>> {
        if self.attempts >= MAX_REPLAYS {
            return None;
        }
        let root = model.variables();
        let mut clause = Vec::new();
        for &(j, lower, upper) in path {
            if model.kinds()[j].is_integral() && root.lower[j] == 0. && root.upper[j] == 1. {
                let lower = lower.max(0.);
                let upper = upper.min(1.);
                if lower == upper
                    && matches!(lower, 0. | 1.)
                    && !clause.iter().any(|&(col, _)| col == j)
                {
                    clause.push((j, lower == 1.));
                }
                if clause.len() == MAX_LITERALS {
                    break;
                }
            }
        }
        if clause.is_empty() || !self.infeasible(root, &clause, budget) {
            return None;
        }
        let mut i = 0;
        while clause.len() > 1 && i < clause.len() {
            let mut short = clause.clone();
            short.remove(i);
            if self.infeasible(root, &short, budget) {
                clause = short;
            } else {
                i += 1;
            }
        }
        clause.sort_unstable();
        Some(clause)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{CancellationToken, Instant, NativeOptions, Sense};
    use lp_ip_craft::{CsrMatrix, ModelData, VariableKind};

    #[test]
    fn replay_minimizes_a_conflict_without_learning_from_a_sibling() {
        let model = Model::new(ModelData {
            sense: Sense::Maximize,
            objective: vec![1.; 3],
            objective_offset: 0.,
            variables: Bounds::new(vec![0.; 3], vec![1.; 3]),
            kinds: vec![VariableKind::Binary; 3],
            matrix: CsrMatrix::from_dense(1, 3, &[1., 1., 0.]).unwrap(),
            rows: Bounds::new(vec![f64::NEG_INFINITY], vec![1.]),
        })
        .unwrap();
        let settings = NativeOptions::default();
        let budget = Budget {
            start: Instant::now(),
            settings: &settings,
            cancel: &CancellationToken::default(),
            pivots: 0,
        };
        let mut replay = Replay::new(&model, 1e-7);
        assert_eq!(
            replay.learn(&model, &[(2, 1., 1.), (0, 1., 1.), (1, 1., 1.)], &budget),
            Some(vec![(0, true), (1, true)])
        );
        assert_eq!(
            replay.learn(&model, &[(0, 0., 0.), (1, 1., 1.)], &budget),
            None
        );
    }
}
