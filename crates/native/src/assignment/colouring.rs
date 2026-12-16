//! DSATUR construction and TabuCol for pure conflict graphs.

use std::collections::VecDeque;

use super::{
    AssignmentDiagnostics, AssignmentModel, AssignmentStopReason, Budget, Incumbent, Random,
    UNASSIGNED,
};

const EXACT_VERTICES: usize = 20;

const CLIQUE_STARTS: usize = 32;

fn degree_key(model: &AssignmentModel, v: usize) -> (std::cmp::Reverse<usize>, usize) {
    (std::cmp::Reverse(model.conflicts(v).len()), v)
}

fn clique_from(model: &AssignmentModel, start: usize, budget: &mut Budget<'_>) -> Option<usize> {
    let mut size = 1;
    let mut candidates = model.conflicts(start).to_vec();
    candidates.sort_unstable_by_key(|&v| degree_key(model, v));
    while let Some((&v, remaining)) = candidates.split_first() {
        if !budget.tick(1 + remaining.len() as u64) {
            return None;
        }
        size += 1;
        candidates = remaining
            .iter()
            .copied()
            .filter(|&u| model.conflicts(v).binary_search(&u).is_ok())
            .collect();
    }
    Some(size)
}

fn greedy_clique(model: &AssignmentModel, budget: &mut Budget<'_>) -> Option<usize> {
    let mut starts: Vec<_> = (0..model.n).collect();
    let key = |&v: &usize| degree_key(model, v);
    if starts.len() > CLIQUE_STARTS {
        starts.select_nth_unstable_by_key(CLIQUE_STARTS, key);
        starts.truncate(CLIQUE_STARTS);
    }
    starts.sort_unstable_by_key(key);
    let mut best = 1;
    for start in starts {
        best = best.max(clique_from(model, start, budget)?);
    }
    Some(best)
}

fn dsatur(model: &AssignmentModel, budget: &mut Budget<'_>) -> Option<Vec<u32>> {
    let n = model.n;
    let words = n.div_ceil(64);
    let mut seen = vec![0u64; n * words];
    let mut saturation = vec![0usize; n];
    let mut remaining: Vec<_> = (0..n).map(|v| model.conflicts(v).len()).collect();
    let mut colour = vec![UNASSIGNED; n];
    for _ in 0..n {
        let v = (0..n)
            .filter(|&v| colour[v] == UNASSIGNED)
            .max_by_key(|&v| (saturation[v], remaining[v], std::cmp::Reverse(v)))?;
        if !budget.tick(1 + n as u64 + model.conflicts(v).len() as u64) {
            return None;
        }
        let (word, bits) = seen[v * words..(v + 1) * words]
            .iter()
            .enumerate()
            .find(|&(_, &bits)| bits != u64::MAX)?;
        let c = word * 64 + bits.trailing_ones() as usize;
        colour[v] = c as u32;
        for &u in model.conflicts(v) {
            if colour[u] == UNASSIGNED {
                remaining[u] -= 1;
                let flags = &mut seen[u * words + c / 64];
                let bit = 1 << (c % 64);
                saturation[u] += usize::from(*flags & bit == 0);
                *flags |= bit;
            }
        }
    }
    Some(colour)
}

/// Peel vertices with fewer than `lower` neighbours. Each can be put back
/// with one of the original colours. Only the remaining core needs ordering.
fn sparse_greedy(
    model: &AssignmentModel,
    lower: usize,
    budget: &mut Budget<'_>,
    clique_starts: &mut VecDeque<usize>,
) -> Option<Vec<u32>> {
    let n = model.n;
    let mut degree: Vec<_> = (0..n).map(|v| model.conflicts(v).len()).collect();
    let mut removed: Vec<_> = (0..n).filter(|&v| degree[v] < lower).collect();
    let mut front = 0;
    while front < removed.len() {
        let v = removed[front];
        front += 1;
        if !budget.tick(1 + model.conflicts(v).len() as u64) {
            return None;
        }
        for &u in model.conflicts(v) {
            if degree[u] >= lower {
                degree[u] -= 1;
                if degree[u] < lower {
                    removed.push(u);
                }
            }
        }
    }
    let mut core: Vec<_> = (0..n).filter(|&v| degree[v] >= lower).collect();
    core.sort_unstable_by_key(|&v| (std::cmp::Reverse(degree[v]), v));
    let mut stamp = vec![usize::MAX; n];
    let mut colour = vec![UNASSIGNED; n];
    let mut used = 0;
    for v in core.into_iter().chain(removed.into_iter().rev()) {
        if !budget.tick(1 + model.conflicts(v).len() as u64) {
            return None;
        }
        for &u in model.conflicts(v) {
            let c = colour[u];
            if c != UNASSIGNED {
                stamp[c as usize] = v;
            }
        }
        // At most degree(v) colours can be forbidden here.
        let c = (0..=model.conflicts(v).len()).find(|&c| stamp[c] != v)?;
        colour[v] = c as u32;
        if c == used {
            used += 1;
            if clique_starts.len() == CLIQUE_STARTS {
                clique_starts.pop_front();
            }
            clique_starts.push_back(v);
        }
    }
    Some(colour)
}

fn colour_count(colour: &[u32]) -> usize {
    colour.iter().copied().max().map_or(0, |c| c as usize + 1)
}

/// Symmetry-broken DSATUR enumeration for the tiny exact path.
fn exact(
    neighbours: &[u32],
    classes: &mut [u32],
    uncoloured: u32,
    used: usize,
    k: usize,
    budget: &mut Budget<'_>,
) -> Option<bool> {
    if uncoloured == 0 {
        return Some(true);
    }
    if !budget.tick(1) {
        return None;
    }
    let (v, _) = neighbours
        .iter()
        .enumerate()
        .filter(|&(v, _)| uncoloured & (1 << v) != 0)
        .max_by_key(|&(_, &adj)| {
            let saturated = classes[..used].iter().filter(|&&c| c & adj != 0).count();
            (saturated, (adj & uncoloured).count_ones())
        })?;
    for c in 0..k.min(used + 1) {
        if classes[c] & neighbours[v] != 0 {
            continue;
        }
        classes[c] |= 1 << v;
        if exact(
            neighbours,
            classes,
            uncoloured ^ (1 << v),
            used.max(c + 1),
            k,
            budget,
        )? {
            return Some(true);
        }
        classes[c] ^= 1 << v;
    }
    Some(false)
}

fn compress(model: &AssignmentModel, colour: &[u32], k: usize, random: &mut Random) -> Vec<u32> {
    let mut count = vec![0; k + 1];
    for &c in colour {
        count[c as usize] += 1;
    }
    let removed = (0..=k).min_by_key(|&c| (count[c], c)).unwrap();
    let mut reduced: Vec<_> = colour
        .iter()
        .map(|&c| {
            if c as usize == removed {
                UNASSIGNED
            } else {
                c - u32::from(c as usize > removed)
            }
        })
        .collect();
    let mut frequency = vec![0u32; k];
    for v in 0..model.n {
        if reduced[v] != UNASSIGNED {
            continue;
        }
        frequency.fill(0);
        for &u in model.conflicts(v) {
            let c = reduced[u];
            if c != UNASSIGNED {
                frequency[c as usize] += 1;
            }
        }
        let offset = random.below(k);
        let c = (offset..k)
            .chain(0..offset)
            .min_by_key(|&c| frequency[c])
            .unwrap();
        reduced[v] = c as u32;
    }
    reduced
}

struct Tabu {
    colour: Vec<u32>,
    counts: Vec<u32>,
    until: Vec<u32>,
    active: Vec<usize>,
    position: Vec<usize>,
    conflicts: u64,
    round: u32,
    k: usize,
}

impl Tabu {
    fn new(model: &AssignmentModel, colour: Vec<u32>, k: usize) -> Self {
        let mut state = Self {
            colour,
            counts: vec![0; model.n * k],
            until: vec![0; model.n * k],
            active: Vec::new(),
            position: vec![usize::MAX; model.n],
            conflicts: 0,
            round: 0,
            k,
        };
        for v in 0..model.n {
            for &u in model.conflicts(v) {
                state.counts[v * k + state.colour[u] as usize] += 1;
            }
            state.conflicts += u64::from(state.counts[v * k + state.colour[v] as usize]);
            state.sync(v);
        }
        state.conflicts /= 2;
        state
    }

    fn sync(&mut self, v: usize) {
        let slot = self.position[v];
        let conflicted = self.counts[v * self.k + self.colour[v] as usize] != 0;
        if conflicted && slot == usize::MAX {
            self.position[v] = self.active.len();
            self.active.push(v);
        } else if !conflicted && slot != usize::MAX {
            self.active.swap_remove(slot);
            if slot < self.active.len() {
                self.position[self.active[slot]] = slot;
            }
            self.position[v] = usize::MAX;
        }
    }

    fn step(&mut self, model: &AssignmentModel, best: u64, random: &mut Random) {
        self.round += 1;
        let k = self.k;
        let mut allowed = None;
        let mut forced = None;
        let first = random.below(self.active.len());
        let offset = random.below(k);
        for &v in self.active[first..].iter().chain(&self.active[..first]) {
            let old = self.colour[v] as usize;
            let counts = &self.counts[v * k..(v + 1) * k];
            let tabu = &self.until[v * k..(v + 1) * k];
            let base = self.conflicts - u64::from(counts[old]);
            for c in (offset..k).chain(0..offset) {
                if c == old {
                    continue;
                }
                let value = base + u64::from(counts[c]);
                if tabu[c] <= self.round || value < best {
                    if allowed.is_none_or(|(score, _, _)| value < score) {
                        allowed = Some((value, v, c));
                    }
                } else if allowed.is_none() && forced.is_none_or(|(score, _, _)| value < score) {
                    forced = Some((value, v, c));
                }
            }
        }
        let (value, v, c) = allowed.or(forced).expect("at least two colours");
        let old = self.colour[v] as usize;
        let tenure = 1 + random.below(10) + self.active.len() * 3 / 5;
        self.until[v * k + old] = self.round + tenure as u32;
        self.conflicts = value;
        self.colour[v] = c as u32;
        self.sync(v);
        for &u in model.conflicts(v) {
            self.counts[u * k + old] -= 1;
            self.counts[u * k + c] += 1;
            self.sync(u);
        }
    }
}

fn tabu(
    model: &AssignmentModel,
    colour: Vec<u32>,
    k: usize,
    rounds: u32,
    budget: &mut Budget<'_>,
    random: &mut Random,
    diagnostics: &mut AssignmentDiagnostics,
) -> (u64, Vec<u32>) {
    if !budget.tick((model.conf_adj.len() / 64 + model.n) as u64) {
        return (u64::MAX, colour);
    }
    let mut state = Tabu::new(model, colour, k);
    let mut best = (state.conflicts, state.colour.clone());
    for _ in 0..rounds {
        if best.0 == 0 || !budget.tick(1 + (state.active.len() * k / 64) as u64) {
            break;
        }
        diagnostics.iterations += 1;
        state.step(model, best.0, random);
        if state.conflicts < best.0 {
            best.0 = state.conflicts;
            best.1.copy_from_slice(&state.colour);
        }
    }
    best
}

/// Greedy partition crossover: alternate parents and take the largest
/// remaining colour class. Randomly fill slots left over after k classes.
fn crossover(parents: &[Vec<u32>], k: usize, random: &mut Random) -> Vec<u32> {
    let groups = |parent: &[u32]| {
        let mut groups = vec![Vec::new(); k];
        for (v, &c) in parent.iter().enumerate() {
            groups[c as usize].push(v);
        }
        groups
    };
    let groups = [groups(&parents[0]), groups(&parents[1])];
    let counts = |groups: &[Vec<usize>]| groups.iter().map(Vec::len).collect::<Vec<_>>();
    let mut counts = [counts(&groups[0]), counts(&groups[1])];
    let mut child = vec![UNASSIGNED; parents[0].len()];
    for c in 0..k {
        let p = c % 2;
        let class = (0..k).max_by_key(|&i| counts[p][i]).unwrap();
        for &v in &groups[p][class] {
            if child[v] == UNASSIGNED {
                child[v] = c as u32;
                counts[p][class] -= 1;
                counts[1 - p][parents[1 - p][v] as usize] -= 1;
            }
        }
    }
    for colour in &mut child {
        if *colour == UNASSIGNED {
            *colour = random.below(k) as u32;
        }
    }
    child
}

fn improve(
    model: &AssignmentModel,
    colour: &[u32],
    k: usize,
    memetic: bool,
    budget: &mut Budget<'_>,
    random: &mut Random,
    diagnostics: &mut AssignmentDiagnostics,
) -> Option<Vec<u32>> {
    if k < 2 || model.n.saturating_mul(k) > 16_000_000 {
        return None;
    }
    let mut parents = Vec::new();
    let mut generation = 0;
    loop {
        let seed = if parents.len() == 2 {
            crossover(&parents, k, random)
        } else {
            compress(model, colour, k, random)
        };
        let rounds = if parents.len() == 2 { 8_000 } else { 20_000 };
        let (conflicts, best) = tabu(model, seed, k, rounds, budget, random, diagnostics);
        if conflicts == 0 {
            return Some(best);
        }
        if budget.stopped().is_some() {
            return None;
        }
        if memetic {
            if parents.len() < 2 {
                parents.push(best);
            } else {
                // The next child replaces the older parent.
                parents[generation % 2] = best;
                generation += 1;
            }
        }
        diagnostics.perturbations += 1;
    }
}

pub(super) fn run(
    model: &AssignmentModel,
    memetic: bool,
    budget: &mut Budget<'_>,
    random: &mut Random,
    incumbent: &mut Incumbent<'_>,
    diagnostics: &mut AssignmentDiagnostics,
) {
    if budget.limits.cancellation.is_cancelled() {
        budget.stop(AssignmentStopReason::Cancelled);
        return;
    }
    if budget.limits.time_limit_seconds == Some(0.0) {
        budget.stop(AssignmentStopReason::TimeLimit);
        return;
    }
    let Some(mut lower) = greedy_clique(model, budget) else {
        return;
    };
    diagnostics.lower_bound = Some(lower as f64);
    let mut clique_starts = VecDeque::new();
    let (initial, source) = if model.n > 8192 {
        (
            sparse_greedy(model, lower, budget, &mut clique_starts),
            "sparse_greedy",
        )
    } else {
        (dsatur(model, budget), "dsatur")
    };
    let Some(mut colour) = initial else {
        return;
    };
    if colour_count(&colour) <= model.m {
        incumbent.offer(&colour, source, budget, diagnostics);
    }
    // Vertices opening the highest colours have neighbours in many colour
    // classes. Test actual cliques from those vertices before trying TabuCol.
    for start in clique_starts.into_iter().rev() {
        if incumbent.assign.is_none() || lower as f64 == incumbent.objective {
            break;
        }
        let degree = model.conflicts(start).len();
        if degree < lower {
            continue;
        }
        if !budget.tick(1 + degree as u64) {
            break;
        }
        let Some(size) = clique_from(model, start, budget) else {
            break;
        };
        if size > lower {
            lower = size;
            diagnostics.lower_bound = Some(lower as f64);
            if lower as f64 == incumbent.objective {
                budget.stop(AssignmentStopReason::Proved);
                return;
            }
        }
    }
    if let Some(start) = &incumbent.assign {
        let mut map = vec![UNASSIGNED; model.m];
        let mut next = 0;
        let compact: Vec<_> = start
            .iter()
            .map(|&c| {
                let label = &mut map[c as usize];
                if *label == UNASSIGNED {
                    *label = next;
                    next += 1;
                }
                *label
            })
            .collect();
        if next as usize <= colour_count(&colour) {
            colour = compact;
        }
    }
    while colour_count(&colour) > lower && budget.stopped().is_none() {
        let k = colour_count(&colour) - 1;
        let improved = if model.n <= EXACT_VERTICES {
            let neighbours: Vec<u32> = (0..model.n)
                .map(|v| {
                    model
                        .conflicts(v)
                        .iter()
                        .fold(0, |mask, &u| mask | (1 << u))
                })
                .collect();
            let mut classes = vec![0; k];
            match exact(&neighbours, &mut classes, (1 << model.n) - 1, 0, k, budget) {
                Some(true) => {
                    for (c, mask) in classes.into_iter().enumerate() {
                        for (v, assigned) in colour.iter_mut().enumerate() {
                            if mask & (1 << v) != 0 {
                                *assigned = c as u32;
                            }
                        }
                    }
                    Some(colour.clone())
                }
                Some(false) => {
                    lower = k + 1;
                    diagnostics.lower_bound = Some(lower as f64);
                    None
                }
                None => None,
            }
        } else {
            improve(model, &colour, k, memetic, budget, random, diagnostics)
        };
        let Some(improved) = improved else { break };
        colour = improved;
        if colour_count(&colour) <= model.m {
            incumbent.offer(&colour, "colouring_search", budget, diagnostics);
        }
    }
    if incumbent.assign.is_some() && incumbent.objective == lower as f64 {
        budget.stop(AssignmentStopReason::Proved);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::assignment::{
        AssignmentData, AssignmentLimits, AssignmentMode, solve_assignment_with_mode,
    };

    fn data(n: usize, m: usize, conflicts: Vec<(usize, usize)>) -> AssignmentData {
        AssignmentData {
            model_id: "colouring-test".into(),
            item_ids: (0..n as u64).collect(),
            bin_ids: (0..m as u64).collect(),
            open_cost: vec![1.0; m],
            max_open: m,
            conflicts,
            ..AssignmentData::default()
        }
    }

    #[test]
    fn exact_colouring_raises_the_clique_bound_on_an_odd_cycle() {
        let n = 7;
        let edges: Vec<_> = (0..n).map(|v| (v, (v + 1) % n)).collect();
        let model = AssignmentModel::new(data(n, n, edges.clone())).unwrap();
        for mode in [AssignmentMode::Colouring, AssignmentMode::ColouringTabu] {
            let result =
                solve_assignment_with_mode(&model, None, &AssignmentLimits::default(), 1, mode)
                    .unwrap();
            assert_eq!(result.stop_reason, AssignmentStopReason::Proved);
            assert_eq!(result.objective, Some(3.0));
            assert_eq!(result.diagnostics.lower_bound, Some(3.0));
            let assignment = result.assignment.unwrap();
            assert!(assignment.iter().all(Option::is_some));
            assert!(edges.iter().all(|&(u, v)| assignment[u] != assignment[v]));
        }
    }

    #[test]
    fn colouring_work_limit_retains_a_checked_incumbent() {
        let n = 7;
        let model =
            AssignmentModel::new(data(n, n, (0..n).map(|v| (v, (v + 1) % n)).collect())).unwrap();
        let limits = AssignmentLimits {
            // Clique scans and DSATUR cost 84 units, leaving only four exact-search nodes.
            max_work: 89,
            time_limit_seconds: None,
            ..AssignmentLimits::default()
        };
        let result =
            solve_assignment_with_mode(&model, None, &limits, 1, AssignmentMode::Colouring)
                .unwrap();
        assert_eq!(result.stop_reason, AssignmentStopReason::WorkLimit);
        assert_eq!(result.objective, Some(3.0));
        assert_eq!(result.diagnostics.lower_bound, Some(2.0));
    }

    #[test]
    fn sparse_colouring_restores_a_path_attached_to_a_clique() {
        let n = 8193;
        let mut edges = vec![(0, 1), (1, 2), (2, 0)];
        edges.extend((3..n).map(|v| (v - 1, v)));
        let model = AssignmentModel::new(data(n, n, edges.clone())).unwrap();
        let result = solve_assignment_with_mode(
            &model,
            None,
            &AssignmentLimits::default(),
            1,
            AssignmentMode::Auto,
        )
        .unwrap();
        assert_eq!(result.stop_reason, AssignmentStopReason::Proved);
        assert_eq!(result.objective, Some(3.0));
        let assignment = result.assignment.unwrap();
        assert!(assignment.iter().all(Option::is_some));
        assert!(edges.iter().all(|&(u, v)| assignment[u] != assignment[v]));
    }

    #[test]
    fn tabu_moves_keep_conflict_counts_and_active_vertices_consistent() {
        let n = 7;
        let edges: Vec<_> = (0..n).map(|v| (v, (v + 1) % n)).collect();
        let model = AssignmentModel::new(data(n, n, edges.clone())).unwrap();
        let mut state = Tabu::new(&model, vec![0; n], 2);
        let mut random = Random::new(1);
        let mut best = state.conflicts;
        for _ in 0..32 {
            state.step(&model, best, &mut random);
            best = best.min(state.conflicts);
            let mut conflicts = 0;
            let mut active = vec![false; n];
            for &(u, v) in &edges {
                if state.colour[u] == state.colour[v] {
                    conflicts += 1;
                    active[u] = true;
                    active[v] = true;
                }
            }
            assert_eq!(state.conflicts, conflicts);
            for (v, conflicted) in active.into_iter().enumerate() {
                if conflicted {
                    assert_eq!(state.active[state.position[v]], v);
                } else {
                    assert_eq!(state.position[v], usize::MAX);
                }
            }
            assert_eq!(
                state.active.len(),
                state.position.iter().filter(|&&p| p != usize::MAX).count()
            );
        }
        assert_eq!(best, 1);
    }

    #[test]
    fn colouring_reports_the_failed_requirement() {
        let base = data(2, 2, vec![(0, 1)]);
        let mut maximize = base.clone();
        maximize.maximize = true;
        let mut optional = base.clone();
        optional.optional = vec![true, false];
        let mut eligibility = base.clone();
        eligibility.item_ptr = vec![0, 1, 2];
        eligibility.pair_bin = vec![0, 1];
        eligibility.pair_cost = vec![0.0, 0.0];
        let mut costs = base;
        costs.open_cost = vec![2.0; 2];

        for (input, expected) in [
            (maximize, "minimize the number of colours"),
            (optional, "every vertex must be mandatory"),
            (eligibility, "every vertex can take every colour"),
            (costs, "opening cost of one for every colour"),
        ] {
            let model = AssignmentModel::new(input).unwrap();
            let error = solve_assignment_with_mode(
                &model,
                None,
                &AssignmentLimits::default(),
                1,
                AssignmentMode::Colouring,
            )
            .unwrap_err();
            assert!(error.to_string().contains(expected), "{error}");
        }
    }
}
