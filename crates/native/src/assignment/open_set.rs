//! Open-set search for uncapacitated location (p-median and similar): every
//! item goes to its cheapest open bin. Whitaker's fast interchange finds the
//! best bin to close for each candidate opening in O(items + open bins).
use super::{
    AssignmentDiagnostics, AssignmentModel, AssignmentStopReason, Budget, Incumbent, Random,
    UNASSIGNED,
};

const EPS: f64 = 1e-9;

struct Nearest {
    d1: Vec<f64>,
    n1: Vec<usize>,
    d2: Vec<f64>,
    n2: Vec<usize>,
}

struct State<'m> {
    model: &'m AssignmentModel,
    cost: &'m [f64],
    n: usize,
    m: usize,
    open: Vec<bool>,
    list: Vec<usize>,
    near: Nearest,
}

impl<'m> State<'m> {
    fn new(model: &'m AssignmentModel) -> Self {
        let (n, m) = (model.n, model.m);
        Self {
            model,
            cost: model
                .cost
                .as_deref()
                .expect("open-set mode has dense costs"),
            n,
            m,
            open: vec![false; m],
            list: Vec::new(),
            near: Nearest {
                d1: vec![f64::INFINITY; n],
                n1: vec![usize::MAX; n],
                d2: vec![f64::INFINITY; n],
                n2: vec![usize::MAX; n],
            },
        }
    }

    fn c(&self, i: usize, b: usize) -> f64 {
        self.cost[i * self.m + b]
    }

    fn rescan(&mut self, i: usize) {
        let (mut d1, mut n1, mut d2, mut n2) =
            (f64::INFINITY, usize::MAX, f64::INFINITY, usize::MAX);
        for &b in &self.list {
            let c = self.c(i, b);
            if c < d1 || (c == d1 && b < n1) {
                (d2, n2) = (d1, n1);
                (d1, n1) = (c, b);
            } else if c < d2 || (c == d2 && b < n2) {
                (d2, n2) = (c, b);
            }
        }
        self.near.d1[i] = d1;
        self.near.n1[i] = n1;
        self.near.d2[i] = d2;
        self.near.n2[i] = n2;
    }

    fn add(&mut self, b: usize) {
        self.open[b] = true;
        self.list.push(b);
        for i in 0..self.n {
            let c = self.c(i, b);
            let nr = &mut self.near;
            if c < nr.d1[i] || (c == nr.d1[i] && b < nr.n1[i]) {
                nr.d2[i] = nr.d1[i];
                nr.n2[i] = nr.n1[i];
                nr.d1[i] = c;
                nr.n1[i] = b;
            } else if c < nr.d2[i] || (c == nr.d2[i] && b < nr.n2[i]) {
                nr.d2[i] = c;
                nr.n2[i] = b;
            }
        }
    }

    fn remove(&mut self, b: usize) {
        self.open[b] = false;
        let p = self.list.iter().position(|&x| x == b).expect("open bin");
        self.list.swap_remove(p);
        for i in 0..self.n {
            if self.near.n1[i] == b || self.near.n2[i] == b {
                self.rescan(i);
            }
        }
    }

    fn total(&self) -> f64 {
        let assign: f64 = self.near.d1.iter().sum();
        assign
            + self
                .list
                .iter()
                .map(|&b| self.model.open_cost[b])
                .sum::<f64>()
    }

    /// Cheapest open bin per item, giving every open bin at least one item
    /// where a tie allows it (an empty bin does not count as open).
    fn assignment(&self) -> Option<Vec<u32>> {
        if self.near.d1.iter().any(|d| d.is_infinite()) {
            return None;
        }
        let mut assign: Vec<u32> = self.near.n1.iter().map(|&b| b as u32).collect();
        let mut count = vec![0usize; self.m];
        for &b in &assign {
            count[b as usize] += 1;
        }
        for &b in &self.list {
            if count[b] > 0 {
                continue;
            }
            if let Some(i) = (0..self.n)
                .find(|&i| self.c(i, b) == self.near.d1[i] && count[assign[i] as usize] > 1)
            {
                count[assign[i] as usize] -= 1;
                assign[i] = b as u32;
                count[b] += 1;
            }
        }
        Some(assign)
    }
}

pub(super) fn run(
    model: &AssignmentModel,
    initial: Option<&[u32]>,
    budget: &mut Budget<'_>,
    random: &mut Random,
    incumbent: &mut Incumbent<'_>,
    diagnostics: &mut AssignmentDiagnostics,
) {
    let (n, m) = (model.n, model.m);
    let lo = model.data.min_open.max(1);
    let hi = model.data.max_open.min(m);
    if lo > hi {
        budget.stop(AssignmentStopReason::Proved);
        return;
    }
    let mut state = State::new(model);
    if let Some(initial) = initial {
        let mut used: Vec<usize> = initial
            .iter()
            .filter(|&&b| b != UNASSIGNED)
            .map(|&b| b as usize)
            .collect();
        used.sort_unstable();
        used.dedup();
        for b in used.into_iter().take(hi) {
            state.add(b);
        }
    }
    // Greedy opening up to the lower bound, then while it pays.
    let sample = (m * n * lo.max(1) > 200_000_000).then_some(256);
    while state.list.len() < hi {
        let need = state.list.len() < lo;
        let candidates: Vec<usize> = match sample {
            Some(k) => (0..k)
                .map(|_| random.below(m))
                .filter(|&b| !state.open[b])
                .collect(),
            None => (0..m).filter(|&b| !state.open[b]).collect(),
        };
        let mut best: Option<((f64, f64), usize)> = None;
        for &b in &candidates {
            if !budget.tick(n as u64) {
                return;
            }
            let mut uncovered_gain = 0usize;
            let mut gain = 0.0;
            for i in 0..n {
                let c = state.c(i, b);
                let d = state.near.d1[i];
                if d.is_infinite() {
                    if c.is_finite() {
                        uncovered_gain += 1;
                    }
                } else if c < d {
                    gain += d - c;
                }
            }
            let score = (-(uncovered_gain as f64), -gain + model.open_cost[b]);
            if best.is_none_or(|(s, _)| score.0 < s.0 || (score.0 == s.0 && score.1 < s.1)) {
                best = Some((score, b));
            }
        }
        match best {
            Some((score, b)) if need || score.0 < 0.0 || score.1 < -EPS => state.add(b),
            _ => break,
        }
    }
    let offer = |state: &State<'_>,
                 incumbent: &mut Incumbent<'_>,
                 budget: &Budget<'_>,
                 diagnostics: &mut AssignmentDiagnostics| {
        if let Some(assign) = state.assignment() {
            incumbent.offer(&assign, "open_set", budget, diagnostics);
        }
    };
    offer(&state, incumbent, budget, diagnostics);
    let mut best_open: Vec<usize> = state.list.clone();
    let mut best_total = state.total();
    let mut loss = vec![0.0; m];
    let mut order: Vec<usize> = (0..m).collect();
    loop {
        // One sweep of the neighbourhood: swaps, adds and drops.
        if !budget.tick(1 + state.list.len() as u64) {
            break;
        }
        if state.list.len() == m && lo == m {
            // Every bin must be open: the assignment is forced and optimal.
            budget.stop(AssignmentStopReason::Proved);
            break;
        }
        let mut improved = false;
        for k in (1..order.len()).rev() {
            order.swap(k, random.below(k + 1));
        }
        // Drops.
        if state.list.len() > lo {
            for &b in &state.list {
                loss[b] = -model.open_cost[b];
            }
            for i in 0..n {
                loss[state.near.n1[i]] += state.near.d2[i] - state.near.d1[i];
            }
            if let Some(&b) = state
                .list
                .iter()
                .min_by(|&&a, &&b| loss[a].total_cmp(&loss[b]))
            {
                if loss[b] < -EPS {
                    state.remove(b);
                    diagnostics.open_set_swaps += 1;
                    improved = true;
                }
            }
        }
        for &j in &order {
            if improved {
                break;
            }
            if state.open[j] {
                continue;
            }
            diagnostics.iterations += 1;
            if !budget.tick((n + state.list.len()) as u64) {
                break;
            }
            let mut w = 0.0;
            for &b in &state.list {
                loss[b] = 0.0;
            }
            for i in 0..n {
                let c = state.c(i, j);
                let (d1, d2) = (state.near.d1[i], state.near.d2[i]);
                if c < d1 {
                    w += d1 - c;
                } else {
                    loss[state.near.n1[i]] += c.min(d2) - d1;
                }
            }
            let add_delta = -w + model.open_cost[j];
            let out = state.list.iter().copied().min_by(|&a, &b| {
                (loss[a] - model.open_cost[a]).total_cmp(&(loss[b] - model.open_cost[b]))
            });
            let swap_delta = out.map(|k| loss[k] - w + model.open_cost[j] - model.open_cost[k]);
            if state.list.len() < hi
                && add_delta < -EPS
                && swap_delta.is_none_or(|s| add_delta <= s)
            {
                state.add(j);
                improved = true;
            } else if let (Some(k), Some(delta)) = (out, swap_delta) {
                if delta < -EPS && delta.is_finite() {
                    state.add(j);
                    state.remove(k);
                    improved = true;
                }
            }
            if improved {
                diagnostics.open_set_swaps += 1;
            }
        }
        if budget.stopped().is_some() {
            break;
        }
        let total = state.total();
        if total < best_total - EPS {
            best_total = total;
            best_open = state.list.clone();
            offer(&state, incumbent, budget, diagnostics);
        }
        if !improved {
            // Local optimum: perturb from the best open set.
            diagnostics.perturbations += 1;
            for b in state.list.clone() {
                if !best_open.contains(&b) {
                    state.remove(b);
                }
            }
            for &b in &best_open {
                if !state.open[b] {
                    state.add(b);
                }
            }
            let swaps = 1 + random.below(3.min(state.list.len()).max(1));
            for _ in 0..swaps {
                let closed: Vec<usize> = (0..m).filter(|&b| !state.open[b]).collect();
                if closed.is_empty() || state.list.is_empty() {
                    break;
                }
                let j = closed[random.below(closed.len())];
                let k = state.list[random.below(state.list.len())];
                if !budget.tick(n as u64) {
                    break;
                }
                state.add(j);
                state.remove(k);
            }
        }
    }
}
