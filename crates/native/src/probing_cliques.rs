//! Presolve clique extension using conflicts proved by exact binary probing.
//!
//! A literal `2*j + (1-v)` denotes `x[j] == v`. A trial that fixes
//! `x[j] = v` and propagates `x[k] = w` proves the other value of
//! `x[k]` conflicts with the trial literal. Every pair in an emitted row
//! conflicts, so at most one literal can be true. Neither the objective nor an
//! LP solution participates in the proof. Columns, the objective and the
//! point reconstruction are unchanged.

use crate::{Budget, certified_cuts::Cut, cliques, propagate};
use lp_ip_craft::{Bounds, Model};
use std::collections::{BTreeMap, BTreeSet, HashSet};

const COLUMNS: usize = 100_000;
const ENTRIES: usize = 1_000_000;
const TRIALS: u64 = 4_000;
const TERMS: u64 = 4_000_000;
const EDGES: usize = 65_536;
const ROWS: usize = 16_384;
const CLIQUE_SIZE: usize = 16;
const MERGE_WORK: usize = 8_000_000;
const LINK_WORK: usize = 1_000_000;

type Edge = (usize, usize);

#[derive(Default)]
pub(crate) struct Stats {
    pub trials: u64,
    pub edges: u64,
    pub rows: u64,
    pub terms: u64,
    pub linked_rows: u64,
}

fn edge(left: usize, right: usize) -> Edge {
    (left.min(right), left.max(right))
}

/// A stable pair witness is either a row-derived clique in the frozen input
/// or a literal whose trial propagates the complement of the other literal.
#[derive(Clone, Copy)]
enum Reason {
    RowClique,
    Trial(usize),
}

fn collect_trials(
    model: &Model,
    feasibility: f64,
    budget: &Budget<'_>,
    graph: &mut BTreeMap<Edge, Reason>,
    stats: &mut Stats,
) {
    let base = model.variables();
    let binary =
        |j: usize| model.kinds()[j].is_integral() && base.lower[j] == 0. && base.upper[j] == 1.;
    let mut domain = propagate::Domain::new(model, true, feasibility);
    domain.enable_statistics();
    let mut bounds = base.clone();
    let mut changes = Vec::new();
    if !domain.apply(&mut bounds, &mut changes, budget) {
        return;
    }
    // Start trials from the same frozen LP box. Discard unconditional changes:
    // presolve already applies those, and they are separate from trial reasons.
    for &j in &changes {
        bounds.lower[j] = base.lower[j];
        bounds.upper[j] = base.upper[j];
    }
    domain.reset(base, &changes);
    'columns: for j in (0..model.n()).filter(|&j| binary(j)) {
        for (side, value) in [1., 0.].into_iter().enumerate() {
            stats.terms = domain.statistics().map_or(0, |s| s.terms_examined);
            if budget.stop().is_some()
                || stats.trials >= TRIALS
                || stats.terms >= TERMS
                || graph.len() >= EDGES
            {
                break 'columns;
            }
            #[cfg(feature = "work-budget")]
            if !crate::work_budget::charge(crate::WorkKind::Probe, 1) {
                break 'columns;
            }
            stats.trials += 1;
            bounds.lower[j] = value;
            bounds.upper[j] = value;
            changes.clear();
            changes.push(j);
            let feasible = domain.apply(&mut bounds, &mut changes, budget);
            if feasible {
                let trigger = 2 * j + side;
                for &k in &changes {
                    if graph.len() == EDGES {
                        break;
                    }
                    if k != j && binary(k) && bounds.lower[k] == bounds.upper[k] {
                        let conflict = 2 * k + usize::from(bounds.lower[k] == 1.);
                        if let std::collections::btree_map::Entry::Vacant(e) =
                            graph.entry(edge(trigger, conflict))
                        {
                            e.insert(Reason::Trial(trigger));
                            stats.edges += 1;
                        }
                    }
                }
            }
            for &k in &changes {
                bounds.lower[k] = base.lower[k];
                bounds.upper[k] = base.upper[k];
            }
            domain.reset(base, &changes);
        }
    }
    stats.terms = domain.statistics().map_or(0, |s| s.terms_examined);
}

/// A row-side conflict after a trial and clique propagation. Each supporting
/// entry gives a forced true literal and the source clique from which the
/// trial excludes its complement.
#[cfg_attr(not(any(feature = "decision-capture", test)), allow(dead_code))]
pub(crate) struct GuardProof {
    pub target: usize,
    pub row: usize,
    pub upper: bool,
    pub supporting: Vec<(usize, u32)>,
}

/// Apply short signed binary rows to trials with cliques as propagation
/// reasons. For example, try x = 1 in x <= y + z. If x conflicts with each
/// of y and z, the row is violated and x must be zero. A row may use one
/// clique for all reasons or separate cliques for different literals.
pub(crate) fn fix_guarded_rows(
    model: &Model,
    table: &cliques::Table,
    feasibility: f64,
    bounds: &mut Bounds,
    budget: &Budget<'_>,
    mut proofs: Option<&mut Vec<GuardProof>>,
) -> Option<u64> {
    const WORK: usize = 2_000_000;
    const TERMS: usize = 8;
    if !(0. ..1.).contains(&feasibility) || table.len() == 0 {
        return Some(0);
    }
    let matrix = model.matrix();
    let frozen = model.variables();
    let mut remaining = WORK;
    let mut fixed = 0;
    let mut literals = Vec::with_capacity(TERMS);
    let mut supporting = Vec::with_capacity(TERMS - 1);
    'rows: for row in 0..model.m() {
        if remaining == 0 || budget.stop().is_some() {
            break;
        }
        remaining -= 1;
        let entries = matrix.pattern.indptr[row]..matrix.pattern.indptr[row + 1];
        if !(3..=TERMS).contains(&entries.len()) {
            continue;
        }
        for (upper, side, sign) in [
            (true, model.rows().upper[row], 1.),
            (false, model.rows().lower[row], -1.),
        ] {
            // With only unit integer terms, widening an integer side by
            // less than one does not change which integer points satisfy it.
            if !side.is_finite() || side.fract() != 0. || side.abs() > TERMS as f64 {
                continue;
            }
            let mut cap = (sign * side) as i32;
            literals.clear();
            for k in entries.clone() {
                let j = matrix.pattern.indices[k];
                let a = sign * matrix.values[k];
                if a == 0. {
                    continue;
                }
                if a.abs() != 1. || !model.kinds()[j].is_integral() {
                    continue 'rows;
                }
                match (frozen.lower[j], frozen.upper[j]) {
                    (0., 0.) => {}
                    (1., 1.) => cap -= a as i32,
                    (0., 1.) => {
                        let complemented = a < 0.;
                        literals.push(2 * j + usize::from(complemented));
                        cap += i32::from(complemented);
                    }
                    _ => continue 'rows,
                }
            }
            if cap < 1 || cap >= literals.len() as i32 || literals.len() < 3 {
                continue;
            }
            for &target in &literals {
                let j = target / 2;
                let value = (target % 2) as f64;
                if bounds.lower[j] == value && bounds.upper[j] == value {
                    continue;
                }
                supporting.clear();
                for &forced in &literals {
                    if forced == target {
                        continue;
                    }
                    if remaining == 0 || budget.stop().is_some() {
                        break 'rows;
                    }
                    #[cfg(feature = "work-budget")]
                    if !crate::work_budget::charge(crate::WorkKind::Propagation, 1) {
                        break 'rows;
                    }
                    let (clique, steps) = table.conflict_witness(target, forced ^ 1, remaining - 1);
                    remaining -= steps + 1;
                    if let Some(clique) = clique {
                        supporting.push((forced, clique));
                    }
                    if supporting.len() as i32 >= cap {
                        if value < bounds.lower[j] || value > bounds.upper[j] {
                            return None;
                        }
                        bounds.lower[j] = value;
                        bounds.upper[j] = value;
                        fixed += 1;
                        if let Some(proofs) = &mut proofs {
                            proofs.push(GuardProof {
                                target,
                                row,
                                upper,
                                supporting: supporting.clone(),
                            });
                        }
                        break;
                    }
                }
            }
        }
    }
    Some(fixed)
}

fn as_cut(members: &[usize]) -> Cut {
    Cut {
        terms: members
            .iter()
            .map(|&l| (l / 2, if l % 2 == 0 { 1. } else { -1. }))
            .collect(),
        rhs: 1. - members.iter().filter(|&&l| l % 2 == 1).count() as f64,
        family: "probing_clique",
    }
}

fn merge(graph: &BTreeMap<Edge, Reason>, literals: usize, budget: &Budget<'_>) -> Vec<Vec<usize>> {
    let mut adjacent = vec![Vec::new(); literals];
    for &(left, right) in graph.keys() {
        adjacent[left].push(right);
        adjacent[right].push(left);
    }
    // Edges arrive sorted by their lower endpoint, then their upper endpoint;
    // each adjacency list is likewise sorted.
    let mut candidates = BTreeSet::new();
    let mut covered: HashSet<_> = graph
        .iter()
        .filter_map(|(&pair, reason)| matches!(reason, Reason::RowClique).then_some(pair))
        .collect();
    let mut work = 0_usize;
    for &(left, right) in graph.keys() {
        if budget.stop().is_some() || work >= MERGE_WORK {
            break;
        }
        let shorter = if adjacent[left].len() <= adjacent[right].len() {
            left
        } else {
            right
        };
        let mut choices = adjacent[shorter].clone();
        let mut members = vec![left, right];
        work += choices.len();
        choices.retain(|&c| {
            c / 2 != left / 2
                && c / 2 != right / 2
                && adjacent[left].binary_search(&c).is_ok()
                && adjacent[right].binary_search(&c).is_ok()
        });
        while !choices.is_empty() && members.len() < CLIQUE_SIZE && work < MERGE_WORK {
            let Some(&next) = choices
                .iter()
                .min_by_key(|&&c| (std::cmp::Reverse(adjacent[c].len()), c))
            else {
                break;
            };
            members.push(next);
            work += choices.len();
            choices.retain(|&c| c / 2 != next / 2 && adjacent[next].binary_search(&c).is_ok());
        }
        if members.len() > 2 {
            members.sort_unstable();
            candidates.insert((std::cmp::Reverse(members.len()), members));
        }
    }
    let mut rows = Vec::new();
    for (_, members) in candidates {
        if budget.stop().is_some() || rows.len() >= ROWS {
            break;
        }
        let mut new_edge = false;
        for (i, &left) in members.iter().enumerate() {
            for &right in &members[i + 1..] {
                new_edge |= covered.insert((left, right));
            }
        }
        if new_edge {
            rows.push(members);
        }
    }
    for (&pair, &reason) in graph {
        if budget.stop().is_some() || rows.len() >= ROWS {
            break;
        }
        if !covered.contains(&pair) {
            let Reason::Trial(trigger) = reason else {
                continue;
            };
            debug_assert!(trigger == pair.0 || trigger == pair.1);
            rows.push(vec![pair.0, pair.1]);
        }
    }
    rows
}

/// If a literal conflicts with several members of an existing clique, extend
/// that subset by the conflicting literal. Work is linear in the link lookup
/// entries instead of the number of pairs in a long packing row.
fn extend_linked_cliques(
    table: &cliques::Table,
    literals: usize,
    budget: &Budget<'_>,
) -> BTreeMap<Vec<usize>, usize> {
    let mut links = vec![Vec::new(); literals];
    for members in table.literals() {
        if budget.stop().is_some() {
            return BTreeMap::new();
        }
        if let &[left, right] = members {
            links[left].push(right);
            links[right].push(left);
        }
    }
    let mut work = 0;
    let mut rows = BTreeMap::new();
    let mut in_clique = vec![0; literals / 2];
    for (i, members) in table.literals().enumerate() {
        if rows.len() >= ROWS || budget.stop().is_some() {
            break;
        }
        if members.len() < 3 {
            continue;
        }
        let stamp = i + 1;
        for &l in members {
            in_clique[l / 2] = stamp;
        }
        let mut subsets = BTreeMap::<usize, Vec<usize>>::new();
        for &l in members {
            work += links[l].len();
            if work > LINK_WORK || budget.stop().is_some() {
                return rows;
            }
            for &q in &links[l] {
                if in_clique[q / 2] != stamp {
                    subsets.entry(q).or_default().push(l);
                }
            }
        }
        for (q, mut members) in subsets {
            if rows.len() >= ROWS || budget.stop().is_some() {
                return rows;
            }
            if members.len() >= 2 {
                members.push(q);
                members.sort_unstable();
                rows.entry(members).or_insert(q);
            }
        }
    }
    rows
}

pub(crate) fn run(model: &Model, feasibility: f64, budget: &Budget<'_>) -> (Vec<Cut>, Stats) {
    let mut stats = Stats::default();
    if model.n() > COLUMNS || model.matrix().values.len() > ENTRIES || budget.stop().is_some() {
        return (Vec::new(), stats);
    }
    let table = cliques::Table::extract(model, feasibility, budget);
    let linked = extend_linked_cliques(&table, 2 * model.n(), budget);
    stats.linked_rows = linked.len() as u64;
    let mut graph = BTreeMap::new();
    let mut pairs = 0;
    for members in table.literals() {
        pairs += members.len().saturating_mul(members.len() - 1) / 2;
        if pairs >= EDGES || budget.stop().is_some() {
            break;
        }
        for (i, &left) in members.iter().enumerate() {
            for &right in &members[i + 1..] {
                graph.insert(edge(left, right), Reason::RowClique);
            }
        }
    }
    let mut rows: BTreeSet<_> = linked.keys().cloned().collect();
    if pairs < EDGES && budget.stop().is_none() {
        collect_trials(model, feasibility, budget, &mut graph, &mut stats);
        for clique in merge(&graph, 2 * model.n(), budget) {
            if rows.len() >= ROWS {
                break;
            }
            rows.insert(clique);
        }
    }
    #[cfg(feature = "decision-capture")]
    capture(model, feasibility, &rows, &linked, &graph);
    stats.rows = rows.len() as u64;
    (rows.iter().map(|m| as_cut(m)).collect(), stats)
}

#[cfg(feature = "decision-capture")]
fn capture(
    model: &Model,
    feasibility: f64,
    rows: &BTreeSet<Vec<usize>>,
    linked: &BTreeMap<Vec<usize>, usize>,
    graph: &BTreeMap<Edge, Reason>,
) {
    use crate::decision_capture::{hex, model_record, write_to};
    use std::fmt::Write as _;

    const FILE: &str = "LPIP_PRESOLVE_PROBE_FILE";
    model_record(FILE, "presolve_probe_input", model);
    write_to(FILE, || {
        let kinds: Vec<_> = model.kinds().iter().map(|kind| kind.as_str()).collect();
        let mut record = format!(
            "{{\"kind\":\"presolve_probe_cliques\",\"feasibility\":{},\"kinds\":{kinds:?},\"rows\":[",
            hex(feasibility)
        );
        for (index, members) in rows.iter().enumerate() {
            if index > 0 {
                record.push(',');
            }
            let _ = write!(record, "{{\"literals\":{members:?}");
            if let Some(anchor) = linked.get(members) {
                let _ = write!(record, ",\"anchor\":{anchor}");
            } else {
                let mut trials = Vec::new();
                for (i, &left) in members.iter().enumerate() {
                    for &right in &members[i + 1..] {
                        if let Reason::Trial(trigger) = graph[&(left, right)] {
                            trials.push([left, right, trigger]);
                        }
                    }
                }
                let _ = write!(record, ",\"trial_edges\":{trials:?}");
            }
            record.push('}');
        }
        record.push_str("]}");
        record
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{CancellationToken, NativeOptions};
    use lp_ip_craft::{Bounds, CsrMatrix, ModelData, Sense, VariableKind};
    use std::time::Instant;

    fn model(n: usize, rows: &[(&[(usize, f64)], f64)]) -> Model {
        let mut ptr = vec![0];
        let mut columns = Vec::new();
        let mut values = Vec::new();
        for (row, _) in rows {
            columns.extend(row.iter().map(|&(j, _)| j));
            values.extend(row.iter().map(|&(_, a)| a));
            ptr.push(columns.len());
        }
        Model::new(ModelData {
            sense: Sense::Minimize,
            objective: vec![1.; n],
            objective_offset: 7.,
            variables: Bounds::new(vec![0.; n], vec![1.; n]),
            kinds: vec![VariableKind::Binary; n],
            matrix: CsrMatrix::new(rows.len(), n, ptr, columns, values),
            rows: Bounds::new(
                vec![f64::NEG_INFINITY; rows.len()],
                rows.iter().map(|&(_, b)| b).collect(),
            ),
        })
        .unwrap()
    }

    fn preserves_binary_points(model: &Model, cuts: &[Cut]) {
        let mut strengthened = model.clone();
        crate::certified_cuts::append(&mut strengthened, cuts).unwrap();
        assert_eq!(strengthened.objective(), model.objective());
        assert_eq!(strengthened.objective_offset(), model.objective_offset());
        for mask in 0..(1 << model.n()) {
            let point: Vec<_> = (0..model.n()).map(|j| ((mask >> j) & 1) as f64).collect();
            let tolerances = Default::default();
            let before = crate::check::evaluate(model, &point, &tolerances).unwrap();
            let after = crate::check::evaluate(&strengthened, &point, &tolerances).unwrap();
            assert_eq!(before.feasible_candidate, after.feasible_candidate);
        }
    }

    #[test]
    fn chained_probe_reasons_extend_a_clique() {
        let model = model(
            4,
            &[
                (&[(0, 1.), (1, -1.)], 0.),
                (&[(1, 1.), (2, 1.)], 1.),
                (&[(2, 1.), (3, 1.)], 1.),
                (&[(0, 1.), (3, 1.)], 1.),
            ],
        );
        let cancel = CancellationToken::default();
        let budget = Budget {
            start: Instant::now(),
            settings: &NativeOptions::default(),
            cancel: &cancel,
            pivots: 0,
        };
        let mut graph = BTreeMap::new();
        collect_trials(&model, 1e-7, &budget, &mut graph, &mut Stats::default());
        assert!(matches!(graph.get(&(0, 4)), Some(Reason::Trial(0))));
        // Replay from the saved original-coordinate trigger.
        let mut bounds = model.variables().clone();
        let mut domain = propagate::Domain::new(&model, true, 1e-7);
        bounds.lower[0] = 1.;
        let mut changes = vec![0];
        assert!(domain.apply(&mut bounds, &mut changes, &budget));
        assert_eq!(bounds.upper[2], 0.);

        let (cuts, stats) = run(&model, 1e-7, &budget);
        assert!(stats.edges > 0);
        assert!(
            cuts.iter()
                .any(|c| { c.terms == vec![(0, 1.), (2, 1.), (3, 1.)] && c.rhs == 1. })
        );
        preserves_binary_points(&model, &cuts);
    }

    #[test]
    fn guarded_row_uses_conflicts_from_separate_cliques() {
        let model = model(
            4,
            &[
                (&[(0, 1.), (1, -1.), (2, -1.), (3, -1.)], 0.),
                (&[(0, 1.), (1, 1.), (2, 1.)], 1.),
                (&[(0, 1.), (3, 1.)], 1.),
            ],
        );
        let budget = Budget {
            start: Instant::now(),
            settings: &NativeOptions::default(),
            cancel: &CancellationToken::default(),
            pivots: 0,
        };
        let mut origins = Vec::new();
        let table = cliques::Table::extract_rows(&model, 1e-7, &budget, true, Some(&mut origins));
        let mut bounds = model.variables().clone();
        let mut proofs = Vec::new();
        assert_eq!(
            fix_guarded_rows(
                &model,
                &table,
                1e-7,
                &mut bounds,
                &budget,
                Some(&mut proofs)
            ),
            Some(1)
        );
        assert_eq!(bounds.upper, [0., 1., 1., 1.]);
        assert_eq!(
            (proofs[0].target, proofs[0].row, proofs[0].upper),
            (0, 0, true)
        );
        let witnesses: Vec<_> = proofs[0]
            .supporting
            .iter()
            .map(|&(forced, clique)| (forced, origins[clique as usize]))
            .collect();
        assert_eq!(witnesses, [(3, (1, true)), (5, (1, true)), (7, (2, true))]);
        for mask in 0..16 {
            let point: Vec<_> = (0..4).map(|j| ((mask >> j) & 1) as f64).collect();
            let feasible = crate::check::evaluate(&model, &point, &Default::default())
                .unwrap()
                .feasible_candidate;
            assert!(!feasible || point[0] == 0.);
        }
    }

    #[test]
    fn packing_links_strengthen_only_the_linked_subset() {
        let model = model(
            4,
            &[
                (&[(0, 1.), (1, 1.), (2, 1.)], 1.),
                (&[(0, 1.), (3, -1.)], 0.),
                (&[(1, 1.), (3, -1.)], 0.),
            ],
        );
        let cancel = CancellationToken::default();
        let budget = Budget {
            start: Instant::now(),
            settings: &NativeOptions::default(),
            cancel: &cancel,
            pivots: 0,
        };
        let (cuts, stats) = run(&model, 1e-7, &budget);
        assert_eq!(stats.linked_rows, 1);
        assert!(
            cuts.iter()
                .any(|c| { c.terms == vec![(0, 1.), (1, 1.), (3, -1.)] && c.rhs == 0. })
        );
        preserves_binary_points(&model, &cuts);
        cancel.cancel();
        assert!(run(&model, 1e-7, &budget).0.is_empty());
    }
}
