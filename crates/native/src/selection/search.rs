//! Weighted-violation feasibility search followed by a feasible-region tabu
//! walk with flips, swaps, conflict ejections, exact repairs of small
//! neighbourhoods and perturbation from the best selection.
use super::{Budget, Incumbent, Random, SelectionDiagnostics, SelectionModel};

const RESYNC_INTERVAL: u32 = 4096;
const EPS: f64 = 1e-9;

/// A set of indices with O(1) insert, remove and random sampling.
struct IndexSet {
    items: Vec<usize>,
    position: Vec<usize>,
}

impl IndexSet {
    fn new(n: usize) -> Self {
        Self {
            items: Vec::new(),
            position: vec![usize::MAX; n],
        }
    }

    fn insert(&mut self, i: usize) {
        if self.position[i] == usize::MAX {
            self.position[i] = self.items.len();
            self.items.push(i);
        }
    }

    fn remove(&mut self, i: usize) {
        let p = self.position[i];
        if p != usize::MAX {
            let last = *self.items.last().expect("nonempty set");
            self.items[p] = last;
            self.position[last] = p;
            self.items.pop();
            self.position[i] = usize::MAX;
        }
    }

    fn set(&mut self, i: usize, present: bool) {
        if present {
            self.insert(i);
        } else {
            self.remove(i);
        }
    }

    fn is_empty(&self) -> bool {
        self.items.is_empty()
    }

    fn len(&self) -> usize {
        self.items.len()
    }

    fn clear(&mut self) {
        for &i in &self.items {
            self.position[i] = usize::MAX;
        }
        self.items.clear();
    }
}

struct State<'m> {
    model: &'m SelectionModel,
    x: Vec<bool>,
    act: Vec<f64>,
    tol: Vec<f64>,
    weight: Vec<f64>,
    conflict_weight: f64,
    conf: Vec<u32>,
    gain: Vec<f64>,
    f: f64,
    violated: IndexSet,
    conflicted: IndexSet,
    selected: IndexSet,
    unselected: IndexSet,
    tabu: Vec<u64>,
    iter: u64,
    since_resync: u32,
    scratch: Vec<f64>,
    touched: Vec<usize>,
}

#[derive(Clone, Copy)]
enum Move {
    Flip(usize),
    Swap(usize, usize),
}

impl<'m> State<'m> {
    fn new(model: &'m SelectionModel, x: Vec<bool>) -> Self {
        let n = model.n();
        let m = model.m();
        let d = &model.data;
        let tol = (0..m)
            .map(|r| {
                if model.integral {
                    1e-7
                } else {
                    let bound = [d.row_lower[r], d.row_upper[r]]
                        .into_iter()
                        .filter(|b| b.is_finite())
                        .fold(1.0_f64, |s, b| s.max(b.abs()));
                    5e-10 * bound
                }
            })
            .collect();
        let mut state = Self {
            model,
            x,
            act: vec![0.0; m],
            tol,
            weight: vec![1.0; m],
            conflict_weight: 1.0,
            conf: vec![0; n],
            gain: vec![0.0; n],
            f: 0.0,
            violated: IndexSet::new(m),
            conflicted: IndexSet::new(n),
            selected: IndexSet::new(n),
            unselected: IndexSet::new(n),
            tabu: vec![0; n],
            iter: 0,
            since_resync: 0,
            scratch: vec![0.0; m],
            touched: Vec::new(),
        };
        state.recompute();
        state
    }

    /// Rebuild every incremental quantity from x. Returns true on drift.
    fn recompute(&mut self) -> bool {
        let model = self.model;
        let n = model.n();
        let old_act = std::mem::take(&mut self.act);
        let old_f = self.f;
        self.act = vec![0.0; model.m()];
        for j in 0..n {
            if self.x[j] {
                let (rows, values) = model.column(j);
                for (&r, &a) in rows.iter().zip(values) {
                    self.act[r] += a;
                }
            }
        }
        let mut f = 0.0;
        for j in 0..n {
            let (adj, val) = model.quadratic(j);
            let mut g = model.cost[j];
            for (&k, &q) in adj.iter().zip(val) {
                if self.x[k] {
                    g += q;
                }
            }
            self.gain[j] = g;
            self.conf[j] = model.conflicts(j).iter().filter(|&&k| self.x[k]).count() as u32;
            if self.x[j] {
                f += model.cost[j];
                for (&k, &q) in adj.iter().zip(val) {
                    if k > j && self.x[k] {
                        f += q;
                    }
                }
            }
        }
        let drift = !old_act.is_empty()
            && (old_act
                .iter()
                .zip(&self.act)
                .any(|(a, b)| (a - b).abs() > 1e-6 * b.abs().max(1.0))
                || (old_f - f).abs() > 1e-6 * f.abs().max(1.0));
        self.f = f;
        self.violated.clear();
        for r in 0..model.m() {
            let v = self.violation(r, self.act[r]) > 0.0;
            self.violated.set(r, v);
        }
        self.conflicted.clear();
        self.selected.clear();
        self.unselected.clear();
        for j in 0..n {
            if model.fixed(j).is_some() {
                continue;
            }
            if self.x[j] {
                self.selected.insert(j);
                if self.conf[j] > 0 {
                    self.conflicted.insert(j);
                }
            } else {
                self.unselected.insert(j);
            }
        }
        // Fixed variables can be in conflict too.
        for j in 0..n {
            if model.fixed(j).is_some() && self.x[j] && self.conf[j] > 0 {
                self.conflicted.insert(j);
            }
        }
        self.since_resync = 0;
        drift
    }

    fn violation(&self, r: usize, act: f64) -> f64 {
        let d = &self.model.data;
        let (lo, up) = (d.row_lower[r], d.row_upper[r]);
        if act > up + self.tol[r] {
            act - up
        } else if act < lo - self.tol[r] {
            lo - act
        } else {
            0.0
        }
    }

    fn feasible(&self) -> bool {
        self.violated.is_empty() && self.conflicted.is_empty()
    }

    fn movable(&self, j: usize) -> bool {
        self.model.fixed(j).is_none()
    }

    /// Weighted violation change and objective change of flipping j.
    fn flip_delta(&self, j: usize) -> (f64, f64) {
        let s = if self.x[j] { -1.0 } else { 1.0 };
        let (rows, values) = self.model.column(j);
        let mut dv = 0.0;
        for (&r, &a) in rows.iter().zip(values) {
            let old = self.violation(r, self.act[r]);
            let new = self.violation(r, self.act[r] + s * a);
            dv += self.weight[r] * (new - old);
        }
        dv += self.conflict_weight * s * self.conf[j] as f64;
        (dv, s * self.gain[j])
    }

    /// Swap in i (unselected) and out j (selected).
    fn swap_delta(&mut self, i: usize, j: usize) -> (f64, f64) {
        let model = self.model;
        for (column, sign) in [(j, -1.0), (i, 1.0)] {
            let (rows, values) = model.column(column);
            for (&r, &a) in rows.iter().zip(values) {
                if self.scratch[r] == 0.0 {
                    self.touched.push(r);
                }
                self.scratch[r] += sign * a;
                if self.scratch[r] == 0.0 {
                    // Keep the row listed; a zero delta is harmless.
                    self.scratch[r] = -0.0;
                }
            }
        }
        let mut dv = 0.0;
        for &r in &self.touched {
            let delta = self.scratch[r];
            let old = self.violation(r, self.act[r]);
            let new = self.violation(r, self.act[r] + delta);
            dv += self.weight[r] * (new - old);
        }
        for &r in &self.touched {
            self.scratch[r] = 0.0;
        }
        self.touched.clear();
        let shared = u32::from(model.adjacent_conflict(i, j));
        let dconf = self.conf[i] as f64 - shared as f64 - self.conf[j] as f64;
        dv += self.conflict_weight * dconf;
        let df = self.gain[i] - self.gain[j] - model.q(i, j);
        (dv, df)
    }

    fn flip(&mut self, j: usize, tenure: u64) {
        let model = self.model;
        let s = if self.x[j] { -1.0 } else { 1.0 };
        self.f += s * self.gain[j];
        self.x[j] = !self.x[j];
        let (rows, values) = model.column(j);
        for (&r, &a) in rows.iter().zip(values) {
            self.act[r] += s * a;
            let v = self.violation(r, self.act[r]) > 0.0;
            self.violated.set(r, v);
        }
        for &k in model.conflicts(j) {
            if s > 0.0 {
                self.conf[k] += 1;
            } else {
                self.conf[k] -= 1;
            }
            let c = self.x[k] && self.conf[k] > 0;
            self.conflicted.set(k, c);
        }
        let c = self.x[j] && self.conf[j] > 0;
        self.conflicted.set(j, c);
        let (adj, val) = model.quadratic(j);
        for (&k, &q) in adj.iter().zip(val) {
            self.gain[k] += s * q;
        }
        if self.movable(j) {
            self.selected.set(j, self.x[j]);
            self.unselected.set(j, !self.x[j]);
        }
        self.tabu[j] = self.iter + tenure;
        self.since_resync += 1;
    }

    fn apply(&mut self, mv: Move, random: &mut Random) {
        let tenure = 3 + random.below(8) as u64;
        match mv {
            Move::Flip(j) => self.flip(j, tenure),
            Move::Swap(i, j) => {
                self.flip(j, tenure);
                self.flip(i, tenure);
            }
        }
    }

    fn tabu(&self, j: usize) -> bool {
        self.tabu[j] > self.iter
    }

    fn work(&self, j: usize) -> u64 {
        let model = self.model;
        1 + (model.col_ptr[j + 1] - model.col_ptr[j]) as u64
    }
}

fn better(a: (f64, f64), b: (f64, f64)) -> bool {
    a.0 < b.0 - EPS || (a.0 <= b.0 + EPS && a.1 < b.1 - EPS)
}

/// One step toward feasibility. Returns false if no variable can move.
fn feasibility_step(
    state: &mut State<'_>,
    budget: &mut Budget<'_>,
    random: &mut Random,
    best_value: f64,
    diagnostics: &mut SelectionDiagnostics,
) -> bool {
    diagnostics.feasibility_steps += 1;
    let model = state.model;
    let d = &model.data;
    let mut candidates: Vec<usize> = Vec::with_capacity(64);
    let use_conflict =
        !state.conflicted.is_empty() && (state.violated.is_empty() || random.below(2) == 0);
    if use_conflict {
        let v = state.conflicted.items[random.below(state.conflicted.len())];
        if state.movable(v) {
            candidates.push(v);
        }
        for &k in model.conflicts(v) {
            if state.x[k] && state.movable(k) {
                candidates.push(k);
            }
        }
    } else if !state.violated.is_empty() {
        let r = state.violated.items[random.below(state.violated.len())];
        let range = d.row_ptr[r]..d.row_ptr[r + 1];
        let too_high = state.act[r] > d.row_upper[r];
        let helpful: Vec<usize> = range
            .filter(|&e| {
                let j = d.row_index[e];
                let a = d.row_value[e];
                state.movable(j) && ((a > 0.0) == (too_high == state.x[j]))
            })
            .map(|e| d.row_index[e])
            .collect();
        if helpful.len() <= 48 {
            candidates.extend(helpful);
        } else {
            for _ in 0..48 {
                candidates.push(helpful[random.below(helpful.len())]);
            }
        }
    }
    if candidates.is_empty() {
        // Nothing helps directly: move a random free variable.
        let pool = if state.selected.is_empty() || random.below(2) == 0 {
            &state.unselected
        } else {
            &state.selected
        };
        if pool.is_empty() {
            return false;
        }
        let j = pool.items[random.below(pool.len())];
        state.apply(Move::Flip(j), random);
        return true;
    }
    let evaluate = |state: &State<'_>, random: &mut Random| {
        let mut best: Option<(usize, (f64, f64))> = None;
        for &j in &candidates {
            let score = state.flip_delta(j);
            let aspiration = state.f + score.1 < best_value - EPS && score.0 < -EPS;
            if state.tabu(j) && !aspiration {
                continue;
            }
            let replace = match best {
                None => true,
                Some((_, b)) => better(score, b) || (!better(b, score) && random.below(2) == 0),
            };
            if replace {
                best = Some((j, score));
            }
        }
        best
    };
    let work: u64 = candidates.iter().map(|&j| state.work(j)).sum();
    budget.tick(work);
    let mut best = evaluate(state, random);
    if best.is_none_or(|(_, (dv, _))| dv >= -EPS) {
        diagnostics.weight_increases += 1;
        let rows: Vec<usize> = state.violated.items.iter().take(256).copied().collect();
        for r in rows {
            state.weight[r] = (state.weight[r] + 1.0).min(1e9);
        }
        if !state.conflicted.is_empty() {
            state.conflict_weight = (state.conflict_weight + 1.0).min(1e9);
        }
        best = evaluate(state, random);
    }
    let j = match best {
        Some((j, _)) => j,
        None => candidates[random.below(candidates.len())],
    };
    state.apply(Move::Flip(j), random);
    true
}

struct Walk {
    stall: u64,
    perturb_size: usize,
    refresh: u64,
    top_in: Vec<usize>,
    top_out: Vec<usize>,
}

fn refresh_tops(state: &State<'_>, walk: &mut Walk, budget: &mut Budget<'_>) {
    const TOP: usize = 24;
    let mut ins: Vec<(f64, usize)> = state
        .unselected
        .items
        .iter()
        .map(|&j| (state.gain[j], j))
        .collect();
    let mut outs: Vec<(f64, usize)> = state
        .selected
        .items
        .iter()
        .map(|&j| (-state.gain[j], j))
        .collect();
    budget.tick((ins.len() + outs.len()) as u64);
    for list in [&mut ins, &mut outs] {
        if list.len() > TOP {
            list.select_nth_unstable_by(TOP, |a, b| a.0.total_cmp(&b.0).then(a.1.cmp(&b.1)));
            list.truncate(TOP);
        }
        list.sort_unstable_by(|a, b| a.0.total_cmp(&b.0).then(a.1.cmp(&b.1)));
    }
    walk.top_in = ins.into_iter().map(|(_, j)| j).collect();
    walk.top_out = outs.into_iter().map(|(_, j)| j).collect();
}

/// Blockers of adding i: its selected conflict neighbours and selected
/// variables of the first row that adding i would violate.
fn blockers(state: &State<'_>, i: usize, random: &mut Random, out: &mut Vec<usize>) {
    let model = state.model;
    let d = &model.data;
    out.clear();
    for &k in model.conflicts(i) {
        if state.x[k] && state.movable(k) {
            out.push(k);
        }
    }
    let (rows, values) = model.column(i);
    for (&r, &a) in rows.iter().zip(values) {
        let after = state.act[r] + a;
        if state.violation(r, after) <= 0.0 {
            continue;
        }
        let too_high = after > d.row_upper[r];
        let members: Vec<usize> = (d.row_ptr[r]..d.row_ptr[r + 1])
            .filter(|&e| {
                let j = d.row_index[e];
                state.x[j] && state.movable(j) && ((d.row_value[e] > 0.0) == too_high)
            })
            .map(|e| d.row_index[e])
            .collect();
        for _ in 0..members.len().min(8) {
            out.push(members[random.below(members.len())]);
        }
        break;
    }
    out.sort_unstable();
    out.dedup();
}

/// Add i and drop all its selected conflict neighbours; keep only if the
/// result is feasible and strictly better.
fn ejection(state: &mut State<'_>, i: usize, random: &mut Random) -> bool {
    let model = state.model;
    let before = state.f;
    let dropped: Vec<usize> = model
        .conflicts(i)
        .iter()
        .copied()
        .filter(|&k| state.x[k] && state.movable(k))
        .collect();
    if dropped.is_empty()
        || dropped.len() > 6
        || model
            .conflicts(i)
            .iter()
            .any(|&k| state.x[k] && !state.movable(k))
    {
        return false;
    }
    let tenure = 3 + random.below(8) as u64;
    for &k in &dropped {
        state.flip(k, tenure);
    }
    state.flip(i, tenure);
    if state.feasible() && state.f < before - EPS {
        return true;
    }
    state.flip(i, 0);
    for &k in dropped.iter().rev() {
        state.flip(k, 0);
    }
    false
}

fn improvement_step(
    state: &mut State<'_>,
    walk: &mut Walk,
    budget: &mut Budget<'_>,
    random: &mut Random,
    best_value: f64,
) -> bool {
    if state.iter >= walk.refresh {
        refresh_tops(state, walk, budget);
        walk.refresh = state.iter + 32;
    }
    let mut ins = walk.top_in.clone();
    let mut outs = walk.top_out.clone();
    for _ in 0..12 {
        if !state.unselected.is_empty() {
            ins.push(state.unselected.items[random.below(state.unselected.len())]);
        }
        if !state.selected.is_empty() {
            outs.push(state.selected.items[random.below(state.selected.len())]);
        }
    }
    ins.retain(|&j| !state.x[j]);
    outs.retain(|&j| state.x[j]);
    ins.sort_unstable();
    ins.dedup();
    outs.sort_unstable();
    outs.dedup();
    let f_now = state.f;
    let mut chosen: Option<(Move, f64)> = None;
    let offer =
        |mv: Move, df: f64, tabu: bool, random: &mut Random, chosen: &mut Option<(Move, f64)>| {
            if tabu && f_now + df >= best_value - EPS {
                return;
            }
            if chosen.is_none_or(|(_, b)| {
                df < b - EPS || ((df - b).abs() <= EPS && random.below(2) == 0)
            }) {
                *chosen = Some((mv, df));
            }
        };
    let mut work = 0;
    let mut blocked = Vec::new();
    let mut infeasible_ins = Vec::new();
    for &j in ins.iter().chain(&outs) {
        work += state.work(j);
        let (dv, df) = state.flip_delta(j);
        if dv > EPS {
            if !state.x[j] {
                infeasible_ins.push(j);
            }
            continue;
        }
        offer(Move::Flip(j), df, state.tabu(j), random, &mut chosen);
    }
    for &i in infeasible_ins.iter().take(16) {
        blockers(state, i, random, &mut blocked);
        for &j in &blocked {
            work += state.work(i) + state.work(j);
            let (dv, df) = state.swap_delta(i, j);
            if dv > EPS {
                continue;
            }
            let tabu = state.tabu(i) || state.tabu(j);
            offer(Move::Swap(i, j), df, tabu, random, &mut chosen);
        }
    }
    budget.tick(work);
    // `stall` counts steps since the last new incumbent (reset by the
    // caller): a drop-then-add cycle improves locally but is no progress.
    walk.stall += 1;
    if let Some((mv, df)) = chosen {
        if df < -EPS {
            state.apply(mv, random);
            return true;
        }
    }
    // Try a conflict ejection before a non-improving step.
    for &i in infeasible_ins.iter().take(4) {
        if state.conf[i] > 0 && !state.tabu(i) && ejection(state, i, random) {
            return true;
        }
    }
    match chosen {
        Some((mv, _)) => {
            state.apply(mv, random);
            true
        }
        None => false,
    }
}

/// Free up to `size` variables around a pivot and enumerate them in Gray
/// code order. Applies the best feasible assignment if it strictly improves.
fn exact_repair(
    state: &mut State<'_>,
    size: usize,
    budget: &mut Budget<'_>,
    random: &mut Random,
    diagnostics: &mut SelectionDiagnostics,
) -> bool {
    let model = state.model;
    let d = &model.data;
    if size < 2 || (state.selected.is_empty() && state.unselected.is_empty()) {
        return false;
    }
    diagnostics.exact_repairs += 1;
    let pivot =
        if !state.selected.is_empty() && (state.unselected.is_empty() || random.below(3) != 0) {
            state.selected.items[random.below(state.selected.len())]
        } else {
            state.unselected.items[random.below(state.unselected.len())]
        };
    let mut free: Vec<usize> = vec![pivot];
    let mut pool: Vec<usize> = Vec::new();
    pool.extend(model.conflicts(pivot).iter().copied());
    pool.extend(model.quadratic(pivot).0.iter().copied());
    let (rows, _) = model.column(pivot);
    for &r in rows.iter().take(4) {
        let range = d.row_ptr[r]..d.row_ptr[r + 1];
        let len = range.len();
        for _ in 0..len.min(2 * size) {
            pool.push(d.row_index[range.start + random.below(len)]);
        }
    }
    while free.len() < size && !pool.is_empty() {
        let j = pool.swap_remove(random.below(pool.len()));
        if state.movable(j) && !free.contains(&j) {
            free.push(j);
        }
    }
    // A variable with a selected conflict neighbour outside the set stays 0.
    let in_set = |j: usize, free: &[usize]| free.contains(&j);
    let mut keep = Vec::with_capacity(free.len());
    for &j in &free {
        let blocked = model
            .conflicts(j)
            .iter()
            .any(|&k| state.x[k] && !in_set(k, &free));
        if blocked && state.x[j] {
            return false;
        }
        if !blocked {
            keep.push(j);
        }
    }
    let free = keep;
    let k = free.len();
    if k < 2 {
        return false;
    }
    // Local rows and their activity without the free variables.
    let mut local_rows: Vec<usize> = Vec::new();
    let mut local_index = std::collections::HashMap::new();
    let mut entries: Vec<Vec<(usize, f64)>> = vec![Vec::new(); k];
    for (b, &j) in free.iter().enumerate() {
        let (rows, values) = model.column(j);
        for (&r, &a) in rows.iter().zip(values) {
            let index = *local_index.entry(r).or_insert_with(|| {
                local_rows.push(r);
                local_rows.len() - 1
            });
            entries[b].push((index, a));
        }
    }
    let mut act: Vec<f64> = local_rows.iter().map(|&r| state.act[r]).collect();
    for (b, &j) in free.iter().enumerate() {
        if state.x[j] {
            for &(index, a) in &entries[b] {
                act[index] -= a;
            }
        }
    }
    let mut conflict = vec![0u32; k];
    let mut qf = vec![0.0; k * k];
    let mut h = vec![0.0; k];
    for (b, &j) in free.iter().enumerate() {
        h[b] = state.gain[j];
        for (c, &w) in free.iter().enumerate() {
            if b == c {
                continue;
            }
            let q = model.q(j, w);
            qf[b * k + c] = q;
            if state.x[w] {
                h[b] -= q;
            }
            if model.adjacent_conflict(j, w) {
                conflict[b] |= 1 << c;
            }
        }
    }
    let violated_count = |act: &[f64], state: &State<'_>| {
        act.iter()
            .enumerate()
            .filter(|&(i, &a)| state.violation(local_rows[i], a) > 0.0)
            .count()
    };
    let mut bad = violated_count(&act, state);
    let mut conflicts = 0u32;
    let mut bits: u32 = 0;
    let mut value = 0.0;
    let current_bits: u32 = free
        .iter()
        .enumerate()
        .filter(|(_, j)| state.x[**j])
        .fold(0, |acc, (b, _)| acc | (1 << b));
    let mut current_value = 0.0;
    for b in 0..k {
        if current_bits >> b & 1 == 1 {
            current_value += h[b];
            for c in b + 1..k {
                if current_bits >> c & 1 == 1 {
                    current_value += qf[b * k + c];
                }
            }
        }
    }
    let mut best: Option<(u32, f64)> = None;
    if bad == 0 {
        best = Some((0, 0.0));
    }
    let steps = 1u64 << k;
    let row_work: u64 = entries.iter().map(|e| e.len() as u64 + 1).sum::<u64>() / k as u64;
    if !budget.tick(steps * row_work) {
        return false;
    }
    for t in 1..steps {
        let b = t.trailing_zeros() as usize;
        let s = if bits >> b & 1 == 1 { -1.0 } else { 1.0 };
        let mut delta = h[b];
        for c in 0..k {
            if c != b && bits >> c & 1 == 1 {
                delta += qf[b * k + c];
            }
        }
        value += s * delta;
        let neighbours = (conflict[b] & bits).count_ones();
        if s > 0.0 {
            conflicts += neighbours;
        } else {
            conflicts -= neighbours;
        }
        for &(index, a) in &entries[b] {
            let r = local_rows[index];
            let before = state.violation(r, act[index]) > 0.0;
            act[index] += s * a;
            let after = state.violation(r, act[index]) > 0.0;
            bad = bad + usize::from(after) - usize::from(before);
        }
        bits ^= 1 << b;
        if bad == 0 && conflicts == 0 && best.is_none_or(|(_, v)| value < v - EPS) {
            best = Some((bits, value));
        }
    }
    let Some((best_bits, best_value)) = best else {
        return false;
    };
    if best_value >= current_value - EPS || best_bits == current_bits {
        return false;
    }
    for (b, &j) in free.iter().enumerate() {
        if (best_bits >> b & 1 == 1) != state.x[j] {
            state.flip(j, 2);
        }
    }
    diagnostics.exact_repair_improvements += 1;
    true
}

fn perturb(
    state: &mut State<'_>,
    best: &[bool],
    walk: &mut Walk,
    random: &mut Random,
    diagnostics: &mut SelectionDiagnostics,
) {
    diagnostics.perturbations += 1;
    for (j, &want) in best.iter().enumerate() {
        if state.x[j] != want {
            state.flip(j, 0);
        }
    }
    let movable = state.selected.len() + state.unselected.len();
    let k = walk.perturb_size.min(movable.max(1));
    for _ in 0..k {
        let pool = if state.selected.is_empty() || random.below(2) == 0 {
            &state.unselected
        } else {
            &state.selected
        };
        if pool.is_empty() {
            break;
        }
        let j = pool.items[random.below(pool.len())];
        let tenure = 5 + random.below(10) as u64;
        state.flip(j, tenure);
    }
    // Grow the kick after each failed restart, then cycle back to small kicks.
    let cap = (movable / 8).max(2);
    walk.perturb_size = if walk.perturb_size >= cap {
        2
    } else {
        walk.perturb_size + 1
    };
    walk.stall = 0;
}

/// Greedy start: add improving variables while the weighted violation does
/// not grow, once in gain order and once in gain per unit of normalized row
/// use (the knapsack ratio); keep the better feasible result.
fn construct(state: &mut State<'_>, budget: &mut Budget<'_>, random: &mut Random) {
    let model = state.model;
    let d = &model.data;
    let start = state.x.clone();
    let scale: Vec<f64> = (0..d.row_lower.len())
        .map(|r| {
            let lo = if d.row_lower[r].is_finite() {
                d.row_lower[r].abs()
            } else {
                0.0
            };
            let up = if d.row_upper[r].is_finite() {
                d.row_upper[r].abs()
            } else {
                0.0
            };
            lo.max(up).max(1.0)
        })
        .collect();
    let candidates: Vec<usize> = state.unselected.items.clone();
    let mut by_gain = candidates.clone();
    by_gain.sort_unstable_by(|&a, &b| state.gain[a].total_cmp(&state.gain[b]).then(a.cmp(&b)));
    let ratio: Vec<f64> = (0..state.x.len())
        .map(|j| {
            let (rows, values) = model.column(j);
            let used: f64 = rows
                .iter()
                .zip(values)
                .map(|(&r, &a)| a.abs() / scale[r])
                .sum();
            state.gain[j]
                / (1e-9
                    + used
                    + 0.05 * model.conflicts(j).len() as f64 / (1.0 + d.ids.len() as f64))
        })
        .collect();
    let mut by_ratio = candidates;
    by_ratio.sort_unstable_by(|&a, &b| ratio[a].total_cmp(&ratio[b]).then(a.cmp(&b)));
    let mut kept: Option<(bool, f64, Vec<bool>)> = None;
    for order in [by_ratio, by_gain] {
        for (j, &want) in start.iter().enumerate() {
            if state.x[j] != want {
                state.flip(j, 0);
            }
        }
        for &j in &order {
            if !budget.tick(state.work(j)) {
                break;
            }
            if state.x[j] || state.gain[j] >= 0.0 {
                continue;
            }
            let (dv, df) = state.flip_delta(j);
            if dv <= EPS && df < 0.0 {
                state.apply(Move::Flip(j), random);
            }
        }
        let feasible = state.feasible();
        let better = match &kept {
            None => true,
            Some((kept_feasible, kept_f, _)) => {
                (feasible && !kept_feasible)
                    || (feasible == *kept_feasible && state.f < kept_f - EPS)
            }
        };
        if better {
            kept = Some((feasible, state.f, state.x.clone()));
        }
    }
    if let Some((_, _, x)) = kept {
        for (j, &want) in x.iter().enumerate() {
            if state.x[j] != want {
                state.flip(j, 0);
            }
        }
    }
}

pub(super) fn run(
    model: &SelectionModel,
    initial: Vec<bool>,
    seeded: bool,
    budget: &mut Budget<'_>,
    random: &mut Random,
    incumbent: &mut Incumbent<'_>,
    diagnostics: &mut SelectionDiagnostics,
) {
    let mut state = State::new(model, initial);
    if !seeded {
        construct(&mut state, budget, random);
    }
    let mut walk = Walk {
        stall: 0,
        perturb_size: 2,
        refresh: 0,
        top_in: Vec::new(),
        top_out: Vec::new(),
    };
    let mut best: Option<Vec<bool>> = incumbent.x.clone();
    let movable = state.selected.len() + state.unselected.len();
    if movable == 0 {
        // Every variable is fixed: one check decides.
        if state.feasible() && incumbent.x.is_none() {
            incumbent.offer(&state.x, "search", budget, diagnostics);
        }
        budget.stop(super::SelectionStopReason::Proved);
        return;
    }
    let stall_limit = 50 + (movable as u64).min(2000) / 4;
    let repair_size = budget.limits.exact_repair_size;
    let mut infeasible_steps: u64 = 0;
    loop {
        state.iter += 1;
        diagnostics.iterations += 1;
        if !budget.tick(1) {
            break;
        }
        if state.since_resync >= RESYNC_INTERVAL {
            diagnostics.resyncs += 1;
            if state.recompute() {
                diagnostics.drift_corrections += 1;
            }
        }
        if state.feasible() {
            infeasible_steps = 0;
            if state.f < incumbent.value - EPS || incumbent.x.is_none() {
                if incumbent.offer(&state.x, "search", budget, diagnostics) {
                    best = Some(state.x.clone());
                    walk.perturb_size = 2;
                    walk.stall = 0;
                } else if state.recompute() {
                    diagnostics.drift_corrections += 1;
                }
            }
            let moved = improvement_step(&mut state, &mut walk, budget, random, incumbent.value);
            if walk.stall > 0 && walk.stall % 64 == 32 && repair_size >= 2 {
                exact_repair(&mut state, repair_size, budget, random, diagnostics);
            }
            if (!moved || walk.stall >= stall_limit) && movable > 0 {
                match &best {
                    Some(best) => perturb(&mut state, best, &mut walk, random, diagnostics),
                    None => {
                        walk.stall = 0;
                    }
                }
            }
        } else {
            infeasible_steps += 1;
            if !feasibility_step(&mut state, budget, random, incumbent.value, diagnostics) {
                break;
            }
            // A long infeasible stretch restarts from the best selection.
            if infeasible_steps > 2000 + 4 * movable as u64 {
                if let Some(best) = &best {
                    perturb(&mut state, best, &mut walk, random, diagnostics);
                }
                infeasible_steps = 0;
            }
        }
    }
}
