//! Maximum weight clique: tabu search with add, swap and drop moves, then an
//! exact branch and bound with greedy colouring bounds on bitsets.
use super::{Budget, Incumbent, Random, SelectionDiagnostics, SelectionModel};

/// Exact search runs on a renumbered copy of the graph up to this size.
const MAX_EXACT_VERTICES: usize = 16_384;

#[derive(Debug)]
pub(crate) struct Graph {
    n: usize,
    words: usize,
    bits: Vec<u64>,
    degree: Vec<usize>,
}

impl Graph {
    pub(crate) fn new(n: usize, ptr: &[usize], adj: &[usize]) -> Self {
        let words = n.div_ceil(64);
        let mut bits = vec![0u64; n * words];
        let mut degree = vec![0; n];
        for v in 0..n {
            for &u in &adj[ptr[v]..ptr[v + 1]] {
                bits[v * words + u / 64] |= 1 << (u % 64);
            }
            degree[v] = ptr[v + 1] - ptr[v];
        }
        Self {
            n,
            words,
            bits,
            degree,
        }
    }

    pub(crate) fn adjacent(&self, i: usize, j: usize) -> bool {
        self.bits[i * self.words + j / 64] >> (j % 64) & 1 == 1
    }

    fn row(&self, v: usize) -> &[u64] {
        &self.bits[v * self.words..(v + 1) * self.words]
    }
}

struct Tabu<'m> {
    model: &'m SelectionModel,
    graph: &'m Graph,
    weight: Vec<f64>,
    in_clique: Vec<bool>,
    members: Vec<usize>,
    miss: Vec<u32>,
    value: f64,
    tabu: Vec<u64>,
    iter: u64,
}

impl<'m> Tabu<'m> {
    fn new(model: &'m SelectionModel, graph: &'m Graph) -> Self {
        let n = graph.n;
        Self {
            model,
            graph,
            weight: model.data.costs.clone(),
            in_clique: vec![false; n],
            members: Vec::new(),
            miss: vec![0; n],
            value: 0.0,
            tabu: vec![0; n],
            iter: 0,
        }
    }

    fn add(&mut self, u: usize) {
        let row = self.graph.row(u);
        for v in 0..self.graph.n {
            if v != u && row[v / 64] >> (v % 64) & 1 == 0 {
                self.miss[v] += 1;
            }
        }
        self.in_clique[u] = true;
        self.members.push(u);
        self.value += self.weight[u];
    }

    fn remove(&mut self, u: usize, tenure: u64) {
        let row = self.graph.row(u);
        for v in 0..self.graph.n {
            if v != u && row[v / 64] >> (v % 64) & 1 == 0 {
                self.miss[v] -= 1;
            }
        }
        self.in_clique[u] = false;
        let p = self.members.iter().position(|&m| m == u).expect("member");
        self.members.swap_remove(p);
        self.value -= self.weight[u];
        self.tabu[u] = self.iter + tenure;
    }

    fn clear(&mut self) {
        for u in self.members.clone() {
            self.remove(u, 0);
        }
    }

    fn fixed_out(&self, v: usize) -> bool {
        self.model.fixed(v) == Some(false)
    }

    fn x(&self) -> Vec<bool> {
        self.in_clique.clone()
    }
}

fn greedy(state: &mut Tabu<'_>, first: usize, random: &mut Random) {
    state.add(first);
    loop {
        let mut best: Option<(f64, usize, usize)> = None;
        for v in 0..state.graph.n {
            if state.in_clique[v] || state.miss[v] != 0 || state.fixed_out(v) {
                continue;
            }
            let key = (
                state.weight[v],
                state.graph.degree[v],
                random.below(1 << 16),
            );
            if best.is_none_or(|b| key.0 > b.0 || (key.0 == b.0 && (key.1, key.2) > (b.1, b.2))) {
                best = Some(key);
            }
        }
        // The key's third field only breaks ties; find the vertex again.
        let Some((w, d, _)) = best else { break };
        let v = (0..state.graph.n)
            .find(|&v| {
                !state.in_clique[v]
                    && state.miss[v] == 0
                    && !state.fixed_out(v)
                    && state.weight[v] == w
                    && state.graph.degree[v] == d
            })
            .expect("candidate exists");
        state.add(v);
    }
}

#[allow(clippy::too_many_arguments)]
fn heuristic(
    model: &SelectionModel,
    graph: &Graph,
    initial: &[bool],
    seeded: bool,
    budget: &mut Budget<'_>,
    random: &mut Random,
    incumbent: &mut Incumbent<'_>,
    diagnostics: &mut SelectionDiagnostics,
    stop_after_stall: Option<u64>,
) {
    let n = graph.n;
    let mut state = Tabu::new(model, graph);
    if model.data.fixed.contains(&Some(true)) {
        // Fixed members are kept in every clique.
        for v in 0..n {
            if model.fixed(v) == Some(true) {
                if state.miss[v] != 0 {
                    return;
                }
                state.add(v);
            }
        }
    }
    let base: Vec<usize> = state.members.clone();
    if seeded {
        for (v, &wanted) in initial.iter().enumerate().take(n) {
            if wanted && !state.in_clique[v] && state.miss[v] == 0 && !state.fixed_out(v) {
                state.add(v);
            }
        }
    }
    if state.members.len() == base.len() {
        let first = (0..n)
            .filter(|&v| !state.in_clique[v] && state.miss[v] == 0 && !state.fixed_out(v))
            .max_by_key(|&v| (graph.degree[v], usize::MAX - v));
        if let Some(first) = first {
            greedy(&mut state, first, random);
        }
    } else {
        // Extend the seeded clique greedily.
        let next =
            (0..n).find(|&v| !state.in_clique[v] && state.miss[v] == 0 && !state.fixed_out(v));
        if let Some(v) = next {
            let members = state.members.clone();
            state.clear();
            for &u in &members {
                if u != v {
                    state.add(u);
                }
            }
            greedy(&mut state, v, random);
        }
    }
    let mut best_value = f64::NEG_INFINITY;
    // Fractional add/drop updates can drift above the same clique's previous
    // value. When exact search is available, use checked improvements to
    // decide when to hand off, while keeping the tabu move and restart rules.
    let stall_on_checked_progress = stop_after_stall.is_some() && !model.integral;
    let mut since_best: u64 = 0;
    let mut since_restart: u64 = 0;
    let restart_after = 4000 + 4 * n as u64;
    loop {
        state.iter += 1;
        diagnostics.iterations += 1;
        if !budget.tick(1 + n as u64 / 64) {
            return;
        }
        let mut progress = false;
        if state.value > best_value {
            best_value = state.value;
            since_restart = 0;
            let accepted = (state.value > -incumbent.value || incumbent.x.is_none())
                && incumbent.offer(&state.x(), "clique_search", budget, diagnostics);
            progress = !stall_on_checked_progress || accepted;
        } else {
            since_restart += 1;
        }
        if progress {
            since_best = 0;
        } else {
            since_best += 1;
        }
        if stop_after_stall.is_some_and(|limit| since_best >= limit) {
            return;
        }
        if since_restart >= restart_after {
            diagnostics.perturbations += 1;
            since_restart = 0;
            state.clear();
            for &v in &base {
                state.add(v);
            }
            let candidates: Vec<usize> = (0..n)
                .filter(|&v| !state.in_clique[v] && state.miss[v] == 0 && !state.fixed_out(v))
                .collect();
            if let Some(&first) = candidates.get(random.below(candidates.len().max(1))) {
                greedy(&mut state, first, random);
            }
            continue;
        }
        let tenure = 7 + random.below(10) as u64;
        // Add the best admissible vertex.
        let mut add: Option<(f64, usize)> = None;
        let mut swap: Option<(f64, usize, usize)> = None;
        for v in 0..n {
            if state.in_clique[v] || state.fixed_out(v) {
                continue;
            }
            let tabu = state.tabu[v] > state.iter;
            if state.miss[v] == 0 {
                if !tabu
                    && add.is_none_or(|(w, _)| {
                        state.weight[v] > w || (state.weight[v] == w && random.below(2) == 0)
                    })
                {
                    add = Some((state.weight[v], v));
                }
            } else if state.miss[v] == 1 {
                let u = *state
                    .members
                    .iter()
                    .find(|&&u| !graph.adjacent(u, v))
                    .expect("one missing member");
                if model.fixed(u) == Some(true) {
                    continue;
                }
                let delta = state.weight[v] - state.weight[u];
                let aspiration = state.value + delta > best_value;
                if (!tabu || aspiration)
                    && swap
                        .is_none_or(|(d, _, _)| delta > d || (delta == d && random.below(2) == 0))
                {
                    swap = Some((delta, v, u));
                }
            }
        }
        if let Some((_, v)) = add {
            state.add(v);
            continue;
        }
        let drop = state
            .members
            .iter()
            .copied()
            .filter(|&u| model.fixed(u) != Some(true))
            .min_by(|&a, &b| state.weight[a].total_cmp(&state.weight[b]));
        match (swap, drop) {
            (Some((delta, v, u)), Some(d)) if delta >= -state.weight[d] => {
                state.remove(u, tenure);
                state.add(v);
            }
            (Some((_, v, u)), None) => {
                state.remove(u, tenure);
                state.add(v);
            }
            (_, Some(d)) => state.remove(d, tenure),
            (None, None) => return,
        }
    }
}

/// Exact search state on the renumbered graph.
struct Exact {
    n: usize,
    words: usize,
    bits: Vec<u64>,
    weight: Vec<f64>,
    original: Vec<usize>,
    best: f64,
    best_set: Vec<usize>,
    current: Vec<usize>,
    integral: bool,
    complete: bool,
    keep_best: bool,
}

/// Retain the colouring of shallow ancestors. Deeper ancestors can rebuild it
/// from their entry candidates if their remaining branches survive the bound.
const RETAINED_COLOURINGS: usize = 64;

struct ExactFrame {
    value: f64,
    p: Vec<u64>,
    entry: Option<Vec<u64>>,
    colour: Vec<(usize, f64)>,
    remaining: usize,
    next_bound: Option<f64>,
}

impl Exact {
    fn neighbours(&self, v: usize) -> &[u64] {
        &self.bits[v * self.words..(v + 1) * self.words]
    }

    fn prunes(&self, value: f64) -> bool {
        if self.integral {
            value <= self.best
        } else {
            value < self.best - 1e-9 * self.best.abs().max(1.0)
        }
    }

    /// Greedy colouring of p: vertices in class order with cumulative bounds.
    fn colour(&self, p: &[u64], colour: &mut Vec<(usize, f64)>) {
        colour.clear();
        let mut uncoloured = p.to_vec();
        let mut total = 0.0;
        while uncoloured.iter().any(|&w| w != 0) {
            let mut available = uncoloured.clone();
            let mut class_max: f64 = 0.0;
            let start = colour.len();
            while let Some(word) = available.iter().position(|&w| w != 0) {
                let v = word * 64 + available[word].trailing_zeros() as usize;
                available[word] &= !(1 << (v % 64));
                uncoloured[word] &= !(1 << (v % 64));
                for (a, &b) in available.iter_mut().zip(self.neighbours(v)) {
                    *a &= !b;
                }
                class_max = class_max.max(self.weight[v]);
                colour.push((v, 0.0));
            }
            total += class_max;
            for (_, bound) in &mut colour[start..] {
                *bound = total;
            }
        }
    }

    fn expand(&mut self, value: f64, p: Vec<u64>, budget: &mut Budget<'_>, nodes: &mut u64) {
        let mut stack = Vec::<ExactFrame>::new();
        let mut child = Some((value, p));
        let mut spare_colour = Vec::new();
        loop {
            if let Some((value, p)) = child.take() {
                *nodes += 1;
                if !budget.tick(1 + self.words as u64) {
                    self.complete = false;
                    self.current.clear();
                    return;
                }
                let mut colour = std::mem::take(&mut spare_colour);
                self.colour(&p, &mut colour);
                stack.push(ExactFrame {
                    value,
                    entry: (stack.len() >= RETAINED_COLOURINGS).then(|| p.clone()),
                    remaining: colour.len(),
                    next_bound: colour.last().map(|&(_, bound)| bound),
                    p,
                    colour,
                });
            }
            let spill = stack.len() > RETAINED_COLOURINGS;
            let Some(frame) = stack.last_mut() else {
                return;
            };
            if frame
                .next_bound
                .is_none_or(|bound| self.prunes(frame.value + bound))
            {
                let finished = stack.pop().expect("active frame");
                if finished.colour.capacity() > spare_colour.capacity() {
                    spare_colour = finished.colour;
                }
                self.current.pop();
                continue;
            }
            if frame.colour.is_empty() {
                frame.colour = std::mem::take(&mut spare_colour);
                self.colour(
                    frame.entry.as_ref().expect("spilled colouring"),
                    &mut frame.colour,
                );
            }
            frame.remaining -= 1;
            let v = frame.colour[frame.remaining].0;
            frame.next_bound = frame.remaining.checked_sub(1).map(|k| frame.colour[k].1);
            let next: Vec<u64> = frame
                .p
                .iter()
                .zip(self.neighbours(v))
                .map(|(&a, &b)| a & b)
                .collect();
            frame.p[v / 64] &= !(1 << (v % 64));
            let w = frame.value + self.weight[v];
            self.current.push(v);
            if next.iter().all(|&x| x == 0) {
                if (!self.keep_best || w > self.best) && !self.prunes(w) {
                    self.best = w;
                    self.best_set.clone_from(&self.current);
                }
                self.current.pop();
            } else {
                if spill {
                    spare_colour = std::mem::take(&mut frame.colour);
                }
                child = Some((w, next));
            }
        }
    }
}

/// Returns `(proved, upper bound)` in the original sense.
pub(super) fn solve(
    model: &SelectionModel,
    initial: &[bool],
    seeded: bool,
    budget: &mut Budget<'_>,
    random: &mut Random,
    incumbent: &mut Incumbent<'_>,
    diagnostics: &mut SelectionDiagnostics,
) -> (bool, Option<f64>) {
    let graph = model.graph.as_ref().expect("clique mode has a graph");
    let n = graph.n;
    let exact = budget.limits.clique_exact && n <= MAX_EXACT_VERTICES;
    let stall = exact.then_some(2000 + 2 * n as u64);
    heuristic(
        model,
        graph,
        initial,
        seeded,
        budget,
        random,
        incumbent,
        diagnostics,
        stall,
    );
    if !exact || budget.stopped().is_some() {
        return (false, None);
    }
    // Vertices allowed in the search: not fixed out. Fixed-in vertices are
    // handled by restricting to their common neighbourhood.
    let forced: Vec<usize> = (0..n).filter(|&v| model.fixed(v) == Some(true)).collect();
    let mut allowed: Vec<usize> = (0..n)
        .filter(|&v| model.fixed(v).is_none())
        .filter(|&v| forced.iter().all(|&f| graph.adjacent(f, v)))
        .collect();
    allowed.sort_unstable_by(|&a, &b| graph.degree[b].cmp(&graph.degree[a]).then(a.cmp(&b)));
    let k = allowed.len();
    let words = k.div_ceil(64).max(1);
    let mut bits = vec![0u64; k * words];
    for (a, &u) in allowed.iter().enumerate() {
        for (b, &v) in allowed.iter().enumerate() {
            if a != b && graph.adjacent(u, v) {
                bits[a * words + b / 64] |= 1 << (b % 64);
            }
        }
    }
    budget.tick((k * k / 64) as u64);
    let forced_weight: f64 = forced.iter().map(|&v| model.data.costs[v]).sum();
    let incumbent_value = if incumbent.x.is_some() {
        incumbent.objective
    } else {
        f64::NEG_INFINITY
    };
    let mut exact = Exact {
        n: k,
        words,
        bits,
        weight: allowed.iter().map(|&v| model.data.costs[v]).collect(),
        original: allowed.clone(),
        best: incumbent_value - forced_weight,
        best_set: Vec::new(),
        current: Vec::new(),
        integral: model.integral,
        complete: true,
        keep_best: false,
    };
    let mut root = vec![0u64; words];
    for v in 0..exact.n {
        root[v / 64] |= 1 << (v % 64);
    }
    let mut colour = Vec::new();
    exact.colour(&root, &mut colour);
    let root_bound = forced_weight + colour.last().map_or(0.0, |&(_, bound)| bound);
    let mut nodes = 0;
    if exact.n > 0 {
        exact.expand(0.0, root, budget, &mut nodes);
    }
    diagnostics.clique_nodes += nodes;
    if !exact.best_set.is_empty() {
        let mut x = vec![false; n];
        for &v in &forced {
            x[v] = true;
        }
        for &v in &exact.best_set {
            x[exact.original[v]] = true;
        }
        incumbent.offer(&x, "clique_exact", budget, diagnostics);
    }
    if exact.complete {
        if incumbent.x.is_none()
            && forced
                .iter()
                .all(|&a| forced.iter().all(|&b| a == b || graph.adjacent(a, b)))
        {
            // Only the forced vertices (possibly none) form the optimum.
            let mut x = vec![false; n];
            for &v in &forced {
                x[v] = true;
            }
            incumbent.offer(&x, "clique_exact", budget, diagnostics);
        }
        let proved = incumbent.x.as_ref().map(|_| incumbent.objective);
        return (proved.is_some(), proved);
    }
    (
        false,
        Some(root_bound.max(if incumbent.x.is_some() {
            incumbent.objective
        } else {
            f64::NEG_INFINITY
        })),
    )
}

/// Run the same bitset branch and bound on the neighbours of one root.
pub(super) fn solve_neighbourhood(
    model: &SelectionModel,
    vertices: &[usize],
    fixed_weight: f64,
    best: f64,
    integral: bool,
    budget: &mut Budget<'_>,
    nodes: &mut u64,
) -> (Vec<usize>, bool) {
    let n = vertices.len();
    let words = n.div_ceil(64);
    let mut bits = vec![0; n * words];
    for (a, &u) in vertices.iter().enumerate() {
        if !budget.tick(1 + words as u64) {
            return (Vec::new(), false);
        }
        for (b, &v) in vertices.iter().enumerate().skip(a + 1) {
            if model.adjacent_conflict(u, v) {
                bits[a * words + b / 64] |= 1 << (b % 64);
                bits[b * words + a / 64] |= 1 << (a % 64);
            }
        }
    }
    let mut exact = Exact {
        n,
        words,
        bits,
        weight: vertices.iter().map(|&v| model.data.costs[v]).collect(),
        original: vertices.to_vec(),
        best,
        best_set: Vec::new(),
        current: Vec::new(),
        integral,
        complete: true,
        keep_best: true,
    };
    let mut root = vec![u64::MAX; words];
    if n % 64 != 0 {
        root[words - 1] = (1 << (n % 64)) - 1;
    }
    if n > 0 {
        exact.expand(fixed_weight, root, budget, nodes);
    }
    let chosen = exact.best_set.iter().map(|&v| exact.original[v]).collect();
    (chosen, exact.complete)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::selection::SelectionLimits;

    #[test]
    fn deep_clique_resumes_a_tied_branch_on_a_small_stack() {
        std::thread::Builder::new()
            .stack_size(32 * 1024)
            .spawn(|| {
                let n: usize = 384;
                let words = n.div_ceil(64);
                let mut bits = vec![u64::MAX; n * words];
                for v in 0..n {
                    bits[v * words + v / 64] &= !(1 << (v % 64));
                }
                bits[words] &= !(1 << 2);
                bits[2 * words] &= !(1 << 1);
                let expected: Vec<usize> = (3..n).rev().chain([2, 0]).collect();
                let charge = 1 + words as u64;
                for max_work in [u64::MAX, n as u64 * charge] {
                    let mut exact = Exact {
                        n,
                        words,
                        bits: bits.clone(),
                        weight: vec![0.5; n],
                        original: (0..n).collect(),
                        best: 0.0,
                        best_set: Vec::new(),
                        current: Vec::new(),
                        integral: false,
                        complete: true,
                        keep_best: true,
                    };
                    let limits = SelectionLimits {
                        time_limit_seconds: None,
                        max_work,
                        ..Default::default()
                    };
                    let mut budget = Budget::new(&limits);
                    let mut nodes = 0;
                    exact.expand(0.0, vec![u64::MAX; words], &mut budget, &mut nodes);

                    assert_eq!(exact.best_set, expected);
                    assert_eq!(exact.best, (n - 1) as f64 * 0.5);
                    assert_eq!(nodes, n as u64);
                    assert_eq!(budget.work, nodes * charge);
                    assert_eq!(exact.complete, max_work == u64::MAX);
                    assert!(exact.current.is_empty());
                }
            })
            .unwrap()
            .join()
            .unwrap();
    }
}
