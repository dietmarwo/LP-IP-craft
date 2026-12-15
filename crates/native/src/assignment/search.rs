//! General assignment search. Infeasible states minimize a weighted violation
//! (overload, underload, conflicts, class excess, open-bin bounds, unassigned
//! mandatory items) with the objective as tie-break; feasible states take
//! improving relocations, swaps and bin closings, with tabu and perturbation.
//! Bin-count objectives fix the number of bins and close one more each time
//! a feasible assignment is found.
use super::{
    AssignmentDiagnostics, AssignmentModel, AssignmentStopReason, Budget, Incumbent, Random,
    UNASSIGNED,
};

const EPS: f64 = 1e-9;
const RESYNC_INTERVAL: u32 = 4096;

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

    fn set(&mut self, i: usize, present: bool) {
        let p = self.position[i];
        if present && p == usize::MAX {
            self.position[i] = self.items.len();
            self.items.push(i);
        } else if !present && p != usize::MAX {
            let last = *self.items.last().expect("nonempty");
            self.items[p] = last;
            self.position[last] = p;
            self.items.pop();
            self.position[i] = usize::MAX;
        }
    }

    fn is_empty(&self) -> bool {
        self.items.is_empty()
    }

    fn pick(&self, random: &mut Random) -> usize {
        self.items[random.below(self.items.len())]
    }
}

struct State<'m> {
    model: &'m AssignmentModel,
    n: usize,
    m: usize,
    dims: usize,
    assign: Vec<u32>,
    load: Vec<f64>,
    count: Vec<u32>,
    members: Vec<Vec<usize>>,
    slot: Vec<usize>,
    open: usize,
    conf_in: Option<Vec<u32>>,
    class_cnt: Vec<u32>,
    distinct: Vec<u32>,
    gain: Option<Vec<f64>>,
    sa: f64,
    sb: f64,
    f: f64,
    conflict_pairs: usize,
    bin_viol: IndexSet,
    conflicted: IndexSet,
    missing: IndexSet,
    bin_weight: Vec<f64>,
    conflict_weight: f64,
    missing_weight: f64,
    open_weight: f64,
    closed: Vec<bool>,
    tabu_bin: Vec<u32>,
    tabu_until: Vec<u64>,
    iter: u64,
    since_resync: u32,
    tol: f64,
}

#[derive(Clone, Copy)]
enum Move {
    Relocate(usize, u32),
    Swap(usize, usize),
}

impl<'m> State<'m> {
    fn new(model: &'m AssignmentModel, assign: Vec<u32>) -> Self {
        let (n, m) = (model.n, model.m);
        let dims = model.data.dimensions;
        let dense = n.saturating_mul(m) <= super::MAX_DENSE_PAIRS;
        let mut state = Self {
            model,
            n,
            m,
            dims,
            assign,
            load: vec![0.0; m * dims],
            count: vec![0; m],
            members: vec![Vec::new(); m],
            slot: vec![usize::MAX; n],
            open: 0,
            conf_in: (dense && !model.data.conflicts.is_empty()).then(|| vec![0; n * m]),
            class_cnt: vec![0; m * model.class_count],
            distinct: vec![0; m],
            gain: (dense && model.has_pairs()).then(|| vec![0.0; n * m]),
            sa: 0.0,
            sb: 0.0,
            f: 0.0,
            conflict_pairs: 0,
            bin_viol: IndexSet::new(m),
            conflicted: IndexSet::new(n),
            missing: IndexSet::new(n),
            bin_weight: vec![1.0; m],
            conflict_weight: 1.0,
            missing_weight: 1.0,
            open_weight: 1.0,
            closed: vec![false; m],
            tabu_bin: vec![UNASSIGNED; n],
            tabu_until: vec![0; n],
            iter: 0,
            since_resync: 0,
            tol: if model.integral { 1e-7 } else { 1e-10 },
        };
        state.recompute();
        state
    }

    fn recompute(&mut self) -> bool {
        let model = self.model;
        let (n, m, dims) = (self.n, self.m, self.dims);
        let old_f = self.f;
        self.load.iter_mut().for_each(|v| *v = 0.0);
        self.count.iter_mut().for_each(|v| *v = 0);
        self.members.iter_mut().for_each(Vec::clear);
        self.class_cnt.iter_mut().for_each(|v| *v = 0);
        self.distinct.iter_mut().for_each(|v| *v = 0);
        let (mut sa, mut sb) = (0.0, 0.0);
        let mut f = 0.0;
        for i in 0..n {
            let b = self.assign[i];
            if b == UNASSIGNED {
                f += model.unassigned[i];
                continue;
            }
            let b = b as usize;
            self.count[b] += 1;
            self.slot[i] = self.members[b].len();
            self.members[b].push(i);
            for (k, &w) in model.weight(i).iter().enumerate() {
                self.load[b * dims + k] += w;
            }
            if model.class_count > 0 {
                let c = model.data.classes[i] as usize;
                let cell = &mut self.class_cnt[b * model.class_count + c];
                if *cell == 0 {
                    self.distinct[b] += 1;
                }
                *cell += 1;
            }
            f += model.cost(i, b).unwrap_or(f64::INFINITY);
            if model.product {
                let (a, bb) = model.product_terms(i, b);
                sa += a;
                sb += bb;
            }
        }
        self.open = self.count.iter().filter(|&&c| c > 0).count();
        for b in 0..m {
            if self.count[b] > 0 {
                f += model.open_cost[b];
            }
        }
        if let Some(conf) = &mut self.conf_in {
            conf.iter_mut().for_each(|v| *v = 0);
            for i in 0..n {
                for &j in model.conflicts(i) {
                    if self.assign[j] != UNASSIGNED {
                        conf[i * m + self.assign[j] as usize] += 1;
                    }
                }
            }
        }
        let mut pair_total = 0.0;
        if model.has_pairs() {
            if let Some(gain) = &mut self.gain {
                gain.iter_mut().for_each(|v| *v = 0.0);
            }
            for b in 0..m {
                let bin = &self.members[b];
                for (a, &i) in bin.iter().enumerate() {
                    for &j in &bin[a + 1..] {
                        pair_total += model.pair(i, j);
                    }
                }
            }
            if let Some(gain) = &mut self.gain {
                for i in 0..n {
                    for j in 0..n {
                        if i != j && self.assign[j] != UNASSIGNED {
                            let w = model.pair(i, j);
                            if w != 0.0 {
                                gain[i * m + self.assign[j] as usize] += w;
                            }
                        }
                    }
                }
            }
        }
        f += pair_total;
        if model.product {
            f += sa * sb;
        }
        self.sa = sa;
        self.sb = sb;
        let drift = (old_f - f).abs() > 1e-6 * f.abs().max(1.0) && self.since_resync > 0;
        self.f = f;
        self.conflict_pairs = 0;
        for i in 0..n {
            let c = self.conf(i, self.assign[i]);
            self.conflict_pairs += c as usize;
            self.conflicted.set(i, c > 0);
            self.missing
                .set(i, self.assign[i] == UNASSIGNED && !model.optional(i));
        }
        self.conflict_pairs /= 2;
        for b in 0..m {
            let v = self.bin_violation(b, None, None) > 0.0;
            self.bin_viol.set(b, v);
        }
        self.since_resync = 0;
        drift
    }

    fn conf(&self, i: usize, b: u32) -> u32 {
        if b == UNASSIGNED {
            return 0;
        }
        match &self.conf_in {
            Some(conf) => conf[i * self.m + b as usize],
            None => self
                .model
                .conflicts(i)
                .iter()
                .filter(|&&j| self.assign[j] == b)
                .count() as u32,
        }
    }

    fn g(&self, i: usize, b: u32) -> f64 {
        if b == UNASSIGNED || !self.model.has_pairs() {
            return 0.0;
        }
        match &self.gain {
            Some(gain) => gain[i * self.m + b as usize],
            None => self.members[b as usize]
                .iter()
                .filter(|&&j| j != i)
                .map(|&j| self.model.pair(i, j))
                .sum(),
        }
    }

    fn item_cost(&self, i: usize, b: u32) -> Option<f64> {
        if b == UNASSIGNED {
            Some(self.model.unassigned[i])
        } else {
            self.model.cost(i, b as usize)
        }
    }

    /// Violation of bin b with item `add` added and `remove` removed.
    fn bin_violation(&self, b: usize, add: Option<usize>, remove: Option<usize>) -> f64 {
        let model = self.model;
        let d = &model.data;
        let mut v = 0.0;
        for k in 0..self.dims {
            let mut l = self.load[b * self.dims + k];
            if let Some(i) = add {
                l += model.weight(i)[k];
            }
            if let Some(i) = remove {
                l -= model.weight(i)[k];
            }
            let cap = d.capacity[b * self.dims + k];
            let lo = d.min_load.get(b * self.dims + k).copied().unwrap_or(0.0);
            let scale = model.scale[b * self.dims + k];
            if l > cap + self.tol * scale {
                v += (l - cap) / scale;
            }
            if l < lo - self.tol * scale {
                v += (lo - l) / scale;
            }
        }
        if model.class_count > 0 {
            let cc = model.class_count;
            let mut distinct = self.distinct[b] as i64;
            let ca = add.map(|i| d.classes[i] as usize);
            let cr = remove.map(|i| d.classes[i] as usize);
            if ca != cr {
                if let Some(c) = ca {
                    if self.class_cnt[b * cc + c] == 0 {
                        distinct += 1;
                    }
                }
                if let Some(c) = cr {
                    if self.class_cnt[b * cc + c] == 1 {
                        distinct -= 1;
                    }
                }
            }
            let excess = distinct - d.max_classes[b] as i64;
            if excess > 0 {
                v += excess as f64;
            }
        }
        v
    }

    fn open_violation(&self, open: usize) -> f64 {
        let d = &self.model.data;
        (open.saturating_sub(d.max_open) + d.min_open.saturating_sub(open)) as f64
    }

    fn feasible(&self) -> bool {
        self.bin_viol.is_empty()
            && self.conflict_pairs == 0
            && self.missing.is_empty()
            && self.open_violation(self.open) == 0.0
    }

    fn product_delta(&self, da: f64, db: f64) -> f64 {
        (self.sa + da) * (self.sb + db) - self.sa * self.sb
    }

    /// (weighted violation change, objective change) of moving i to `to`.
    fn relocate_delta(&self, i: usize, to: u32) -> Option<(f64, f64)> {
        let model = self.model;
        let from = self.assign[i];
        if to == from || (to == UNASSIGNED && !model.optional(i)) {
            return None;
        }
        if to != UNASSIGNED && self.closed[to as usize] {
            return None;
        }
        let new_cost = self.item_cost(i, to)?;
        let old_cost = self.item_cost(i, from).unwrap_or(0.0);
        let mut df = new_cost - old_cost;
        let mut dv = 0.0;
        let mut open = self.open;
        if from != UNASSIGNED {
            let b = from as usize;
            dv += self.bin_weight[b]
                * (self.bin_violation(b, None, Some(i)) - self.bin_violation(b, None, None));
            if self.count[b] == 1 {
                df -= model.open_cost[b];
                open -= 1;
            }
        } else if !model.optional(i) {
            dv -= self.missing_weight;
        }
        if to != UNASSIGNED {
            let b = to as usize;
            dv += self.bin_weight[b]
                * (self.bin_violation(b, Some(i), None) - self.bin_violation(b, None, None));
            if self.count[b] == 0 {
                df += model.open_cost[b];
                open += 1;
            }
        }
        dv += self.open_weight * (self.open_violation(open) - self.open_violation(self.open));
        dv += self.conflict_weight * (self.conf(i, to) as f64 - self.conf(i, from) as f64);
        df += self.g(i, to) - self.g(i, from);
        if model.product {
            let (na, nb) = if to == UNASSIGNED {
                (0.0, 0.0)
            } else {
                model.product_terms(i, to as usize)
            };
            let (oa, ob) = if from == UNASSIGNED {
                (0.0, 0.0)
            } else {
                model.product_terms(i, from as usize)
            };
            df += self.product_delta(na - oa, nb - ob);
        }
        Some((dv, df))
    }

    fn swap_delta(&self, i: usize, j: usize) -> Option<(f64, f64)> {
        let model = self.model;
        let (a, b) = (self.assign[i], self.assign[j]);
        if a == b || a == UNASSIGNED || b == UNASSIGNED {
            return None;
        }
        let cost = self.item_cost(i, b)? + self.item_cost(j, a)?
            - self.item_cost(i, a).unwrap_or(0.0)
            - self.item_cost(j, b).unwrap_or(0.0);
        let (ua, ub) = (a as usize, b as usize);
        let viol_a = self.bin_violation_swap(ua, j, i);
        let viol_b = self.bin_violation_swap(ub, i, j);
        let mut dv = self.bin_weight[ua] * (viol_a - self.bin_violation(ua, None, None))
            + self.bin_weight[ub] * (viol_b - self.bin_violation(ub, None, None));
        let shared = if model.conflicts(i).binary_search(&j).is_ok() {
            1.0
        } else {
            0.0
        };
        dv += self.conflict_weight
            * (self.conf(i, b) as f64 - shared - self.conf(i, a) as f64 + self.conf(j, a) as f64
                - shared
                - self.conf(j, b) as f64);
        let mut df = cost;
        if model.has_pairs() {
            let w = model.pair(i, j);
            df += self.g(i, b) - w - self.g(i, a) + self.g(j, a) - w - self.g(j, b);
        }
        if model.product {
            let (ia, ib) = model.product_terms(i, ub);
            let (oa, ob) = model.product_terms(i, ua);
            let (ja, jb) = model.product_terms(j, ua);
            let (pa, pb) = model.product_terms(j, ub);
            df += self.product_delta(ia - oa + ja - pa, ib - ob + jb - pb);
        }
        Some((dv, df))
    }

    /// Bin violation after `add` replaces `remove` in bin b.
    fn bin_violation_swap(&self, b: usize, add: usize, remove: usize) -> f64 {
        self.bin_violation(b, Some(add), Some(remove))
    }

    fn relocate(&mut self, i: usize, to: u32, tenure: u64) {
        let model = self.model;
        let (m, dims) = (self.m, self.dims);
        let from = self.assign[i];
        let old_cost = self.item_cost(i, from).unwrap_or(0.0);
        let new_cost = self.item_cost(i, to).expect("eligible target");
        let mut df = new_cost - old_cost + self.g(i, to) - self.g(i, from);
        let conf_from = self.conf(i, from);
        let conf_to = self.conf(i, to);
        if model.product {
            let (na, nb) = if to == UNASSIGNED {
                (0.0, 0.0)
            } else {
                model.product_terms(i, to as usize)
            };
            let (oa, ob) = if from == UNASSIGNED {
                (0.0, 0.0)
            } else {
                model.product_terms(i, from as usize)
            };
            df += self.product_delta(na - oa, nb - ob);
            self.sa += na - oa;
            self.sb += nb - ob;
        }
        if from != UNASSIGNED {
            let b = from as usize;
            let s = self.slot[i];
            let last = *self.members[b].last().expect("member");
            self.members[b][s] = last;
            self.slot[last] = s;
            self.members[b].pop();
            self.count[b] -= 1;
            if self.count[b] == 0 {
                df -= model.open_cost[b];
                self.open -= 1;
            }
            for (k, &w) in model.weight(i).iter().enumerate() {
                self.load[b * dims + k] -= w;
            }
            if model.class_count > 0 {
                let cell =
                    &mut self.class_cnt[b * model.class_count + model.data.classes[i] as usize];
                *cell -= 1;
                if *cell == 0 {
                    self.distinct[b] -= 1;
                }
            }
        }
        if to != UNASSIGNED {
            let b = to as usize;
            self.slot[i] = self.members[b].len();
            self.members[b].push(i);
            if self.count[b] == 0 {
                df += model.open_cost[b];
                self.open += 1;
            }
            self.count[b] += 1;
            for (k, &w) in model.weight(i).iter().enumerate() {
                self.load[b * dims + k] += w;
            }
            if model.class_count > 0 {
                let cell =
                    &mut self.class_cnt[b * model.class_count + model.data.classes[i] as usize];
                if *cell == 0 {
                    self.distinct[b] += 1;
                }
                *cell += 1;
            }
        }
        self.assign[i] = to;
        self.f += df;
        // Conflicts.
        self.conflict_pairs = self.conflict_pairs + conf_to as usize - conf_from as usize;
        for &j in model.conflicts(i) {
            if let Some(conf) = &mut self.conf_in {
                if from != UNASSIGNED {
                    conf[j * m + from as usize] -= 1;
                }
                if to != UNASSIGNED {
                    conf[j * m + to as usize] += 1;
                }
            }
            let bj = self.assign[j];
            if bj != UNASSIGNED && (bj == from || bj == to) {
                let c = self.conf(j, bj);
                self.conflicted.set(j, c > 0);
            }
        }
        let c = self.conf(i, to);
        self.conflicted.set(i, c > 0);
        // Pair gains.
        if let Some(gain) = &mut self.gain {
            let mut update = |j: usize, w: f64| {
                if from != UNASSIGNED {
                    gain[j * m + from as usize] -= w;
                }
                if to != UNASSIGNED {
                    gain[j * m + to as usize] += w;
                }
            };
            match &model.pairs {
                super::Pairs::Dense(w) => {
                    for j in 0..self.n {
                        if j != i {
                            update(j, w[i * self.n + j]);
                        }
                    }
                }
                super::Pairs::Sparse { ptr, adj, val } => {
                    for e in ptr[i]..ptr[i + 1] {
                        update(adj[e], val[e]);
                    }
                }
                super::Pairs::None => {}
            }
        }
        for b in [from, to] {
            if b != UNASSIGNED {
                let v = self.bin_violation(b as usize, None, None) > 0.0;
                self.bin_viol.set(b as usize, v);
            }
        }
        self.missing.set(i, to == UNASSIGNED && !model.optional(i));
        self.tabu_bin[i] = from;
        self.tabu_until[i] = self.iter + tenure;
        self.since_resync += 1;
    }

    fn apply(&mut self, mv: Move, tenure: u64) {
        match mv {
            Move::Relocate(i, b) => self.relocate(i, b, tenure),
            Move::Swap(i, j) => {
                let (a, b) = (self.assign[i], self.assign[j]);
                self.relocate(i, b, tenure);
                self.relocate(j, a, tenure);
            }
        }
    }

    fn tabu(&self, i: usize, to: u32) -> bool {
        self.tabu_until[i] > self.iter && self.tabu_bin[i] == to
    }

    /// Up to `limit` candidate bins for item i: open bins first, cheap bins,
    /// one empty bin, and random eligible bins.
    fn targets(&self, i: usize, limit: usize, random: &mut Random, out: &mut Vec<u32>) {
        out.clear();
        let (bins, _) = self.model.eligible(i);
        if bins.len() <= limit {
            out.extend(bins.iter().filter(|&&b| !self.closed[b]).map(|&b| b as u32));
        } else {
            let mut empty_added = false;
            for _ in 0..2 * limit {
                let b = bins[random.below(bins.len())];
                if self.closed[b] {
                    continue;
                }
                if self.count[b] == 0 {
                    if empty_added {
                        continue;
                    }
                    empty_added = true;
                }
                out.push(b as u32);
                if out.len() >= limit {
                    break;
                }
            }
            out.sort_unstable();
            out.dedup();
        }
        if self.model.optional(i) && self.assign[i] != UNASSIGNED {
            out.push(UNASSIGNED);
        }
    }
}

fn better(a: (f64, f64), b: (f64, f64)) -> bool {
    a.0 < b.0 - EPS || (a.0 <= b.0 + EPS && a.1 < b.1 - EPS)
}

fn construct(
    state: &mut State<'_>,
    budget: &mut Budget<'_>,
    random: &mut Random,
    count_mode: bool,
) {
    let model = state.model;
    let n = state.n;
    let mut order: Vec<usize> = (0..n).filter(|&i| state.assign[i] == UNASSIGNED).collect();
    let size = |i: usize| -> f64 {
        let w = model.weight(i);
        let mut s: f64 = 0.0;
        for (k, &x) in w.iter().enumerate() {
            let caps = (0..state.m)
                .map(|b| model.data.capacity[b * state.dims + k])
                .fold(0.0_f64, f64::max);
            if caps.is_finite() && caps > 0.0 {
                s = s.max(x / caps);
            }
        }
        s + model.conflicts(i).len() as f64 * 1e-6
    };
    let keys: Vec<f64> = (0..n).map(size).collect();
    order.sort_unstable_by(|&a, &b| keys[b].total_cmp(&keys[a]).then(a.cmp(&b)));
    let mut targets = Vec::new();
    for i in order {
        if !budget.tick(1 + model.eligible(i).0.len() as u64) {
            return;
        }
        if count_mode {
            // First fit in bin order among open bins, else the first empty bin.
            let (bins, _) = model.eligible(i);
            let mut chosen = None;
            let mut fallback: Option<(f64, u32)> = None;
            for &b in bins {
                if state.closed[b] {
                    continue;
                }
                let Some((dv, _)) = state.relocate_delta(i, b as u32) else {
                    continue;
                };
                if dv <= EPS && state.count[b] > 0 {
                    chosen = Some(b as u32);
                    break;
                }
                if fallback.is_none_or(|(v, _)| dv < v) && (state.count[b] > 0 || dv <= EPS) {
                    fallback = Some((dv, b as u32));
                }
            }
            let target = chosen.or_else(|| {
                bins.iter()
                    .find(|&&b| !state.closed[b] && state.count[b] == 0)
                    .map(|&b| b as u32)
            });
            if let Some(b) = target.or(fallback.map(|(_, b)| b)) {
                state.relocate(i, b, 0);
            }
            continue;
        }
        state.targets(i, 64, random, &mut targets);
        let mut best: Option<((f64, f64), u32)> = None;
        for &b in &targets {
            if let Some(score) = state.relocate_delta(i, b) {
                if best.is_none_or(|(s, _)| better(score, s)) {
                    best = Some((score, b));
                }
            }
        }
        if let Some(((dv, df), b)) = best {
            if !model.optional(i) || (dv <= EPS && df < -EPS) {
                state.relocate(i, b, 0);
            }
        }
    }
}

fn feasibility_step(
    state: &mut State<'_>,
    budget: &mut Budget<'_>,
    random: &mut Random,
    best_value: f64,
    diagnostics: &mut AssignmentDiagnostics,
) -> bool {
    diagnostics.feasibility_steps += 1;
    let model = state.model;
    let mut items: Vec<usize> = Vec::with_capacity(16);
    let mut source_bin = None;
    let choice = random.below(3);
    if !state.missing.is_empty()
        && (choice == 0 || (state.conflicted.is_empty() && state.bin_viol.is_empty()))
    {
        items.push(state.missing.pick(random));
    } else if !state.conflicted.is_empty() && (choice == 1 || state.bin_viol.is_empty()) {
        items.push(state.conflicted.pick(random));
    } else if !state.bin_viol.is_empty() {
        let b = state.bin_viol.pick(random);
        source_bin = Some(b);
        let members = &state.members[b];
        if members.is_empty() {
            // Underloaded empty bin: pull items from elsewhere.
            for _ in 0..12 {
                let i = random.below(state.n);
                if state.assign[i] != b as u32 {
                    items.push(i);
                }
            }
        } else {
            for _ in 0..members.len().min(12) {
                items.push(members[random.below(members.len())]);
            }
        }
    } else {
        // Open-bin bounds: move items out of the smallest bin, or into an
        // empty one.
        if state.open > model.data.max_open {
            let b = (0..state.m)
                .filter(|&b| state.count[b] > 0)
                .min_by_key(|&b| state.count[b])
                .expect("open bin");
            items.extend(state.members[b].iter().copied().take(12));
        } else {
            for _ in 0..12 {
                items.push(random.below(state.n));
            }
        }
    }
    items.sort_unstable();
    items.dedup();
    let mut targets = Vec::new();
    let mut best: Option<((f64, f64), Move)> = None;
    let mut work = 0;
    let consider = |state: &State<'_>,
                    mv: Move,
                    score: (f64, f64),
                    best: &mut Option<((f64, f64), Move)>,
                    random: &mut Random| {
        let tabu = match mv {
            Move::Relocate(i, b) => state.tabu(i, b),
            Move::Swap(i, j) => state.tabu(i, state.assign[j]) || state.tabu(j, state.assign[i]),
        };
        let aspiration = score.0 < -EPS && state.f + score.1 < best_value - EPS;
        if tabu && !aspiration {
            return;
        }
        if best.is_none_or(|(s, _)| better(score, s) || (!better(s, score) && random.below(2) == 0))
        {
            *best = Some((score, mv));
        }
    };
    for &i in &items {
        state.targets(i, 24, random, &mut targets);
        if let Some(b) = source_bin {
            if state.members[b].is_empty()
                && !targets.contains(&(b as u32))
                && model.cost(i, b).is_some()
            {
                targets.push(b as u32);
            }
        }
        for &b in &targets {
            work += 1 + state.dims as u64;
            if let Some(score) = state.relocate_delta(i, b) {
                consider(state, Move::Relocate(i, b), score, &mut best, random);
            }
        }
        if state.assign[i] != UNASSIGNED {
            for _ in 0..6 {
                let j = random.below(state.n);
                work += 2 + state.dims as u64;
                if let Some(score) = state.swap_delta(i, j) {
                    consider(state, Move::Swap(i, j), score, &mut best, random);
                }
            }
        }
    }
    budget.tick(work);
    let tenure = 3 + random.below(10) as u64;
    match best {
        Some(((dv, _), mv)) if dv < -EPS => {
            state.apply(mv, tenure);
            true
        }
        other => {
            diagnostics.weight_increases += 1;
            if let Some(b) = source_bin {
                state.bin_weight[b] = (state.bin_weight[b] + 1.0).min(1e9);
            }
            if !state.conflicted.is_empty() {
                state.conflict_weight = (state.conflict_weight + 0.5).min(1e9);
            }
            if !state.missing.is_empty() {
                state.missing_weight = (state.missing_weight + 1.0).min(1e9);
            }
            if state.open_violation(state.open) > 0.0 {
                state.open_weight = (state.open_weight + 1.0).min(1e9);
            }
            match other {
                Some((_, mv)) => {
                    state.apply(mv, tenure);
                    true
                }
                None => !items.is_empty(),
            }
        }
    }
}

struct Walk {
    stall: u64,
    perturb: usize,
}

fn improvement_step(
    state: &mut State<'_>,
    walk: &mut Walk,
    budget: &mut Budget<'_>,
    random: &mut Random,
    best_value: f64,
) -> bool {
    let n = state.n;
    let mut targets = Vec::new();
    let mut best: Option<(f64, Move)> = None;
    let mut work = 0;
    let f_now = state.f;
    let mut consider = |state: &State<'_>, mv: Move, (dv, df): (f64, f64), random: &mut Random| {
        if dv > EPS {
            return;
        }
        let tabu = match mv {
            Move::Relocate(i, b) => state.tabu(i, b),
            Move::Swap(i, j) => state.tabu(i, state.assign[j]) || state.tabu(j, state.assign[i]),
        };
        if tabu && f_now + df >= best_value - EPS {
            return;
        }
        if best.is_none_or(|(b, _)| df < b - EPS || ((df - b).abs() <= EPS && random.below(2) == 0))
        {
            best = Some((df, mv));
        }
    };
    for _ in 0..16 {
        let i = random.below(n);
        state.targets(i, 16, random, &mut targets);
        for &b in &targets {
            work += 1 + state.dims as u64;
            if let Some(score) = state.relocate_delta(i, b) {
                consider(state, Move::Relocate(i, b), score, random);
            }
        }
        if state.assign[i] != UNASSIGNED {
            for _ in 0..4 {
                let j = random.below(n);
                work += 2 + state.dims as u64;
                if let Some(score) = state.swap_delta(i, j) {
                    consider(state, Move::Swap(i, j), score, random);
                }
            }
        }
    }
    budget.tick(work);
    let tenure = 5 + random.below(10) as u64;
    match best {
        Some((df, mv)) => {
            state.apply(mv, tenure);
            if df < -EPS {
                walk.stall = 0;
            } else {
                walk.stall += 1;
            }
            true
        }
        None => {
            walk.stall += 1;
            false
        }
    }
}

/// Empty the least-filled bin into the cheapest feasible bins; keep it only
/// if the result is feasible and strictly better.
fn close_bin(
    state: &mut State<'_>,
    random: &mut Random,
    budget: &mut Budget<'_>,
    diagnostics: &mut AssignmentDiagnostics,
) -> bool {
    let model = state.model;
    let candidates: Vec<usize> = (0..state.m).filter(|&b| state.count[b] > 0).collect();
    if candidates.len() <= model.data.min_open || candidates.is_empty() {
        return false;
    }
    let b = if random.below(2) == 0 {
        *candidates
            .iter()
            .min_by_key(|&&b| state.count[b])
            .expect("open bin")
    } else {
        candidates[random.below(candidates.len())]
    };
    let before = state.f;
    let moved: Vec<usize> = state.members[b].clone();
    let mut done: Vec<(usize, u32)> = Vec::new();
    state.closed[b] = true;
    let mut targets = Vec::new();
    let mut ok = true;
    for &i in &moved {
        state.targets(i, 32, random, &mut targets);
        budget.tick(targets.len() as u64 + 1);
        let mut best: Option<(f64, u32)> = None;
        for &t in &targets {
            if let Some((dv, df)) = state.relocate_delta(i, t) {
                if dv <= EPS && best.is_none_or(|(c, _)| df < c) {
                    best = Some((df, t));
                }
            }
        }
        match best {
            Some((_, t)) => {
                done.push((i, b as u32));
                state.relocate(i, t, 0);
            }
            None => {
                ok = false;
                break;
            }
        }
    }
    state.closed[b] = false;
    if ok && state.feasible() && state.f < before - EPS {
        diagnostics.closed_bins += 1;
        return true;
    }
    for &(i, from) in done.iter().rev() {
        state.relocate(i, from, 0);
    }
    false
}

fn restore(state: &mut State<'_>, best: &[u32]) {
    state.assign.copy_from_slice(best);
    state.recompute();
}

fn perturb(
    state: &mut State<'_>,
    best: &[u32],
    walk: &mut Walk,
    random: &mut Random,
    diagnostics: &mut AssignmentDiagnostics,
) {
    diagnostics.perturbations += 1;
    restore(state, best);
    let mut targets = Vec::new();
    for _ in 0..walk.perturb {
        let i = random.below(state.n);
        state.targets(i, 8, random, &mut targets);
        if targets.is_empty() {
            continue;
        }
        let b = targets[random.below(targets.len())];
        if state.relocate_delta(i, b).is_some() {
            state.relocate(i, b, 8);
        }
    }
    walk.perturb = (walk.perturb + 1).min((state.n / 10).max(3));
    walk.stall = 0;
}

/// Lower bound on the number of bins for bin-count objectives.
fn count_lower_bound(model: &AssignmentModel) -> usize {
    let dims = model.data.dimensions;
    let mut bound = 1usize;
    for k in 0..dims {
        let cap = (0..model.m)
            .map(|b| model.data.capacity[b * dims + k])
            .fold(0.0_f64, f64::max);
        if cap.is_finite() && cap > 0.0 {
            let total: f64 = (0..model.n).map(|i| model.weight(i)[k]).sum();
            bound = bound.max((total / cap - 1e-9).ceil() as usize);
        }
    }
    // A greedy clique in the conflict graph needs one bin per member.
    if !model.data.conflicts.is_empty() {
        let mut order: Vec<usize> = (0..model.n).collect();
        order.sort_unstable_by_key(|&i| std::cmp::Reverse(model.conflicts(i).len()));
        for &start in order.iter().take(32) {
            let mut clique = vec![start];
            for &v in model.conflicts(start) {
                if clique
                    .iter()
                    .all(|&u| model.conflicts(u).binary_search(&v).is_ok())
                {
                    clique.push(v);
                }
            }
            bound = bound.max(clique.len());
        }
    }
    bound.max(model.data.min_open)
}

pub(super) fn run(
    model: &AssignmentModel,
    initial: Option<Vec<u32>>,
    budget: &mut Budget<'_>,
    random: &mut Random,
    incumbent: &mut Incumbent<'_>,
    diagnostics: &mut AssignmentDiagnostics,
) {
    let n = model.n;
    let count_mode = model.count_mode();
    let seeded = initial.is_some();
    let mut state = State::new(model, initial.unwrap_or_else(|| vec![UNASSIGNED; n]));
    if !seeded || !state.missing.is_empty() {
        construct(&mut state, budget, random, count_mode);
    }
    let lower = count_mode.then(|| count_lower_bound(model));
    if let Some(lower) = lower {
        diagnostics.lower_bound =
            Some(lower as f64 * model.data.open_cost.first().copied().unwrap_or(1.0));
    }
    let mut best: Option<Vec<u32>> = incumbent.assign.clone();
    let mut walk = Walk {
        stall: 0,
        perturb: 2,
    };
    let stall_limit = 200 + (n as u64).min(5000) / 2;
    let mut infeasible_steps: u64 = 0;
    let fail_limit = 20_000 + 50 * n as u64;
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
            if state.f < incumbent.value - EPS || incumbent.assign.is_none() {
                if incumbent.offer(&state.assign, "search", budget, diagnostics) {
                    best = Some(state.assign.clone());
                    walk.perturb = 2;
                } else if state.recompute() {
                    diagnostics.drift_corrections += 1;
                }
            }
            if count_mode {
                if lower.is_some_and(|lb| state.open <= lb) {
                    budget.stop(AssignmentStopReason::Proved);
                    break;
                }
                // Fix the open bins, close the emptiest one and redistribute.
                let open: Vec<usize> = (0..state.m).filter(|&b| state.count[b] > 0).collect();
                let b = *open
                    .iter()
                    .min_by_key(|&&b| (state.count[b], b))
                    .expect("an open bin");
                for c in 0..state.m {
                    state.closed[c] = state.count[c] == 0 || c == b;
                }
                diagnostics.closed_bins += 1;
                let items = state.members[b].clone();
                let mut targets = Vec::new();
                for i in items {
                    state.targets(i, 64, random, &mut targets);
                    let mut choice: Option<((f64, f64), u32)> = None;
                    for &t in &targets {
                        if let Some(score) = state.relocate_delta(i, t) {
                            if choice.is_none_or(|(s, _)| better(score, s)) {
                                choice = Some((score, t));
                            }
                        }
                    }
                    if let Some((_, t)) = choice {
                        state.relocate(i, t, 0);
                    }
                }
                continue;
            }
            let moved = improvement_step(&mut state, &mut walk, budget, random, incumbent.value);
            if walk.stall > 0 && walk.stall % 64 == 0 && model.open_cost.iter().any(|&c| c > 0.0) {
                close_bin(&mut state, random, budget, diagnostics);
            }
            if !moved || walk.stall >= stall_limit {
                if let Some(best) = &best {
                    perturb(&mut state, best, &mut walk, random, diagnostics);
                } else {
                    walk.stall = 0;
                }
            }
        } else {
            infeasible_steps += 1;
            if !feasibility_step(&mut state, budget, random, incumbent.value, diagnostics) {
                break;
            }
            if infeasible_steps > fail_limit {
                infeasible_steps = 0;
                if let Some(best) = &best {
                    if count_mode {
                        // Retry the same bin count with a different bin closed.
                        restore(&mut state, best);
                        let open: Vec<usize> =
                            (0..state.m).filter(|&b| state.count[b] > 0).collect();
                        let b = open[random.below(open.len())];
                        for c in 0..state.m {
                            state.closed[c] = state.count[c] == 0 || c == b;
                        }
                        let items = state.members[b].clone();
                        let mut targets = Vec::new();
                        for i in items {
                            state.targets(i, 64, random, &mut targets);
                            if let Some(&t) = targets.iter().min_by(|&&x, &&y| {
                                let a = state.relocate_delta(i, x).map_or(f64::INFINITY, |s| s.0);
                                let c = state.relocate_delta(i, y).map_or(f64::INFINITY, |s| s.0);
                                a.total_cmp(&c)
                            }) {
                                if state.relocate_delta(i, t).is_some() {
                                    state.relocate(i, t, 0);
                                }
                            }
                        }
                        diagnostics.perturbations += 1;
                    } else {
                        perturb(&mut state, best, &mut walk, random, diagnostics);
                    }
                }
            }
        }
    }
}
