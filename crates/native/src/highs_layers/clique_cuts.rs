//! Serial clique separation on a supplied binary implication graph.
use super::{HighsRandom, LayerCut};
use std::collections::HashSet;

struct Search<'a> {
    weights: Vec<f64>,
    edges: &'a HashSet<(usize, usize)>,
    tolerance: f64,
    min_weight: f64,
    max_cliques: usize,
    max_queries: usize,
    calls: usize,
    queries: usize,
    current: Vec<usize>,
    cliques: Vec<Vec<usize>>,
}

impl Search<'_> {
    fn exhausted(&self) -> bool {
        self.calls == 10000
            || self.cliques.len() == self.max_cliques
            || self.queries > self.max_queries
    }

    fn neighbours(&mut self, vertex: usize, candidates: &[usize]) -> Vec<usize> {
        candidates
            .iter()
            .enumerate()
            .filter_map(|(i, &other)| {
                if other / 2 == vertex / 2 {
                    return None;
                }
                self.queries += 1;
                self.edges
                    .contains(&(vertex.min(other), vertex.max(other)))
                    .then_some(i)
            })
            .collect()
    }

    fn partition(&mut self, vertex: usize, candidates: &mut [usize]) -> usize {
        let positions = self.neighbours(vertex, candidates);
        for (i, &j) in positions.iter().enumerate() {
            candidates.swap(i, j);
        }
        positions.len()
    }

    fn visit(&mut self, mut candidates: &mut [usize], visited: &[usize], weight: f64) {
        let mut available = candidates
            .iter()
            .fold(weight, |sum, &v| sum + self.weights[v]);
        if available < self.min_weight - self.tolerance {
            return;
        }
        if candidates.is_empty() && visited.is_empty() {
            if self.min_weight < available - self.tolerance {
                self.max_cliques -= self.cliques.len();
                self.min_weight = available;
                self.cliques.clear();
            }
            self.cliques.push(self.current.clone());
            return;
        }

        self.calls += 1;
        if self.exhausted() {
            return;
        }
        let mut best = -1.;
        let mut pivot = 0;
        for &v in visited.iter().chain(candidates.iter()) {
            if self.weights[v] > best {
                pivot = v;
                best = self.weights[v];
                if best >= 1. - self.tolerance {
                    break;
                }
            }
        }
        let neighbours = self.neighbours(pivot, candidates);
        let mut neighbours = neighbours.into_iter().peekable();
        let mut iter: Vec<_> = candidates
            .iter()
            .enumerate()
            .filter_map(|(i, &v)| {
                if neighbours.peek() == Some(&i) {
                    neighbours.next();
                    None
                } else {
                    Some(v)
                }
            })
            .collect();
        iter.sort_unstable_by(|&a, &b| self.weights[b].total_cmp(&self.weights[a]).then(b.cmp(&a)));
        let mut local_visited = visited.to_vec();
        for v in iter {
            let p = self.partition(v, candidates);
            let x = self.partition(v, &mut local_visited);
            self.current.push(v);
            let branch_weight = self.weights[v];
            self.visit(
                &mut candidates[..p],
                &local_visited[..x],
                weight + branch_weight,
            );
            if self.exhausted() {
                return;
            }
            self.current.pop();
            available -= branch_weight;
            if available < self.min_weight {
                return;
            }
            let position = candidates[p..].iter().position(|&j| j == v).unwrap() + p;
            let last = candidates.len() - 1;
            candidates.swap(position, last);
            candidates = &mut candidates[..last];
            local_visited.push(v);
        }
    }
}

/// Literal indices are 2 * column + value. Each edge certifies that its two
/// literals cannot both hold. The query budget belongs to the caller.
pub fn separate_cliques(
    point: &[f64],
    edges: &[(usize, usize)],
    tolerance: f64,
    query_budget: usize,
    random: &mut HighsRandom,
) -> Vec<LayerCut> {
    separate_cliques_with_work(point, edges, tolerance, query_budget, random).0
}

pub fn separate_cliques_with_work(
    point: &[f64],
    edges: &[(usize, usize)],
    tolerance: f64,
    query_budget: usize,
    random: &mut HighsRandom,
) -> (Vec<LayerCut>, usize) {
    let edges: HashSet<_> = edges.iter().map(|&(a, b)| (a.min(b), a.max(b))).collect();
    let mut present = vec![false; 2 * point.len()];
    for &(a, b) in &edges {
        present[a] = true;
        present[b] = true;
    }
    let weights: Vec<_> = point.iter().flat_map(|&x| [1. - x, x]).collect();
    let (mut available, mut zero): (Vec<_>, Vec<_>) = (0..weights.len())
        .filter(|&v| present[v])
        .partition(|&v| weights[v] > tolerance);
    let mut search = Search {
        weights,
        edges: &edges,
        tolerance,
        min_weight: 1.05,
        max_cliques: 100,
        max_queries: query_budget,
        calls: 0,
        queries: 0,
        current: Vec::new(),
        cliques: Vec::new(),
    };
    search.visit(&mut available, &[], 0.);
    let cuts = std::mem::take(&mut search.cliques)
        .into_iter()
        .map(|mut clique| {
            let mut end = zero.len();
            for &literal in &clique {
                end = search.partition(literal, &mut zero[..end]);
            }
            for n in (2..=end).rev() {
                let position = random.index(n as u32) as usize;
                zero.swap(position, n - 1);
            }
            let mut i = 0;
            while i < end {
                end = i + 1 + search.partition(zero[i], &mut zero[i + 1..end]);
                i += 1;
            }
            clique.extend_from_slice(&zero[..end]);
            let mut rhs = 1.;
            let entries = clique
                .into_iter()
                .map(|v| {
                    if v % 2 == 0 {
                        rhs -= 1.;
                        (v / 2, -1.)
                    } else {
                        (v / 2, 1.)
                    }
                })
                .collect();
            LayerCut { entries, rhs }
        })
        .collect();
    (cuts, search.queries)
}
