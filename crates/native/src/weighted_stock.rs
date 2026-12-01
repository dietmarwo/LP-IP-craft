//! Opt-in branch-and-price for bounded production-stock chains with shared time.
//!
//! With openings fixed, each independent chain is an integral network after
//! outward rounding on a production grid. The restricted master only suggests
//! nonnegative resource prices and branch choices. Every search bound comes
//! from exact integer pricing of all chains at those prices.
use crate::dyadic::{Dy, Int};
use crate::{Budget, NativeOptions, controls, effective_options, incumbent, lp::Lp, witness};
use lp_ip_craft::{
    BackendReport, Bounds, CancellationToken, CsrMatrix, Evaluation, Model, ModelData, Options,
    Result, Sense, SolveResult, StartStatus, Status, VariableKind, WarmStart, check,
    safe_farkas_margin,
};
use std::cmp::Reverse;
use std::collections::{BinaryHeap, HashSet, VecDeque};
use std::rc::Rc;
use std::time::Instant;

const TIME_GRID: i64 = 40;
const PRICE_GRID: i64 = 4096;
const PRICE_BOX: i64 = 16;
const MAX_PRICE_ROUNDS: usize = 32;
const MAX_POOL: usize = 1024;
const INF: i64 = i64::MAX / 8;

#[derive(Clone, Copy)]
struct RawMode {
    flow: usize,
    opening: usize,
    resource: usize,
    rate: i64,
    overhead: f64,
}
struct RawPeriod {
    previous: Option<usize>,
    stock: usize,
    demand: i64,
    modes: Vec<RawMode>,
}
struct Mode {
    opening: usize,
    resource: usize,
    unit_use: i64,
    setup_use: i64,
    max_output: usize,
    cost: i64,
}
struct Period {
    demand: i64,
    lower: i64,
    upper: i64,
    modes: Vec<Mode>,
}
struct Problem {
    groups: Vec<Vec<Period>>,
    capacities: Vec<i64>,
    usage_unit: i64,
    objective_unit: i64,
}

fn integer(x: f64) -> Option<i64> {
    (x.abs() <= 1_000_000. && x == (x as i64) as f64).then_some(x as i64)
}

fn gcd(mut a: i64, mut b: i64) -> i64 {
    while b != 0 {
        (a, b) = (b, a % b);
    }
    a.abs()
}

fn rounded(x: &Dy, factor: i64, round_up: bool) -> Option<i64> {
    let (lower, upper) = x.mul_int(&Int::from_i64(factor))?.bracket()?;
    let endpoint = if round_up {
        upper.ceil()
    } else {
        lower.floor()
    };
    (endpoint.abs() <= 1e10).then_some(endpoint as i64)
}

fn recognize(model: &Model) -> Option<Problem> {
    if !model.is_mip()
        || model.sense() != Sense::Minimize
        || model.objective_offset() != 0.
        || model.n() > 1024
        || model.m() > 1024
        || model.nnz() > 8192
    {
        return None;
    }
    let columns = model.variables();
    let rows = model.rows();
    if columns
        .lower
        .iter()
        .chain(&columns.upper)
        .any(|v| !v.is_finite())
    {
        return None;
    }
    let kinds = model.kinds();
    let obj = model.objective();
    let matrix = model.matrix();
    let terms = |i: usize| {
        let ks = matrix.pattern.indptr[i]..matrix.pattern.indptr[i + 1];
        ks.filter_map(|k| {
            (matrix.values[k] != 0.).then_some((matrix.pattern.indices[k], matrix.values[k]))
        })
        .collect::<Vec<_>>()
    };
    let mut links = vec![None; model.n()];
    let mut flow_for_opening = vec![None; model.n()];
    let mut resource_rows = Vec::new();
    let mut balance_rows = Vec::new();
    for i in 0..model.m() {
        let row = terms(i);
        let (l, u) = (rows.lower[i], rows.upper[i]);
        let link_sign = if l == 0. && u == f64::INFINITY {
            Some(-1.)
        } else if l == f64::NEG_INFINITY && u == 0. {
            Some(1.)
        } else {
            None
        };
        if let (Some(sign), &[(a, ac), (b, bc)]) = (link_sign, row.as_slice()) {
            let (x, xc, y, yc) = if kinds[a].is_integral() {
                (b, bc, a, ac)
            } else {
                (a, ac, b, bc)
            };
            if kinds[y].is_integral() && !kinds[x].is_integral() && xc == -yc && sign * xc > 0. {
                let cost = integer(obj[y] * 4.)?;
                if !(1..=256).contains(&cost)
                    || obj[x] != 0.
                    || columns.lower[x] != 0.
                    || (columns.lower[y], columns.upper[y]) != (0., 1.)
                    || links[x].replace(y).is_some()
                    || flow_for_opening[y].replace(x).is_some()
                {
                    return None;
                }
                continue;
            }
        }
        if l == u && l.is_finite() {
            balance_rows.push((integer(l)?, row));
        } else if l == f64::NEG_INFINITY && u.is_finite() && u > 0. && u <= 64. {
            resource_rows.push((u, row));
        } else {
            return None;
        }
    }
    if !(2..=64).contains(&resource_rows.len()) {
        return None;
    }
    let mut resource_for_flow = vec![None; model.n()];
    let mut overhead = vec![0.; model.n()];
    for (i, (capacity, row)) in resource_rows.iter().enumerate() {
        for &(j, a) in row {
            if links[j].is_some() {
                if a != 1. || resource_for_flow[j].replace(i).is_some() {
                    return None;
                }
            } else {
                let flow = flow_for_opening[j]?;
                if !(a >= 0. && a < *capacity && row.contains(&(flow, 1.))) {
                    return None;
                }
                overhead[flow] = a;
            }
        }
    }
    let mut by_date = Vec::new();
    let mut producer = vec![None; model.n()];
    let mut consumer = vec![None; model.n()];
    let mut used_flow = vec![false; model.n()];
    let mut rate_gcd = 0;
    for (demand, row) in balance_rows {
        let (mut previous, mut stock) = (None, None);
        let mut modes = Vec::new();
        for (j, a) in row {
            if let Some(y) = links[j] {
                let rate = integer(a)?;
                if rate <= 0 || used_flow[j] {
                    return None;
                }
                used_flow[j] = true;
                rate_gcd = gcd(rate_gcd, rate);
                modes.push(RawMode {
                    flow: j,
                    opening: y,
                    rate,
                    resource: resource_for_flow[j]?,
                    overhead: overhead[j],
                });
            } else if kinds[j].is_integral() || obj[j] != 0. {
                return None;
            } else if a == 1. && previous.is_none() && consumer[j].is_none() {
                consumer[j] = Some(by_date.len());
                previous = Some(j);
            } else if a == -1. && stock.is_none() && producer[j].is_none() {
                producer[j] = Some(by_date.len());
                stock = Some(j);
            } else {
                return None;
            }
        }
        let stock = stock?;
        if modes.is_empty() || modes.len() > 8 {
            return None;
        }
        rate_gcd = gcd(rate_gcd, demand);
        rate_gcd = gcd(rate_gcd, integer(columns.lower[stock])?);
        rate_gcd = gcd(rate_gcd, integer(columns.upper[stock])?);
        by_date.push(RawPeriod {
            previous,
            stock,
            demand,
            modes,
        });
    }
    for j in 0..model.n() {
        let used = used_flow[j]
            || flow_for_opening[j].is_some_and(|x| used_flow[x])
            || producer[j].is_some();
        if !used || (consumer[j].is_some() && producer[j].is_none()) {
            return None;
        }
    }
    let mut rate_lcm = 1;
    for p in &by_date {
        for mode in &p.modes {
            let rate = mode.rate / rate_gcd;
            rate_lcm = rate_lcm / gcd(rate_lcm, rate) * rate;
            if rate_lcm > 1000 {
                return None;
            }
        }
    }
    let usage_unit = TIME_GRID * rate_lcm;
    let capacities = resource_rows
        .iter()
        .map(|(b, _)| rounded(&Dy::from_f64(*b)?, usage_unit, true))
        .collect::<Option<Vec<_>>>()?;
    let mut groups = Vec::new();
    let mut periods_visited = 0;
    let scale = |stock: i64| stock / rate_gcd * TIME_GRID;
    let mut group_owner = vec![None; resource_rows.len()];
    let mut coupled = false;
    for (i, period) in by_date.iter().enumerate() {
        if period.previous.is_some() {
            continue;
        }
        let mut group = Vec::new();
        let mut min_stock = 0;
        let mut next = Some(i);
        let mut group_bits = 0;
        while let Some(index) = next {
            let p = &by_date[index];
            let demand = scale(p.demand);
            let upper = scale(integer(columns.upper[p.stock])?);
            let input_floor = min_stock - demand;
            min_stock = scale(integer(columns.lower[p.stock])?).max(input_floor);
            if min_stock > upper || upper - input_floor > 4096 || group.len() == 8 {
                return None;
            }
            let mut modes = Vec::new();
            for mode in &p.modes {
                let cap = Dy::from_f64(resource_rows[mode.resource].0)?
                    .sub(&Dy::from_f64(mode.overhead)?)?;
                let rate = mode.rate / rate_gcd;
                let capacity_output = rounded(&cap, rate * TIME_GRID, true)?;
                let column_output = rounded(
                    &Dy::from_f64(columns.upper[mode.flow])?,
                    rate * TIME_GRID,
                    true,
                )?;
                let max_output = capacity_output.min(column_output).min(upper - input_floor);
                let setup_time = rounded(&Dy::from_f64(mode.overhead)?, TIME_GRID, false)?;
                let owner = &mut group_owner[mode.resource];
                coupled |= owner.is_some_and(|g| g != groups.len());
                *owner = Some(groups.len());
                modes.push(Mode {
                    opening: mode.opening,
                    resource: mode.resource,
                    unit_use: rate_lcm / rate,
                    setup_use: setup_time * rate_lcm,
                    max_output: usize::try_from(max_output).ok()?,
                    cost: integer(obj[mode.opening] * 4.)?,
                });
            }
            group_bits += modes.len();
            if group_bits > 64 {
                return None;
            }
            group.push(Period {
                demand,
                lower: min_stock,
                upper,
                modes,
            });
            next = consumer[p.stock];
            periods_visited += 1;
        }
        // With fixed openings, allow any amount up to each original flow.
        // Reachable stocks form intervals, with lower recurrence max(l, s-d).
        // Thus every feasible schedule can reduce its production (never
        // increasing shared time) to finish at that lower endpoint.
        let last = group.last_mut()?;
        last.upper = last.lower;
        for t in (0..group.len() - 1).rev() {
            group[t].upper = group[t].upper.min(group[t + 1].upper + group[t + 1].demand);
        }
        for first in 0..group.len() {
            let incoming = first.checked_sub(1).map_or(0, |p| group[p].lower);
            let mut cumulative_demand = 0;
            for end in first..group.len() {
                cumulative_demand += group[end].demand;
                let cap = usize::try_from(cumulative_demand + group[end].upper - incoming).ok()?;
                for p in &mut group[first..=end] {
                    for m in &mut p.modes {
                        m.max_output = m.max_output.min(cap);
                    }
                }
            }
        }
        groups.push(group);
    }
    if periods_visited != by_date.len() || !(2..=12).contains(&groups.len()) || !coupled {
        return None;
    }
    Some(Problem {
        groups,
        capacities,
        usage_unit,
        objective_unit: usage_unit * PRICE_GRID,
    })
}

#[derive(Clone, Copy, Debug, Default)]
struct Fixed {
    opened: u64,
    closed: u64,
}
impl Fixed {
    fn admits(self, mask: u64) -> bool {
        self.opened & !mask == 0 && self.closed & mask == 0
    }
}
#[derive(Clone, Debug, Eq, Hash, PartialEq)]
struct Pattern {
    cost: i64,
    opened: u64,
    usage: Vec<i64>,
}
struct Stage<'a> {
    mode: &'a Mode,
    predecessor: Option<Vec<(usize, bool)>>,
    lower: i64,
}

fn priced_path(group: &[Period], fix: Fixed, prices: &[i64], unit: i64) -> Option<(i64, Pattern)> {
    let mut before = vec![0];
    let mut lower = 0;
    let mut stages = Vec::new();
    let mut bit_index = 0;
    for period in group {
        lower -= period.demand;
        let max_span = usize::try_from(period.upper - lower + 1).ok()?;
        before.truncate(max_span);
        for mode in &period.modes {
            let bit = 1u64 << bit_index;
            bit_index += 1;
            let can_open = fix.closed & bit == 0;
            if !can_open {
                stages.push(Stage {
                    mode,
                    predecessor: None,
                    lower,
                });
                continue;
            }
            let can_close = fix.opened & bit == 0;
            let max_output = mode.max_output;
            let span = (before.len() + max_output).min(max_span);
            let marginal = prices[mode.resource] * mode.unit_use;
            let fixed = unit * mode.cost + prices[mode.resource] * mode.setup_use;
            let mut after = vec![INF; span];
            let mut predecessor = vec![(0, false); span];
            let mut window = VecDeque::<(usize, i64)>::new();
            for point in 0..span {
                if let Some(&v) = before.get(point).filter(|&&v| v < INF) {
                    let shifted = v - point as i64 * marginal;
                    while window.back().is_some_and(|&(_, p)| p >= shifted) {
                        window.pop_back();
                    }
                    window.push_back((point, shifted));
                    if can_close {
                        after[point] = v;
                        predecessor[point] = (point, false);
                    }
                }
                while window.front().is_some_and(|&(j, _)| j + max_output < point) {
                    window.pop_front();
                }
                if let Some(&(j, v)) = window.front() {
                    let cost = v + point as i64 * marginal + fixed;
                    if cost < after[point] {
                        after[point] = cost;
                        predecessor[point] = (j, true);
                    }
                }
            }
            stages.push(Stage {
                mode,
                predecessor: Some(predecessor),
                lower,
            });
            before = after;
        }
        let drop = usize::try_from(period.lower - lower)
            .unwrap_or(0)
            .min(before.len());
        before.drain(..drop);
        lower = lower.max(period.lower);
    }
    let (end, cost) = before.into_iter().enumerate().min_by_key(|&(_, v)| v)?;
    if cost >= INF {
        return None;
    }
    let mut pattern = Pattern {
        cost: 0,
        opened: 0,
        usage: vec![0; prices.len()],
    };
    let mut stock = lower + end as i64;
    for period in group.iter().rev() {
        for _ in &period.modes {
            let Stage {
                mode,
                predecessor,
                lower,
            } = stages.pop().expect("one stage per mode");
            let point = (stock - lower) as usize;
            let (j, open) = predecessor.map_or((point, false), |p| p[point]);
            pattern.opened = (pattern.opened << 1) | u64::from(open);
            if open {
                pattern.usage[mode.resource] += (point - j) as i64 * mode.unit_use + mode.setup_use;
                pattern.cost += mode.cost;
            }
            stock = lower + j as i64;
        }
        stock += period.demand;
    }
    debug_assert_eq!(stock, 0);
    Some((cost, pattern))
}

#[derive(Default)]
struct Pool {
    paths: Vec<Pattern>,
    seen: HashSet<Pattern>,
}
impl Pool {
    fn insert(&mut self, path: Pattern) -> bool {
        if !self.seen.insert(path.clone()) {
            return false;
        }
        self.paths.push(path);
        true
    }
}

struct Master {
    prices: Vec<i64>,
    mixture: Vec<Vec<(u64, f64)>>,
    objective: f64,
}

fn master(
    problem: &Problem,
    pools: &[Pool],
    fixed: &[Fixed],
    options: &Options,
    budget: &mut Budget<'_>,
) -> Result<Option<Master>> {
    let resources = problem.capacities.len();
    let usage_unit = problem.usage_unit as f64;
    let mut row_terms = vec![Vec::new(); resources + fixed.len()];
    let mut cost = vec![PRICE_BOX as f64; resources];
    for (r, row) in row_terms[..resources].iter_mut().enumerate() {
        row.push((r, -1.));
    }
    let mut reference = Vec::new();
    for (g, (pool, &bounds)) in pools.iter().zip(fixed).enumerate() {
        for path in pool.paths.iter().filter(|p| bounds.admits(p.opened)) {
            let j = cost.len();
            cost.push(path.cost as f64);
            reference.push((g, path.opened));
            for (r, &value) in path.usage.iter().enumerate().filter(|&(_, a)| *a != 0) {
                row_terms[r].push((j, value as f64 / usage_unit));
            }
            row_terms[resources + g].push((j, 1.));
        }
    }
    let mut ptr = vec![0];
    let (mut indices, mut values) = (Vec::new(), Vec::new());
    for row in row_terms {
        for (j, value) in row {
            indices.push(j);
            values.push(value);
        }
        ptr.push(indices.len());
    }
    let m = resources + fixed.len();
    let n = cost.len();
    let mut lo = vec![f64::NEG_INFINITY; resources];
    lo.resize(m, 1.);
    let mut hi: Vec<_> = problem
        .capacities
        .iter()
        .map(|&v| v as f64 / usage_unit)
        .collect();
    hi.resize(m, 1.);
    let mut upper = vec![f64::INFINITY; resources];
    upper.resize(n, 1.);
    let model = Model::new(ModelData {
        objective: cost,
        objective_offset: 0.,
        sense: Sense::Minimize,
        variables: Bounds::new(vec![0.; n], upper),
        rows: Bounds::new(lo, hi),
        kinds: vec![VariableKind::Continuous; n],
        matrix: CsrMatrix::new(m, n, ptr, indices, values),
    })?;
    let mut kernel = Lp::new(
        &model,
        &vec![true; m],
        &vec![true; n],
        controls(&model, options, budget.settings),
    )?;
    if kernel.solve(budget, true)? != Status::Optimal {
        return Ok(None);
    }
    let point = kernel.point();
    let dual = kernel.duals(&model);
    let prices = dual.row_duals[..resources]
        .iter()
        .map(|&v| {
            (-v * PRICE_GRID as f64)
                .round()
                .clamp(0., (PRICE_BOX * PRICE_GRID) as f64) as i64
        })
        .collect();
    let mut mixture = vec![Vec::new(); fixed.len()];
    for ((group, mask), &weight) in reference.into_iter().zip(&point[resources..]) {
        if weight > 1e-8 {
            mixture[group].push((mask, weight));
        }
    }
    let objective = point
        .iter()
        .zip(model.objective())
        .map(|(x, c)| x * c)
        .sum();
    Ok(Some(Master {
        prices,
        mixture,
        objective,
    }))
}

#[derive(Default)]
struct Stats {
    nodes: u64,
    price_calls: u64,
    master_calls: u64,
    dispatch_solves: u64,
    witness_attempts: u64,
    witness_successes: u64,
    checked_empty: u64,
    cutoff_nodes: u64,
    root_bound: Option<f64>,
    events: Vec<String>,
}
struct ParentPrice {
    changed_group: usize,
    paths: Rc<[(i64, Pattern)]>,
}
struct Node {
    fixed: Vec<Fixed>,
    prices: Vec<i64>,
    bound: i64,
    serial: u64,
    reuse: Option<ParentPrice>,
}
impl Node {
    fn key(&self) -> (Reverse<i64>, Reverse<u64>) {
        (Reverse(self.bound), Reverse(self.serial))
    }
}
impl PartialEq for Node {
    fn eq(&self, other: &Self) -> bool {
        self.key() == other.key()
    }
}
impl Eq for Node {}
impl PartialOrd for Node {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}
impl Ord for Node {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        self.key().cmp(&other.key())
    }
}

#[derive(Default)]
struct Incumbent {
    checked: Option<(Vec<f64>, Evaluation)>,
    exact: Option<(i64, Vec<f64>, Evaluation)>,
}
impl Incumbent {
    fn cutoff(&self, unit: i64) -> Option<i64> {
        self.exact.as_ref().map(|(cost, _, _)| (cost - 1) * unit)
    }
    fn record(
        &mut self,
        model: &Model,
        options: &Options,
        candidate: Vec<f64>,
        source: &str,
        budget: &Budget<'_>,
        stats: &mut Stats,
    ) -> Result<()> {
        let checked = check::evaluate(model, &candidate, &options.tolerances)?;
        if !checked.feasible_candidate {
            return Ok(());
        }
        if self
            .checked
            .as_ref()
            .is_none_or(|(_, e)| checked.objective < e.objective)
        {
            self.checked = Some((candidate.clone(), checked.clone()));
        }
        if self
            .exact
            .as_ref()
            .is_some_and(|(cost, _, _)| *cost as f64 / 4. <= checked.objective)
            || budget.stop().is_some()
        {
            return Ok(());
        }
        let upper = if let Some(upper) = incumbent::upper(model, &candidate) {
            Some((upper, candidate))
        } else {
            stats.witness_attempts += 1;
            let (w, _, _) = witness::upper(model, &candidate, budget, witness::ATTEMPT_WORK);
            if w.is_some() {
                stats.witness_successes += 1;
            }
            w.map(|w| (w.upper, w.point))
        };
        if let Some((upper, point)) = upper {
            let evaluated = check::evaluate(model, &point, &options.tolerances)?;
            if evaluated.feasible_candidate
                && upper >= evaluated.objective
                && upper - evaluated.objective < 0.25
            {
                let Some(cost) = integer(evaluated.objective * 4.) else {
                    return Ok(());
                };
                if self.exact.as_ref().is_none_or(|(old, _, _)| cost < *old) {
                    self.exact = Some((cost, point, evaluated));
                    if budget.settings.mip_diagnostics {
                        stats.events.push(format!("{{\"source\":\"{source}\",\"seconds\":{},\"nodes\":{},\"pivots\":{},\"objective\":{}}}",
                            budget.start.elapsed().as_secs_f64(),stats.nodes,budget.pivots,cost as f64/4.));
                    }
                }
            }
        }
        Ok(())
    }
}

enum Dispatch {
    Point(Vec<f64>),
    Infeasible,
    Unresolved,
}
fn dispatch(
    model: &Model,
    problem: &Problem,
    selected: &[u64],
    options: &Options,
    budget: &mut Budget<'_>,
) -> Result<Dispatch> {
    let mut data = model.data().clone();
    for (group, &mask) in problem.groups.iter().zip(selected) {
        for (j, mode) in group.iter().flat_map(|p| &p.modes).enumerate() {
            let x = f64::from((mask >> j) & 1 != 0);
            data.variables.lower[mode.opening] = x;
            data.variables.upper[mode.opening] = x;
        }
    }
    data.kinds.fill(VariableKind::Continuous);
    let reduced = Model::new(data)?;
    let keep: Vec<_> = reduced
        .variables()
        .lower
        .iter()
        .zip(&reduced.variables().upper)
        .map(|(a, b)| a != b)
        .collect();
    let mut kernel = Lp::new(
        &reduced,
        &vec![true; reduced.m()],
        &keep,
        controls(&reduced, options, budget.settings),
    )?;
    match kernel.solve(budget, true)? {
        Status::Optimal => Ok(Dispatch::Point(kernel.point())),
        Status::Infeasible => {
            if let Some(mut prices) = kernel.infeasibility_prices(&reduced) {
                if safe_farkas_margin(model, reduced.variables(), &prices)?
                    .bound
                    .is_some_and(|b| b > 0.)
                {
                    return Ok(Dispatch::Infeasible);
                }
                prices.iter_mut().for_each(|p| *p = -*p);
                if safe_farkas_margin(model, reduced.variables(), &prices)?
                    .bound
                    .is_some_and(|b| b > 0.)
                {
                    return Ok(Dispatch::Infeasible);
                }
            }
            Ok(Dispatch::Unresolved)
        }
        _ => Ok(Dispatch::Unresolved),
    }
}

fn closest_to_half(prob: f64) -> f64 {
    prob.min(1. - prob)
}

pub(crate) fn solve(
    model: &Model,
    options: &Options,
    start: Option<&WarmStart>,
    settings: &NativeOptions,
    cancel: &CancellationToken,
    began: Instant,
) -> Result<Option<SolveResult>> {
    if !settings.objective_lattice
        || settings.has_gap_limit()
        || !settings.rational_certification
        || options.threads != 1
    {
        return Ok(None);
    }
    let Some(problem) = recognize(model) else {
        return Ok(None);
    };
    let conversion = began.elapsed().as_secs_f64();
    let mut budget = Budget {
        start: began,
        settings,
        cancel,
        pivots: 0,
    };
    let mut stats = Stats::default();
    let mut incumbent = Incumbent::default();
    if let Some(point) = start {
        incumbent.record(
            model,
            options,
            point.primal.clone(),
            "start",
            &budget,
            &mut stats,
        )?;
    }
    let mut fixed = Vec::new();
    for g in &problem.groups {
        let closed = g
            .iter()
            .flat_map(|p| &p.modes)
            .enumerate()
            .filter(|(_, m)| m.max_output == 0)
            .fold(0u64, |mask, (j, _)| mask | (1 << j));
        fixed.push(Fixed { opened: 0, closed });
    }
    let mut heap = BinaryHeap::from([Node {
        fixed,
        prices: vec![0; problem.capacities.len()],
        bound: 0,
        serial: 0,
        reuse: None,
    }]);
    let mut serial = 0;
    let mut pools: Vec<Pool> = problem.groups.iter().map(|_| Pool::default()).collect();
    let mut tried = HashSet::new();
    let mut unresolved = None::<i64>;
    let mut status = Status::Optimal;
    let unit = problem.objective_unit;
    while let Some(mut node) = heap.pop() {
        if incumbent.cutoff(unit).is_some_and(|cut| node.bound > cut) {
            stats.cutoff_nodes += 1;
            continue;
        }
        if let Some(stop) = budget.stop().or_else(|| {
            settings
                .node_limit
                .filter(|&n| stats.nodes >= n)
                .map(|_| Status::NodeLimit)
        }) {
            heap.push(node);
            status = stop;
            break;
        }
        stats.nodes += 1;
        let mut best_prices = node.prices.clone();
        let mut best_paths = None;
        let mut current = Master {
            prices: Vec::new(),
            mixture: vec![Vec::new(); problem.groups.len()],
            objective: f64::INFINITY,
        };
        let mut paths = Vec::new();
        let mut prune = false;
        for round in 0..MAX_PRICE_ROUNDS {
            if budget.stop().is_some() {
                break;
            }
            stats.price_calls += 1;
            let mut lower = 0;
            paths.clear();
            let reuse = node.reuse.take();
            for (g, (group, &domain)) in problem.groups.iter().zip(&node.fixed).enumerate() {
                let previous = reuse.as_ref().filter(|parent| parent.changed_group != g);
                let response = match previous {
                    Some(parent) => Some(parent.paths[g].clone()),
                    None => priced_path(group, domain, &node.prices, unit),
                };
                let Some((cost, path)) = response else {
                    stats.checked_empty += 1;
                    prune = true;
                    break;
                };
                lower += cost;
                paths.push((cost, path));
            }
            if prune {
                break;
            }
            lower -= node
                .prices
                .iter()
                .zip(&problem.capacities)
                .map(|(p, b)| p * b)
                .sum::<i64>();
            if lower > node.bound || (lower == node.bound && best_paths.is_none()) {
                node.bound = lower;
                best_prices.clone_from(&node.prices);
                best_paths = Some(Rc::from(paths.clone()));
            }
            if incumbent.cutoff(unit).is_some_and(|cut| node.bound > cut) {
                prune = true;
                stats.cutoff_nodes += 1;
                break;
            }
            let mut new_path = false;
            for (pool, (_, path)) in pools.iter_mut().zip(&paths) {
                if pool.paths.len() >= MAX_POOL {
                    pool.paths.clear();
                    pool.seen.clear();
                }
                new_path |= pool.insert(path.clone());
            }
            if !new_path && round > 0 {
                break;
            }
            let Some(next) = master(&problem, &pools, &node.fixed, options, &mut budget)? else {
                break;
            };
            stats.master_calls += 1;
            node.prices.clone_from(&next.prices);
            current = next;
            if current.objective <= node.bound as f64 / unit as f64 + 1e-7 {
                break;
            }
        }
        if stats.nodes == 1 {
            stats.root_bound = Some(node.bound as f64 / (4. * unit as f64));
        }
        if prune {
            continue;
        }
        if let Some(stop) = budget.stop() {
            heap.push(node);
            status = stop;
            break;
        }
        let mut branch = None::<(f64, i64, usize, usize, f64)>;
        let mut proposed = Vec::new();
        let mut proposed_cost = 0;
        for (g, ((group, options), fixed)) in problem
            .groups
            .iter()
            .zip(&current.mixture)
            .zip(&node.fixed)
            .enumerate()
        {
            let mask = options
                .iter()
                .max_by(|(m, a), (n, b)| a.total_cmp(b).then_with(|| n.cmp(m)))
                .map_or(paths[g].1.opened, |(mask, _)| *mask);
            proposed.push(mask);
            for (j, mode) in group.iter().flat_map(|p| &p.modes).enumerate() {
                let bit = 1 << j;
                if bit & mask != 0 {
                    proposed_cost += mode.cost;
                }
                if bit & (fixed.opened | fixed.closed) != 0 {
                    continue;
                }
                let p = options
                    .iter()
                    .filter(|(m, _)| m & bit != 0)
                    .map(|(_, w)| w)
                    .sum::<f64>();
                let score = (closest_to_half(p), mode.cost, g, j, p);
                if branch.is_none_or(|old| score > old) {
                    branch = Some(score);
                }
            }
        }
        let mut feasible_terminal = false;
        let mut infeasible_terminal = false;
        if branch.is_none()
            || (settings.incumbent_heuristic
                && incumbent
                    .exact
                    .as_ref()
                    .is_none_or(|(c, _, _)| proposed_cost < *c)
                && tried.insert(proposed.clone()))
        {
            stats.dispatch_solves += 1;
            match dispatch(model, &problem, &proposed, options, &mut budget)? {
                Dispatch::Point(point) => {
                    incumbent.record(
                        model,
                        options,
                        point,
                        "group_patterns",
                        &budget,
                        &mut stats,
                    )?;
                    feasible_terminal = incumbent
                        .exact
                        .as_ref()
                        .is_some_and(|(c, _, _)| *c <= proposed_cost);
                }
                Dispatch::Infeasible => infeasible_terminal = true,
                Dispatch::Unresolved => {}
            }
        }
        if incumbent.cutoff(unit).is_some_and(|cut| node.bound > cut) {
            stats.cutoff_nodes += 1;
            continue;
        }
        if let Some((_, _, g, j, p)) = branch {
            for open in [p > 0.5, p <= 0.5] {
                let mut fixed = node.fixed.clone();
                if open {
                    fixed[g].opened |= 1 << j;
                } else {
                    fixed[g].closed |= 1 << j;
                }
                serial += 1;
                heap.push(Node {
                    fixed,
                    prices: best_prices.clone(),
                    bound: node.bound,
                    serial,
                    reuse: best_paths.as_ref().map(|p| ParentPrice {
                        changed_group: g,
                        paths: Rc::clone(p),
                    }),
                });
            }
        } else if !feasible_terminal && !infeasible_terminal {
            if let Some(stop) = budget.stop() {
                heap.push(node);
                status = stop;
                break;
            }
            unresolved = Some(unresolved.map_or(node.bound, |old| old.min(node.bound)));
        }
    }
    if status == Status::Optimal && unresolved.is_some() {
        status = Status::NumericalFailure;
    }
    if status == Status::Optimal && incumbent.exact.is_none() {
        status = if incumbent.checked.is_some() {
            Status::NumericalFailure
        } else {
            Status::Infeasible
        };
    }
    let exact_cost = incumbent.exact.as_ref().map(|(c, _, _)| *c);
    let bound = if status == Status::Optimal {
        exact_cost.map(|v| v as f64 / 4.)
    } else {
        let frontier = heap
            .peek()
            .map(|n| n.bound)
            .into_iter()
            .chain(unresolved)
            .min();
        frontier.map(|v| {
            let rounded = v.div_euclid(unit) + i64::from(v.rem_euclid(unit) != 0);
            exact_cost.map_or(rounded, |cost| rounded.min(cost)) as f64 / 4.
        })
    };
    let mut report = BackendReport::new("native");
    report.version = Some(env!("CARGO_PKG_VERSION").into());
    report.raw_status = Some(status.as_str().into());
    report.start_status = if start.is_some() {
        StartStatus::Evaluated
    } else {
        StartStatus::NotProvided
    };
    report.effective_options = effective_options(settings);
    report.effective_options.retain(|(k, _)| k != "algorithm");
    report.effective_options.extend([
        ("algorithm".into(), "weighted_stock_branch_and_price".into()),
        (
            "diagnostics.stock_groups".into(),
            problem.groups.len().to_string(),
        ),
        (
            "diagnostics.stock_resources".into(),
            problem.capacities.len().to_string(),
        ),
        (
            "diagnostics.stock_pricing_calls".into(),
            stats.price_calls.to_string(),
        ),
        (
            "diagnostics.stock_master_solves".into(),
            stats.master_calls.to_string(),
        ),
        (
            "diagnostics.stock_dispatch_solves".into(),
            stats.dispatch_solves.to_string(),
        ),
        (
            "diagnostics.stock_witness_attempts".into(),
            stats.witness_attempts.to_string(),
        ),
        (
            "diagnostics.stock_witness_successes".into(),
            stats.witness_successes.to_string(),
        ),
        (
            "diagnostics.stock_pruned_empty".into(),
            stats.checked_empty.to_string(),
        ),
        (
            "diagnostics.stock_pruned_bound".into(),
            stats.cutoff_nodes.to_string(),
        ),
    ]);
    if let Some(root) = stats.root_bound {
        report
            .effective_options
            .push(("diagnostics.stock_root_bound".into(), root.to_string()));
    }
    if settings.mip_diagnostics {
        report.effective_options.push((
            "diagnostics.stock_incumbents".into(),
            format!("[{}]", stats.events.join(",")),
        ));
    }
    report.conversion_seconds = conversion;
    report.total_seconds = began.elapsed().as_secs_f64();
    report.solve_seconds = report.total_seconds - conversion;
    report.time_budget_exceeded = settings
        .time_limit_seconds
        .is_some_and(|t| report.total_seconds > t);
    let mut result = SolveResult::empty(
        status,
        "Weighted stock-chain numerical branch-and-price solve",
        report,
    );
    result.best_bound = bound;
    result.nodes = stats.nodes;
    result.iterations = budget.pivots;
    let point = if status == Status::Optimal {
        incumbent.exact.map(|(_, p, e)| (p, e))
    } else {
        incumbent
            .checked
            .or_else(|| incumbent.exact.map(|(_, p, e)| (p, e)))
    };
    if let Some((x, e)) = point {
        result.candidate = Some(x);
        result.evaluation = Some(e);
    }
    Ok(Some(result))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{LpIpSolver, NativeSolver};

    fn two_period_group() -> Vec<Period> {
        vec![
            Period {
                demand: 2,
                lower: 0,
                upper: 2,
                modes: vec![
                    Mode {
                        opening: 0,
                        resource: 0,
                        unit_use: 2,
                        setup_use: 1,
                        max_output: 3,
                        cost: 1,
                    },
                    Mode {
                        opening: 1,
                        resource: 1,
                        unit_use: 1,
                        setup_use: 2,
                        max_output: 4,
                        cost: 2,
                    },
                ],
            },
            Period {
                demand: 3,
                lower: 0,
                upper: 0,
                modes: vec![
                    Mode {
                        opening: 2,
                        resource: 2,
                        unit_use: 2,
                        setup_use: 1,
                        max_output: 2,
                        cost: 1,
                    },
                    Mode {
                        opening: 3,
                        resource: 3,
                        unit_use: 1,
                        setup_use: 2,
                        max_output: 4,
                        cost: 2,
                    },
                ],
            },
        ]
    }

    #[test]
    fn subgroup_pricing_matches_exhaustive_openings_and_dispatch() {
        let group = two_period_group();
        let modes: Vec<_> = group.iter().flat_map(|p| &p.modes).collect();
        for prices in [[0; 4], [1, 13, 3, 17], [75, 2, 88, 5]] {
            for opened in 0..16u64 {
                for closed in 0..16u64 {
                    if opened & closed != 0 {
                        continue;
                    }
                    let fixed = Fixed { opened, closed };
                    let mut expected = None;
                    for bits in (0..16).filter(|&o| fixed.admits(o)) {
                        let cap = [0, 1, 2, 3].map(|i| {
                            if bits & (1 << i) != 0 {
                                modes[i].max_output as i64
                            } else {
                                0
                            }
                        });
                        for x0 in 0..=cap[0] {
                            for x1 in 0..=cap[1] {
                                let stock = x0 + x1 - 2;
                                if !(0..=2).contains(&stock) {
                                    continue;
                                }
                                for x2 in 0..=cap[2] {
                                    let x3 = 3 - stock - x2;
                                    if !(0..=cap[3]).contains(&x3) {
                                        continue;
                                    }
                                    let output = [x0, x1, x2, x3];
                                    let cost = modes
                                        .iter()
                                        .enumerate()
                                        .filter(|(i, _)| bits & (1 << i) != 0)
                                        .map(|(i, m)| {
                                            11 * m.cost
                                                + prices[m.resource]
                                                    * (m.setup_use + output[i] * m.unit_use)
                                        })
                                        .sum::<i64>();
                                    expected = Some(expected.map_or(cost, |v: i64| v.min(cost)));
                                }
                            }
                        }
                    }
                    let actual = priced_path(&group, fixed, &prices, 11);
                    assert_eq!(actual.as_ref().map(|(c, _)| *c), expected);
                    if let Some((value, path)) = actual {
                        assert!(fixed.admits(path.opened));
                        assert_eq!(
                            value,
                            path.cost * 11
                                + path
                                    .usage
                                    .iter()
                                    .zip(prices)
                                    .map(|(a, b)| a * b)
                                    .sum::<i64>()
                        );
                    }
                }
            }
        }
    }

    fn small_stock_instance() -> Model {
        let rows: [Vec<(usize, f64)>; 8] = [
            vec![(0, 4.), (1, 4.), (8, -1.)],
            vec![(2, 4.), (3, 4.), (9, -1.)],
            vec![(0, 1.), (4, -1.)],
            vec![(1, 1.), (5, -1.)],
            vec![(2, 1.), (6, -1.)],
            vec![(3, 1.), (7, -1.)],
            vec![(0, 1.), (2, 1.), (4, 0.125), (6, 0.125)],
            vec![(1, 1.), (3, 1.), (5, 0.1), (7, 0.1)],
        ];
        let mut ptr = vec![0];
        let mut indices = Vec::new();
        let mut values = Vec::new();
        for r in rows {
            for (j, a) in r {
                indices.push(j);
                values.push(a);
            }
            ptr.push(indices.len());
        }
        let mut hi = vec![1.; 10];
        hi[8..].fill(0.);
        let mut kinds = vec![VariableKind::Continuous; 10];
        kinds[4..8].fill(VariableKind::Binary);
        Model::new(ModelData {
            objective: vec![0., 0., 0., 0., 0.25, 0.75, 0.25, 0.75, 0., 0.],
            objective_offset: 0.,
            sense: Sense::Minimize,
            variables: Bounds::new(vec![0.; 10], hi),
            rows: Bounds::new(
                vec![
                    3.,
                    3.,
                    f64::NEG_INFINITY,
                    f64::NEG_INFINITY,
                    f64::NEG_INFINITY,
                    f64::NEG_INFINITY,
                    f64::NEG_INFINITY,
                    f64::NEG_INFINITY,
                ],
                vec![3., 3., 0., 0., 0., 0., 1., 1.],
            ),
            kinds,
            matrix: CsrMatrix::new(8, 10, ptr, indices, values),
        })
        .unwrap()
    }

    #[test]
    fn shared_resources_raise_price_bound_and_search_proves_original_model() {
        let model = small_stock_instance();
        let opts = Options::default();
        let cancel = CancellationToken::default();
        let native = NativeOptions {
            weighted_stock_search: true,
            ..NativeOptions::default()
        };
        let recognized = recognize(&model).unwrap();
        assert_eq!(recognized.groups.len(), 2);
        assert_eq!(recognized.capacities.len(), 2);
        let cold = NativeSolver::new(native.clone())
            .solve(&model, &opts, None, &cancel)
            .unwrap();
        assert_eq!(cold.status, Status::Optimal);
        assert_eq!(cold.best_bound, Some(1.));
        assert!(
            cold.evaluation
                .as_ref()
                .is_some_and(|e| e.feasible_candidate && e.objective == 1.)
        );
        let warm = WarmStart::from_primal(cold.candidate.unwrap());
        let limited = NativeSolver::new(NativeOptions {
            node_limit: Some(0),
            ..native.clone()
        })
        .solve(&model, &opts, Some(&warm), &cancel)
        .unwrap();
        assert_eq!(limited.status, Status::NodeLimit);
        assert_eq!(limited.nodes, 0);
        assert_eq!(limited.evaluation.unwrap().objective, 1.);
        let mut broken = model.data().clone();
        broken.matrix.values[0] = -4.;
        assert!(recognize(&Model::new(broken).unwrap()).is_none());
        let mut wrong_cost = model.data().clone();
        wrong_cost.objective[4] = 0.3;
        assert!(recognize(&Model::new(wrong_cost).unwrap()).is_none());
        let mut altered = model.data().clone();
        altered.objective[5] = 1.;
        let altered = Model::new(altered).unwrap();
        let finished = NativeSolver::new(native)
            .solve(&altered, &opts, None, &cancel)
            .unwrap();
        assert_eq!(finished.status, Status::Optimal);
        assert_eq!(finished.best_bound, Some(1.));
    }
}
