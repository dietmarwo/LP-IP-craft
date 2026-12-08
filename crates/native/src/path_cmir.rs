//! Exact path aggregation inspired by `HighsPathSeparator` (MIT, 68b9b17).
//! Candidate ordering is numerical. Every accepted path step combines two
//! finite row sides with nonnegative exact multipliers. See Marchand and
//! Wolsey, "Aggregation and Mixed Integer Rounding to Solve MIPs" (2001).
use crate::{Budget, dyadic::Dy, rational, transform::VariableBound};
use lp_ip_craft::Model;
use std::collections::BTreeMap;

pub(crate) const MAX_PATH_ROWS: usize = 6;
// Keep even the last (in-flight) derivation bounded when it crosses its
// exact-work allowance. Supports larger models with sparse constraint rows.
const MAX_TERMS: usize = 256;
const MAX_ARCS: usize = 8;
const INSIDE: f64 = 1e-6;

#[derive(Clone, Copy)]
struct Side {
    row: usize,
    sign: f64,
    bound: f64,
}

#[derive(Clone, Copy)]
struct Edge {
    side: Side,
    coefficient: f64,
    distance: f64,
    length: usize,
}

struct Graph<'a> {
    model: &'a Model,
    interior: Vec<f64>,
    upper_edges: Vec<Vec<Edge>>,
    lower_edges: Vec<Vec<Edge>>,
    seeds: Vec<Edge>,
}

type Row = Vec<(usize, Dy)>;
fn exceeded(budget: &Budget<'_>, cap: u64) -> bool {
    budget.stop().is_some() || rational::work() >= cap
}

pub(crate) fn eligible(model: &Model, x: &[f64]) -> bool {
    let vars = model.variables();
    let mut fractional = false;
    let mut interior = false;
    for (j, &value) in x.iter().enumerate() {
        if model.kinds()[j].is_integral() {
            fractional |= (value - value.round()).abs() > INSIDE;
        } else {
            interior |= (value - vars.lower[j]).min(vars.upper[j] - value) > INSIDE;
        }
        if fractional && interior {
            return true;
        }
    }
    false
}

impl<'a> Graph<'a> {
    fn build(
        model: &'a Model,
        x: &[f64],
        links: &[Option<VariableBound>],
        budget: &Budget<'_>,
        cap: u64,
    ) -> Option<Self> {
        let a = model.matrix();
        let vars = model.variables();
        let interior: Vec<_> = (0..model.n())
            .map(|j| {
                if model.kinds()[j].is_integral() {
                    0.
                } else {
                    (x[j] - vars.lower[j]).min(vars.upper[j] - x[j])
                }
            })
            .collect();
        let fractional = |j: usize| (x[j] - x[j].round()).abs() > INSIDE;
        let may_cut: Vec<_> = (0..model.n())
            .map(|j| {
                (model.kinds()[j].is_integral() && fractional(j))
                    || links[j].is_some_and(|link| fractional(link.binary))
            })
            .collect();
        let mut upper_edges = vec![Vec::new(); model.n()];
        let mut lower_edges = vec![Vec::new(); model.n()];
        let mut seeds = Vec::new();

        for i in 0..model.m() {
            if exceeded(budget, cap) {
                return None;
            }
            let range = a.pattern.indptr[i]..a.pattern.indptr[i + 1];
            rational::charge(range.len() + 1);
            if range.len() > MAX_TERMS
                || !range
                    .clone()
                    .any(|t| interior[a.pattern.indices[t]] > INSIDE)
            {
                continue;
            }
            let activity: f64 = range
                .clone()
                .map(|t| a.values[t] * x[a.pattern.indices[t]])
                .sum();
            if !activity.is_finite() {
                continue;
            }
            let scale = range.clone().map(|t| a.values[t].abs()).fold(0., f64::max);
            let can_seed = range.clone().any(|t| may_cut[a.pattern.indices[t]]);
            for (sign, bound) in [(1., model.rows().upper[i]), (-1., -model.rows().lower[i])] {
                if !bound.is_finite() || scale == 0. {
                    continue;
                }
                let side = Side {
                    row: i,
                    sign,
                    bound,
                };
                let slack = (bound - sign * activity).max(0.);
                if can_seed {
                    seeds.push(Edge {
                        side,
                        coefficient: 0.,
                        distance: slack / scale,
                        length: range.len(),
                    });
                }
                for t in range.clone() {
                    let j = a.pattern.indices[t];
                    let coefficient = sign * a.values[t];
                    if interior[j] <= INSIDE || coefficient == 0. {
                        continue;
                    }
                    let edge = Edge {
                        side,
                        coefficient,
                        distance: slack / coefficient.abs(),
                        length: range.len(),
                    };
                    if coefficient > 0. {
                        upper_edges[j].push(edge);
                    } else {
                        lower_edges[j].push(edge);
                    }
                }
            }
        }
        // Ties are resolved by support size and the original CSR row order.
        seeds.sort_by(edge_order);
        Some(Self {
            model,
            interior,
            upper_edges,
            lower_edges,
            seeds,
        })
    }

    fn terms(&self, side: Side) -> Option<Row> {
        let a = self.model.matrix();
        (a.pattern.indptr[side.row]..a.pattern.indptr[side.row + 1])
            .filter(|&t| a.values[t] != 0.)
            .map(|t| Some((a.pattern.indices[t], Dy::from_f64(side.sign * a.values[t])?)))
            .collect()
    }

    fn next(
        &self,
        aggregate: &[(usize, Dy)],
        visited: &[usize],
        budget: &Budget<'_>,
        cap: u64,
    ) -> Option<(usize, Edge)> {
        let mut arcs: Vec<_> = aggregate
            .iter()
            .enumerate()
            .filter_map(|(k, (j, c))| {
                let edges = if c.is_positive() {
                    &self.lower_edges[*j]
                } else {
                    &self.upper_edges[*j]
                };
                if self.interior[*j] <= INSIDE || edges.is_empty() {
                    return None;
                }
                let weight = c.upper()?.abs() * self.interior[*j];
                Some((k, edges, weight))
            })
            .collect();
        arcs.sort_by(|a, b| b.2.total_cmp(&a.2).then(a.0.cmp(&b.0)));
        for (k, edges, _) in arcs.into_iter().take(MAX_ARCS) {
            let mut best: Option<Edge> = None;
            for &edge in edges {
                if exceeded(budget, cap) {
                    return None;
                }
                rational::charge(1);
                if visited.contains(&edge.side.row) || aggregate.len() + edge.length > MAX_TERMS + 2
                {
                    continue;
                }
                if best.is_none_or(|other| edge_order(&edge, &other).is_lt()) {
                    best = Some(edge);
                }
            }
            if let Some(edge) = best {
                return Some((k, edge));
            }
        }
        None
    }
}

fn edge_order(a: &Edge, b: &Edge) -> std::cmp::Ordering {
    a.distance
        .total_cmp(&b.distance)
        .then(a.length.cmp(&b.length))
        .then(a.side.row.cmp(&b.side.row))
}

fn combine(
    left: &[(usize, Dy)],
    left_side: &Dy,
    right: &[(usize, Dy)],
    right_side: &Dy,
    arc: (usize, f64),
) -> Option<(Row, Dy)> {
    let (k, coefficient) = arc;
    let (column, value) = &left[k];
    let a = Dy::from_f64(coefficient.abs())?;
    let b = if value.is_positive() {
        value.clone()
    } else {
        value.neg()
    };
    let rhs = left_side.mul(&a)?.add(&right_side.mul(&b)?)?;
    let mut result = BTreeMap::new();
    for (j, c) in left {
        result.insert(*j, c.mul(&a)?);
    }
    for (j, c) in right {
        let entry = result.entry(*j).or_insert_with(Dy::zero);
        *entry = entry.add(&c.mul(&b)?)?;
    }
    // Do not force an arc to zero. It must cancel in exact arithmetic.
    if !result.get(column)?.is_zero() {
        return None;
    }
    result.retain(|_, c| !c.is_zero());
    Some((result.into_iter().collect(), rhs))
}

pub(crate) fn visit(
    model: &Model,
    x: &[f64],
    links: &[Option<VariableBound>],
    budget: &Budget<'_>,
    cap: u64,
    margin: Option<&Dy>,
    mut inspect: impl FnMut(&[(usize, Dy)], &Dy, usize),
) {
    let Some(graph) = Graph::build(model, x, links, budget, cap) else {
        return;
    };
    let row_side = |value| {
        let side = Dy::from_f64(value)?;
        match margin {
            Some(margin) => side.add(margin),
            None => Some(side),
        }
    };
    for edge in &graph.seeds {
        if exceeded(budget, cap) {
            break;
        }
        let Some(seed) = graph.terms(edge.side) else {
            continue;
        };
        let Some(seed_rhs) = row_side(edge.side.bound) else {
            continue;
        };
        inspect(&seed, &seed_rhs, 1);
        if exceeded(budget, cap) {
            break;
        }
        let mut visited = vec![edge.side.row];
        let mut aggregate = (seed, seed_rhs);
        while visited.len() < MAX_PATH_ROWS && !exceeded(budget, cap) {
            let (terms, rhs) = &aggregate;
            let Some((index, arc)) = graph.next(terms, &visited, budget, cap) else {
                break;
            };
            let Some(row) = graph.terms(arc.side) else {
                break;
            };
            let Some(side) = row_side(arc.side.bound) else {
                break;
            };
            let Some((terms, rhs)) = combine(terms, rhs, &row, &side, (index, arc.coefficient))
            else {
                break;
            };
            visited.push(arc.side.row);
            inspect(&terms, &rhs, visited.len());
            aggregate = (terms, rhs);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{CancellationToken, Instant, NativeOptions};
    use lp_ip_craft::{Bounds, CsrMatrix, ModelData, Sense, VariableKind};

    #[test]
    fn path_cancels_the_shared_column_and_carries_both_row_sides() {
        let dy = |v| Dy::from_f64(v).unwrap();
        // 3 a + 1.5 b <= 7 and -2 a + 2 c <= 4.
        let left = [(0, dy(3.)), (1, dy(1.5))];
        let right = [(0, dy(-2.)), (2, dy(2.))];
        let (terms, rhs) = combine(&left, &dy(7.), &right, &dy(4.), (0, -2.)).unwrap();
        assert_eq!(
            terms
                .iter()
                .map(|(j, v)| (*j, v.upper().unwrap()))
                .collect::<Vec<_>>(),
            [(1, 3.), (2, 6.)]
        );
        assert_eq!(rhs.upper(), Some(26.));
        // Same coefficient sign must never be accepted as a cancelling step.
        assert!(combine(&left, &dy(7.), &[(0, dy(2.))], &dy(4.), (0, 2.)).is_none());
    }

    #[test]
    fn path_keeps_the_margin_from_both_rows_after_cancelling_an_arc() {
        let margin = 2_f64.powi(-20);
        let allowed_residual = 0.75 * margin;
        let model = Model::new(ModelData {
            sense: Sense::Minimize,
            objective: vec![0.; 2],
            objective_offset: 0.,
            variables: Bounds::new(vec![0., 0.], vec![1., 3.]),
            kinds: vec![VariableKind::Binary, VariableKind::Continuous],
            matrix: CsrMatrix::from_dense(2, 2, &[1., 3., 1., -2.]).unwrap(),
            rows: Bounds::new(
                vec![f64::NEG_INFINITY; 2],
                vec![4. - allowed_residual, -1. - allowed_residual],
            ),
        })
        .unwrap();
        let budget = Budget {
            start: Instant::now(),
            settings: &NativeOptions::default(),
            cancel: &CancellationToken::default(),
            pivots: 0,
        };
        // The point (1, 1) is feasible within tolerance in both source rows.
        // Cancelling x leaves 5y <= 5 + 5(margin - allowed_residual).
        let mut aggregates = 0;
        rational::reset_work();
        visit(
            &model,
            &[0.6, 1.2],
            &[None; 2],
            &budget,
            100_000,
            Dy::from_f64(margin).as_ref(),
            |terms, side, depth| {
                if depth == 2 {
                    assert_eq!(terms.len(), 1);
                    assert_eq!(terms[0].0, 0);
                    assert_eq!(terms[0].1.upper(), Some(5.));
                    assert_eq!(side.upper(), Some(5. + 1.25 * margin));
                    aggregates += 1;
                }
            },
        );
        assert_eq!(aggregates, 2);
    }
}
