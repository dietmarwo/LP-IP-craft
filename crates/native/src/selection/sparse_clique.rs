//! Degeneracy-ordered maximum clique over sorted adjacency lists.

use super::{
    Budget, Incumbent, Random, SelectionDiagnostics, SelectionModel, SelectionStopReason, clique,
};

fn offer(
    model: &SelectionModel,
    members: &[usize],
    source: &'static str,
    budget: &Budget<'_>,
    incumbent: &mut Incumbent<'_>,
    diagnostics: &mut SelectionDiagnostics,
) {
    let mut x = vec![false; model.n()];
    for &v in members {
        x[v] = true;
    }
    incumbent.offer(&x, source, budget, diagnostics);
}

fn weight(model: &SelectionModel, vertices: &[usize]) -> f64 {
    vertices.iter().map(|&v| model.data.costs[v]).sum()
}

/// Greedily extend a feasible base by weight and degree.
fn extend(
    model: &SelectionModel,
    clique: &mut Vec<usize>,
    mut candidates: Vec<usize>,
    budget: &mut Budget<'_>,
) {
    candidates.sort_unstable_by(|&a, &b| {
        model.data.costs[b]
            .total_cmp(&model.data.costs[a])
            .then_with(|| model.conflicts(b).len().cmp(&model.conflicts(a).len()))
            .then(a.cmp(&b))
    });
    for v in candidates {
        if !budget.tick(1 + clique.len() as u64) {
            return;
        }
        if clique.iter().all(|&u| model.adjacent_conflict(u, v)) {
            clique.push(v);
        }
    }
}

pub(super) fn solve(
    model: &SelectionModel,
    initial: &[bool],
    seeded: bool,
    budget: &mut Budget<'_>,
    random: &mut Random,
    incumbent: &mut Incumbent<'_>,
    diagnostics: &mut SelectionDiagnostics,
) -> (bool, Option<f64>) {
    if budget.limits.cancellation.is_cancelled() {
        budget.stop(SelectionStopReason::Cancelled);
        return (false, None);
    }
    if budget.limits.time_limit_seconds == Some(0.0) {
        budget.stop(SelectionStopReason::TimeLimit);
        return (false, None);
    }
    if !budget.tick(1) {
        return (false, None);
    }
    let n = model.n();
    let forced: Vec<_> = (0..n).filter(|&v| model.fixed(v) == Some(true)).collect();
    let mut active: Vec<_> = (0..n).map(|v| model.fixed(v).is_none()).collect();
    if !forced.is_empty() {
        let mut hits = vec![0; n];
        for &v in &forced {
            if !budget.tick(1 + model.conflicts(v).len() as u64) {
                return (false, None);
            }
            for &u in model.conflicts(v) {
                hits[u] += 1;
            }
        }
        if forced.iter().any(|&v| hits[v] + 1 != forced.len()) {
            return (false, None);
        }
        for v in 0..n {
            active[v] &= hits[v] == forced.len();
        }
    }
    if incumbent.x.is_none() {
        offer(
            model,
            &forced,
            "clique_greedy",
            budget,
            incumbent,
            diagnostics,
        );
    }
    let mut seed = forced.clone();
    if seeded {
        extend(
            model,
            &mut seed,
            (0..n).filter(|&v| active[v] && initial[v]).collect(),
            budget,
        );
    }
    if !model.data.quadratic.is_empty() {
        let candidates: Vec<_> = (0..n).filter(|&v| active[v]).collect();
        local_search(
            model,
            &seed,
            &candidates,
            true,
            budget,
            random,
            incumbent,
            diagnostics,
        );
        return (false, None);
    }
    let Some((order, core)) =
        crate::graph::core_order(&model.conf_ptr, &model.conf_adj, &active, |work| {
            budget.tick(work)
        })
    else {
        return (false, None);
    };
    let mut starts = order.clone();
    let key = |&v: &usize| (core[v], model.conflicts(v).len(), std::cmp::Reverse(v));
    if starts.len() > 32 {
        let split = starts.len() - 32;
        starts.select_nth_unstable_by_key(split, key);
        starts.drain(..split);
    }
    for &v in &starts {
        let mut candidate = forced.clone();
        candidate.push(v);
        extend(
            model,
            &mut candidate,
            model
                .conflicts(v)
                .iter()
                .copied()
                .filter(|&u| active[u])
                .collect(),
            budget,
        );
        if weight(model, &candidate) > incumbent.objective {
            seed = candidate;
            offer(
                model,
                &seed,
                "clique_greedy",
                budget,
                incumbent,
                diagnostics,
            );
        }
        if budget.stopped().is_some() {
            return (false, None);
        }
    }
    // Improve the greedy clique using a bounded set of seed neighbourhood
    // candidates on large graphs. Exact search still considers every root.
    let candidates: Vec<_> = if n <= 2_000 {
        (0..n).filter(|&v| active[v]).collect()
    } else {
        let mut seen = vec![false; n];
        starts
            .into_iter()
            .chain(
                seed.iter()
                    .flat_map(|&v| model.conflicts(v).iter().copied()),
            )
            .filter(|&v| active[v] && !std::mem::replace(&mut seen[v], true))
            .take(4_096)
            .collect()
    };
    local_search(
        model,
        &seed,
        &candidates,
        false,
        budget,
        random,
        incumbent,
        diagnostics,
    );
    if !budget.limits.clique_exact || budget.stopped().is_some() {
        return (false, None);
    }
    let mut rank = vec![usize::MAX; n];
    for (r, &v) in order.iter().enumerate() {
        rank[v] = r;
    }
    let forced_weight = weight(model, &forced);
    let unit = model.data.costs.iter().all(|&w| w == 1.0);
    // Only add integral weights without a guard when the sum fits exactly.
    let exact_sum = model.integral && model.data.costs.iter().sum::<f64>() <= (1u64 << 52) as f64;
    let mut later = Vec::new();
    for &v in &order {
        if !budget.tick(1) {
            return (false, None);
        }
        if unit && forced_weight + (core[v] + 1) as f64 <= incumbent.objective {
            continue;
        }
        later.clear();
        later.extend(
            model
                .conflicts(v)
                .iter()
                .copied()
                .filter(|&u| active[u] && rank[u] > rank[v]),
        );
        let base = forced_weight + model.data.costs[v];
        let upper = base
            + if unit {
                later.len() as f64
            } else {
                weight(model, &later)
            };
        if if exact_sum {
            upper <= incumbent.objective
        } else {
            upper < incumbent.objective - 1e-9 * incumbent.objective.abs().max(1.0)
        } {
            continue;
        }
        let (best, complete) = clique::solve_neighbourhood(
            model,
            &later,
            base,
            incumbent.objective,
            exact_sum,
            budget,
            &mut diagnostics.clique_nodes,
        );
        if !best.is_empty() || base > incumbent.objective {
            let mut candidate = forced.clone();
            candidate.push(v);
            candidate.extend(best);
            offer(
                model,
                &candidate,
                "clique_exact",
                budget,
                incumbent,
                diagnostics,
            );
        }
        if !complete {
            return (false, None);
        }
    }
    (true, Some(incumbent.objective))
}

fn gain(model: &SelectionModel, v: usize, members: &[usize], quadratic: bool) -> f64 {
    let pairs = if quadratic {
        members
            .iter()
            .filter(|&&u| u != v)
            .map(|&u| -model.q(u, v))
            .sum()
    } else {
        0.0
    };
    -model.cost[v] + pairs
}

/// Feasible add, one-blocker swap and drop moves with tabu tenure.
#[allow(clippy::too_many_arguments)]
fn local_search(
    model: &SelectionModel,
    initial: &[usize],
    candidates: &[usize],
    quadratic: bool,
    budget: &mut Budget<'_>,
    random: &mut Random,
    incumbent: &mut Incumbent<'_>,
    diagnostics: &mut SelectionDiagnostics,
) {
    let n = model.n();
    let mut members = initial.to_vec();
    let mut selected = vec![false; n];
    let mut tabu = vec![0; n];
    let mut value = 0.0;
    for (j, &v) in members.iter().enumerate() {
        selected[v] = true;
        value += gain(model, v, &members[..j], quadratic);
    }
    if value > incumbent.objective {
        offer(
            model,
            &members,
            "clique_tabu",
            budget,
            incumbent,
            diagnostics,
        );
    }
    let rounds = if quadratic {
        1000 + 20 * n.min(500)
    } else {
        32
    };
    for round in 1..=rounds {
        if !budget.tick(1 + candidates.len() as u64) {
            return;
        }
        diagnostics.iterations += 1;
        let mut best_move: Option<(f64, Option<usize>, Option<usize>)> = None;
        let mut prefer = |delta: f64, add: Option<usize>, drop: Option<usize>| {
            if best_move.is_none_or(|(d, _, _)| delta > d || (delta == d && random.below(2) == 0)) {
                best_move = Some((delta, add, drop));
            }
        };
        for &v in &members {
            if model.fixed(v).is_none() && tabu[v] <= round {
                prefer(-gain(model, v, &members, quadratic), None, Some(v));
            }
        }
        for &v in candidates {
            if selected[v] {
                continue;
            }
            let mut missing = members
                .iter()
                .copied()
                .filter(|&u| !model.adjacent_conflict(u, v));
            let blocker = missing.next();
            if blocker.is_some_and(|u| model.fixed(u).is_some() || missing.next().is_some()) {
                continue;
            }
            let mut delta = gain(model, v, &members, quadratic);
            if let Some(u) = blocker {
                delta -= gain(model, u, &members, quadratic);
                if quadratic {
                    delta += model.q(u, v);
                }
            }
            if (tabu[v] <= round && blocker.is_none_or(|u| tabu[u] <= round))
                || value + delta > incumbent.objective
            {
                prefer(delta, Some(v), blocker);
            }
        }
        let Some((delta, add, drop)) = best_move else {
            // A small graph can temporarily have every move tabu.
            continue;
        };
        let tenure = 2 + random.below(5);
        if let Some(v) = drop {
            members.retain(|&u| u != v);
            selected[v] = false;
            tabu[v] = round + tenure;
        }
        if let Some(v) = add {
            members.push(v);
            selected[v] = true;
            tabu[v] = round + tenure;
        }
        value += delta;
        if value > incumbent.objective {
            offer(
                model,
                &members,
                "clique_tabu",
                budget,
                incumbent,
                diagnostics,
            );
        }
    }
    if !budget.limits.clique_exact || quadratic {
        budget.stop(SelectionStopReason::WorkLimit);
    }
}
