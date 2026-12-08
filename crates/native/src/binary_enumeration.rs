//! Enumerate short pure-binary rows to find exact fixings and conflicts.
use crate::{Budget, cliques, incumbent, mixed, propagate};
use lp_ip_craft::{Bounds, Model, ModelData};
use std::collections::HashSet;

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

#[derive(Default)]
pub(crate) struct Enumeration {
    pub rows: u64,
    pub assignments: u64,
    pub bound_changes: u64,
    pub relationships: u64,
    pub cardinality: u64,
}

#[derive(PartialEq, Eq, Hash)]
pub(crate) struct Row {
    terms: Vec<(usize, i8)>,
    lower: u8,
    upper: u8,
}

impl Row {
    pub(crate) fn append(&self, data: &mut ModelData) {
        let matrix = &mut data.matrix;
        matrix.pattern.rows += 1;
        for &(j, a) in &self.terms {
            matrix.pattern.indices.push(j);
            matrix.values.push(f64::from(a));
        }
        matrix.pattern.indptr.push(matrix.values.len());
        data.rows.lower.push(f64::from(self.lower));
        data.rows.upper.push(f64::from(self.upper));
    }

    fn conflicting_pairs(&self) -> Vec<(usize, usize)> {
        if let [(x, 1), (y, -1)] = self.terms.as_slice() {
            if self.lower == 0 && self.upper == 0 {
                return vec![(2 * x, 2 * y + 1), (2 * x + 1, 2 * y)];
            }
        }
        if self.terms.iter().any(|&(_, a)| a != 1) {
            return Vec::new();
        }
        let mut pairs = Vec::new();
        for (i, &(x, _)) in self.terms.iter().enumerate() {
            for &(y, _) in self.terms.iter().skip(i + 1) {
                if self.upper <= 1 {
                    pairs.push((2 * x, 2 * y));
                }
                if usize::from(self.lower) + 1 >= self.terms.len() {
                    pairs.push((2 * x + 1, 2 * y + 1));
                }
            }
        }
        pairs
    }
}

/// A single surviving assignment is enough to disprove a relationship.
/// Only the final summary of a complete enumeration may enter presolve.
fn relationships(columns: &[usize], leaves: &[usize]) -> Vec<(bool, Row)> {
    let mut rows = Vec::new();
    let Some(lo) = leaves.iter().map(|leaf| leaf.count_ones()).min() else {
        return rows;
    };
    let hi = leaves.iter().map(|leaf| leaf.count_ones()).max().unwrap();
    if hi < columns.len() as u32 || lo > 0 {
        rows.push((
            true,
            Row {
                terms: columns.iter().map(|&j| (j, 1)).collect(),
                lower: lo as u8,
                upper: hi as u8,
            },
        ));
    }
    for (i, &x) in columns.iter().enumerate() {
        for (j, &y) in columns.iter().enumerate().skip(i + 1) {
            let complement = (leaves[0] >> i ^ leaves[0] >> j) & 1;
            if leaves
                .iter()
                .all(|&mask| (mask >> i ^ mask >> j) & 1 == complement)
            {
                rows.push((
                    false,
                    Row {
                        terms: vec![(x, 1), (y, if complement == 0 { -1 } else { 1 })],
                        lower: complement as u8,
                        upper: complement as u8,
                    },
                ));
            }
        }
    }
    rows
}

fn novel(model: &Model, bounds: &Bounds, source: usize, row: &Row) -> bool {
    let a = model.matrix();
    let range = a.pattern.indptr[source]..a.pattern.indptr[source + 1];
    let natural_lower = -(row.terms.iter().filter(|&&(_, a)| a < 0).count() as f64);
    let natural_upper = row.terms.iter().filter(|&&(_, a)| a > 0).count() as f64;
    let lower = model.rows().lower[source];
    let upper = model.rows().upper[source];
    !(lower.max(natural_lower) >= f64::from(row.lower)
        && upper.min(natural_upper) <= f64::from(row.upper)
        && range
            .filter(|&k| a.values[k] != 0. && bounds.upper[a.pattern.indices[k]] != 0.)
            .map(|k| (a.pattern.indices[k], a.values[k]))
            .eq(row.terms.iter().map(|&(j, a)| (j, f64::from(a)))))
}

/// Try all assignments to a short set of binaries and keep the hull of the
/// propagated boxes. A stopped enumeration contributes no bounds for that
/// set. Stage 3 also preserves relationships shared by the surviving leaves.
pub(crate) fn propagate_rows(
    model: &Model,
    feasibility: f64,
    budget: &Budget<'_>,
) -> (Bounds, Enumeration, Vec<Row>) {
    let advanced = budget.settings.effective_stage3_presolve().enumeration()
        && !crate::postsolve::requires_original_layout(budget.settings);
    let max_rows = if advanced { 1_600 } else { 96 };
    let max_work = if advanced { 140_000_000 } else { 12_000_000 };
    let max_columns = if advanced { 8 } else { 6 };
    let mut emitted = Vec::new();
    let base = model.variables();
    let mut bounds = base.clone();
    let mut stats = Enumeration::default();
    let mut settings = budget.settings.clone();
    if !advanced {
        let allowance = settings
            .time_limit_seconds
            .map_or(2., |total| (0.04 * total).min(2.));
        let end = budget.start.elapsed().as_secs_f64() + allowance;
        settings.time_limit_seconds = Some(settings.time_limit_seconds.map_or(end, |t| t.min(end)));
    }
    let budget = &Budget {
        settings: &settings,
        ..*budget
    };
    let matrix = model.matrix();
    let mut cliques = advanced.then(|| cliques::Table::extract(model, feasibility, budget));
    let mut literal_degree = vec![0; 2 * model.n()];
    if let Some(table) = &cliques {
        for row in table.literals() {
            for &literal in row {
                literal_degree[literal] += row.len() - 1;
            }
        }
    }
    let mut degree = vec![0usize; model.n()];
    for &column in &matrix.pattern.indices {
        degree[column] += 1;
    }
    let mut candidates = Vec::new();
    for i in 0..model.m() {
        if budget.stop().is_some() {
            return (bounds, stats, emitted);
        }
        let (lo, hi) = (model.rows().lower[i], model.rows().upper[i]);
        if !lo.is_finite() && !hi.is_finite() {
            continue;
        }
        let range = matrix.pattern.indptr[i]..matrix.pattern.indptr[i + 1];
        let mut columns = Vec::new();
        for k in range {
            let j = matrix.pattern.indices[k];
            if matrix.values[k] == 0. || base.lower[j] == base.upper[j] {
                continue;
            }
            if !model.kinds()[j].is_integral()
                || base.lower[j] != 0.
                || base.upper[j] != 1.
                || columns.len() == max_columns
            {
                columns.clear();
                break;
            }
            columns.push(j);
        }
        if columns.len() >= 2 {
            columns.sort_unstable();
            let reach = columns.iter().map(|&j| degree[j]).sum::<usize>();
            let (score, secondary) = if advanced {
                let (joint, total) = columns.iter().fold((0, 0), |(joint, total), &j| {
                    let (a, b) = (literal_degree[2 * j], literal_degree[2 * j + 1]);
                    (
                        joint + a.saturating_mul(b).min(5_000),
                        total + (a + b).min(100),
                    )
                });
                (joint * 256 / columns.len(), total * 256 / columns.len())
            } else {
                (reach * 256 / (1 << columns.len()), 0)
            };
            candidates.push((score, secondary, lo == hi, columns, i));
        }
    }
    candidates.sort_unstable_by(|a, b| {
        b.0.cmp(&a.0)
            .then(b.1.cmp(&a.1))
            .then(b.2.cmp(&a.2))
            .then(a.3.cmp(&b.3))
            .then(a.4.cmp(&b.4))
    });
    let mut domain = propagate::Domain::new(model, true, feasibility);
    domain.enable_statistics();
    let mut mixed = mixed::Domain::new(model, advanced, feasibility);
    let mut trail = Vec::new();
    if !domain.apply(&mut bounds, &mut trail, budget)
        || (advanced && !mixed.apply(model, &mut bounds, &mut trail, budget))
    {
        return (base.clone(), stats, emitted);
    }
    trail.sort_unstable();
    trail.dedup();
    if advanced {
        stats.bound_changes += trail.len() as u64;
    }
    #[cfg(feature = "decision-capture")]
    if advanced {
        crate::decision_capture::model_record("LPIP_STAGE3_FILE", "enumeration_model", model);
        crate::decision_capture::write_to("LPIP_STAGE3_FILE", || {
            let integral: Vec<_> = model
                .kinds()
                .iter()
                .map(|kind| kind.is_integral())
                .collect();
            format!("{{\"kind\":\"enumeration_integrality\",\"integral\":{integral:?}}}")
        });
    }
    domain.reset(&bounds, &trail);
    let mut trial = bounds.clone();
    let mut seen = HashSet::new();
    let mut seen_relationships = HashSet::new();
    let mut work = 0;
    for (_, _, _, mut columns, source) in candidates {
        columns.retain(|&j| bounds.lower[j] < bounds.upper[j]);
        if columns.len() < 2 || !seen.insert(columns.clone()) {
            continue;
        }
        if stats.rows >= max_rows || work >= max_work || budget.stop().is_some() {
            break;
        }
        let mut hull: Option<Vec<(usize, f64, f64)>> = None;
        let mut leaves = Vec::new();
        let mut complete = true;
        for assignment in 0..1 << columns.len() {
            if work >= max_work || budget.stop().is_some() {
                complete = false;
                break;
            }
            stats.assignments += 1;
            trail.clear();
            for (i, &j) in columns.iter().enumerate() {
                let value = ((assignment >> i) & 1) as f64;
                trial.lower[j] = value;
                trial.upper[j] = value;
                trail.push(j);
            }
            let before = domain
                .statistics()
                .expect("statistics enabled")
                .terms_examined;
            let mixed_before = mixed.stats.terms;
            let mut feasible = if advanced {
                domain.apply_integral_box(&mut trial, &mut trail, budget)
            } else {
                domain.apply(&mut trial, &mut trail, budget)
            };
            if let Some(table) = &cliques {
                for _ in 0..3 {
                    if !feasible || work >= max_work {
                        break;
                    }
                    let prev = trail.len();
                    let (clique_feasible, visits) =
                        table.propagate_counted(&mut trial, &mut trail, budget, true);
                    work += visits as u64;
                    feasible = clique_feasible
                        && mixed.apply(model, &mut trial, &mut trail, budget)
                        && domain.apply_integral_box(&mut trial, &mut trail, budget);
                    if trail.len() == prev {
                        break;
                    }
                }
            }
            if feasible {
                if advanced {
                    leaves.push(assignment);
                }
                if let Some(hull) = &mut hull {
                    hull.retain_mut(|(j, lo, hi)| {
                        *lo = lo.min(trial.lower[*j]);
                        *hi = hi.max(trial.upper[*j]);
                        *lo > bounds.lower[*j] || *hi < bounds.upper[*j]
                    });
                } else {
                    trail.sort_unstable();
                    trail.dedup();
                    hull = Some(
                        trail
                            .iter()
                            .map(|&j| (j, trial.lower[j], trial.upper[j]))
                            .collect(),
                    );
                }
            }
            work += if advanced {
                columns.len() as u64
            } else {
                model.n() as u64
            } + mixed.stats.terms
                - mixed_before
                + domain
                    .statistics()
                    .expect("statistics enabled")
                    .terms_examined
                - before;
            for &j in &trail {
                trial.lower[j] = bounds.lower[j];
                trial.upper[j] = bounds.upper[j];
            }
            domain.reset(&bounds, &trail);
            if !advanced && hull.as_ref().is_some_and(Vec::is_empty) {
                break;
            }
        }
        if complete && budget.stop().is_none() {
            stats.rows += 1;
            if let Some(table) = &mut cliques {
                #[cfg(feature = "decision-capture")]
                let before = emitted.len();
                for (cardinality, row) in relationships(&columns, &leaves) {
                    if !novel(model, &bounds, source, &row)
                        || !seen_relationships.insert((row.terms.clone(), row.lower, row.upper))
                    {
                        continue;
                    }
                    if cardinality {
                        stats.cardinality += 1;
                    } else {
                        stats.relationships += 1;
                    }
                    table.add_pairs(row.conflicting_pairs());
                    emitted.push(row);
                }
                #[cfg(feature = "decision-capture")]
                if emitted.len() > before {
                    use crate::decision_capture::{hex, write_to};
                    write_to("LPIP_STAGE3_FILE", || {
                        let base = model.variables();
                        let updates = (0..model.n())
                            .filter(|&j| {
                                bounds.lower[j] != base.lower[j] || bounds.upper[j] != base.upper[j]
                            })
                            .map(|j| {
                                format!("[{j},{},{}]", hex(bounds.lower[j]), hex(bounds.upper[j]))
                            })
                            .collect::<Vec<_>>()
                            .join(",");
                        let rows = emitted[before..]
                            .iter()
                            .map(|row| {
                                let terms: Vec<_> = row
                                    .terms
                                    .iter()
                                    .map(|&(j, a)| [j as i64, i64::from(a)])
                                    .collect();
                                format!(
                                    "{{\"terms\":{terms:?},\"lower\":{},\"upper\":{}}}",
                                    row.lower, row.upper,
                                )
                            })
                            .collect::<Vec<_>>()
                            .join(",");
                        format!(
                            "{{\"kind\":\"binary_enumeration\",\"source_row\":{source},\"columns\":{columns:?},\"surviving\":{leaves:?},\"box_updates\":[{updates}],\"rows\":[{rows}]}}",
                        )
                    });
                }
            }
            trail.clear();
            for (j, lo, hi) in hull.into_iter().flatten() {
                let lo = lo.max(bounds.lower[j]);
                let hi = hi.min(bounds.upper[j]);
                if lo > bounds.lower[j] || hi < bounds.upper[j] {
                    bounds.lower[j] = lo;
                    bounds.upper[j] = hi;
                    trial.lower[j] = lo;
                    trial.upper[j] = hi;
                    stats.bound_changes += 1;
                    trail.push(j);
                }
            }
            domain.reset(&bounds, &trail);
        }
    }
    (bounds, stats, emitted)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{CancellationToken, Instant, NativeOptions, Sense};
    use lp_ip_craft::{CsrMatrix, ModelData, VariableKind};

    #[test]
    fn mixed_branches_derive_binary_equality_and_keep_every_feasible_leaf() {
        let model = Model::new(ModelData {
            sense: Sense::Minimize,
            objective: vec![0.; 3],
            objective_offset: 0.,
            variables: Bounds::new(vec![0.; 3], vec![1.; 3]),
            kinds: vec![
                VariableKind::Binary,
                VariableKind::Binary,
                VariableKind::Continuous,
            ],
            matrix: CsrMatrix::from_dense(3, 3, &[1., 1., 0., 1., 0., -1., 0., 1., -1.]).unwrap(),
            rows: Bounds::new(vec![f64::NEG_INFINITY, 0., 0.], vec![2., 0., 0.]),
        })
        .unwrap();
        let budget = Budget {
            start: Instant::now(),
            settings: &NativeOptions {
                stage3_presolve: crate::Stage3Presolve::Enumeration,
                ..Default::default()
            },
            cancel: &CancellationToken::default(),
            pivots: 0,
        };
        let (bounds, stats, rows) = propagate_rows(&model, 1e-7, &budget);
        assert_eq!(&bounds, model.variables());
        assert_eq!(stats.relationships, 1);
        assert_eq!(stats.cardinality, 0);
        let [row] = rows.as_slice() else {
            panic!("expected one equality")
        };
        assert_eq!(row.terms, [(0, 1), (1, -1)]);
        assert_eq!((row.lower, row.upper), (0, 0));
    }

    #[test]
    fn propagated_row_enumeration_keeps_the_union_of_feasible_branches() {
        let model = Model::new(ModelData {
            sense: Sense::Minimize,
            objective: vec![0., 0., 1.],
            objective_offset: 0.,
            variables: Bounds::new(vec![0.; 3], vec![1.; 3]),
            kinds: vec![VariableKind::Binary; 3],
            // x + y = 1, z >= x, z >= y. LP permits z = 0.5; both
            // integral assignments force z = 1 and both must survive.
            matrix: CsrMatrix::from_dense(3, 3, &[1., 1., 0., 1., 0., -1., 0., 1., -1.]).unwrap(),
            rows: Bounds::new(
                vec![1., f64::NEG_INFINITY, f64::NEG_INFINITY],
                vec![1., 0., 0.],
            ),
        })
        .unwrap();
        let budget = Budget {
            start: Instant::now(),
            settings: &NativeOptions::default(),
            cancel: &CancellationToken::default(),
            pivots: 0,
        };
        let (bounds, stats, _) = propagate_rows(&model, 1e-7, &budget);
        assert_eq!(stats.bound_changes, 1);
        assert_eq!(bounds.lower, [0., 0., 1.]);
        assert_eq!(bounds.upper, [1., 1., 1.]);
    }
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
