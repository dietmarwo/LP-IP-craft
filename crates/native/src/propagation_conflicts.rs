//! Learn short clauses only after replaying exact propagation from the
//! stable root box. The discovery node merely proposes integer assumptions.
use crate::{Budget, proof_conflicts::Literal, propagate};
use lp_ip_craft::{Bounds, Model};

const MAX_LITERALS: usize = 8;
const MAX_ASSUMPTIONS: usize = u64::BITS as usize;
const MAX_REPLAYS: u64 = 256;
const EXACT_INTEGER: f64 = 9_007_199_254_740_991.;

pub(crate) struct Replay {
    domain: propagate::Domain,
    pub attempts: u64,
    pub explained: u64,
    pub reason_cores: u64,
    pub general_cores: u64,
}

impl Replay {
    pub fn new(model: &Model, feasibility: f64) -> Self {
        Self {
            domain: propagate::Domain::new(model, true, feasibility),
            attempts: 0,
            explained: 0,
            reason_cores: 0,
            general_cores: 0,
        }
    }

    fn replay(
        &mut self,
        root: &Bounds,
        clause: &[Literal],
        budget: &Budget<'_>,
        explain: bool,
    ) -> (bool, Option<u64>) {
        if self.attempts >= MAX_REPLAYS || budget.stop().is_some() {
            return (false, None);
        }
        self.attempts += 1;
        self.explained += u64::from(explain);
        let mut reasons = explain.then(|| propagate::Reasons::new(root.lower.len()));
        let mut bounds = root.clone();
        let mut changed = Vec::new();
        for (i, &literal) in clause.iter().enumerate() {
            let j = literal.column();
            let active_reason = match literal {
                Literal::Lower(_, value) if value as f64 > bounds.lower[j] => {
                    bounds.lower[j] = value as f64;
                    reasons.as_mut().map(|reasons| &mut reasons.lower[j])
                }
                Literal::Upper(_, value) if (value as f64) < bounds.upper[j] => {
                    bounds.upper[j] = value as f64;
                    reasons.as_mut().map(|reasons| &mut reasons.upper[j])
                }
                _ => continue,
            };
            if let Some(reason) = active_reason {
                *reason = 1 << i;
            }
            if bounds.lower[j] > bounds.upper[j] {
                return (
                    true,
                    reasons.map(|reasons| reasons.lower[j] | reasons.upper[j]),
                );
            }
            changed.push(j);
        }
        let (feasible, reason) = if let Some(reasons) = &mut reasons {
            let feasible = self
                .domain
                .apply_explained(&mut bounds, &mut changed, budget, reasons);
            (feasible, reasons.conflict())
        } else {
            (self.domain.apply(&mut bounds, &mut changed, budget), None)
        };
        self.domain.reset(root, &changed);
        (!feasible, reason)
    }

    fn infeasible(&mut self, root: &Bounds, clause: &[Literal], budget: &Budget<'_>) -> bool {
        self.replay(root, clause, budget, false).0
    }

    /// A one-value probe for a heuristic neighborhood. Both equalities
    /// are tested against the model box, independent of the current dive.
    pub(crate) fn incompatible_values(
        &mut self,
        model: &Model,
        first: (usize, f64),
        second: (usize, f64),
        budget: &Budget<'_>,
    ) -> bool {
        if [first.1, second.1]
            .iter()
            .any(|x| x.abs() > EXACT_INTEGER || *x != x.round())
        {
            return false;
        }
        let (j, value) = first;
        let (k, other) = second;
        self.infeasible(
            model.variables(),
            &[
                Literal::Lower(j, value as i64),
                Literal::Upper(j, value as i64),
                Literal::Lower(k, other as i64),
                Literal::Upper(k, other as i64),
            ],
            budget,
        )
    }

    pub fn learn(
        &mut self,
        model: &Model,
        path: &[(usize, f64, f64)],
        budget: &Budget<'_>,
    ) -> Option<Vec<Literal>> {
        if self.attempts >= MAX_REPLAYS {
            return None;
        }
        let root = model.variables();
        let binary =
            |j: usize| model.kinds()[j].is_integral() && root.lower[j] == 0. && root.upper[j] == 1.;
        let mut clause = Vec::new();
        for &(j, lower, upper) in path {
            if !binary(j) {
                continue;
            }
            let lower = lower.max(0.);
            let upper = upper.min(1.);
            if lower == upper
                && matches!(lower, 0. | 1.)
                && !clause.iter().any(|literal: &Literal| literal.column() == j)
            {
                clause.push(Literal::binary(j, lower == 1.));
            }
            if clause.len() == MAX_LITERALS {
                break;
            }
        }
        if clause.is_empty() || !self.infeasible(root, &clause, budget) {
            let mut assumptions = Vec::new();
            for &(j, lower, upper) in path {
                if !model.kinds()[j].is_integral() {
                    continue;
                }
                let lower = lower.ceil();
                let upper = upper.floor();
                let candidates = [
                    (lower.abs() <= EXACT_INTEGER && lower > root.lower[j].ceil())
                        .then_some(Literal::Lower(j, lower as i64)),
                    (upper.abs() <= EXACT_INTEGER && upper < root.upper[j].floor())
                        .then_some(Literal::Upper(j, upper as i64)),
                ];
                for literal in candidates.into_iter().flatten() {
                    if assumptions.len() < MAX_ASSUMPTIONS && !assumptions.contains(&literal) {
                        assumptions.push(literal);
                    }
                }
                if assumptions.len() == MAX_ASSUMPTIONS {
                    break;
                }
            }
            if assumptions.is_empty()
                || (assumptions.len() == clause.len()
                    && assumptions.iter().all(|literal| clause.contains(literal)))
            {
                return None;
            }
            let (_, reasons) = self.replay(root, &assumptions, budget, true);
            let reasons = reasons?;
            if reasons == 0 || reasons.count_ones() as usize > MAX_LITERALS {
                return None;
            }
            clause = assumptions
                .into_iter()
                .enumerate()
                .filter_map(|(i, literal)| (reasons & (1 << i) != 0).then_some(literal))
                .collect();
            // The reason mask proposes a core. Its own independent replay
            // must prove infeasible before any prunes or implications use it.
            if !self.infeasible(root, &clause, budget) {
                return None;
            }
            self.reason_cores += 1;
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
        self.general_cores += u64::from(clause.iter().any(|literal| !binary(literal.column())));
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
            Some(vec![Literal::Lower(0, 1), Literal::Lower(1, 1)])
        );
        assert_eq!(
            replay.learn(&model, &[(0, 0., 0.), (1, 1., 1.)], &budget),
            None
        );
    }

    #[test]
    fn reason_replay_recovers_a_conflict_across_a_deep_branch_path() {
        const COLUMNS: usize = 16;
        let mut a = vec![0.; 3 * COLUMNS];
        a[0] = 1.;
        a[1] = 1.;
        a[COLUMNS] = -1.;
        a[COLUMNS + 2] = 1.;
        a[2 * COLUMNS + 2] = -1.;
        a[2 * COLUMNS + 3] = 1.;
        let model = Model::new(ModelData {
            sense: Sense::Minimize,
            objective: vec![0.; COLUMNS],
            objective_offset: 0.,
            variables: Bounds::new(vec![0.; COLUMNS], vec![1.; COLUMNS]),
            kinds: vec![VariableKind::Binary; COLUMNS],
            matrix: CsrMatrix::from_dense(3, COLUMNS, &a).unwrap(),
            rows: Bounds::new(vec![f64::NEG_INFINITY; 3], vec![1., 0., 0.]),
        })
        .unwrap();
        let settings = NativeOptions::default();
        let budget = Budget {
            start: Instant::now(),
            settings: &settings,
            cancel: &CancellationToken::default(),
            pivots: 0,
        };
        let mut path: Vec<_> = (3..COLUMNS).map(|j| (j, 1., 1.)).collect();
        path.push((1, 1., 1.));
        let mut replay = Replay::new(&model, 1e-7);
        assert_eq!(
            replay.learn(&model, &path, &budget),
            Some(vec![Literal::Lower(1, 1), Literal::Lower(3, 1)])
        );
        assert_eq!((replay.explained, replay.reason_cores), (1, 1));

        path[0] = (3, 0., 0.);
        assert_eq!(replay.learn(&model, &path, &budget), None);
        assert_eq!(replay.reason_cores, 1);
    }

    #[test]
    fn general_integer_conflict_replays_and_propagates_the_opposite_bound() {
        let model = Model::new(ModelData {
            sense: Sense::Minimize,
            objective: vec![0.; 2],
            objective_offset: 0.,
            variables: Bounds::new(vec![0.; 2], vec![8.; 2]),
            kinds: vec![VariableKind::Integer; 2],
            matrix: CsrMatrix::from_dense(1, 2, &[1., 1.]).unwrap(),
            rows: Bounds::new(vec![f64::NEG_INFINITY], vec![6.]),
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
        let core = replay
            .learn(&model, &[(1, 4., 8.), (0, 4., 8.)], &budget)
            .unwrap();
        assert_eq!(core, [Literal::Lower(0, 4), Literal::Lower(1, 4)]);
        assert_eq!(replay.general_cores, 1);
        let mut pool = crate::proof_conflicts::Pool::default();
        assert!(pool.add_primal(core));
        let mut changes = Vec::new();
        let mut closed = f64::INFINITY;
        let mut x_high = Bounds::new(vec![4., 0.], vec![8.; 2]);
        assert!(pool.apply(&mut x_high, &mut changes, &mut closed));
        assert_eq!(x_high.upper, [8., 3.]);
        assert_eq!(changes, [1]);
        let mut sibling = Bounds::new(vec![0., 4.], vec![3., 8.]);
        changes.clear();
        assert!(pool.apply(&mut sibling, &mut changes, &mut closed));
        assert!(changes.is_empty());
        let mut conflict = Bounds::new(vec![4.; 2], vec![8.; 2]);
        assert!(!pool.apply(&mut conflict, &mut changes, &mut closed));
    }
}
