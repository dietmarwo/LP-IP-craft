use super::{
    BoundChange, BoundSide, ChildInferences, DomainReason, HighsRandom, LayerCut, MipProbing,
    MipRowPrefix, ModelDomain, SweepOptions,
};
use crate::highs_layers::domain::row_activity;
use crate::highs_layers::mip_cliques::Literal;
use std::collections::BTreeSet;

const ROW_LIMIT: usize = 400;
const VARIABLE_LIMIT: usize = 8;

struct Candidate {
    row: usize,
    columns: Vec<usize>,
    primary: f64,
    secondary: f64,
    tie: u32,
}

#[derive(Debug)]
pub struct BinaryRowEnumeration {
    pub row: usize,
    pub columns: Vec<usize>,
    pub feasible_assignments: Vec<u8>,
    pub changed_columns: usize,
    pub clique_change: isize,
    pub new_clique_substitutions: usize,
}

impl MipProbing {
    pub fn for_binary_enumeration(
        prefix: &MipRowPrefix,
        integral: &[bool],
        options: SweepOptions,
        inherited: &ChildInferences,
    ) -> Self {
        let domain = prefix.model_domain_with_inferences(integral, options, inherited, false);
        let mut probing = Self::from_domain(prefix, domain);
        for change in prefix.active_implied_bounds() {
            probing
                .domain
                .change_bound(change, DomainReason::Unspecified);
        }
        probing.domain.propagate();
        let row_count = probing.domain.rows().len();
        for row in 0..row_count {
            if probing.domain.conflict.is_some() {
                break;
            }
            let original_row = prefix.state.rows[row];
            let row = probing.domain.rows()[row].clone();
            let packing = packing_literals(&row, &probing.domain, options.primal_tolerance);
            let known_upper = packing.is_some();
            if let Some(literals) = packing {
                if row.lower == f64::NEG_INFINITY {
                    probing.enumeration_rows.push(original_row);
                }
                let mut duplicates = Vec::new();
                for (i, &left) in literals.iter().enumerate() {
                    for &right in &literals[i + 1..] {
                        let left = probing.domain.resolve_binary(left);
                        let right = probing.domain.resolve_binary(right);
                        if left.0 != right.0 && probing.domain.has_binary_edge(left, right) {
                            duplicates.push((left, right));
                        }
                    }
                }
                let resolved: Vec<_> = literals
                    .iter()
                    .map(|&literal| probing.domain.resolve_binary(literal))
                    .collect();
                probing.learn_cut_clique(&resolved);
                for (left, right) in duplicates {
                    if probing.domain.binary(left.0)
                        && probing.domain.binary(right.0)
                        && probing.domain.resolve_binary(left) == left
                        && probing.domain.resolve_binary(right) == right
                    {
                        probing.domain.add_binary_edge(left, right);
                    }
                }
            }
            let sides = [(1., row.upper), (-1., -row.lower)];
            for (sign, rhs) in sides {
                if rhs.is_finite() && !(known_upper && sign > 0.) {
                    let cut = LayerCut {
                        entries: row
                            .entries
                            .iter()
                            .map(|&(column, value)| (column, sign * value))
                            .collect(),
                        rhs,
                    };
                    probing.extract_cut_cliques(&cut, options.primal_tolerance);
                }
            }
        }
        probing.domain.propagate();
        for column in 0..probing.domain.columns.len() {
            let bounds = probing.domain.columns[column];
            if bounds.lower == bounds.upper && (bounds.lower == 0. || bounds.lower == 1.) {
                probing
                    .domain
                    .detach_binary_column(column, bounds.lower == 1.);
            }
        }
        probing
    }

    pub fn binary_row_scores(&self) -> impl Iterator<Item = (f64, f64, usize, usize)> + '_ {
        self.domain
            .columns
            .iter()
            .enumerate()
            .map(|(column, bounds)| {
                (
                    bounds.lower,
                    bounds.upper,
                    self.domain.binary_degree(column, false),
                    self.domain.binary_degree(column, true),
                )
            })
    }

    /// Enumerate small binary rows by propagating each branch in a reversible
    /// domain, then keep the bounds and binary relations shared by every leaf.
    pub fn enumerate_binary_rows(
        &mut self,
        prefix: &MipRowPrefix,
        seed: u32,
        tolerance: f64,
        observe: impl FnMut(&BinaryRowEnumeration),
    ) -> Result<usize, usize> {
        let candidates = ordered_rows(&self.domain, prefix, seed, tolerance);
        self.enumerate_rows(prefix, candidates, tolerance, observe)
    }

    /// Compare assignment propagation at an explicitly supplied row order.
    pub fn replay_binary_rows(
        &mut self,
        prefix: &MipRowPrefix,
        original_rows: &[usize],
        tolerance: f64,
        observe: impl FnMut(&BinaryRowEnumeration),
    ) -> Result<usize, usize> {
        let rows: Vec<_> = original_rows
            .iter()
            .map(|original| {
                prefix
                    .state
                    .rows
                    .binary_search(original)
                    .map_err(|_| *original)
            })
            .collect::<Result<_, _>>()?;
        self.enumerate_rows(prefix, rows, tolerance, observe)
    }

    fn enumerate_rows(
        &mut self,
        prefix: &MipRowPrefix,
        candidates: Vec<usize>,
        tolerance: f64,
        mut observe: impl FnMut(&BinaryRowEnumeration),
    ) -> Result<usize, usize> {
        let mut visited = 0;
        let mut failures = 0;
        let mut learned_equalities = BTreeSet::new();
        for row in candidates {
            let Some(columns) = eligible_row(&self.domain, row, tolerance) else {
                continue;
            };
            if self.domain.conflict.is_some() {
                return Err(prefix.state.rows[row]);
            }
            self.domain.clear_changed_columns();
            let mut leaves = Leaves::new(self.domain.columns.len());
            enumerate(&mut self.domain, &columns, &mut leaves);
            if leaves.assignments.is_empty() {
                return Err(prefix.state.rows[row]);
            }
            let before = self.enumeration_mark();
            self.learn_enumeration(&columns, &leaves, &mut learned_equalities);
            self.domain.propagate();
            if self.domain.conflict.is_some() {
                return Err(prefix.state.rows[row]);
            }
            let after = self.enumeration_mark();
            visited += 1;
            observe(&BinaryRowEnumeration {
                row: prefix.state.rows[row],
                columns: columns
                    .iter()
                    .map(|&column| prefix.state.columns[column])
                    .collect(),
                feasible_assignments: leaves.assignments,
                changed_columns: self.domain.changed_columns.len(),
                clique_change: after[1] as isize - before[1] as isize,
                new_clique_substitutions: after[2] - before[2],
            });
            failures = if after == before { failures + 1 } else { 0 };
            if failures > 6 {
                break;
            }
        }
        Ok(visited)
    }

    fn enumeration_mark(&self) -> [usize; 3] {
        [
            self.domain.changes.len(),
            self.domain.clique_count(),
            self.clique_substitutions.len(),
        ]
    }

    fn learn_enumeration(
        &mut self,
        columns: &[usize],
        leaves: &Leaves,
        learned_equalities: &mut BTreeSet<Vec<(usize, bool)>>,
    ) {
        let activity = leaves
            .assignments
            .iter()
            .map(|mask| mask.count_ones() as usize);
        let min = activity.clone().min().expect("enumerated row has a leaf");
        let max = activity.max().expect("enumerated row has a leaf");
        if max == 1 || min == columns.len() - 1 {
            let value = max == 1;
            let clique: Vec<_> = columns.iter().map(|&column| (column, value)).collect();
            self.learn_cut_clique(&clique);
            if min == max && columns.len() > 2 && learned_equalities.insert(clique) {
                self.domain.add_conflict(
                    columns
                        .iter()
                        .map(|&column| BoundChange {
                            column,
                            side: if value {
                                BoundSide::Upper
                            } else {
                                BoundSide::Lower
                            },
                            value: f64::from(u8::from(!value)),
                        })
                        .collect(),
                );
            }
        }
        for (column, &[lower, upper]) in leaves.bounds.iter().enumerate() {
            for (side, value) in [(BoundSide::Lower, lower), (BoundSide::Upper, upper)] {
                let old = self.domain.columns[column];
                if (side == BoundSide::Lower && value > old.lower)
                    || (side == BoundSide::Upper && value < old.upper)
                {
                    self.domain.change_bound(
                        BoundChange {
                            column,
                            side,
                            value,
                        },
                        DomainReason::Unspecified,
                    );
                }
            }
        }
        for (i, &column) in columns.iter().enumerate() {
            for (j, &other) in columns.iter().enumerate().skip(i + 1) {
                let opposite = |mask: u8| ((mask >> i) ^ (mask >> j)) & 1 == 1;
                let inverted = opposite(leaves.assignments[0]);
                if leaves
                    .assignments
                    .iter()
                    .all(|&mask| opposite(mask) == inverted)
                {
                    self.learn_edge((column, false), (other, !inverted));
                    self.learn_edge((column, true), (other, inverted));
                }
            }
        }
    }
}

impl MipRowPrefix {
    /// Lift formulated packing rows using the learned conflict graph, then
    /// remove upper sides implied by the resulting rows and variable bounds.
    pub fn apply_enumeration_cliques(
        &mut self,
        probing: &MipProbing,
        options: SweepOptions,
    ) -> bool {
        let columns = self.state.columns.clone();
        if !self.finish_probing(probing, options, false) {
            return false;
        }
        let mut neighbours = vec![[BTreeSet::new(), BTreeSet::new()]; columns.len()];
        for [a, b] in probing.edges() {
            if probing.domain.binary(a.0) && probing.domain.binary(b.0) {
                neighbours[a.0][usize::from(a.1)].insert(b);
                neighbours[b.0][usize::from(b.1)].insert(a);
            }
        }
        let mut cliques = Vec::new();
        let mut redundant = BTreeSet::new();
        for &original_row in &probing.enumeration_rows {
            let Ok(row) = self.state.rows.binary_search(&original_row) else {
                continue;
            };
            let lp = self.state.reduced.as_ref().expect("active MIP");
            let entries = self.state.mip_row_entries(row);
            let old_column = |j| {
                columns
                    .binary_search(&self.state.columns[j])
                    .expect("retained column")
            };
            let mut literals: Vec<Literal> = Vec::new();
            let mut max = super::Compensated::new(0.);
            for &(j, a) in &entries {
                let upper = if a > 0. {
                    lp.column_upper[j]
                } else {
                    lp.column_lower[j]
                };
                max.add_product(a, upper);
                literals.push((old_column(j), a > 0.));
            }
            if max.value() <= lp.row_upper[row] {
                redundant.insert(original_row);
                continue;
            }
            let complemented = literals.iter().filter(|&&(_, value)| !value).count() as f64;
            if entries.len() < 2
                || lp.row_upper[row] != 1. - complemented
                || entries
                    .iter()
                    .any(|&(j, a)| a.abs() != 1. || !probing.domain.binary(old_column(j)))
            {
                continue;
            }
            let edge_set = |(j, value): Literal| &neighbours[j][usize::from(value)];
            let least = *literals
                .iter()
                .min_by_key(|&&literal| edge_set(literal).len())
                .unwrap();
            let mut lifted = Vec::new();
            for &candidate in edge_set(least) {
                if self
                    .state
                    .columns
                    .binary_search(&columns[candidate.0])
                    .is_ok()
                    && literals.iter().all(|&literal| {
                        literal.0 != candidate.0 && edge_set(literal).contains(&candidate)
                    })
                    && lifted.iter().all(|&other: &Literal| {
                        other.0 != candidate.0 && edge_set(other).contains(&candidate)
                    })
                {
                    lifted.push(candidate);
                }
            }
            literals.extend(lifted.iter().copied());
            literals.sort_unstable();
            cliques.push((original_row, literals, lifted));
        }
        for (row, literals, _) in &cliques {
            if cliques.iter().any(|(other, superset, _)| {
                (superset.len() > literals.len()
                    || (superset.len() == literals.len() && other > row))
                    && literals
                        .iter()
                        .all(|literal| superset.binary_search(literal).is_ok())
            }) {
                redundant.insert(*row);
            }
        }
        for (row, literals, lifted) in cliques {
            if !lifted.is_empty() && !redundant.contains(&row) {
                let terms: Vec<_> = literals
                    .iter()
                    .map(|&(column, value)| (columns[column], if value { 1. } else { -1. }))
                    .collect();
                let side = 1. - literals.iter().filter(|&&(_, value)| !value).count() as f64;
                self.replace_enumeration_row(row, side, &terms);
            }
        }
        for row in redundant {
            self.remove_enumeration_row(row);
        }
        true
    }
}

fn packing_literals(
    row: &super::DomainRow,
    domain: &ModelDomain,
    tolerance: f64,
) -> Option<Vec<(usize, bool)>> {
    let mut slack = row.upper;
    let mut literals = Vec::new();
    for &(column, value) in &row.entries {
        let bounds = domain.columns[column];
        if bounds.lower == bounds.upper {
            slack -= value * bounds.lower;
        } else if !domain.binary(column) || value.abs() != 1. {
            return None;
        } else {
            if value < 0. {
                slack += 1.;
            }
            literals.push((column, value > 0.));
        }
    }
    (literals.len() >= 2 && (slack + tolerance).floor() == 1.).then_some(literals)
}

fn ordered_rows(
    domain: &ModelDomain,
    prefix: &MipRowPrefix,
    seed: u32,
    tolerance: f64,
) -> Vec<usize> {
    let mut random = HighsRandom::seed(seed);
    let mut candidates = Vec::new();
    for row in 0..domain.rows().len() {
        let Some(columns) = eligible_row(domain, row, tolerance) else {
            continue;
        };
        let (mut primary, mut secondary) = (0, 0);
        for &column in &columns {
            let down = domain.binary_degree(column, false);
            let up = domain.binary_degree(column, true);
            primary += down.saturating_mul(up).min(5000)
                / (1 + prefix.past_probes(prefix.state.columns[column]));
            secondary += (down + up).min(100);
        }
        let size = columns.len() as f64;
        candidates.push(Candidate {
            row,
            columns,
            primary: primary as f64 / size,
            secondary: secondary as f64 / size,
            tie: random.integer(),
        });
    }
    candidates.sort_unstable_by(|a, b| {
        b.primary
            .total_cmp(&a.primary)
            .then_with(|| b.secondary.total_cmp(&a.secondary))
            .then_with(|| (a.tie, a.row).cmp(&(b.tie, b.row)))
    });
    let mut retained: Vec<Candidate> = Vec::new();
    for candidate in candidates {
        if retained.iter().any(|other| {
            let common = candidate
                .columns
                .iter()
                .filter(|col| other.columns.binary_search(col).is_ok())
                .count();
            2 * common > candidate.columns.len().min(other.columns.len())
        }) {
            continue;
        }
        retained.push(candidate);
        if retained.len() == ROW_LIMIT {
            break;
        }
    }
    retained
        .into_iter()
        .map(|candidate| candidate.row)
        .collect()
}

fn eligible_row(domain: &ModelDomain, row: usize, tolerance: f64) -> Option<Vec<usize>> {
    let row = &domain.rows()[row];
    let (min, min_inf) = row_activity(&domain.columns, &row.entries, true);
    let (max, max_inf) = row_activity(&domain.columns, &row.entries, false);
    let lower_redundant =
        !row.lower.is_finite() || (min_inf == 0 && min.value() >= row.lower - tolerance);
    let upper_redundant =
        !row.upper.is_finite() || (max_inf == 0 && max.value() <= row.upper + tolerance);
    if lower_redundant && upper_redundant {
        return None;
    }
    let columns: Vec<_> = row
        .entries
        .iter()
        .map(|&(column, _)| column)
        .filter(|&column| {
            let bounds = domain.columns[column];
            bounds.lower != bounds.upper
        })
        .collect();
    ((1..=VARIABLE_LIMIT).contains(&columns.len())
        && columns.iter().all(|&column| domain.binary(column)))
    .then_some(columns)
}

struct Leaves {
    assignments: Vec<u8>,
    bounds: Vec<[f64; 2]>,
}

impl Leaves {
    fn new(columns: usize) -> Self {
        Self {
            assignments: Vec::new(),
            bounds: vec![[f64::INFINITY, f64::NEG_INFINITY]; columns],
        }
    }

    fn add(&mut self, domain: &ModelDomain, columns: &[usize]) {
        let mask = columns.iter().enumerate().fold(0, |mask, (i, &column)| {
            mask | (u8::from(domain.columns[column].lower == 1.) << i)
        });
        self.assignments.push(mask);
        for (bounds, leaf) in self.bounds.iter_mut().zip(&domain.columns) {
            bounds[0] = bounds[0].min(leaf.lower);
            bounds[1] = bounds[1].max(leaf.upper);
        }
    }
}

fn enumerate(domain: &mut ModelDomain, columns: &[usize], leaves: &mut Leaves) {
    let outstanding = columns.iter().copied().find(|&column| {
        let bounds = domain.columns[column];
        bounds.lower != bounds.upper
    });
    let Some(column) = outstanding else {
        leaves.add(domain, columns);
        return;
    };
    for (side, value) in [(BoundSide::Upper, 0.), (BoundSide::Lower, 1.)] {
        let checkpoint = domain.search_checkpoint();
        domain.change_bound(
            BoundChange {
                column,
                side,
                value,
            },
            DomainReason::Branch,
        );
        domain.propagate();
        if domain.conflict.is_none() {
            enumerate(domain, columns, leaves);
        }
        domain.restore_search_checkpoint(checkpoint);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::highs_layers::{DomainBox, DomainRow, PropagationOptions};

    #[test]
    fn exhaustive_branches_keep_both_sides_and_restore_the_domain() {
        let columns = vec![
            DomainBox {
                lower: 0.,
                upper: 1.,
                integral: true,
            },
            DomainBox {
                lower: 0.,
                upper: 1.,
                integral: true,
            },
            DomainBox {
                lower: 0.,
                upper: 4.,
                integral: true,
            },
        ];
        let rows = vec![
            DomainRow {
                lower: 1.,
                upper: 1.,
                entries: vec![(0, 1.), (1, 1.)],
            },
            DomainRow {
                lower: 2.,
                upper: 2.,
                entries: vec![(0, 1.), (2, 1.)],
            },
        ];
        let mut domain = ModelDomain::new(
            columns,
            rows,
            PropagationOptions {
                feasibility: 1e-6,
                epsilon: 1e-9,
            },
        );
        let mut leaves = Leaves::new(3);
        enumerate(&mut domain, &[0, 1], &mut leaves);
        assert_eq!(leaves.assignments, [2, 1]);
        assert_eq!(leaves.bounds, [[0., 1.], [0., 1.], [1., 2.]]);
        assert!(domain.changes.is_empty());
        assert!(domain.conflict.is_none());
    }
}
