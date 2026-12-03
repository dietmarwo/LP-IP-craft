//! Short cutoff clauses derived by rechecking the dual on a root-sized box.
use crate::*;
use lp_ip_craft::PreparedDualBound;

/// One closed integer half-space assumed by a conflict proof.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum Literal {
    Lower(usize, i64),
    Upper(usize, i64),
}

impl Literal {
    pub fn binary(column: usize, one: bool) -> Self {
        if one {
            Self::Lower(column, 1)
        } else {
            Self::Upper(column, 0)
        }
    }

    pub fn column(self) -> usize {
        match self {
            Self::Lower(j, _) | Self::Upper(j, _) => j,
        }
    }

    /// Returns whether the entire box satisfies or excludes the assumption.
    fn state(self, bounds: &Bounds) -> Option<bool> {
        match self {
            Self::Lower(j, value) => {
                let threshold = value as f64;
                if bounds.lower[j] >= threshold {
                    Some(true)
                } else if bounds.upper[j] < threshold {
                    Some(false)
                } else {
                    None
                }
            }
            Self::Upper(j, value) => {
                let threshold = value as f64;
                if bounds.upper[j] <= threshold {
                    Some(true)
                } else if bounds.lower[j] > threshold {
                    Some(false)
                } else {
                    None
                }
            }
        }
    }

    fn forbid(self, bounds: &mut Bounds) -> bool {
        match self {
            Self::Lower(j, value) => {
                let upper = (value - 1) as f64;
                if upper < bounds.lower[j] {
                    return false;
                }
                bounds.upper[j] = bounds.upper[j].min(upper);
            }
            Self::Upper(j, value) => {
                let lower = (value + 1) as f64;
                if lower > bounds.upper[j] {
                    return false;
                }
                bounds.lower[j] = bounds.lower[j].max(lower);
            }
        }
        true
    }
}

struct Clause {
    literals: Vec<Literal>,
    lower_bound: f64,
}

#[derive(Default)]
pub(crate) struct Pool {
    clauses: Vec<Clause>,
    pub learned: u64,
    pub primal_learned: u64,
    pub prunes: u64,
    pub implications: u64,
}

impl Pool {
    pub(crate) fn learn(
        &mut self,
        model: &Model,
        root: &Bounds,
        local: &Bounds,
        dual: &Duals,
        upper: f64,
        budget: &Budget<'_>,
    ) -> Result<()> {
        if self.clauses.len() >= budget.settings.proof_conflict_limit
            || !upper.is_finite()
            || budget.stop().is_some()
        {
            return Ok(());
        }
        let mut candidates: Vec<_> = (0..model.n())
            .filter(|&j| {
                model.kinds()[j].is_integral()
                    && root.lower[j] == 0.
                    && root.upper[j] == 1.
                    && local.lower[j] == local.upper[j]
                    && matches!(local.lower[j], 0. | 1.)
            })
            .map(|j| {
                let value = local.lower[j];
                let gain = oriented(model, dual.reduced_costs[j]) * (2. * value - 1.);
                (j, value, gain)
            })
            .collect();
        if candidates.len() < 2 {
            return Ok(());
        }
        candidates.sort_unstable_by(|a, b| b.2.total_cmp(&a.2).then(a.0.cmp(&b.0)));
        let mut prepared = PreparedDualBound::new(model, root, &dual.row_duals)?;
        let mut used = Vec::new();
        for &(j, value, _) in candidates.iter().take(8) {
            prepared.set_bound(j, value, value)?;
            used.push(Literal::binary(j, value == 1.));
            if let Some(lower_bound) = prepared
                .bound()
                .bound
                .map(|b| oriented(model, b))
                .filter(|&b| b >= upper)
            {
                used.sort_unstable();
                if !self.clauses.iter().any(|row| row.literals == used) {
                    self.clauses.push(Clause {
                        literals: used,
                        lower_bound,
                    });
                    self.learned += 1;
                }
                break;
            }
        }
        Ok(())
    }

    pub fn add_primal(&mut self, literals: Vec<Literal>) -> bool {
        if self
            .clauses
            .iter()
            .any(|clause| clause.literals == literals && clause.lower_bound.is_infinite())
        {
            return false;
        }
        self.clauses.push(Clause {
            literals,
            lower_bound: f64::INFINITY,
        });
        self.primal_learned += 1;
        true
    }

    /// A forbidden assignment may be dropped wherever the same literals
    /// recur. The excluded objective region remains in the global bound.
    pub(crate) fn apply(
        &mut self,
        bounds: &mut Bounds,
        changes: &mut Vec<usize>,
        closed: &mut f64,
    ) -> bool {
        'clauses: for clause in &self.clauses {
            let mut open = None;
            for &literal in &clause.literals {
                match literal.state(bounds) {
                    Some(false) => continue 'clauses,
                    Some(true) => (),
                    None if open.replace(literal).is_some() => continue 'clauses,
                    None => (),
                }
            }
            *closed = closed.min(clause.lower_bound);
            if let Some(literal) = open.filter(|literal| literal.forbid(bounds)) {
                changes.push(literal.column());
                self.implications += 1;
            } else {
                self.prunes += 1;
                return false;
            }
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use lp_ip_craft::{CsrMatrix, ModelData, VariableKind};

    #[test]
    fn a_cutoff_clause_excludes_only_its_verified_binary_box() {
        let model = Model::new(ModelData {
            sense: Sense::Minimize,
            objective: vec![2., 2.],
            objective_offset: 1.,
            variables: Bounds::new(vec![0.; 2], vec![1.; 2]),
            kinds: vec![VariableKind::Binary; 2],
            matrix: CsrMatrix::from_dense(0, 2, &[]).unwrap(),
            rows: Bounds::new(vec![], vec![]),
        })
        .unwrap();
        let dual = Duals {
            row_duals: vec![],
            reduced_costs: vec![2., 2.],
        };
        let settings = NativeOptions {
            proof_conflict_limit: 16,
            ..NativeOptions::default()
        };
        let cancel = CancellationToken::default();
        let budget = Budget {
            start: Instant::now(),
            settings: &settings,
            cancel: &cancel,
            pivots: 0,
        };
        let root = model.variables();
        let fixed = Bounds::new(vec![1.; 2], vec![1.; 2]);
        let mut pool = Pool::default();
        pool.learn(&model, root, &fixed, &dual, 5.1, &budget)
            .unwrap();
        assert_eq!(pool.learned, 0);
        pool.learn(&model, root, &fixed, &dual, 4.9, &budget)
            .unwrap();
        assert_eq!(pool.learned, 1);
        let mut bound = f64::INFINITY;
        let mut changed = Vec::new();
        assert!(pool.apply(&mut root.clone(), &mut changed, &mut bound));
        assert!(changed.is_empty() && bound.is_infinite());
        let mut partial = Bounds::new(vec![1., 0.], vec![1., 1.]);
        assert!(pool.apply(&mut partial, &mut changed, &mut bound));
        assert_eq!(changed, [1]);
        assert_eq!(partial.upper, [1., 0.]);
        assert!((4.9..=5.).contains(&bound));
        assert!(!pool.apply(&mut fixed.clone(), &mut changed, &mut bound));
    }
}
