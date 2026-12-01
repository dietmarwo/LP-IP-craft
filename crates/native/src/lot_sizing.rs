//! Interval-demand cuts on structurally recognized lot-sizing balances.
//!
//! Sum production over an interval and add stock entering and backlog
//! leaving it. This covers interval demand. Each production term can be
//! replaced by its setup capacity. It can also be replaced by remaining
//! demand times its setup plus backlog entering its period. If one of these
//! replacements underestimates production, the earliest such period has its
//! setup on. The preceding terms, entering stock and backlog cover all
//! earlier demand by the preceding balances. Its setup covers the rest.
use crate::{Budget, certified_cuts::Cut};
use lp_ip_craft::{Model, VariableKind};
use std::collections::{BTreeMap, BTreeSet};

const MAX_HORIZON: usize = 32;
const MAX_INTEGER: u64 = 1 << 40;
const ROWS_PER_ROUND: usize = 96;

#[derive(Clone)]
struct Period {
    flow: usize,
    setup: usize,
    capacity: u64,
    demand: u64,
    stock_in: Option<usize>,
    stock_out: Option<usize>,
    backlog_in: Option<usize>,
    backlog_out: Option<usize>,
}

struct Balance {
    flow: usize,
    setup: usize,
    capacity: u64,
    demand: u64,
    carry: Vec<(usize, bool)>,
}

#[derive(Clone, Copy)]
struct Edge {
    row: usize,
    stock: Option<usize>,
    backlog: Option<usize>,
}

type Key = (Vec<(usize, u64)>, u64);

pub(crate) struct Separator {
    chains: Vec<Vec<Period>>,
    seen: BTreeSet<Key>,
}

fn integer(value: f64) -> Option<u64> {
    ((0. ..=MAX_INTEGER as f64).contains(&value) && value == value.trunc()).then_some(value as u64)
}

fn power_of_two(value: f64) -> bool {
    value.is_normal() && value > 0. && value.to_bits() & ((1_u64 << 52) - 1) == 0
}

impl Separator {
    pub(crate) fn new(model: &Model, budget: &Budget<'_>) -> Option<Self> {
        // Window enumeration is intended for short horizons.
        if model.n() > 8192 || model.m() > 8192 || model.nnz() > 100_000 {
            return None;
        }
        let a = model.matrix();
        let row = |i: usize| {
            let range = a.pattern.indptr[i]..a.pattern.indptr[i + 1];
            a.pattern.indices[range.clone()]
                .iter()
                .copied()
                .zip(a.values[range].iter().copied())
                .filter(|(_, c)| *c != 0.)
        };
        let nonnegative = |j: usize| {
            model.kinds()[j] == VariableKind::Continuous && model.variables().lower[j] >= 0.
        };
        let mut links = vec![None; model.n()];
        for i in 0..model.m() {
            if budget.stop().is_some() {
                return None;
            }
            if model.rows().upper[i] != 0. {
                continue;
            }
            let mut terms = row(i);
            if let (Some(mut x), Some(mut y), None) = (terms.next(), terms.next(), terms.next()) {
                if x.1 < y.1 {
                    std::mem::swap(&mut x, &mut y);
                }
                if power_of_two(x.1)
                    && y.1 < 0.
                    && nonnegative(x.0)
                    && model.kinds()[y.0].is_integral()
                    && model.variables().lower[y.0] >= 0.
                    && model.variables().upper[y.0] <= 1.
                {
                    if let Some(capacity) = integer(-y.1 / x.1).filter(|&c| c as f64 * x.1 == -y.1)
                    {
                        let link = (capacity, y.0);
                        links[x.0] = Some(links[x.0].map_or(link, |old| link.min(old)));
                    }
                }
            }
        }
        let mut occurrences = vec![Vec::new(); model.n()];
        let mut balances = Vec::new();
        for i in 0..model.m() {
            if budget.stop().is_some() {
                return None;
            }
            let rhs = model.rows().lower[i];
            if !rhs.is_finite() || rhs != model.rows().upper[i] {
                continue;
            }
            let mut terms = row(i);
            let Some(first) = terms.next() else { continue };
            let scale = first.1.abs();
            let Some(demand) =
                integer(rhs / scale).filter(|&d| power_of_two(scale) && d as f64 * scale == rhs)
            else {
                continue;
            };
            let mut production = None;
            let mut carry = Vec::new();
            let valid = std::iter::once(first).chain(terms).all(|(j, c)| {
                if !nonnegative(j) || c.abs() != scale {
                    return false;
                }
                if let Some((capacity, setup)) = links[j] {
                    if c < 0. || production.is_some() {
                        return false;
                    }
                    production = Some((j, setup, capacity));
                } else {
                    carry.push((j, c > 0.));
                }
                true
            });
            if let Some((flow, setup, capacity)) = production.filter(|_| valid && carry.len() <= 4)
            {
                for &(j, positive) in &carry {
                    occurrences[j].push((balances.len(), positive));
                }
                balances.push(Balance {
                    flow,
                    setup,
                    capacity,
                    demand,
                    carry,
                });
            }
        }
        let adjacency: Vec<_> = balances
            .iter()
            .enumerate()
            .map(|(i, b)| neighbors(i, b, &occurrences))
            .collect();
        let mut visited = vec![false; balances.len()];
        let mut chains = Vec::new();
        for start in 0..balances.len() {
            if visited[start]
                || adjacency[start]
                    .as_ref()
                    .is_none_or(|edges| edges.len() != 1)
            {
                continue;
            }
            if let Some(mut chain) = walk(start, &balances, &adjacency, &occurrences, &mut visited)
            {
                let has_stock = chain.iter().any(|period| period.stock_out.is_some());
                let has_backlog = chain.iter().any(|period| period.backlog_out.is_some());
                if has_stock && has_backlog {
                    chains.push(reversed(&chain));
                } else if has_backlog {
                    chain = reversed(&chain);
                }
                chains.push(chain);
            }
        }
        chains.sort_by_key(|chain| chain[0].flow);
        (!chains.is_empty()).then_some(Self {
            chains,
            seen: BTreeSet::new(),
        })
    }

    pub(crate) fn separate(&mut self, point: &[f64], budget: &Budget<'_>) -> Vec<Cut> {
        let mut candidates = BTreeMap::<Key, f64>::new();
        let mut terms = Vec::new();
        for chain in &self.chains {
            if budget.stop().is_some() {
                return Vec::new();
            }
            let mut prefix = Vec::with_capacity(chain.len() + 1);
            prefix.push(0);
            for period in chain {
                prefix.push(prefix.last().unwrap() + period.demand);
            }
            for start in 0..chain.len() {
                for end in start + 1..=chain.len() {
                    let total = prefix[end] - prefix[start];
                    if total == 0 {
                        continue;
                    }
                    terms.clear();
                    terms.extend(
                        [chain[start].stock_in, chain[end - 1].backlog_out]
                            .into_iter()
                            .flatten()
                            .map(|j| (j, 1)),
                    );
                    for t in start..end {
                        let p = &chain[t];
                        let remaining = prefix[end] - prefix[t];
                        // Backlog ahead of the first period is unnecessary
                        // since this interval has no earlier demand to cover.
                        let incoming = p.backlog_in.filter(|_| t != start);
                        let flow = point[p.flow];
                        let capacity = p.capacity as f64 * point[p.setup];
                        let demand =
                            remaining as f64 * point[p.setup] + incoming.map_or(0., |j| point[j]);
                        if flow <= capacity && flow <= demand {
                            terms.push((p.flow, 1));
                        } else if capacity <= demand {
                            terms.push((p.setup, p.capacity));
                        } else {
                            terms.push((p.setup, remaining));
                            terms.extend(incoming.map(|j| (j, 1)));
                        }
                    }
                    let lhs = terms.iter().map(|&(j, c)| c as f64 * point[j]).sum::<f64>();
                    let violation = total as f64 - lhs;
                    if violation <= 1e-7 {
                        continue;
                    }
                    terms.retain(|&(_, c)| c != 0);
                    terms.sort_unstable_by_key(|&(j, _)| j);
                    let mut merged = Vec::<(usize, u64)>::new();
                    for &(j, c) in &terms {
                        if let Some(last) = merged.last_mut().filter(|last| last.0 == j) {
                            last.1 += c;
                        } else {
                            merged.push((j, c));
                        }
                    }
                    let norm = merged.iter().map(|&(_, c)| (c as f64).powi(2)).sum::<f64>();
                    let key = (merged, total);
                    if !self.seen.contains(&key) {
                        candidates.insert(key, violation / norm.sqrt().max(1.));
                    }
                }
            }
        }
        let mut order: Vec<_> = candidates.into_iter().collect();
        order.sort_unstable_by(|(a, score_a), (b, score_b)| {
            score_b.total_cmp(score_a).then(a.cmp(b))
        });
        order
            .into_iter()
            .take(ROWS_PER_ROUND)
            .map(|((terms, rhs), _)| {
                let cut = Cut {
                    terms: terms.iter().map(|&(j, c)| (j, -(c as f64))).collect(),
                    rhs: -(rhs as f64),
                    family: "lot_sizing",
                };
                self.seen.insert((terms, rhs));
                cut
            })
            .collect()
    }
}

fn neighbors(i: usize, b: &Balance, occurrences: &[Vec<(usize, bool)>]) -> Option<Vec<Edge>> {
    let mut neighbors = Vec::<Edge>::new();
    for &(j, positive) in &b.carry {
        if occurrences[j].len() == 1 {
            continue; // Boundary stock or backlog, checked while walking.
        }
        let [(a, pa), (b, pb)] = occurrences[j].as_slice() else {
            return None;
        };
        let other = if *a == i && *pa == positive {
            (*b, *pb)
        } else {
            (*a, *pa)
        };
        if other.0 == i || other.1 == positive {
            return None;
        }
        let k = neighbors.iter().position(|edge| edge.row == other.0);
        let edge = if let Some(k) = k {
            &mut neighbors[k]
        } else {
            neighbors.push(Edge {
                row: other.0,
                stock: None,
                backlog: None,
            });
            neighbors.last_mut().unwrap()
        };
        // Interpret the signs for the current row when the other row is later.
        let column = if positive {
            &mut edge.backlog
        } else {
            &mut edge.stock
        };
        if column.replace(j).is_some() {
            return None;
        }
    }
    (neighbors.len() <= 2).then_some(neighbors)
}

fn walk(
    start: usize,
    balances: &[Balance],
    adjacency: &[Option<Vec<Edge>>],
    occurrences: &[Vec<(usize, bool)>],
    visited: &mut [bool],
) -> Option<Vec<Period>> {
    let mut path = Vec::new();
    let (mut i, mut previous) = (start, None::<Edge>);
    loop {
        if visited[i] || path.len() >= MAX_HORIZON {
            return None;
        }
        visited[i] = true;
        let next = adjacency[i]
            .as_ref()?
            .iter()
            .find(|e| Some(e.row) != previous.map(|p| p.row));
        let b = &balances[i];
        let mut period = Period {
            flow: b.flow,
            setup: b.setup,
            capacity: b.capacity,
            demand: b.demand,
            stock_in: previous.and_then(|e| e.stock),
            backlog_in: previous.and_then(|e| e.backlog),
            stock_out: next.and_then(|e| e.stock),
            backlog_out: next.and_then(|e| e.backlog),
        };
        for &(column, positive) in &b.carry {
            if occurrences[column].len() != 1 {
                continue;
            }
            let end = match (previous.is_none(), next.is_none(), positive) {
                (true, false, true) => &mut period.stock_in,
                (true, false, false) => &mut period.backlog_in,
                (false, true, true) => &mut period.backlog_out,
                (false, true, false) => &mut period.stock_out,
                _ => return None,
            };
            if end.replace(column).is_some() {
                return None;
            }
        }
        path.push(period);
        let Some(edge) = next else { break };
        previous = Some(Edge { row: i, ..*edge });
        i = edge.row;
    }
    Some(path)
}

fn reversed(chain: &[Period]) -> Vec<Period> {
    chain
        .iter()
        .rev()
        .map(|p| Period {
            stock_in: p.backlog_out,
            stock_out: p.backlog_in,
            backlog_in: p.stock_out,
            backlog_out: p.stock_in,
            ..*p
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::NativeOptions;
    use lp_ip_craft::{Bounds, CancellationToken, CsrMatrix, ModelData, Sense};
    use std::time::Instant;

    fn fixture(row_order: [usize; 6]) -> Model {
        // Setups 0..3, production 3..6, stock 6..8, backlog 8..10.
        let rows = [
            [-3., 0., 0., 1., 0., 0., 0., 0., 0., 0.],
            [0., -3., 0., 0., 1., 0., 0., 0., 0., 0.],
            [0., 0., -3., 0., 0., 1., 0., 0., 0., 0.],
            [0., 0., 0., 1., 0., 0., -1., 0., 1., 0.],
            [0., 0., 0., 0., 1., 0., 1., -1., -1., 1.],
            [0., 0., 0., 0., 0., 1., 0., 1., 0., -1.],
        ];
        let matrix = row_order.iter().flat_map(|&i| rows[i]).collect::<Vec<_>>();
        let mut upper = vec![f64::INFINITY; 10];
        upper[..3].fill(1.);
        let mut kinds = vec![VariableKind::Continuous; 10];
        kinds[..3].fill(VariableKind::Binary);
        Model::new(ModelData {
            sense: Sense::Minimize,
            objective: vec![1.; 10],
            objective_offset: 0.,
            variables: Bounds::new(vec![0.; 10], upper),
            kinds,
            matrix: CsrMatrix::from_dense(6, 10, &matrix).unwrap(),
            rows: Bounds::new(
                row_order
                    .iter()
                    .map(|&i| if i < 3 { f64::NEG_INFINITY } else { 1. })
                    .collect(),
                row_order
                    .iter()
                    .map(|&i| if i < 3 { 0. } else { 1. })
                    .collect(),
            ),
        })
        .unwrap()
    }

    #[test]
    fn separated_rows_survive_backlog_and_row_permutations() {
        let settings = NativeOptions::default();
        let cancel = CancellationToken::default();
        let budget = Budget {
            start: Instant::now(),
            settings: &settings,
            cancel: &cancel,
            pivots: 0,
        };
        for order in [[0, 1, 2, 3, 4, 5], [5, 1, 3, 2, 0, 4]] {
            let model = fixture(order);
            let mut separator = Separator::new(&model, &budget).unwrap();
            assert_eq!(separator.chains.len(), 2);
            let point = [1. / 3., 1. / 3., 1. / 3., 1., 1., 1., 0., 0., 0., 0.];
            let cuts = separator.separate(&point, &budget);
            assert!(!cuts.is_empty());
            assert!(separator.separate(&point, &budget).is_empty());
            for mask in 0..8 {
                let setups = [mask & 1, (mask >> 1) & 1, (mask >> 2) & 1];
                for x0 in 0..=3 * setups[0] {
                    for x1 in 0..=3 * setups[1] {
                        let x2 = 3 - x0 - x1;
                        if x2 < 0 || x2 > 3 * setups[2] {
                            continue;
                        }
                        let net0 = x0 - 1;
                        let net1 = x0 + x1 - 2;
                        for cycle0 in [0, 1, 64] {
                            for cycle1 in [0, 1, 64] {
                                let point = [
                                    setups[0],
                                    setups[1],
                                    setups[2],
                                    x0,
                                    x1,
                                    x2,
                                    net0.max(0) + cycle0,
                                    net1.max(0) + cycle1,
                                    (-net0).max(0) + cycle0,
                                    (-net1).max(0) + cycle1,
                                ];
                                for cut in &cuts {
                                    let lhs = cut
                                        .terms
                                        .iter()
                                        .map(|&(j, c)| c as i64 * i64::from(point[j]))
                                        .sum::<i64>();
                                    assert!(lhs <= cut.rhs as i64);
                                }
                            }
                        }
                    }
                }
            }
        }
    }
}
