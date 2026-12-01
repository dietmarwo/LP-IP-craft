//! Cardinality cuts from short chains of bounded stock balances.
//!
//! An eligible balance normalizes to sum(a*x) + incoming - outgoing = rhs,
//! with positive integral a and a separate x <= y link for every flow.
//! Adding consecutive balances cancels interior stocks. Bounds at the ends
//! imply a weighted binary covering constraint; a sorted prefix bounds the
//! capacity of any given number of active binaries.
use crate::{Budget, certified_cuts::Cut};
use lp_ip_craft::{Model, Sense};

const MAX_ENTRIES: usize = 32_768;
const MAX_LENGTH: usize = 32;
const MAX_TERMS: usize = 16;
const MAX_WORK: usize = 200_000;
const MAX_INPUT: f64 = (1u64 << 40) as f64;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum BalanceChainCuts {
    #[default]
    Off,
    Disjoint,
    All,
    Objective,
    Bound,
    Presolved,
}

impl BalanceChainCuts {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::Disjoint => "disjoint",
            Self::All => "all",
            Self::Objective => "objective",
            Self::Bound => "bound",
            Self::Presolved => "presolved",
        }
    }
}

#[derive(Clone, Copy)]
struct Link {
    x: usize,
    y: usize,
    row: usize,
}

struct Balance {
    row: usize,
    sign: i64,
    rhs: i64,
    input: Option<usize>,
    output: usize,
    terms: Vec<(Link, i64)>,
}

#[derive(Debug)]
struct Window {
    first: usize,
    last: usize,
    count: usize,
    demand: i64,
    prefix: i64,
    binary: Vec<usize>,
}

#[derive(Default)]
pub(crate) struct Analysis {
    pub cuts: Vec<Cut>,
    pub balances: usize,
    pub intervals: usize,
    pub work: usize,
    pub disjoint_count: usize,
    pub objective_count: Option<usize>,
    pub derivations: String,
    pub candidate: Option<Vec<f64>>,
    pub attempts: usize,
}

fn integer(v: f64) -> Option<i64> {
    (v.abs() <= MAX_INPUT && v == (v as i64) as f64).then_some(v as i64)
}

fn link(model: &Model, r: usize, terms: [(usize, f64); 2]) -> Option<(usize, Link)> {
    let sign = if model.rows().upper[r] == 0. {
        1.
    } else if model.rows().lower[r] == 0. {
        -1.
    } else {
        return None;
    };
    let (mut a, mut b) = (terms[0], terms[1]);
    if model.kinds()[a.0].is_integral() {
        std::mem::swap(&mut a, &mut b);
    }
    let x = a.0;
    let y = b.0;
    if a.1 != -b.1
        || sign * a.1 <= 0.
        || model.kinds()[x].is_integral()
        || !model.kinds()[y].is_integral()
        || model.variables().lower[x] < 0.
        || model.variables().lower[y] < 0.
        || model.variables().upper[y] > 1.
    {
        return None;
    }
    Some((x, Link { x, y, row: r }))
}

fn balance(
    model: &Model,
    r: usize,
    terms: impl Iterator<Item = (usize, f64)> + Clone,
    links: &[Option<Link>],
) -> Option<Balance> {
    let rhs = model.rows().lower[r];
    if rhs != model.rows().upper[r] {
        return None;
    }
    let rhs = integer(rhs)?;
    let mut flow = Vec::new();
    let mut stock = Vec::with_capacity(2);
    for (j, a) in terms.filter(|&(_, a)| a != 0.) {
        let a = integer(a)?;
        if let Some(link) = links[j] {
            if flow.len() == MAX_TERMS || flow.first().is_some_and(|&(_, b)| (a > 0) != (b > 0)) {
                return None;
            }
            flow.push((link, a));
        } else {
            if stock.len() == 2
                || model.kinds()[j].is_integral()
                || integer(model.variables().lower[j]).is_none()
                || integer(model.variables().upper[j]).is_none()
            {
                return None;
            }
            stock.push((j, a));
        }
    }
    let sign = flow.first()?.1.signum();
    let output = stock.iter().find(|&&(_, a)| sign * a < 0)?.0;
    let scale = stock.first()?.1.abs();
    if stock.iter().any(|&(_, a)| a.abs() != scale)
        || (stock.len() == 2 && stock[0].1 == stock[1].1)
        || rhs % scale != 0
        || flow.iter().any(|&(_, a)| a % scale != 0)
    {
        return None;
    }
    for (_, a) in &mut flow {
        *a = *a * sign / scale;
    }
    let input = stock.iter().find(|&&(_, a)| sign * a > 0).map(|v| v.0);
    Some(Balance {
        row: r,
        sign: sign * scale,
        rhs: rhs * sign / scale,
        input,
        output,
        terms: flow,
    })
}

fn unique(p: &mut [Option<usize>], j: usize, i: usize) {
    p[j] = Some(if p[j].is_none() { i } else { usize::MAX });
}

fn window(
    model: &Model,
    chain: &[&Balance],
    first: usize,
    last: usize,
    rhs: i64,
    flows: &[(usize, i64)],
) -> Option<Window> {
    let incoming = chain[first]
        .input
        .map_or(0, |j| model.variables().upper[j] as i64);
    let outgoing = model.variables().lower[chain[last].output] as i64;
    let demand = rhs + outgoing - incoming;
    if demand <= 0 {
        return None;
    }
    let mut terms = flows.to_vec();
    terms.sort_unstable_by_key(|&(j, _)| j);
    let mut distinct: Vec<(usize, i64)> = Vec::new();
    for (j, a) in terms {
        if let Some(entry) = distinct.last_mut().filter(|entry| entry.0 == j) {
            entry.1 += a;
        } else {
            distinct.push((j, a));
        }
    }
    let mut weights: Vec<_> = distinct.iter().map(|v| v.1).collect();
    weights.sort_unstable_by(|a, b| b.cmp(a));
    let mut prefix = 0;
    for (i, a) in weights.into_iter().enumerate() {
        if prefix + a >= demand {
            return Some(Window {
                first,
                last,
                count: i + 1,
                demand,
                prefix,
                binary: distinct.into_iter().map(|v| v.0).collect(),
            });
        }
        prefix += a;
    }
    // An over-capacity interval implies infeasibility. Leave that conclusion
    // to the regular solver so this pass also respects the start contract.
    None
}

fn select(windows: &[Window], length: usize) -> Vec<usize> {
    let mut best = vec![(0, 0, None); length + 1];
    for end in 1..=length {
        let (count, rows, _) = best[end - 1];
        best[end] = (count, rows, None);
        for (i, w) in windows
            .iter()
            .enumerate()
            .filter(|(_, w)| w.last + 1 == end)
        {
            let (a, b, _) = best[w.first];
            let score = (a + w.count, b + 1);
            if score.0 > best[end].0 || (score.0 == best[end].0 && score.1 < best[end].1) {
                best[end] = (score.0, score.1, Some(i));
            }
        }
    }
    let mut selected = Vec::new();
    let mut end = length;
    while end > 0 {
        if let Some(i) = best[end].2 {
            selected.push(i);
            end = windows[i].first;
        } else {
            end -= 1;
        }
    }
    selected.reverse();
    selected
}

fn trace(model: &Model, chain: &[&Balance], w: &Window) -> String {
    let rows = chain[w.first..=w.last]
        .iter()
        .map(|b| format!("[{},{}]", b.row, b.sign))
        .collect::<Vec<_>>()
        .join(",");
    let links = chain[w.first..=w.last]
        .iter()
        .flat_map(|b| b.terms.iter().map(|(link, _)| link.row))
        .collect::<Vec<_>>();
    let lower = model.variables().lower[chain[w.last].output];
    let upper = chain[w.first]
        .input
        .map_or(0., |j| model.variables().upper[j]);
    format!(
        "{{\"balances\":[{rows}],\"links\":{links:?},\"binary\":{:?},\"demand\":{},\"prefix\":{},\"count\":{},\"incoming_upper\":{upper},\"outgoing_lower\":{lower}}}",
        w.binary, w.demand, w.prefix, w.count,
    )
}

fn chains(columns: usize, balances: &[Balance]) -> Vec<Vec<&Balance>> {
    let mut producer = vec![None; columns];
    let mut consumer = vec![None; columns];
    for (i, b) in balances.iter().enumerate() {
        unique(&mut producer, b.output, i);
        if let Some(j) = b.input {
            unique(&mut consumer, j, i);
        }
    }
    let next = |i: usize| {
        let j = balances[i].output;
        consumer[j].filter(|&v| v != usize::MAX && producer[j] == Some(i))
    };
    let mut predecessor = vec![false; balances.len()];
    for i in 0..balances.len() {
        if let Some(j) = next(i) {
            predecessor[j] = true;
        }
    }
    let heads = (0..balances.len())
        .filter(|&i| !predecessor[i])
        .chain(0..balances.len());
    let mut seen = vec![false; balances.len()];
    let mut chains = Vec::new();
    for head in heads {
        if seen[head] {
            continue;
        }
        let mut chain = Vec::new();
        let mut pos = Some(head);
        while let Some(i) = pos.filter(|&i| !seen[i] && chain.len() < MAX_LENGTH) {
            seen[i] = true;
            chain.push(&balances[i]);
            pos = next(i);
        }
        chains.push(chain);
    }
    chains
}

pub(crate) fn analyze(
    model: &Model,
    mode: BalanceChainCuts,
    seed: bool,
    budget: &Budget<'_>,
) -> Analysis {
    let mut out = Analysis::default();
    if model.nnz() > MAX_ENTRIES
        || model.m() > MAX_ENTRIES
        || model.n() > MAX_ENTRIES
        || !model.is_mip()
        || budget.stop().is_some()
    {
        return out;
    }
    let plain_objective = matches!(mode, BalanceChainCuts::Objective | BalanceChainCuts::Bound)
        && model.sense() == Sense::Minimize
        && model.objective().iter().enumerate().all(|(j, &c)| {
            c == 0.
                || (c == 1. && model.kinds()[j].is_integral() && model.variables().lower[j] >= 0.)
        });
    let a = model.matrix();
    let row = |r| {
        (a.pattern.indptr[r]..a.pattern.indptr[r + 1]).map(|k| (a.pattern.indices[k], a.values[k]))
    };
    let mut links = vec![None; model.n()];
    for r in 0..model.m() {
        if r % 64 == 0 && budget.stop().is_some() {
            return out;
        }
        let mut terms = row(r);
        if terms.len() == 2 {
            let pair = [terms.next().unwrap(), terms.next().unwrap()];
            if let Some((j, l)) = link(model, r, pair) {
                links[j].get_or_insert(l);
            }
        }
    }
    if links.iter().all(Option::is_none) {
        return out;
    }
    let mut balances = Vec::new();
    for r in 0..model.m() {
        if r % 64 == 0 && budget.stop().is_some() {
            return out;
        }
        if let Some(b) = balance(model, r, row(r), &links) {
            balances.push(b);
        }
    }
    out.balances = balances.len();
    let chains = chains(model.n(), &balances);
    let mut objective_support = vec![false; model.n()];
    let mut traces = Vec::new();
    let mut tracing_terms = 0;
    for chain in &chains {
        if budget.stop().is_some() || out.work >= MAX_WORK {
            break;
        }
        let mut windows = Vec::new();
        for first in 0..chain.len() {
            let mut flow = Vec::new();
            let mut rhs = 0;
            for (last, b) in chain.iter().enumerate().skip(first) {
                flow.extend(b.terms.iter().map(|(l, a)| (l.y, *a)));
                if out.work + flow.len() > MAX_WORK || budget.stop().is_some() {
                    break;
                }
                rhs += b.rhs;
                out.work += flow.len();
                out.intervals += 1;
                if let Some(w) = window(model, chain, first, last, rhs, &flow) {
                    windows.push(w);
                }
            }
        }
        let picks = select(&windows, chain.len());
        out.disjoint_count += picks.iter().map(|&i| windows[i].count).sum::<usize>();
        if plain_objective {
            for &i in &picks {
                let w = &windows[i];
                if w.binary
                    .iter()
                    .all(|&j| !objective_support[j] && model.objective()[j] == 1.)
                {
                    for &j in &w.binary {
                        objective_support[j] = true;
                    }
                    *out.objective_count.get_or_insert(0) += w.count;
                }
            }
        }
        let indices;
        let chosen = if mode == BalanceChainCuts::All {
            indices = (0..windows.len()).collect::<Vec<_>>();
            &indices
        } else {
            &picks
        };
        for &i in chosen {
            let w = &windows[i];
            if budget.settings.mip_diagnostics && tracing_terms + w.binary.len() <= 3_000 {
                traces.push(trace(model, chain, w));
                tracing_terms += w.binary.len();
            }
            if mode != BalanceChainCuts::Bound {
                out.cuts.push(Cut {
                    terms: w.binary.iter().map(|&j| (j, -1.)).collect(),
                    rhs: -(w.count as f64),
                    family: "balance_chain",
                });
            }
        }
    }
    if let Some(count) = out
        .objective_count
        .filter(|_| mode == BalanceChainCuts::Objective)
    {
        let terms = model
            .objective()
            .iter()
            .enumerate()
            .filter(|&(_, &c)| c != 0.)
            .map(|(j, &c)| (j, -c))
            .collect();
        out.cuts = vec![Cut {
            terms,
            rhs: -(count as f64),
            family: "balance_chain_objective",
        }];
    }
    if let Some(count) = out
        .objective_count
        .filter(|_| mode == BalanceChainCuts::Bound && seed)
    {
        (out.candidate, out.attempts) = schedule(model, &chains, count, budget);
    }
    if budget.settings.mip_diagnostics && !traces.is_empty() {
        out.derivations = format!("[{}]", traces.join(","));
    }
    out
}

/// Recognize independent stock chains coupled by upper bounds on sums of
/// flows. The heuristic uses residual capacity from earlier chains.
fn resources(model: &Model, chains: &[Vec<&Balance>]) -> Option<(Vec<Option<usize>>, Vec<f64>)> {
    let mut flows = vec![false; model.n()];
    let mut binaries = vec![false; model.n()];
    let mut stocks = vec![false; model.n()];
    for chain in chains {
        if chain[0].input.is_some() || chain.iter().map(|b| b.terms.len()).sum::<usize>() > 64 {
            return None;
        }
        for b in chain {
            if std::mem::replace(&mut stocks[b.output], true) {
                return None;
            }
            for &(link, _) in &b.terms {
                if std::mem::replace(&mut flows[link.x], true)
                    || std::mem::replace(&mut binaries[link.y], true)
                    || model.variables().lower[link.x] != 0.
                    || !(0. ..=1.).contains(&model.variables().upper[link.x])
                    || model.variables().lower[link.y] != 0.
                    || model.variables().upper[link.y] != 1.
                    || model.objective()[link.y] != 1.
                {
                    return None;
                }
            }
        }
    }
    let mut capacities = Vec::new();
    let mut owner = vec![None; model.n()];
    let a = model.matrix();
    for r in 0..model.m() {
        let (lo, hi) = (model.rows().lower[r], model.rows().upper[r]);
        let terms = a.pattern.indptr[r]..a.pattern.indptr[r + 1];
        if terms.is_empty() {
            continue;
        }
        let scale = a.values[terms.start];
        let limit = if scale > 0. { hi / scale } else { lo / scale };
        if limit.is_finite()
            && limit >= 0.
            && terms
                .clone()
                .all(|k| flows[a.pattern.indices[k]] && a.values[k] == scale)
        {
            for k in terms {
                if owner[a.pattern.indices[k]]
                    .replace(capacities.len())
                    .is_some()
                {
                    return None;
                }
            }
            capacities.push(limit);
        }
    }
    for chain in chains {
        let mut seen = vec![false; capacities.len()];
        for &(link, _) in chain.iter().flat_map(|b| &b.terms) {
            if let Some(r) = owner[link.x] {
                if std::mem::replace(&mut seen[r], true) {
                    return None;
                }
            }
        }
    }
    Some((owner, capacities))
}

#[derive(Clone, Copy)]
struct Stock {
    maximum: f64,
    prior_budget: usize,
    used: usize,
}

#[derive(Clone, Copy)]
struct Flow {
    maximum: f64,
    coefficient: f64,
    link: Link,
}

/// For a cap on the number of activations, keep the largest reachable stock
/// at each stage. With zero lower bounds on flows, every stock down to the
/// stage's minimum is also reachable. Trace back the smallest feasible cap.
fn schedule_chain(
    model: &Model,
    chain: &[&Balance],
    owner: &[Option<usize>],
    capacity: &mut [f64],
    point: &mut [f64],
) -> Option<usize> {
    let width = 1 + chain.iter().map(|r| r.terms.len()).sum::<usize>();
    let empty = Stock {
        maximum: f64::NEG_INFINITY,
        prior_budget: 0,
        used: 0,
    };
    let mut stages = vec![vec![
        Stock {
            maximum: 0.,
            ..empty
        };
        width
    ]];
    let mut periods = Vec::with_capacity(chain.len());
    let mut min_stock = 0.;
    for b in chain {
        let rhs = b.rhs as f64;
        let upper = model.variables().upper[b.output];
        min_stock = model.variables().lower[b.output].max(min_stock - rhs);
        if min_stock > upper {
            return None;
        }
        let mut flows = b
            .terms
            .iter()
            .map(|&(link, a)| {
                let cap = owner[link.x].map_or(1., |r| capacity[r]);
                let limit = cap.min(model.variables().upper[link.x]).max(0.);
                Flow {
                    maximum: limit * a as f64,
                    coefficient: a as f64,
                    link,
                }
            })
            .filter(|f| f.maximum > 0.)
            .collect::<Vec<_>>();
        flows.sort_unstable_by(|a, b| {
            b.maximum
                .total_cmp(&a.maximum)
                .then_with(|| b.link.x.cmp(&a.link.x))
        });
        let mut prefix = vec![0.];
        for f in &flows {
            prefix.push(prefix.last().unwrap() + f.maximum);
        }
        let previous = stages.last()?;
        let mut states = vec![empty; width];
        for (budget, state) in states.iter_mut().enumerate() {
            for (used, &supply) in prefix.iter().take(budget + 1).enumerate() {
                let prior_budget = budget - used;
                let s = (previous[prior_budget].maximum + supply - rhs).min(upper);
                if s >= min_stock - 1e-9 && s > state.maximum {
                    *state = Stock {
                        maximum: s,
                        prior_budget,
                        used,
                    };
                }
            }
        }
        periods.push(flows);
        stages.push(states);
    }
    let last = stages.last()?;
    let cost = last.iter().position(|state| state.maximum.is_finite())?;
    let (mut stock, mut budget) = (last[cost].maximum, cost);
    for t in (0..chain.len()).rev() {
        let b = chain[t];
        let state = stages[t + 1][budget];
        point[b.output] = stock;
        let next_stock = (stock + b.rhs as f64).min(stages[t][state.prior_budget].maximum);
        let mut total = stock + b.rhs as f64 - next_stock;
        for f in periods[t].iter().take(state.used) {
            let used = f.maximum.min(total);
            if used > 1e-10 {
                let flow = used / f.coefficient;
                point[f.link.x] = flow;
                point[f.link.y] = 1.;
                if let Some(r) = owner[f.link.x] {
                    capacity[r] -= flow;
                }
            }
            total -= used;
        }
        if total > 1e-7 {
            return None;
        }
        stock = next_stock;
        budget = state.prior_budget;
    }
    Some(cost)
}

fn schedule(
    model: &Model,
    chains: &[Vec<&Balance>],
    target: usize,
    budget: &Budget<'_>,
) -> (Option<Vec<f64>>, usize) {
    if chains.is_empty() || chains.len() > 16 || budget.stop().is_some() {
        return (None, 0);
    }
    let Some((owner, resources)) = resources(model, chains) else {
        return (None, 0);
    };
    let mut order = (0..chains.len()).collect::<Vec<_>>();
    let mut rng = 1_u64;
    let attempts = chains.len() + 16;
    for attempt in 0..attempts {
        if budget.stop().is_some() {
            return (None, attempt);
        }
        if attempt < chains.len() {
            if attempt != 0 {
                order.rotate_left(1);
            }
        } else {
            for i in (1..order.len()).rev() {
                rng = rng.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1);
                order.swap(i, ((rng >> 32) as usize) % (i + 1));
            }
        }
        let mut point = model.variables().lower.clone();
        let mut caps = resources.clone();
        let mut used = 0;
        for (i, &j) in order.iter().enumerate() {
            let c = &chains[j];
            let Some(cost) = schedule_chain(model, c, &owner, &mut caps, &mut point) else {
                break;
            };
            used += cost;
            if used > target {
                break;
            }
            if i + 1 == chains.len() && used <= target {
                return (Some(point), attempt + 1);
            }
        }
    }
    (None, attempts)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::NativeOptions;
    use lp_ip_craft::{Bounds, CancellationToken, CsrMatrix, ModelData, Sense, VariableKind};

    fn fixture(demand: f64, shared_binary: bool, stock_upper: f64) -> Model {
        let other = if shared_binary { -2. } else { 0. };
        Model::new(ModelData {
            sense: Sense::Minimize,
            objective: vec![0., 0., 1., 1., 0.],
            objective_offset: 0.,
            variables: Bounds::new(vec![0.; 5], vec![1., 1., 1., 1., stock_upper]),
            kinds: vec![
                VariableKind::Continuous,
                VariableKind::Continuous,
                VariableKind::Binary,
                VariableKind::Binary,
                VariableKind::Continuous,
            ],
            matrix: CsrMatrix::from_dense(
                3,
                5,
                &[
                    -4.,
                    -4.,
                    0.,
                    0.,
                    2.,
                    3.,
                    0.,
                    -3.,
                    0.,
                    0.,
                    0.,
                    2.,
                    other,
                    if shared_binary { 0. } else { -2. },
                    0.,
                ],
            )
            .unwrap(),
            rows: Bounds::new(
                vec![-demand * 2., f64::NEG_INFINITY, f64::NEG_INFINITY],
                vec![-demand * 2., 0., 0.],
            ),
        })
        .unwrap()
    }

    #[test]
    fn sorted_prefix_requires_strict_capacity_shortfall() {
        let settings = NativeOptions::default();
        let cancel = CancellationToken::default();
        let budget = Budget {
            start: std::time::Instant::now(),
            settings: &settings,
            cancel: &cancel,
            pivots: 0,
        };
        for (demand, count) in [(0., 0), (2., 1), (3., 2), (5., 0)] {
            let m = fixture(demand, false, 0.);
            let a = analyze(&m, BalanceChainCuts::Bound, false, &budget);
            assert_eq!(a.objective_count.unwrap_or(0), count, "{demand}");
        }
        let a = analyze(
            &fixture(3., true, 0.),
            BalanceChainCuts::Disjoint,
            false,
            &budget,
        );
        assert_eq!(a.cuts.len(), 1);
        assert_eq!(a.cuts[0].terms, vec![(2, -1.)]);
        assert_eq!(a.cuts[0].rhs, -1.);
    }

    #[test]
    fn non_integral_or_unbounded_stock_balance_falls_back() {
        let settings = NativeOptions::default();
        let cancel = CancellationToken::default();
        let budget = Budget {
            start: std::time::Instant::now(),
            settings: &settings,
            cancel: &cancel,
            pivots: 0,
        };
        for m in [fixture(2.125, false, 0.), fixture(3., false, f64::INFINITY)] {
            let a = analyze(&m, BalanceChainCuts::Bound, true, &budget);
            assert_eq!(a.objective_count, None);
            assert_eq!(a.attempts, 0);
        }
    }

    /// Random chains of one to three balances with one or two linked flows
    /// each, optional shared binaries, an optional bounded initial stock and
    /// scaled or negated rows. Columns: x flows, y binaries, then stocks.
    fn random_chain(seed: &mut u64) -> Model {
        let mut next = |n: u64| {
            *seed ^= *seed << 13;
            *seed ^= *seed >> 7;
            *seed ^= *seed << 17;
            *seed % n
        };
        let periods = 1 + next(3) as usize;
        let flows: Vec<usize> = (0..periods).map(|_| 1 + next(2) as usize).collect();
        let nx: usize = flows.iter().sum();
        let shared = nx > 1 && next(3) == 0;
        let ny = if shared { nx - 1 } else { nx };
        let initial = next(2) == 0;
        let ns = periods + usize::from(initial);
        let n = nx + ny + ns;
        let (mut lower, mut upper) = (vec![0.; n], vec![1.; n]);
        let mut kinds = vec![VariableKind::Continuous; n];
        let mut objective = vec![0.; n];
        for j in nx..nx + ny {
            kinds[j] = VariableKind::Binary;
            objective[j] = 1.;
        }
        for j in nx + ny..n {
            lower[j] = next(2) as f64;
            upper[j] = lower[j] + next(3) as f64;
        }
        let mut dense = Vec::new();
        let (mut row_lower, mut row_upper) = (Vec::new(), Vec::new());
        // Links c*x - c*y <= 0, sometimes written as -c*x + c*y >= 0.
        for k in 0..nx {
            let y = nx + k.min(ny - 1);
            let c = (1 + next(3)) as f64;
            let flip = if next(2) == 0 { 1. } else { -1. };
            let mut row = vec![0.; n];
            row[k] = c * flip;
            row[y] = -c * flip;
            dense.push(row);
            if flip > 0. {
                row_lower.push(f64::NEG_INFINITY);
                row_upper.push(0.);
            } else {
                row_lower.push(0.);
                row_upper.push(f64::INFINITY);
            }
        }
        // Balances in*(t) + sum a*x - out(t) = d, scaled by +-1 or +-2.
        let mut x = 0;
        for (t, &count) in flows.iter().enumerate() {
            let scale = [1., -1., 2., -2.][next(4) as usize];
            let mut row = vec![0.; n];
            for _ in 0..count {
                row[x] = scale * (1 + next(3)) as f64;
                x += 1;
            }
            let out = nx + ny + usize::from(initial) + t;
            row[out] = -scale;
            if t > 0 {
                row[out - 1] = scale;
            } else if initial {
                row[nx + ny] = scale;
            }
            let demand = scale * next(5) as f64;
            dense.push(row);
            row_lower.push(demand);
            row_upper.push(demand);
        }
        let m = dense.len();
        let flat: Vec<f64> = dense.into_iter().flatten().collect();
        Model::new(ModelData {
            sense: Sense::Minimize,
            objective,
            objective_offset: 0.,
            variables: Bounds::new(lower, upper),
            kinds,
            matrix: CsrMatrix::from_dense(m, n, &flat).unwrap(),
            rows: Bounds::new(row_lower, row_upper),
        })
        .unwrap()
    }

    /// Every derived cut and the objective bound hold on every binary
    /// assignment whose continuous completion is feasible, and every mode
    /// returns the stock optimum.
    #[test]
    fn random_chains_match_an_enumeration_oracle() {
        use crate::NativeSolver;
        use lp_ip_craft::{LpIpSolver, Options, Status};
        let settings = NativeOptions::default();
        let cancel = CancellationToken::default();
        let budget = Budget {
            start: std::time::Instant::now(),
            settings: &settings,
            cancel: &cancel,
            pivots: 0,
        };
        let solve = |m: &Model, o: NativeOptions| {
            NativeSolver::new(o)
                .solve(m, &Options::default(), None, &cancel)
                .unwrap()
        };
        let mut seed = 0x9e37_79b9_7f4a_7c15;
        let (mut recognized, mut cuts, mut assignments, mut closed) = (0, 0, 0, 0);
        let mut tight = 0;
        for _ in 0..200 {
            let m = random_chain(&mut seed);
            let bound = analyze(&m, BalanceChainCuts::Bound, false, &budget);
            let mut derived = analyze(&m, BalanceChainCuts::All, false, &budget).cuts;
            derived.extend(analyze(&m, BalanceChainCuts::Disjoint, false, &budget).cuts);
            recognized += usize::from(bound.balances > 0);
            cuts += derived.len();
            let binaries: Vec<usize> = (0..m.n()).filter(|&j| m.kinds()[j].is_integral()).collect();
            let mut best = None::<f64>;
            for mask in 0u32..1 << binaries.len() {
                let mut data = m.data().clone();
                let mut y = vec![0.; m.n()];
                for (i, &j) in binaries.iter().enumerate() {
                    y[j] = f64::from((mask >> i) & 1);
                    data.variables.lower[j] = y[j];
                    data.variables.upper[j] = y[j];
                }
                let fixed = Model::new(data).unwrap();
                let r = solve(&fixed, NativeOptions::default());
                assert!(matches!(r.status, Status::Optimal | Status::Infeasible));
                if r.status != Status::Optimal {
                    continue;
                }
                assignments += 1;
                let active = f64::from(mask.count_ones());
                best = Some(best.map_or(active, |b| b.min(active)));
                for c in &derived {
                    let lhs: f64 = c.terms.iter().map(|&(j, a)| a * y[j]).sum();
                    assert!(lhs <= c.rhs, "{c:?} cut off {y:?}");
                }
                if let Some(k) = bound.objective_count {
                    assert!(active >= k as f64, "bound {k} above {active}");
                }
            }
            tight += usize::from(
                bound
                    .objective_count
                    .is_some_and(|k| k > 0 && best == Some(k as f64)),
            );
            let stock = solve(&m, NativeOptions::default());
            assert_eq!(stock.status == Status::Optimal, best.is_some());
            for (cuts, heuristic, pruning) in [
                (BalanceChainCuts::Disjoint, false, true),
                (BalanceChainCuts::All, false, false),
                (BalanceChainCuts::Presolved, false, true),
                (BalanceChainCuts::Objective, false, false),
                (BalanceChainCuts::Bound, false, false),
                (BalanceChainCuts::Bound, true, true),
            ] {
                let r = solve(
                    &m,
                    NativeOptions {
                        balance_chain_cuts: cuts,
                        balance_chain_heuristic: heuristic,
                        mixed_lattice_pruning: pruning,
                        ..Default::default()
                    },
                );
                assert_eq!(r.status, stock.status, "{cuts:?}");
                if let Some(b) = best {
                    let e = r.evaluation.unwrap();
                    assert!(e.feasible_candidate);
                    assert_eq!(e.objective, b, "{cuts:?}");
                    assert!(r.best_bound.unwrap() <= b + 1e-9, "{cuts:?}");
                    closed += usize::from(
                        r.backend
                            .effective_options
                            .iter()
                            .any(|(k, v)| k == "algorithm" && v == "native_balance_chain_bound"),
                    );
                }
            }
        }
        // The generator must exercise the detector, the bound and the
        // direct close (seed-fixed: 200, 557, 530, 96, 31).
        assert!(recognized >= 180 && cuts >= 400 && assignments >= 400);
        assert!(tight >= 60 && closed >= 20, "{tight} {closed}");
    }
}
