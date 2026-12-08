//! A bounded pool of globally valid rows, following the separation and
//! inactive-cut aging in HiGHS's HighsCutPool::separate (MIT, 68b9b17).
//! Each row is in the column space of one general serial search.
use lp_ip_craft::{Bounds, CsrMatrix, Model, ModelData, Result};

use crate::{
    Budget,
    certified_cuts::{self, Cut},
    incumbent, mixed, propagate,
};

pub(crate) const MAX_PENDING: usize = 256;
const MAX_ACTIVE: usize = 128;
const MAX_ROUNDS: u64 = 64;
const MAX_AGE: u8 = 30;
const MAX_LP_AGE: u8 = 10;
const MAX_ROW_TERMS: usize = 128;
const CUTS_PER_ROUND: usize = 8;
const EXACT_WORK_PER_ROUND: u64 = 100_000;

#[derive(Eq, Hash, PartialEq)]
struct Key {
    terms: Vec<(usize, u64)>,
    rhs: u64,
}

impl Key {
    fn new(cut: &Cut) -> Self {
        Self {
            terms: cut.terms.iter().map(|&(j, c)| (j, c.to_bits())).collect(),
            rhs: if cut.rhs == 0. { 0 } else { cut.rhs.to_bits() },
        }
    }
}

struct Entry {
    row: Cut,
    key: Key,
    from_root: bool,
    age: u8,
}

struct Active {
    cut: Entry,
    row: usize,
}

struct Propagation {
    model: Model,
    integer: propagate::Domain,
    mixed: mixed::Domain,
}

#[derive(Default)]
pub(crate) struct Pool {
    pending: Vec<Entry>,
    // Enclosed MIR rows are already power-of-two scaled. Use the actual
    // binary64 row as the key, without rounding or merging near duplicates.
    active: Vec<Active>,
    propagation: Option<Propagation>,
    pub root_progress: f64,
    pub retired: u64,
    pub propagated: u64,
    pub propagation_conflicts: u64,
    pub rounds: u64,
    pub added: u64,
    pub reused: u64,
    pub stage4_reused: [u64; 2],
    pub expired: u64,
    pub exact_work: u64,
    pub extend_failures: u64,
}

impl Pool {
    pub fn seed(&mut self, cuts: Vec<Cut>) {
        self.insert(cuts, true);
    }

    /// A root restart tightens the previous domain in the same column
    /// space. Pending rows derived over that wider box stay valid.
    pub fn carry_root_cuts(&mut self, prior: Self) {
        self.seed(prior.pending.into_iter().map(|entry| entry.row).collect());
    }

    fn insert(&mut self, cuts: Vec<Cut>, from_root: bool) {
        for row in cuts {
            if self.pending.len() >= MAX_PENDING {
                break;
            }
            if row.terms.is_empty() || row.terms.len() > MAX_ROW_TERMS {
                continue;
            }
            let key = Key::new(&row);
            if !self.active.iter().any(|active| active.cut.key == key)
                && !self.pending.iter().any(|entry| entry.key == key)
            {
                self.pending.push(Entry {
                    row,
                    key,
                    from_root,
                    age: 0,
                });
            }
        }
    }

    pub fn available(&self, source: &str, has_implications: bool) -> bool {
        self.rounds < MAX_ROUNDS
            && self.active.len() < MAX_ACTIVE
            && (source != "root_pool" || !self.pending.is_empty() || has_implications)
    }

    pub fn age_active(&mut self, x: &[f64], row_duals: &[f64]) -> Vec<usize> {
        let mut retired = Vec::new();
        for active in &mut self.active {
            let cut = &mut active.cut;
            let activity = incumbent::dot(cut.row.terms.iter().map(|&(j, a)| (a, x[j])), 0.);
            let slack = row_duals[active.row] == 0.
                && activity.is_some_and(|(_, upper)| {
                    upper < cut.row.rhs - 1e-6 * (1. + cut.row.rhs.abs())
                });
            cut.age = if slack {
                (cut.age + 1).min(MAX_LP_AGE)
            } else {
                0
            };
            if cut.age == MAX_LP_AGE {
                retired.push(active.row);
            }
        }
        retired
    }

    /// Revise row indices after the solver accepts a compacted LP.
    pub fn retire(&mut self, rows: &[usize]) {
        let mut active_rows = Vec::with_capacity(self.active.len() - rows.len());
        for mut active in self.active.drain(..) {
            match rows.binary_search(&active.row) {
                Ok(_) => {
                    active.cut.age = 0;
                    if self.pending.len() < MAX_PENDING {
                        self.pending.push(active.cut);
                    }
                }
                Err(before) => {
                    active.row -= before;
                    active_rows.push(active);
                }
            }
        }
        self.active = active_rows;
        self.retired += rows.len() as u64;
    }

    /// Rebuild only the small cut subsystem on each matrix or global box change.
    pub fn reset_propagation(
        &mut self,
        base: &Model,
        bounds: &Bounds,
        feasibility: f64,
    ) -> Result<()> {
        if self.active.is_empty() {
            self.propagation = None;
            return Ok(());
        }
        let (mut indptr, mut indices, mut values) = (vec![0], Vec::new(), Vec::new());
        let mut rhs = Vec::with_capacity(self.active.len());
        for active in &self.active {
            for &(j, a) in &active.cut.row.terms {
                indices.push(j);
                values.push(a);
            }
            indptr.push(values.len());
            rhs.push(active.cut.row.rhs);
        }
        let model = Model::new(ModelData {
            sense: base.sense(),
            objective: base.objective().to_vec(),
            objective_offset: base.objective_offset(),
            kinds: base.kinds().to_vec(),
            variables: bounds.clone(),
            matrix: CsrMatrix::new(rhs.len(), base.n(), indptr, indices, values),
            rows: Bounds::new(vec![f64::NEG_INFINITY; rhs.len()], rhs),
        })?;
        self.propagation = Some(Propagation {
            integer: propagate::Domain::new(&model, true, feasibility),
            mixed: mixed::Domain::new(&model, true, feasibility),
            model,
        });
        Ok(())
    }

    pub fn propagate(
        &mut self,
        bounds: &mut Bounds,
        changed: &mut Vec<usize>,
        budget: &Budget<'_>,
    ) -> bool {
        let Some(propagation) = &mut self.propagation else {
            return true;
        };
        let before = changed.len();
        let feasible = propagation.integer.apply(bounds, changed, budget)
            && propagation
                .mixed
                .apply(&propagation.model, bounds, changed, budget);
        self.propagated += (changed.len() - before) as u64;
        self.propagation_conflicts += u64::from(!feasible);
        feasible
    }

    /// Use only the global model's rows and bounds for derivation. The
    /// current LP point chooses MIR anchors and scores cuts, but the node
    /// box and the node's tableau are never used to justify a pooled row.
    pub fn separate(
        &mut self,
        global: &Model,
        current: &Model,
        x: &[f64],
        implied: Vec<Cut>,
        budget: &Budget<'_>,
        feasibility: f64,
    ) -> Vec<Cut> {
        self.rounds += 1;
        self.insert(implied, false);
        let cap = budget.settings.cut_exact_work.min(EXACT_WORK_PER_ROUND);
        if cap > 0
            && budget.settings.node_separation
            && budget.settings.node_cut_source != "root_pool"
        {
            let (cuts, work) = certified_cuts::node_mir(global, x, budget, cap, feasibility);
            self.exact_work += work;
            self.insert(cuts, false);
        }
        self.price(current, x)
    }

    fn price(&mut self, model: &Model, x: &[f64]) -> Vec<Cut> {
        let mut violated = Vec::new();
        let previous = self.pending.len();
        self.pending.retain_mut(|entry| {
            if certified_cuts::efficacy(&entry.row, x) > 1e-6 {
                entry.age = 0;
                violated.push(entry.row.clone());
            } else {
                entry.age += 1;
            }
            entry.age < MAX_AGE
        });
        self.expired += (previous - self.pending.len()) as u64;
        let limit = CUTS_PER_ROUND.min(MAX_ACTIVE - self.active.len());
        certified_cuts::select(model, violated, x, limit, MAX_ROW_TERMS)
    }

    /// Commit only after the LP successfully accepts the extended matrix.
    pub fn activate(&mut self, cuts: &[Cut], first_row: usize) {
        for (index, cut) in cuts.iter().enumerate() {
            let key = Key::new(cut);
            if let Some(i) = self.pending.iter().position(|entry| entry.key == key) {
                let mut entry = self.pending.remove(i);
                entry.age = 0;
                self.reused += u64::from(entry.from_root);
                if let Some(index) = crate::cut_effort::STAGE4
                    .iter()
                    .position(|&family| family == entry.row.family)
                {
                    self.stage4_reused[index] += u64::from(entry.from_root);
                }
                self.active.push(Active {
                    cut: entry,
                    row: first_row + index,
                });
            }
        }
        self.added += cuts.len() as u64;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use lp_ip_craft::{Bounds, CsrMatrix, ModelData, Sense, VariableKind};

    #[test]
    fn queued_nodes_add_global_mir_and_keep_checked_bounds() {
        use crate::{NativeOptions, NativeSolver};
        use lp_ip_craft::{CancellationToken, LpIpSolver, Options, Status};

        let n = 12;
        let coefficients: Vec<_> = (0..4)
            .flat_map(|i| (0..n).map(move |j| if j / 3 == i { 2. } else { 0. }))
            .collect();
        let model = Model::new(ModelData {
            sense: Sense::Maximize,
            objective: vec![1.; n],
            objective_offset: 0.,
            variables: Bounds::new(vec![0.; n], vec![1.; n]),
            kinds: vec![VariableKind::Binary; n],
            matrix: CsrMatrix::from_dense(4, n, &coefficients).unwrap(),
            rows: Bounds::new(vec![f64::NEG_INFINITY; 4], vec![3.; 4]),
        })
        .unwrap();
        let settings = NativeOptions {
            presolve: false,
            dive_node_limit: 1,
            incumbent_heuristic: false,
            node_separation: true,
            node_limit: None,
            ..NativeOptions::default()
        };
        for limit in [None, Some(3)] {
            let result = NativeSolver::new(NativeOptions {
                node_limit: limit,
                ..settings.clone()
            })
            .solve(
                &model,
                &Options::default(),
                None,
                &CancellationToken::default(),
            )
            .unwrap();
            let bound = result.best_bound.unwrap();
            assert!(bound >= 4., "maximization upper bound {bound}");
            let added = result
                .backend
                .effective_options
                .iter()
                .find(|(k, _)| k == "diagnostics.node_cuts_added")
                .unwrap()
                .1
                .parse::<u64>()
                .unwrap();
            assert!(added > 0);
            if limit.is_none() {
                assert_eq!(result.status, Status::Optimal);
                assert_eq!(result.evaluation.unwrap().objective, 4.);
            } else {
                assert_eq!(result.status, Status::NodeLimit);
            }
        }
    }

    #[test]
    fn retires_zero_priced_rows_and_reprices_them_for_a_sibling() {
        use lp_ip_craft::CancellationToken;
        let model = Model::new(ModelData {
            sense: Sense::Maximize,
            objective: vec![1.; 2],
            objective_offset: 0.,
            variables: Bounds::new(vec![0.; 2], vec![1.; 2]),
            kinds: vec![VariableKind::Binary; 2],
            matrix: CsrMatrix::from_dense(1, 2, &[2., 2.]).unwrap(),
            rows: Bounds::new(vec![f64::NEG_INFINITY], vec![3.]),
        })
        .unwrap();
        let mut pool = Pool::default();
        pool.seed(vec![Cut {
            terms: vec![(0, 1.), (1, 1.)],
            rhs: 1.,
            family: "mir",
        }]);
        let selected = pool.price(&model, &[0.75, 0.75]);
        pool.activate(&selected, 1);
        let mut bounds = model.variables().clone();
        bounds.lower[0] = 1.;
        pool.reset_propagation(&model, model.variables(), 1e-7)
            .unwrap();
        let mut changed = vec![0];
        let settings = crate::NativeOptions::default();
        let budget = Budget {
            start: std::time::Instant::now(),
            settings: &settings,
            cancel: &CancellationToken::default(),
            pivots: 0,
        };
        assert!(pool.propagate(&mut bounds, &mut changed, &budget));
        assert_eq!(bounds.upper[1], 0.);
        for _ in 0..MAX_LP_AGE {
            assert!(pool.age_active(&[0., 0.], &[0., -1.]).is_empty());
        }
        for _ in 1..MAX_LP_AGE {
            assert!(pool.age_active(&[0., 0.], &[0., 0.]).is_empty());
        }
        let expired = pool.age_active(&[0., 0.], &[0., 0.]);
        assert_eq!(expired, vec![1]);
        pool.retire(&expired);
        pool.reset_propagation(&model, model.variables(), 1e-7)
            .unwrap();
        assert_eq!(pool.retired, 1);
        assert!(!pool.price(&model, &[0.75, 0.75]).is_empty());
    }

    #[test]
    fn ages_inactive_rows_and_only_commits_after_insertion() {
        let model = Model::new(ModelData {
            sense: Sense::Maximize,
            objective: vec![1.; 2],
            objective_offset: 0.,
            variables: Bounds::new(vec![0.; 2], vec![1.; 2]),
            kinds: vec![VariableKind::Binary; 2],
            matrix: CsrMatrix::from_dense(1, 2, &[2., 2.]).unwrap(),
            rows: Bounds::new(vec![f64::NEG_INFINITY], vec![3.]),
        })
        .unwrap();
        let cut = Cut {
            terms: vec![(0, 1.), (1, 1.)],
            rhs: 1.,
            family: "aggregated_cover",
        };
        let mut pool = Pool::default();
        pool.seed(vec![cut.clone(), cut.clone()]);
        assert_eq!(pool.pending.len(), 1);
        assert_eq!(pool.price(&model, &[0.75, 0.75]).len(), 1);
        assert_eq!(pool.price(&model, &[0.75, 0.75]).len(), 1);
        for _ in 0..MAX_AGE {
            assert!(pool.price(&model, &[0., 0.]).is_empty());
        }
        assert_eq!(pool.expired, 1);
        pool.seed(vec![cut]);
        let selected = pool.price(&model, &[0.75, 0.75]);
        pool.activate(&selected, model.m());
        pool.seed(selected);
        assert!(pool.pending.is_empty());
        assert_eq!((pool.added, pool.reused), (1, 1));
        assert_eq!(pool.stage4_reused, [0, 1]);
    }
}
