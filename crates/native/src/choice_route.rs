//! Incumbent improvement using chains of time-compatible one-hot choices.
use crate::{Budget, Model, Options, Result, choice_mass, grouped, primal};
use std::collections::BTreeSet;

const MAX_LEGS: usize = 16;
const LABEL_WORK: usize = 250_000;

struct Route {
    groups: Vec<usize>,
    cap: f64,
}

#[derive(Clone, Copy)]
struct Label {
    fuel: f64,
    reward: f64,
    columns: [usize; MAX_LEGS],
}

struct Layout {
    groups: Vec<Vec<usize>>,
    definitions: grouped::ValueDefinitions,
    departures: Vec<f64>,
    arrivals: Vec<f64>,
    fuel: Vec<f64>,
    routes: Vec<Route>,
    slack_epochs: Vec<(usize, usize)>,
}

struct Link {
    arrivals: Vec<usize>,
    departures: Vec<usize>,
}

struct Chain {
    groups: Vec<Vec<usize>>,
    links: Vec<Link>,
    cap: f64,
}

/// Remove transfers that cannot belong to a compatible path within its fuel
/// cap. The passes compute lower bounds on fuel through each allowed option.
pub(crate) struct Domain {
    chains: Vec<Chain>,
    arrivals: Vec<f64>,
    departures: Vec<f64>,
    fuel: Vec<f64>,
    available: Vec<bool>,
    forward: Vec<f64>,
    backward: Vec<f64>,
}

impl Domain {
    pub(crate) fn read(model: &Model, budget: &Budget<'_>) -> Self {
        let layout = Layout::read(model, budget);
        let chains = layout
            .routes
            .iter()
            .map(|route| {
                let groups: Vec<_> = route
                    .groups
                    .iter()
                    .map(|&g| layout.groups[g].clone())
                    .collect();
                let links = groups
                    .windows(2)
                    .map(|pair| {
                        let mut arrivals = pair[0].clone();
                        let mut departures = pair[1].clone();
                        arrivals
                            .sort_by(|&a, &b| layout.arrivals[a].total_cmp(&layout.arrivals[b]));
                        departures.sort_by(|&a, &b| {
                            layout.departures[a].total_cmp(&layout.departures[b])
                        });
                        Link {
                            arrivals,
                            departures,
                        }
                    })
                    .collect();
                Chain {
                    groups,
                    links,
                    cap: route.cap,
                }
            })
            .collect();
        Self {
            chains,
            arrivals: layout.arrivals,
            departures: layout.departures,
            fuel: layout.fuel,
            available: vec![false; model.n()],
            forward: vec![0.; model.n()],
            backward: vec![0.; model.n()],
        }
    }

    pub(crate) fn apply(
        &mut self,
        bounds: &mut crate::Bounds,
        changed: &mut Vec<usize>,
        budget: &Budget<'_>,
    ) -> bool {
        for chain in &self.chains {
            if budget.stop().is_some() {
                break;
            }
            for group in &chain.groups {
                let mut forced = None;
                for &j in group {
                    if bounds.lower[j] > 0. && forced.replace(j).is_some() {
                        return false;
                    }
                }
                for &j in group {
                    self.available[j] = bounds.upper[j] >= 1. && forced.is_none_or(|f| f == j);
                }
            }
            for &j in &chain.groups[0] {
                self.forward[j] = if self.available[j] {
                    self.fuel[j]
                } else {
                    f64::INFINITY
                };
            }
            for link in &chain.links {
                let mut preceding = link.arrivals.iter().peekable();
                let mut best = f64::INFINITY;
                for &j in &link.departures {
                    while let Some(&&i) = preceding.peek() {
                        if self.arrivals[i] > self.departures[j] {
                            break;
                        }
                        best = best.min(self.forward[i]);
                        preceding.next();
                    }
                    self.forward[j] = if self.available[j] {
                        fuel_sum(best, self.fuel[j])
                    } else {
                        f64::INFINITY
                    };
                }
            }
            for &j in chain.groups.last().unwrap() {
                self.backward[j] = 0.;
            }
            for link in chain.links.iter().rev() {
                let mut following = link.departures.iter().rev().peekable();
                let mut best = f64::INFINITY;
                for &j in link.arrivals.iter().rev() {
                    while let Some(&&i) = following.peek() {
                        if self.departures[i] < self.arrivals[j] {
                            break;
                        }
                        if self.available[i] {
                            best = best.min(fuel_sum(self.fuel[i], self.backward[i]));
                        }
                        following.next();
                    }
                    self.backward[j] = best;
                }
            }
            for group in &chain.groups {
                let mut possible = false;
                for &j in group {
                    if bounds.upper[j] <= 0. {
                        continue;
                    }
                    if fuel_sum(self.forward[j], self.backward[j]) > chain.cap {
                        if bounds.lower[j] > 0. {
                            return false;
                        }
                        bounds.upper[j] = 0.;
                        changed.push(j);
                    } else {
                        possible = true;
                    }
                }
                if !possible {
                    return false;
                }
            }
        }
        true
    }
}

fn fuel_sum(a: f64, b: f64) -> f64 {
    if !a.is_finite() || !b.is_finite() {
        // Infinity is the sentinel for lack of path support.
        f64::INFINITY
    } else if a == 0. || b == 0. {
        a + b
    } else {
        crate::root::down(a + b)
    }
}

impl Layout {
    fn read(model: &Model, budget: &Budget<'_>) -> Self {
        let groups = grouped::groups_with_fixed(model);
        let definitions = grouped::definitions_with_aliases(model, &groups, budget);
        let mut owners = vec![None; model.n()];
        let mut arrivals = vec![0.; model.n()];
        let mut departures = vec![0.; model.n()];
        let mut fuel = vec![0.; model.n()];
        for (i, group) in groups.iter().enumerate() {
            for &column in group {
                owners[column] = Some(i);
            }
        }
        let matrix = model.matrix();
        let row = |i: usize| matrix.pattern.indptr[i]..matrix.pattern.indptr[i + 1];
        let mut links = BTreeSet::new();
        let mut slack_epochs = Vec::new();
        for i in 0..model.m() {
            if budget.stop().is_some() {
                break;
            }
            if model.rows().upper[i] != 0. || !model.rows().lower[i].is_infinite() {
                continue;
            }
            let indices = &matrix.pattern.indices[row(i)];
            let (left, right) = match &matrix.values[row(i)] {
                [1., -1.] => (indices[0], indices[1]),
                [-1., 1.] => (indices[1], indices[0]),
                _ => continue,
            };
            match (&definitions[left], &definitions[right]) {
                (Some((from, times)), Some((to, next))) if from != to => {
                    links.insert((*from, *to, left, right));
                    for &(column, value) in times {
                        arrivals[column] = value;
                    }
                    for &(column, value) in next {
                        departures[column] = value;
                    }
                }
                (Some(_), None)
                    if !model.kinds()[right].is_integral() && model.objective()[right] == 0. =>
                {
                    slack_epochs.push((left, right));
                }
                _ => {}
            }
        }
        let mut next = vec![Vec::new(); groups.len()];
        let mut predecessors = vec![0; groups.len()];
        for (a, b, _, _) in links {
            next[a].push(b);
            predecessors[b] += 1;
        }
        let mut routes = Vec::new();
        for start in 0..groups.len() {
            if budget.stop().is_some() {
                break;
            }
            if predecessors[start] != 0 || next[start].len() != 1 {
                continue;
            }
            let mut path = vec![start];
            let mut at = start;
            while let [to] = next[at].as_slice() {
                if predecessors[*to] != 1 || path.len() > MAX_LEGS {
                    break;
                }
                at = *to;
                path.push(at);
            }
            if !next[at].is_empty() || path.len() < 2 || path.len() > MAX_LEGS {
                continue;
            }
            // A nonnegative upper row across the whole route supplies fuel
            // costs. Any extra model constraints are checked on the proposal.
            for i in 0..model.m() {
                let upper = model.rows().upper[i];
                if !upper.is_finite() || upper <= 0. || model.rows().lower[i].is_finite() {
                    continue;
                }
                let indices = &matrix.pattern.indices[row(i)];
                let coefficients = &matrix.values[row(i)];
                let count: usize = path.iter().map(|&g| groups[g].len()).sum();
                if indices.len() != count || coefficients.iter().any(|&a| a < 0.) {
                    continue;
                }
                if indices
                    .iter()
                    .all(|&j| owners[j].is_some_and(|g| path.contains(&g)))
                {
                    for (&j, &a) in indices.iter().zip(coefficients) {
                        fuel[j] = a;
                    }
                    routes.push(Route {
                        groups: path,
                        cap: upper,
                    });
                    break;
                }
            }
        }
        Self {
            groups,
            definitions,
            departures,
            arrivals,
            fuel,
            routes,
            slack_epochs,
        }
    }

    fn best_response(
        &self,
        model: &Model,
        route: &Route,
        reward: &[f64],
        budget: &Budget<'_>,
        remaining: &mut usize,
    ) -> Option<Label> {
        let mut previous: Vec<(usize, Vec<Label>)> = Vec::new();
        for (leg, &group) in route.groups.iter().enumerate() {
            if budget.stop().is_some() {
                return None;
            }
            let mut layer = Vec::new();
            for &j in &self.groups[group] {
                if model.variables().upper[j] < 1. {
                    continue;
                }
                let fuel = self.fuel[j];
                let mut labels = Vec::new();
                if leg == 0 && fuel <= route.cap {
                    let mut columns = [0; MAX_LEGS];
                    columns[0] = j;
                    labels.push(Label {
                        fuel,
                        reward: reward[j],
                        columns,
                    });
                }
                for (i, endings) in &previous {
                    if self.arrivals[*i] > self.departures[j] {
                        continue;
                    }
                    if endings.len() > *remaining {
                        *remaining = 0;
                        return None;
                    }
                    *remaining -= endings.len();
                    for &label in endings {
                        let fuel = label.fuel + fuel;
                        if fuel <= route.cap {
                            let mut columns = label.columns;
                            columns[leg] = j;
                            labels.push(Label {
                                fuel,
                                reward: label.reward + reward[j],
                                columns,
                            });
                        }
                    }
                }
                labels.sort_unstable_by(|a, b| {
                    a.fuel
                        .total_cmp(&b.fuel)
                        .then_with(|| b.reward.total_cmp(&a.reward))
                        .then_with(|| a.columns.cmp(&b.columns))
                });
                let mut best = f64::NEG_INFINITY;
                labels.retain(|label| {
                    if label.reward <= best {
                        return false;
                    }
                    best = label.reward;
                    true
                });
                if !labels.is_empty() {
                    layer.push((j, labels));
                }
            }
            previous = layer;
        }
        previous
            .into_iter()
            .flat_map(|(_, labels)| labels)
            .max_by(|a, b| {
                a.reward
                    .total_cmp(&b.reward)
                    .then_with(|| b.fuel.total_cmp(&a.fuel))
                    .then_with(|| b.columns.cmp(&a.columns))
            })
    }

    fn candidate(
        &self,
        route: &Route,
        label: &Label,
        pairs: &[choice_mass::Pair],
        base: &[f64],
    ) -> Vec<f64> {
        let mut point = base.to_vec();
        for (leg, &group) in route.groups.iter().enumerate() {
            for &j in &self.groups[group] {
                point[j] = f64::from(j == label.columns[leg]);
            }
        }
        self.fill(pairs, &mut point);
        point
    }

    fn fill(&self, pairs: &[choice_mass::Pair], point: &mut [f64]) {
        for (column, definition) in self.definitions.iter().enumerate() {
            if let Some((_, dates)) = definition {
                point[column] = dates.iter().map(|&(j, v)| point[j] * v).sum();
            }
        }
        for &(left, right) in &self.slack_epochs {
            point[right] = point[right].max(point[left]);
        }
        for p in pairs {
            let difference = point[p.epochs[0]] - point[p.epochs[1]];
            point[p.mass] = p.rate * difference.abs();
            if difference != 0. {
                point[p.switch] = f64::from(difference > 0.);
            }
        }
    }

    fn cold_seed(
        &self,
        model: &Model,
        pairs: &[choice_mass::Pair],
        budget: &Budget<'_>,
        remaining: &mut usize,
    ) -> Option<Vec<f64>> {
        if self.routes.iter().map(|r| r.groups.len()).sum::<usize>() != self.groups.len()
            || self.routes.is_empty()
        {
            return None;
        }
        let mut point: Vec<_> = model
            .variables()
            .lower
            .iter()
            .zip(&model.variables().upper)
            .map(|(&l, &u)| 0.0f64.clamp(l, u))
            .collect();
        let zero = vec![0.; point.len()];
        for route in &self.routes {
            let label = self.best_response(model, route, &zero, budget, remaining)?;
            for (leg, &group) in route.groups.iter().enumerate() {
                for &column in &self.groups[group] {
                    point[column] = f64::from(column == label.columns[leg]);
                }
            }
        }
        self.fill(pairs, &mut point);
        Some(point)
    }
}

pub(crate) fn improve(
    model: &Model,
    pairs: &[choice_mass::Pair],
    options: &Options,
    budget: &Budget<'_>,
    seed: &mut Option<Vec<f64>>,
) -> Result<(u64, usize)> {
    if pairs.is_empty() {
        return Ok((0, 0));
    }
    let layout = Layout::read(model, budget);
    let mut improvements = 0;
    let mut work = 0;
    if seed.is_none() {
        let mut remaining = LABEL_WORK;
        if let Some(point) = layout.cold_seed(model, pairs, budget, &mut remaining) {
            improvements += u64::from(primal::candidate(model, point, options, seed, None)?);
        }
        work += LABEL_WORK - remaining;
    }
    let Some(initial) = seed.clone() else {
        return Ok((improvements, work));
    };
    for trial in 0..budget.settings.choice_route_restarts.clamp(1, 6) {
        let mut proposal = Some(initial.clone());
        let mut remaining = LABEL_WORK;
        let change = coordinate(
            model,
            pairs,
            options,
            budget,
            &layout,
            (trial, &mut remaining),
            &mut proposal,
        )?;
        if trial == 0 {
            *seed = proposal;
            improvements += change;
        } else if let Some(point) = proposal {
            improvements += u64::from(primal::candidate(model, point, options, seed, None)?);
        }
        work += LABEL_WORK - remaining;
        if budget.stop().is_some() {
            break;
        }
    }
    Ok((improvements, work))
}

fn coordinate(
    model: &Model,
    pairs: &[choice_mass::Pair],
    options: &Options,
    budget: &Budget<'_>,
    layout: &Layout,
    (trial, remaining): (usize, &mut usize),
    seed: &mut Option<Vec<f64>>,
) -> Result<u64> {
    let mut improvements = 0;
    let mut reward = vec![0.; model.n()];
    for _ in 0..budget.settings.choice_route_passes.min(12) {
        let mut changed = false;
        for i in 0..layout.routes.len() {
            if *remaining == 0 || budget.stop().is_some() {
                return Ok(improvements);
            }
            let index = (i + trial / 2) % layout.routes.len();
            let route = &layout.routes[if trial % 2 == 0 {
                index
            } else {
                layout.routes.len() - 1 - index
            }];
            let base = seed.as_ref().unwrap();
            reward.fill(0.);
            for p in pairs {
                let [a, b] = p.epochs;
                let order = if base[a] >= base[b] { 1. } else { -1. };
                let owner = |j: usize| layout.definitions[j].as_ref().map(|d| d.0);
                let internal = [a, b].map(|j| owner(j).is_some_and(|g| route.groups.contains(&g)));
                let weight = -crate::oriented(model, model.objective()[p.mass]) * p.rate;
                for (index, (here, other, sign)) in
                    [(a, b, order), (b, a, -order)].into_iter().enumerate()
                {
                    if !internal[index] {
                        continue;
                    }
                    for &(j, epoch) in &layout.definitions[here].as_ref().unwrap().1 {
                        reward[j] += weight
                            * if internal[1 - index] {
                                sign * epoch
                            } else {
                                (epoch - base[other]).abs()
                            };
                    }
                }
            }
            let Some(label) = layout.best_response(model, route, &reward, budget, remaining) else {
                continue;
            };
            let point = layout.candidate(route, &label, pairs, base);
            if primal::candidate(model, point, options, seed, None)? {
                improvements += 1;
                changed = true;
            }
        }
        if !changed {
            break;
        }
    }
    Ok(improvements)
}
