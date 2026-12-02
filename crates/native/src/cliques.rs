//! Conflict graph of binary literals and clique cuts, after HiGHS
//! (`HighsCliqueTable::extractCliques` and `separateCliques`).
//!
//! A literal is a binary column `x_j` or its complement `1 − x_j`. A row side
//! is written as `Σ c_j x_j ≤ r`; every non-binary column is replaced by its
//! least contribution over its bounds, and a binary with `c_j < 0` by its
//! complement with weight `|c_j|` (which adds `|c_j|` to `r`). Two literals
//! with weights `w_p`, `w_q` conflict when `w_p + w_q − r` exceeds four times
//! the feasibility tolerance, decided exactly in dyadic arithmetic on the row
//! data: both at one would violate the row by more than the final check
//! accepts. With the weights sorted, the longest prefix whose last two
//! weights conflict is a clique, and so is each later literal together with
//! the prefix it conflicts with.
//!
//! Separation looks for a set of pairwise conflicting literals whose LP
//! values sum to more than one, greedily from each fractional literal, and
//! adds `Σ literals ≤ 1`. Every pair in a cut shares an extracted clique, so
//! the cut holds for every integral point that passes the final check. The LP
//! point only chooses which cuts to add.
use crate::dyadic::Dy;
use crate::*;
use std::cmp::Ordering;
use std::collections::HashSet;

/// Bound on the literal entries stored over all cliques.
const MAX_ENTRIES: usize = 1 << 21;
/// Bound on the extra cliques (a later literal with a prefix) per row side.
const MAX_EXTRA_PER_SIDE: usize = 64;
/// Cuts added per separation round, at most.
const CUTS_PER_ROUND: usize = 256;

#[derive(Default)]
pub(crate) struct Stats {
    /// Cliques in the table and their literal entries.
    pub cliques: u64,
    pub entries: u64,
    pub rounds: u64,
    pub added: u64,
    /// Cuts skipped because a row of the model already contains them.
    pub duplicates: u64,
    pub nodes: u64,
    pub pivots: u64,
}

/// `2 j` is `x_j`, `2 j + 1` its complement.
type Literal = usize;

fn value(x: &[f64], l: Literal) -> f64 {
    if l % 2 == 0 { x[l / 2] } else { 1. - x[l / 2] }
}

pub(crate) struct Table {
    cliques: Vec<Vec<Literal>>,
    /// Sorted clique ids per literal.
    by_literal: Vec<Vec<u32>>,
}

fn is_binary(model: &Model, j: usize) -> bool {
    model.kinds()[j].is_integral()
        && model.variables().lower[j] == 0.
        && model.variables().upper[j] == 1.
}

impl Table {
    pub(crate) fn extract(model: &Model, feasibility: f64, budget: &Budget<'_>) -> Self {
        let mut table = Self {
            cliques: Vec::new(),
            by_literal: vec![Vec::new(); 2 * model.n()],
        };
        let Some(margin) = Dy::from_f64(4. * feasibility) else {
            return table;
        };
        let a = model.matrix();
        let vars = model.variables();
        let mut seen = HashSet::new();
        let mut entries = 0usize;
        'rows: for i in 0..model.m() {
            if budget.stop().is_some() || entries >= MAX_ENTRIES {
                break;
            }
            let range = a.pattern.indptr[i]..a.pattern.indptr[i + 1];
            if range.len() < 2 {
                continue;
            }
            for (side, sign) in [(model.rows().upper[i], 1.), (model.rows().lower[i], -1.)] {
                if !side.is_finite() {
                    continue;
                }
                // Σ (sign a_j) x_j ≤ sign · side.
                let Some(mut cap) = Dy::from_f64(sign * side) else {
                    continue;
                };
                let mut literals: Vec<(Literal, Dy)> = Vec::new();
                for (&j, &v) in a.pattern.indices[range.clone()]
                    .iter()
                    .zip(&a.values[range.clone()])
                {
                    let c = sign * v;
                    if c == 0. {
                        continue;
                    }
                    let Some(cd) = Dy::from_f64(c) else {
                        continue 'rows;
                    };
                    if is_binary(model, j) {
                        if c > 0. {
                            literals.push((2 * j, cd));
                        } else {
                            // c x = c + |c| (1 − x).
                            let Some(next) = cap.sub(&cd) else {
                                continue 'rows;
                            };
                            cap = next;
                            literals.push((2 * j + 1, cd.neg()));
                        }
                    } else {
                        // The least contribution c·l (c > 0) or c·u (c < 0).
                        let bound = if c > 0. { vars.lower[j] } else { vars.upper[j] };
                        if !bound.is_finite() {
                            literals.clear();
                            break;
                        }
                        let Some(least) = Dy::from_f64(bound).and_then(|b| b.mul(&cd)) else {
                            continue 'rows;
                        };
                        let Some(next) = cap.sub(&least) else {
                            continue 'rows;
                        };
                        cap = next;
                    }
                }
                if literals.len() < 2 {
                    continue;
                }
                literals
                    .sort_by(|p, q| q.1.cmp(&p.1).unwrap_or(Ordering::Equal).then(p.0.cmp(&q.0)));
                let conflict = |p: &Dy, q: &Dy| -> Option<bool> {
                    Some(p.add(q)?.sub(&cap)?.cmp(&margin)? == Ordering::Greater)
                };
                // Longest prefix whose last two weights conflict.
                let mut t = 0;
                while t + 1 < literals.len() {
                    match conflict(&literals[t].1, &literals[t + 1].1) {
                        Some(true) => t += 1,
                        Some(false) => break,
                        None => continue 'rows,
                    }
                }
                if t == 0 {
                    continue;
                }
                let mut add = |mut clique: Vec<Literal>, table: &mut Self| {
                    clique.sort_unstable();
                    if seen.insert(clique.clone()) {
                        let id = table.cliques.len() as u32;
                        for &l in &clique {
                            table.by_literal[l].push(id);
                        }
                        entries += clique.len();
                        table.cliques.push(clique);
                    }
                };
                add(literals[..=t].iter().map(|p| p.0).collect(), &mut table);
                // A later literal with the prefix of literals it conflicts with.
                // Every visited k either adds a clique or ends the loop.
                for k in (t + 1..literals.len()).take(MAX_EXTRA_PER_SIDE) {
                    let mut m = 0;
                    while m < t {
                        match conflict(&literals[m].1, &literals[k].1) {
                            Some(true) => m += 1,
                            _ => break,
                        }
                    }
                    if m == 0 {
                        // Weights only decrease from here on.
                        break;
                    }
                    let mut clique: Vec<Literal> = literals[..m].iter().map(|p| p.0).collect();
                    clique.push(literals[k].0);
                    add(clique, &mut table);
                }
            }
        }
        table
    }

    pub(crate) fn add_pairs(&mut self, pairs: Vec<(usize, usize)>) {
        for (left, right) in pairs {
            if !self.adjacent(left, right) {
                let id = self.cliques.len() as u32;
                self.by_literal[left].push(id);
                self.by_literal[right].push(id);
                self.cliques.push(vec![left, right]);
            }
        }
    }

    pub(crate) fn len(&self) -> usize {
        self.cliques.len()
    }

    pub(crate) fn entries(&self) -> usize {
        self.cliques.iter().map(Vec::len).sum()
    }

    /// Whether two distinct literals share a clique.
    fn adjacent(&self, a: Literal, b: Literal) -> bool {
        let (p, q) = (&self.by_literal[a], &self.by_literal[b]);
        let (mut i, mut k) = (0, 0);
        while i < p.len() && k < q.len() {
            match p[i].cmp(&q[k]) {
                Ordering::Less => i += 1,
                Ordering::Greater => k += 1,
                Ordering::Equal => return true,
            }
        }
        false
    }

    /// Literals that share a clique with `l`.
    pub(crate) fn neighbours(&self, l: Literal) -> Vec<Literal> {
        let mut out: Vec<Literal> = self.by_literal[l]
            .iter()
            .flat_map(|&c| self.cliques[c as usize].iter().copied())
            .filter(|&k| k != l)
            .collect();
        out.sort_unstable();
        out.dedup();
        out
    }

    /// Fix every other literal in a clique when one literal is true.
    pub(crate) fn propagate(
        &self,
        bounds: &mut Bounds,
        changed: &mut Vec<usize>,
        budget: &Budget<'_>,
    ) -> bool {
        const WORK: usize = 32768;
        let mut work = 0;
        let mut cursor = 0;
        while cursor < changed.len() && work < WORK && budget.stop().is_none() {
            let change = changed[cursor];
            cursor += 1;
            let Some(one) = implications::fixed_literal(bounds, change) else {
                continue;
            };
            // Table literals use the opposite polarity from probe indices.
            let active = one ^ 1;
            for &clique in &self.by_literal[active] {
                for &other in &self.cliques[clique as usize] {
                    if work >= WORK {
                        return true;
                    }
                    work += 1;
                    if other == active {
                        continue;
                    }
                    let j = other / 2;
                    let required = (other % 2) as f64;
                    if required < bounds.lower[j] || required > bounds.upper[j] {
                        return false;
                    }
                    if bounds.lower[j] != required || bounds.upper[j] != required {
                        bounds.lower[j] = required;
                        bounds.upper[j] = required;
                        changed.push(j);
                    }
                }
            }
        }
        true
    }

    /// Violated clique cuts at `x`, at most `limit`, most violated first.
    pub(crate) fn separate(&self, x: &[f64], limit: usize) -> Vec<certified_cuts::Cut> {
        let mut seeds: Vec<Literal> = (0..self.by_literal.len())
            .filter(|&l| !self.by_literal[l].is_empty())
            .filter(|&l| value(x, l) > 1e-6)
            .collect();
        seeds.sort_by(|&a, &b| value(x, b).total_cmp(&value(x, a)).then(a.cmp(&b)));
        let mut found: Vec<(f64, Vec<Literal>)> = Vec::new();
        let mut emitted = HashSet::new();
        for seed in seeds {
            if found.len() >= 4 * limit {
                break;
            }
            let mut members = vec![seed];
            let mut candidates = self.neighbours(seed);
            candidates.sort_by(|&a, &b| value(x, b).total_cmp(&value(x, a)).then(a.cmp(&b)));
            let mut total = value(x, seed);
            for &c in &candidates {
                if members.iter().all(|&m| self.adjacent(m, c)) {
                    members.push(c);
                    total += value(x, c);
                }
            }
            if total <= 1. + 1e-6 {
                continue;
            }
            members.sort_unstable();
            if emitted.insert(members.clone()) {
                found.push(((total - 1.) / (members.len() as f64).sqrt(), members));
            }
        }
        found.sort_by(|a, b| b.0.total_cmp(&a.0).then(a.1.cmp(&b.1)));
        found
            .into_iter()
            .take(limit)
            .map(|(_, members)| {
                // Σ x_j (positive) + Σ (1 − x_k) (complemented) ≤ 1.
                let complemented = members.iter().filter(|&&l| l % 2 == 1).count();
                certified_cuts::Cut {
                    terms: members
                        .iter()
                        .map(|&l| (l / 2, if l % 2 == 0 { 1. } else { -1. }))
                        .collect(),
                    rhs: 1. - complemented as f64,
                    family: "clique",
                }
            })
            .collect()
    }
}

/// Root separation: extract the table, then solve the LP, add violated
/// clique cuts and repeat, for at most `mip_cut_rounds` rounds.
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
    let table = Table::extract(model, options.tolerances.feasibility, &budget);
    stats.cliques = table.len() as u64;
    stats.entries = table.entries() as u64;
    if table.len() == 0 || settings.mip_cut_rounds == 0 {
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
    let mut existing = group_conflicts::Existing::new(model);
    for round in 0..settings.mip_cut_rounds {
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
        let mut cuts = table.separate(&lp.point(), CUTS_PER_ROUND);
        stats.duplicates += existing.retain_new(&mut cuts) as u64;
        if cuts.is_empty() {
            break;
        }
        let old_rows = model.m();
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

    /// A row: its terms, lower side and upper side.
    type Row<'a> = (&'a [(usize, f64)], f64, f64);

    fn model(rows: &[Row<'_>], n: usize) -> Model {
        let mut dense = vec![0.; rows.len() * n];
        for (i, (terms, _, _)) in rows.iter().enumerate() {
            for &(j, v) in *terms {
                dense[i * n + j] = v;
            }
        }
        Model::new(ModelData {
            sense: Sense::Maximize,
            objective: vec![1.; n],
            objective_offset: 0.,
            variables: Bounds::new(vec![0.; n], vec![1.; n]),
            kinds: vec![VariableKind::Binary; n],
            matrix: CsrMatrix::from_dense(rows.len(), n, &dense).unwrap(),
            rows: Bounds::new(
                rows.iter().map(|r| r.1).collect(),
                rows.iter().map(|r| r.2).collect(),
            ),
        })
        .unwrap()
    }

    fn budget_settings() -> NativeOptions {
        NativeOptions::default()
    }

    #[test]
    fn knapsack_rows_give_prefix_cliques_and_complements() {
        // 5 x0 + 4 x1 + 3 x2 + x3 ≤ 6: {0,1,2} pairwise exceed 6; x3 joins none.
        // x4 − x5 ≤ 0 means x4 ≤ x5: x4 and (1 − x5) conflict.
        let m = model(
            &[
                (&[(0, 5.), (1, 4.), (2, 3.), (3, 1.)], f64::NEG_INFINITY, 6.),
                (&[(4, 1.), (5, -1.)], f64::NEG_INFINITY, 0.),
            ],
            6,
        );
        let settings = budget_settings();
        let cancel = CancellationToken::default();
        let budget = Budget {
            start: Instant::now(),
            settings: &settings,
            cancel: &cancel,
            pivots: 0,
        };
        let t = Table::extract(&m, 1e-6, &budget);
        assert!(t.cliques.contains(&vec![0, 2, 4]));
        assert!(t.cliques.contains(&vec![8, 11]));
        assert!(!t.adjacent(0, 6));
        // At x = (0.5, 0.5, 0.5, ...) the clique x0 + x1 + x2 ≤ 1 is violated.
        let x = [0.5, 0.5, 0.5, 0., 0.9, 0.2];
        let cuts = t.separate(&x, 10);
        let terms: Vec<_> = cuts.iter().map(|c| (c.terms.clone(), c.rhs)).collect();
        assert!(terms.contains(&(vec![(0, 1.), (1, 1.), (2, 1.)], 1.)));
        // x4 + (1 − x5) ≤ 1, i.e. x4 − x5 ≤ 0: 0.9 − 0.2 is violated.
        assert!(terms.contains(&(vec![(4, 1.), (5, -1.)], 0.)));
    }

    #[test]
    fn near_ties_within_the_margin_do_not_conflict() {
        // x0 + x1 ≤ 2 − 2e-6: both at one violate it by only 2e-6.
        let m = model(&[(&[(0, 1.), (1, 1.)], f64::NEG_INFINITY, 2. - 2e-6)], 2);
        let settings = budget_settings();
        let cancel = CancellationToken::default();
        let budget = Budget {
            start: Instant::now(),
            settings: &settings,
            cancel: &cancel,
            pivots: 0,
        };
        assert_eq!(Table::extract(&m, 1e-6, &budget).len(), 0);
        let m = model(&[(&[(0, 1.), (1, 1.)], f64::NEG_INFINITY, 1.5)], 2);
        assert_eq!(Table::extract(&m, 1e-6, &budget).len(), 1);
    }
}
