//! Clique cuts from rows that link two exactly-one groups.
//!
//! Let a row's columns lie in two exactly-one groups G and H, directly or
//! through continuous columns that a group equality defines (dates). Picking
//! `p` in G and `q` in H gives the row activity `a_p + b_q`, since every other
//! group column is zero. With both groups sorted by value, the pairs that
//! violate a side by more than the margin form a staircase, and every step
//! `{p : a_p > α} ∪ {q : b_q ≤ β}` is a clique: any two of its columns
//! conflict, and each group picks one column. For a precedence row with lag
//! `d`, `Σ t x[j,t] − Σ t x[i,t] ≥ d`, a step says that the successor starts by
//! `β` only if the predecessor starts by `β − d`.
//!
//! Conflicts are decided in exact dyadic arithmetic on the row data, and a
//! pair conflicts only if it violates the side by more than four times the
//! feasibility tolerance. Every cut is therefore valid for the exactly
//! feasible points and for those the final checks accept within tolerance.
//! The LP point only chooses which steps to add.
use crate::dyadic::Dy;
use crate::*;
use std::cmp::Ordering;
use std::collections::{BTreeSet, HashMap};

/// Bound on the columns of the two groups of one row.
const MAX_LINK_COLUMNS: usize = 4096;
/// Bound on the steps kept per model.
const MAX_STEPS: usize = 1 << 20;

#[derive(Default)]
pub(crate) struct Stats {
    /// Row sides that link two exactly-one groups.
    pub rows: u64,
    /// Maximal cliques (steps) over all linked sides.
    pub candidates: u64,
    pub rounds: u64,
    pub added: u64,
    /// Steps skipped because an existing row contains them.
    pub duplicates: u64,
    pub nodes: u64,
    pub pivots: u64,
}

/// One linked row side: the groups' columns in conflict order, and the
/// maximal steps as prefix lengths `(left, right)`.
struct Link {
    left: Vec<usize>,
    right: Vec<usize>,
    steps: Vec<(usize, usize)>,
}

/// Columns of each clique row (all coefficients 1, upper side 1), to skip
/// cuts that an existing row already contains.
pub(crate) struct Existing {
    rows: Vec<Vec<usize>>,
    by_column: HashMap<usize, Vec<usize>>,
}

impl Existing {
    pub(crate) fn new(model: &Model) -> Self {
        let a = model.matrix();
        let mut out = Self {
            rows: Vec::new(),
            by_column: HashMap::new(),
        };
        for i in 0..model.m() {
            let range = a.pattern.indptr[i]..a.pattern.indptr[i + 1];
            if range.len() >= 2
                && model.rows().upper[i] == 1.
                && a.values[range.clone()].iter().all(|&v| v == 1.)
            {
                out.insert(a.pattern.indices[range].to_vec());
            }
        }
        out
    }

    fn insert(&mut self, mut columns: Vec<usize>) {
        columns.sort_unstable();
        let id = self.rows.len();
        for &j in &columns {
            self.by_column.entry(j).or_default().push(id);
        }
        self.rows.push(columns);
    }

    /// Whether a row contains every column of `clique` (sorted).
    pub(crate) fn contains(&self, clique: &[usize]) -> bool {
        let Some(first) = clique.first() else {
            return true;
        };
        self.by_column.get(first).is_some_and(|ids| {
            ids.iter().any(|&id| {
                let row = &self.rows[id];
                row.len() >= clique.len() && clique.iter().all(|j| row.binary_search(j).is_ok())
            })
        })
    }

    /// Keeps the cuts no row contains and records them; returns the number
    /// dropped.
    pub(crate) fn retain_new(&mut self, cuts: &mut Vec<certified_cuts::Cut>) -> usize {
        let before = cuts.len();
        cuts.retain_mut(|cut| {
            cut.terms.sort_unstable_by_key(|t| t.0);
            let columns: Vec<usize> = cut.terms.iter().map(|t| t.0).collect();
            let unit = cut.rhs == 1. && cut.terms.iter().all(|t| t.1 == 1.);
            if unit && self.contains(&columns) {
                return false;
            }
            if unit {
                self.insert(columns);
            }
            true
        });
        before - cuts.len()
    }
}

/// Row sides whose columns lie in exactly two exactly-one groups.
fn links(model: &Model, feasibility: f64, budget: &Budget<'_>) -> Vec<Link> {
    let groups = grouped::groups(model);
    if groups.len() < 2 {
        return Vec::new();
    }
    let mut membership = vec![None; model.n()];
    let mut group_rows = BTreeSet::new();
    for (g, columns) in groups.iter().enumerate() {
        for &j in columns {
            membership[j] = Some(g);
        }
    }
    let a = model.matrix();
    for i in 0..model.m() {
        let range = a.pattern.indptr[i]..a.pattern.indptr[i + 1];
        let columns = &a.pattern.indices[range];
        if columns
            .first()
            .and_then(|&j| membership[j])
            .is_some_and(|g| {
                groups[g].len() == columns.len()
                    && columns.iter().all(|&j| membership[j] == Some(g))
            })
        {
            group_rows.insert(i);
        }
    }
    let dates = grouped::definitions_with_aliases(model, &groups, budget);
    let Some(margin) = Dy::from_f64(4. * feasibility) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    let mut steps = 0usize;
    let mut value = vec![None::<Dy>; model.n()];
    let mut touched = Vec::new();
    'rows: for i in 0..model.m() {
        if budget.stop().is_some() || steps >= MAX_STEPS {
            break;
        }
        if group_rows.contains(&i) {
            continue;
        }
        for &j in &touched {
            value[j] = None;
        }
        touched.clear();
        let mut pair = [None::<usize>; 2];
        let range = a.pattern.indptr[i]..a.pattern.indptr[i + 1];
        for (&j, &c) in a.pattern.indices[range.clone()]
            .iter()
            .zip(&a.values[range])
        {
            let Some(c) = Dy::from_f64(c) else {
                continue 'rows;
            };
            let terms: Vec<(usize, Dy)> = if membership[j].is_some() {
                vec![(j, c)]
            } else if let Some((_, defined)) = &dates[j] {
                let mut terms = Vec::with_capacity(defined.len());
                for &(k, v) in defined {
                    let Some(v) = Dy::from_f64(v).and_then(|v| v.mul(&c)) else {
                        continue 'rows;
                    };
                    terms.push((k, v));
                }
                terms
            } else {
                continue 'rows;
            };
            for (k, v) in terms {
                let g = membership[k].expect("group column");
                if !pair.contains(&Some(g)) {
                    match pair.iter().position(|p| p.is_none()) {
                        Some(slot) => pair[slot] = Some(g),
                        None => continue 'rows,
                    }
                }
                let sum = match &value[k] {
                    Some(old) => old.add(&v),
                    None => {
                        touched.push(k);
                        Some(v)
                    }
                };
                let Some(sum) = sum else {
                    continue 'rows;
                };
                value[k] = Some(sum);
            }
        }
        let [Some(g), Some(h)] = pair else {
            continue;
        };
        if groups[g].len() + groups[h].len() > MAX_LINK_COLUMNS {
            continue;
        }
        let values = |group: usize, sign: &Dy| -> Option<Vec<(usize, Dy)>> {
            groups[group]
                .iter()
                .map(|&j| Some((j, value[j].clone().unwrap_or_else(Dy::zero).mul(sign)?)))
                .collect()
        };
        let one = Dy::from_f64(1.).expect("finite");
        let minus = one.neg();
        for (side, sign) in [
            (model.rows().lower[i], &one),
            (model.rows().upper[i], &minus),
        ] {
            // Lower side L: a pair conflicts iff L − a_p − b_q > margin. The
            // upper side is the lower side of the negated row.
            let Some(limit) = Dy::from_f64(side).and_then(|s| s.mul(sign)) else {
                continue;
            };
            let (Some(left), Some(right)) = (values(g, sign), values(h, sign)) else {
                continue;
            };
            if let Some(link) = link(left, right, &limit, &margin) {
                steps += link.steps.len();
                out.push(link);
            }
        }
    }
    out
}

/// The maximal conflict steps of one row side, if any.
fn link(
    mut left: Vec<(usize, Dy)>,
    mut right: Vec<(usize, Dy)>,
    limit: &Dy,
    margin: &Dy,
) -> Option<Link> {
    let order = |x: &(usize, Dy), y: &(usize, Dy)| {
        x.1.cmp(&y.1).unwrap_or(Ordering::Equal).then(x.0.cmp(&y.0))
    };
    left.sort_by(order);
    right.sort_by(order);
    let conflict = |a: &Dy, b: &Dy| -> Option<bool> {
        Some(limit.sub(a)?.sub(b)?.cmp(margin)? == Ordering::Greater)
    };
    let mut steps = Vec::new();
    let mut p = left.len();
    let mut q = 0;
    while q < right.len() {
        // The next distinct right value β and every right column with b ≤ β.
        let beta = right[q].1.clone();
        while q < right.len() && right[q].1.cmp(&beta)? != Ordering::Greater {
            q += 1;
        }
        while p > 0 && !conflict(&left[p - 1].1, &beta)? {
            p -= 1;
        }
        if p == 0 {
            break;
        }
        // Keep the step unless the next one has the same left part.
        let next_same = q < right.len() && {
            let next = &right[q].1;
            conflict(&left[p - 1].1, next)?
        };
        if !next_same {
            steps.push((p, q));
        }
    }
    (!steps.is_empty()).then(|| Link {
        left: left.into_iter().map(|(j, _)| j).collect(),
        right: right.into_iter().map(|(j, _)| j).collect(),
        steps,
    })
}

/// Violated steps at `x`, most efficacious first, at most `limit`, without
/// those an existing row contains.
fn separate(
    links: &[Link],
    x: &[f64],
    limit: usize,
    existing: &mut Existing,
    stats: &mut Stats,
) -> Vec<certified_cuts::Cut> {
    let mut violated = Vec::new();
    for (k, link) in links.iter().enumerate() {
        let prefix = |columns: &[usize]| {
            let mut sums = Vec::with_capacity(columns.len() + 1);
            sums.push(0.);
            for &j in columns {
                sums.push(sums.last().unwrap() + x[j]);
            }
            sums
        };
        let (left, right) = (prefix(&link.left), prefix(&link.right));
        for (s, &(p, q)) in link.steps.iter().enumerate() {
            let violation = left[p] + right[q] - 1.;
            if violation > 1e-6 {
                violated.push((violation / ((p + q) as f64).sqrt(), k, s));
            }
        }
    }
    violated.sort_by(|a, b| b.0.total_cmp(&a.0));
    let mut cuts = Vec::new();
    for (_, k, s) in violated {
        if cuts.len() >= limit {
            break;
        }
        let link = &links[k];
        let (p, q) = link.steps[s];
        let mut columns: Vec<usize> = link.left[..p]
            .iter()
            .chain(&link.right[..q])
            .copied()
            .collect();
        columns.sort_unstable();
        if existing.contains(&columns) {
            stats.duplicates += 1;
            continue;
        }
        existing.insert(columns.clone());
        cuts.push(certified_cuts::Cut {
            terms: columns.into_iter().map(|j| (j, 1.)).collect(),
            rhs: 1.,
            family: "group_conflict",
        });
    }
    cuts
}

/// Root separation: solve the LP, add the violated steps, repeat.
pub(crate) fn run(
    model: &mut Model,
    options: &Options,
    settings: &NativeOptions,
    cancel: &CancellationToken,
    began: Instant,
) -> Result<Stats> {
    let mut stats = Stats::default();
    let mut budget = Budget {
        start: began,
        settings,
        cancel,
        pivots: 0,
    };
    let mut links = links(model, options.tolerances.feasibility, &budget);
    stats.rows = links.len() as u64;
    stats.candidates = links.iter().map(|l| l.steps.len() as u64).sum();
    // Steps that rows already contain (supplied timing rows, ordered group
    // cuts) need no LP to find out.
    let mut existing = Existing::new(model);
    for link in &mut links {
        let (left, right) = (&link.left, &link.right);
        link.steps.retain(|&(p, q)| {
            let mut columns: Vec<usize> = left[..p].iter().chain(&right[..q]).copied().collect();
            columns.sort_unstable();
            !existing.contains(&columns)
        });
    }
    links.retain(|l| !l.steps.is_empty());
    stats.duplicates = stats.candidates - links.iter().map(|l| l.steps.len() as u64).sum::<u64>();
    if links.is_empty() || settings.group_conflict_rounds == 0 {
        return Ok(stats);
    }
    let Ok(mut lp) = Lp::new(
        model,
        &vec![true; model.m()],
        &presolve::kept_columns(model, model.variables(), settings),
        controls(model, options, settings),
    ) else {
        return Ok(stats);
    };
    for round in 0..settings.group_conflict_rounds {
        if budget.stop().is_some() || settings.node_limit.is_some_and(|n| stats.nodes >= n) {
            break;
        }
        stats.nodes += 1;
        let status = lp
            .solve(&mut budget, round == 0)
            .unwrap_or(Status::NumericalFailure);
        if status != Status::Optimal {
            break;
        }
        let cuts = separate(
            &links,
            &lp.point(),
            settings.group_conflict_limit,
            &mut existing,
            &mut stats,
        );
        if cuts.is_empty() {
            break;
        }
        let old_rows = model.m();
        #[cfg(feature = "decision-capture")]
        for cut in &cuts {
            let columns: Vec<usize> = cut.terms.iter().map(|t| t.0).collect();
            decision_capture::write("group_conflict_cut", format!("\"columns\":{columns:?}"));
        }
        certified_cuts::append(model, &cuts)?;
        stats.added += cuts.len() as u64;
        stats.rounds += 1;
        match lp.extend_rows(model, old_rows) {
            Ok(extended) => lp = extended,
            Err(_) => break,
        }
    }
    stats.pivots = budget.pivots;
    Ok(stats)
}

#[cfg(test)]
mod tests {
    use super::*;
    use lp_ip_craft::{CsrMatrix, ModelData, VariableKind};

    /// Two jobs with starts 0..=3: `i` with duration 2 precedes `j`, as
    /// `Σ t x[j,t] − Σ t x[i,t] ≥ 2`, written with the given row sign.
    fn precedence(sign: f64) -> Model {
        let n = 8;
        let mut dense = vec![0.; 3 * n];
        for t in 0..4 {
            dense[t] = 1.;
            dense[n + 4 + t] = 1.;
            dense[2 * n + t] = -sign * t as f64;
            dense[2 * n + 4 + t] = sign * t as f64;
        }
        let (lower, upper) = if sign > 0. {
            (vec![1., 1., 2.], vec![1., 1., f64::INFINITY])
        } else {
            (vec![1., 1., f64::NEG_INFINITY], vec![1., 1., -2.])
        };
        Model::new(ModelData {
            sense: Sense::Minimize,
            objective: vec![0.; n],
            objective_offset: 0.,
            variables: Bounds::new(vec![0.; n], vec![1.; n]),
            kinds: vec![VariableKind::Binary; n],
            matrix: CsrMatrix::from_dense(3, n, &dense).unwrap(),
            rows: Bounds::new(lower, upper),
        })
        .unwrap()
    }

    fn cliques(model: &Model) -> Vec<Vec<usize>> {
        let settings = NativeOptions::default();
        let cancel = CancellationToken::default();
        let budget = Budget {
            start: Instant::now(),
            settings: &settings,
            cancel: &cancel,
            pivots: 0,
        };
        let mut out: Vec<Vec<usize>> = links(model, 1e-7, &budget)
            .iter()
            .flat_map(|l| {
                l.steps.iter().map(|&(p, q)| {
                    let mut c: Vec<usize> =
                        l.left[..p].iter().chain(&l.right[..q]).copied().collect();
                    c.sort_unstable();
                    c
                })
            })
            .collect();
        out.sort();
        out
    }

    #[test]
    fn precedence_with_lag_gives_the_staircase_from_either_sign() {
        // x[i,a] = column a, x[j,b] = column 4 + b. j may start at b only if
        // i starts by b − 2. The step for β = 0 is contained in the one for
        // β = 1, which says j cannot start before 2.
        let expected = vec![
            vec![0, 1, 2, 3, 4, 5],
            vec![1, 2, 3, 4, 5, 6],
            vec![2, 3, 4, 5, 6, 7],
        ];
        assert_eq!(cliques(&precedence(1.)), expected);
        assert_eq!(cliques(&precedence(-1.)), expected);
        // Every clique is valid: no feasible pair has two of its columns.
        for c in &expected {
            for a in 0..4 {
                for b in 0..4 {
                    if b >= a + 2 {
                        assert!(!(c.contains(&a) && c.contains(&(4 + b))));
                    }
                }
            }
        }
    }

    #[test]
    fn dominated_steps_and_existing_rows_are_skipped() {
        let model = precedence(1.);
        // [0,1,2,3,4] ⊂ [0,1,2,3,4,5]: only the larger is a maximal step.
        let got = cliques(&model);
        assert!(!got.contains(&vec![0, 1, 2, 3, 4]));
        let mut existing = Existing::new(&model);
        existing.insert(vec![0, 1, 2, 3, 4, 5, 7]);
        assert!(existing.contains(&[0, 1, 2, 3, 4, 5]));
        assert!(!existing.contains(&[1, 2, 3, 4, 5, 6]));
    }

    #[test]
    fn date_definitions_link_groups_like_direct_rows() {
        // y_i = Σ t x[i,t], y_j = Σ t x[j,t], y_j − y_i ≥ 2.
        let n = 10;
        let mut dense = vec![0.; 5 * n];
        for t in 0..4 {
            dense[t] = 1.;
            dense[n + 4 + t] = 1.;
            dense[2 * n + t] = -(t as f64);
            dense[3 * n + 4 + t] = -(t as f64);
        }
        dense[2 * n + 8] = 1.;
        dense[3 * n + 9] = 1.;
        dense[4 * n + 8] = -1.;
        dense[4 * n + 9] = 1.;
        let mut kinds = vec![VariableKind::Binary; 8];
        kinds.extend([VariableKind::Continuous; 2]);
        let model = Model::new(ModelData {
            sense: Sense::Minimize,
            objective: vec![0.; n],
            objective_offset: 0.,
            variables: Bounds::new(vec![0.; n], [vec![1.; 8], vec![3.; 2]].concat()),
            kinds,
            matrix: CsrMatrix::from_dense(5, n, &dense).unwrap(),
            rows: Bounds::new(
                vec![1., 1., 0., 0., 2.],
                vec![1., 1., 0., 0., f64::INFINITY],
            ),
        })
        .unwrap();
        assert_eq!(cliques(&model), cliques(&precedence(1.)));
    }

    #[test]
    fn near_ties_within_the_margin_do_not_conflict() {
        // y_j − y_i ≥ 1e-9: equal starts violate the row by less than the
        // margin and stay compatible; only strictly earlier j starts conflict.
        let n = 8;
        let mut dense = vec![0.; 3 * n];
        for t in 0..4 {
            dense[t] = 1.;
            dense[n + 4 + t] = 1.;
            dense[2 * n + t] = -(t as f64);
            dense[2 * n + 4 + t] = t as f64;
        }
        let model = Model::new(ModelData {
            sense: Sense::Minimize,
            objective: vec![0.; n],
            objective_offset: 0.,
            variables: Bounds::new(vec![0.; n], vec![1.; n]),
            kinds: vec![VariableKind::Binary; n],
            matrix: CsrMatrix::from_dense(3, n, &dense).unwrap(),
            rows: Bounds::new(vec![1., 1., 1e-9], vec![1., 1., f64::INFINITY]),
        })
        .unwrap();
        for c in cliques(&model) {
            for t in 0..4 {
                assert!(!(c.contains(&t) && c.contains(&(4 + t))), "{c:?}");
            }
        }
    }
}
