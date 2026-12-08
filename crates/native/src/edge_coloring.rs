//! Bounded proof for complete binary edge-color assignments with interchangeable colors.

use crate::{Budget, effective_options, incumbent};
use lp_ip_craft::{BackendReport, Model, Options, Result, Sense, SolveResult, Status, check};
use std::{cmp::Reverse, time::Instant};

const MAX_EDGES: usize = 1024;
const MAX_COLORS: usize = 8;
const MAX_STATES: u64 = 20_000;
const UNCOLORED: u8 = u8::MAX;

struct Graph {
    palette: Vec<usize>,
    columns: Vec<Vec<usize>>,
    incident: Vec<Vec<usize>>,
    endpoints: Vec<[usize; 2]>,
    adjacent: Vec<Vec<usize>>,
}

impl Graph {
    fn recognize(model: &Model, budget: &Budget<'_>) -> Option<Self> {
        if model.sense() != Sense::Minimize
            || model.objective_offset() != 0.
            || model.n() > (MAX_EDGES + 1) * MAX_COLORS
            || !model.objective().iter().all(|&c| c == 0. || c == 1.)
        {
            return None;
        }
        let palette: Vec<_> = model
            .objective()
            .iter()
            .enumerate()
            .filter_map(|(j, &c)| (c == 1.).then_some(j))
            .collect();
        if !(2..=MAX_COLORS).contains(&palette.len())
            || (0..model.n()).any(|j| {
                !model.kinds()[j].is_integral()
                    || model.variables().lower[j] != 0.
                    || model.variables().upper[j] != 1.
            })
        {
            return None;
        }
        let matrix = model.matrix();
        let terms = |i: usize| {
            (matrix.pattern.indptr[i]..matrix.pattern.indptr[i + 1])
                .map(|k| (matrix.pattern.indices[k], matrix.values[k]))
        };
        let mut activation = vec![None; model.n()];
        for (color, &column) in palette.iter().enumerate() {
            activation[column] = Some(color);
        }
        let mut edge_of = vec![None; model.n()];
        let mut capacity_rows = Vec::new();
        let mut edge_count = 0;
        for i in 0..model.m() {
            if i % 32 == 0 && budget.stop().is_some() {
                return None;
            }
            match (model.rows().lower[i], model.rows().upper[i]) {
                (1., 1.) => {
                    if terms(i).len() != palette.len() || edge_count == MAX_EDGES {
                        return None;
                    }
                    for (j, value) in terms(i) {
                        if value != 1. || activation[j].is_some() || edge_of[j].is_some() {
                            return None;
                        }
                        edge_of[j] = Some(edge_count);
                    }
                    edge_count += 1;
                }
                (f64::NEG_INFINITY, 0.) => capacity_rows.push(i),
                _ => return None,
            }
        }
        if edge_count == 0 || (edge_count + 1) * palette.len() != model.n() {
            return None;
        }
        let mut color_of = vec![None; model.n()];
        let mut columns = vec![vec![usize::MAX; palette.len()]; edge_count];
        let mut groups = vec![Vec::<Vec<usize>>::new(); palette.len()];
        for (sequence, i) in capacity_rows.into_iter().enumerate() {
            if sequence % 32 == 0 && budget.stop().is_some() {
                return None;
            }
            let color = terms(i)
                .find_map(|(j, value)| (value == -1.).then_some(activation[j]).flatten())?;
            let mut group = Vec::new();
            for (j, value) in terms(i) {
                if j == palette[color] && value == -1. {
                    continue;
                }
                let edge = edge_of[j]?;
                if value != 1.
                    || color_of[j].is_some_and(|old_color| old_color != color)
                    || (columns[edge][color] != usize::MAX && columns[edge][color] != j)
                {
                    return None;
                }
                color_of[j] = Some(color);
                columns[edge][color] = j;
                group.push(edge);
            }
            group.sort_unstable();
            if group.is_empty() || group.windows(2).any(|pair| pair[0] == pair[1]) {
                return None;
            }
            groups[color].push(group);
        }
        if columns.iter().flatten().any(|&column| column == usize::MAX) {
            return None;
        }
        for rows in &mut groups {
            rows.sort_unstable();
        }
        let incident = groups.pop()?;
        if groups.iter().any(|rows| *rows != incident) {
            return None;
        }
        let mut ends = vec![Vec::new(); edge_count];
        for (vertex, edges) in incident.iter().enumerate() {
            for &edge in edges {
                ends[edge].push(vertex);
            }
        }
        let endpoints = ends
            .into_iter()
            .map(|pair| pair.try_into().ok())
            .collect::<Option<Vec<[usize; 2]>>>()?;
        let adjacent = endpoints
            .iter()
            .enumerate()
            .map(|(edge, [a, b])| {
                let mut list: Vec<_> = incident[*a]
                    .iter()
                    .chain(&incident[*b])
                    .copied()
                    .filter(|&p| p != edge)
                    .collect();
                list.sort_unstable();
                list.dedup();
                list
            })
            .collect();
        Some(Self {
            palette,
            columns,
            incident,
            endpoints,
            adjacent,
        })
    }

    fn component(&self, start: usize, excluded: &[bool], seen: &mut [bool]) -> Vec<usize> {
        let mut vertices = vec![start];
        seen[start] = true;
        let mut next = 0;
        while next < vertices.len() {
            let vertex = vertices[next];
            next += 1;
            for &edge in &self.incident[vertex] {
                if excluded[edge] {
                    continue;
                }
                let [a, b] = self.endpoints[edge];
                let other = if a == vertex { b } else { a };
                if !seen[other] {
                    seen[other] = true;
                    vertices.push(other);
                }
            }
        }
        vertices
    }

    fn impossible_block(&self, color_count: u8, work: &mut Search<'_>) -> Option<usize> {
        let mut excluded = vec![false; self.endpoints.len()];
        let mut seen = vec![false; self.incident.len()];
        let mut bridges = Vec::with_capacity(excluded.len());
        for (edge, &[a, b]) in self.endpoints.iter().enumerate() {
            if work.budget.stop().is_some() {
                return None;
            }
            seen.fill(false);
            excluded[edge] = true;
            self.component(a, &excluded, &mut seen);
            excluded[edge] = false;
            bridges.push(!seen[b]);
        }
        seen.fill(false);
        for vertex in 0..seen.len() {
            if seen[vertex] {
                continue;
            }
            let block = self.component(vertex, &bridges, &mut seen);
            let mut edges: Vec<_> = block
                .iter()
                .flat_map(|&v| self.incident[v].iter().copied())
                .collect();
            edges.sort_unstable();
            edges.dedup();
            // Keep the bridge edges incident to the block. Keeping both of
            // their endpoint constraints can only add rows from the original graph.
            match work.color(&edges, color_count, 0) {
                Verdict::Infeasible => return Some(block.len()),
                Verdict::Feasible => work.assignment.fill(UNCOLORED),
                Verdict::Stopped => return None,
            }
        }
        None
    }
}

#[derive(PartialEq, Eq)]
enum Verdict {
    Feasible,
    Infeasible,
    Stopped,
}

struct Search<'a> {
    budget: &'a Budget<'a>,
    adjacent: &'a [Vec<usize>],
    assignment: Vec<u8>,
    states: u64,
}

impl Search<'_> {
    fn color(&mut self, edges: &[usize], colors: u8, used: u8) -> Verdict {
        if self.states == MAX_STATES || self.budget.stop().is_some() {
            return Verdict::Stopped;
        }
        #[cfg(feature = "work-budget")]
        if !crate::work_budget::charge(crate::WorkKind::Propagation, edges.len() as u64) {
            return Verdict::Stopped;
        }
        self.states += 1;
        let choices = (1_u16 << colors) - 1;
        let selected = edges
            .iter()
            .copied()
            .filter(|&edge| self.assignment[edge] == UNCOLORED)
            .map(|edge| {
                let blocked = self.adjacent[edge]
                    .iter()
                    .map(|&j| self.assignment[j])
                    .filter(|&color| color != UNCOLORED)
                    .fold(0, |bits, color| bits | (1 << color));
                (edge, choices & !blocked)
            })
            .min_by_key(|&(edge, allowed)| {
                (
                    allowed.count_ones(),
                    Reverse(self.adjacent[edge].len()),
                    edge,
                )
            });
        let Some((edge, allowed)) = selected else {
            return Verdict::Feasible;
        };
        // An unused color is interchangeable with every other unused color.
        for color in 0..colors.min(used + 1) {
            if allowed & (1 << color) == 0 {
                continue;
            }
            self.assignment[edge] = color;
            let verdict = self.color(edges, colors, used.max(color + 1));
            if verdict != Verdict::Infeasible {
                return verdict;
            }
            self.assignment[edge] = UNCOLORED;
        }
        Verdict::Infeasible
    }
}

pub(crate) fn solve(
    model: &Model,
    options: &Options,
    budget: &Budget<'_>,
) -> Result<Option<SolveResult>> {
    let Some(graph) = Graph::recognize(model, budget) else {
        return Ok(None);
    };
    let search_started = Instant::now();
    let mut work = Search {
        budget,
        adjacent: &graph.adjacent,
        assignment: vec![UNCOLORED; graph.columns.len()],
        states: 0,
    };
    let colors = graph.palette.len() as u8;
    let Some(block) = graph.impossible_block(colors - 1, &mut work) else {
        return Ok(None);
    };
    let all = (0..graph.columns.len()).collect::<Vec<_>>();
    if work.color(&all, colors, 0) != Verdict::Feasible {
        return Ok(None);
    }
    let checked_at = Instant::now();
    let mut point = vec![0.; model.n()];
    for (edge, &color) in work.assignment.iter().enumerate() {
        point[graph.columns[edge][color as usize]] = 1.;
        point[graph.palette[color as usize]] = 1.;
    }
    let objective = f64::from(colors);
    let evaluation = check::evaluate(model, &point, &options.tolerances)?;
    if !evaluation.feasible_candidate
        || incumbent::upper(model, &point) != Some(objective)
        || budget.stop().is_some()
    {
        return Ok(None);
    }
    let mut report = BackendReport::new("native");
    report.version = Some(env!("CARGO_PKG_VERSION").into());
    report.raw_status = Some(Status::Optimal.as_str().into());
    report.effective_options = effective_options(budget.settings);
    report
        .effective_options
        .retain(|(name, _)| name != "algorithm");
    report.effective_options.extend([
        ("algorithm".into(), "native_edge_coloring".into()),
        (
            "diagnostics.edge_coloring_block_vertices".into(),
            block.to_string(),
        ),
        (
            "diagnostics.edge_coloring_states".into(),
            work.states.to_string(),
        ),
    ]);
    report.conversion_seconds = search_started.duration_since(budget.start).as_secs_f64();
    report.solve_seconds = checked_at.duration_since(search_started).as_secs_f64();
    report.check_seconds = checked_at.elapsed().as_secs_f64();
    report.total_seconds = budget.start.elapsed().as_secs_f64();
    let mut result = SolveResult::empty(
        Status::Optimal,
        "Checked edge assignment and exhaustive block lower bound",
        report,
    );
    result.candidate = Some(point);
    result.evaluation = Some(evaluation);
    result.best_bound = Some(objective);
    Ok(Some(result))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{NativeOptions, NativeSolver};
    use lp_ip_craft::{Bounds, CancellationToken, CsrMatrix, LpIpSolver, ModelData, VariableKind};

    fn cycle(edges: usize) -> Model {
        let colors = 3;
        let n = (edges + 1) * colors;
        let rows = edges * (colors + 1);
        let mut a = vec![0.; n * rows];
        for edge in 0..edges {
            for color in 0..colors {
                a[edge * n + colors + edge * colors + color] = 1.;
                let previous = (edge + edges - 1) % edges;
                let r = (edges + edge * colors + color) * n;
                a[r + color] = -1.;
                a[r + colors + previous * colors + color] = 1.;
                a[r + colors + edge * colors + color] = 1.;
            }
        }
        let mut objective = vec![0.; n];
        objective[..colors].fill(1.);
        let mut bounds = Bounds::new(vec![f64::NEG_INFINITY; rows], vec![0.; rows]);
        bounds.lower[..edges].fill(1.);
        bounds.upper[..edges].fill(1.);
        Model::new(ModelData {
            sense: Sense::Minimize,
            objective_offset: 0.,
            objective,
            kinds: vec![VariableKind::Binary; n],
            variables: Bounds::new(vec![0.; n], vec![1.; n]),
            rows: bounds,
            matrix: CsrMatrix::from_dense(rows, n, &a).unwrap(),
        })
        .unwrap()
    }

    #[test]
    fn an_odd_cycle_closes_with_three_colors_and_even_cycle_falls_back() {
        let options = Options::default();
        let cancel = CancellationToken::default();
        let settings = NativeOptions {
            stage6_primal_portfolio: true,
            ..Default::default()
        };
        let run = |model, boolean_feasibility| {
            NativeSolver::new(NativeOptions {
                boolean_feasibility,
                ..settings.clone()
            })
            .solve(model, &options, None, &cancel)
            .unwrap()
        };
        let odd = cycle(5);
        let even = cycle(4);
        for enabled in [false, true] {
            let result = run(&odd, enabled);
            assert_eq!(result.status, Status::Optimal);
            assert_eq!(result.best_bound, Some(3.));
            assert!(result.evaluation.unwrap().feasible_candidate);
            assert!(
                result
                    .backend
                    .effective_options
                    .iter()
                    .any(|(key, value)| key == "algorithm" && value == "native_edge_coloring")
            );
            let result = run(&even, enabled);
            assert_eq!(result.status, Status::Optimal);
            assert_eq!(result.best_bound, Some(2.));
        }
        let budget = Budget {
            start: Instant::now(),
            settings: &settings,
            cancel: &cancel,
            pivots: 0,
        };
        let mut changed = odd.data().clone();
        changed.rows.upper[5] = 1.;
        assert!(Graph::recognize(&Model::new(changed).unwrap(), &budget).is_none());
    }
}
