//! Mixed binary fixings proven by an alternate-domain dual bound.
use crate::*;

#[derive(Default)]
pub(crate) struct Stats {
    pub tests: u64,
    pub certified: u64,
    pub implied: u64,
    pub applied: u64,
}

pub(crate) fn narrow(
    model: &Model,
    x: &[f64],
    upper: f64,
    duals: &Duals,
    budget: &Budget<'_>,
    stats: &mut Stats,
) -> Result<Option<Bounds>> {
    narrow_box(model, model.variables(), x, upper, duals, budget, stats)
}

pub(crate) fn narrow_box(
    model: &Model,
    domain: &Bounds,
    x: &[f64],
    upper: f64,
    duals: &Duals,
    budget: &Budget<'_>,
    stats: &mut Stats,
) -> Result<Option<Bounds>> {
    let mut bounds = domain.clone();
    let groups = grouped::groups(model);
    let mut group_of = vec![None; model.n()];
    for (g, columns) in groups.iter().enumerate() {
        for &j in columns {
            group_of[j] = Some(g);
        }
    }
    let mut prepared = lp_ip_craft::PreparedDualBound::new(model, &bounds, &duals.row_duals)?;
    let mut changed = Vec::new();
    let mut trials = Vec::new();
    let candidates = (0..model.n()).filter(|&j| {
        model.kinds()[j].is_integral()
            && bounds.lower[j] == 0.
            && bounds.upper[j] == 1.
            && matches!(x[j], 0. | 1.)
    });
    for j in candidates {
        let cost = oriented(model, duals.reduced_costs[j]);
        trials.push((cost * (1. - 2. * x[j]), j));
    }
    trials.sort_unstable_by(|a, b| b.0.total_cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
    for &(_, j) in trials.iter().take(2048) {
        if budget.stop().is_some() {
            break;
        }
        let other = 1. - x[j];
        // Implied peer exclusions give a stronger bound on the alternative
        // of selecting a choice. Every peer follows from the exactly-one row.
        let peers = group_of[j]
            .filter(|_| other == 1.)
            .map_or([].as_slice(), |g| groups[g].as_slice());
        if peers.iter().any(|&i| i != j && bounds.lower[i] > 0.) {
            continue;
        }
        prepared.set_bound(j, other, other)?;
        for &i in peers.iter().filter(|&&i| i != j && bounds.upper[i] > 0.) {
            prepared.set_bound(i, 0., 0.)?;
        }
        stats.tests += 1;
        let prune = prepared
            .bound()
            .bound
            .is_some_and(|b| oriented(model, b) >= upper);
        for &i in peers.iter().filter(|&&i| i != j && bounds.upper[i] > 0.) {
            prepared.set_bound(i, bounds.lower[i], bounds.upper[i])?;
        }
        if prune {
            bounds.lower[j] = x[j];
            bounds.upper[j] = x[j];
            changed.push(j);
        }
        prepared.set_bound(j, bounds.lower[j], bounds.upper[j])?;
    }
    if changed.is_empty() {
        return Ok(None);
    }
    stats.certified += changed.len() as u64;
    let before = changed.len();
    let mut domain = propagate::Domain::new(model, true, 0.);
    if !domain.apply(&mut bounds, &mut changed, budget) {
        return Ok(None);
    }
    stats.implied += (changed.len() - before) as u64;
    Ok(Some(bounds))
}

/// Work charged to the root and its normal solve limits.
#[derive(Default)]
pub(crate) struct ProbeStats {
    pub tests: u64,
    pub fixed: u64,
    pub pivots: u64,
}

pub(crate) fn probe(
    model: &Model,
    lp: &mut Lp,
    seed: &[f64],
    upper: f64,
    nodes: &mut u64,
    budget: &mut Budget<'_>,
    stats: &mut ProbeStats,
) -> Result<Option<Bounds>> {
    let limit = budget.settings.root_probe_limit;
    let mut bounds = model.variables().clone();
    let groups = grouped::groups(model);
    let mut group_of = vec![None; model.n()];
    for (g, columns) in groups.iter().enumerate() {
        for &j in columns {
            group_of[j] = Some(g);
        }
    }
    let duals = lp.duals(model);
    let mut order: Vec<_> = (0..model.n())
        .filter(|&j| {
            model.kinds()[j].is_integral()
                && bounds.lower[j] == 0.
                && bounds.upper[j] == 1.
                && matches!(seed[j], 0. | 1.)
        })
        .collect();
    let score = |j: usize| oriented(model, duals.reduced_costs[j]) * (1. - 2. * seed[j]);
    order.sort_by(|&a, &b| score(b).total_cmp(&score(a)).then(a.cmp(&b)));
    let basis = lp.snapshot();
    let mut alternate = bounds.clone();
    let mut tightened = Vec::new();
    let total_cap = budget.pivots.saturating_add(limit as u64 * 12);
    for j in order.into_iter().take(limit) {
        if budget.stop().is_some()
            || budget.settings.node_limit.is_some_and(|n| *nodes >= n)
            || budget.pivots >= total_cap
        {
            break;
        }
        let other = 1. - seed[j];
        let peers = group_of[j]
            .filter(|_| other == 1.)
            .map_or([].as_slice(), |g| groups[g].as_slice());
        if peers.iter().any(|&i| i != j && bounds.lower[i] > 0.) {
            continue;
        }
        alternate.lower[j] = other;
        alternate.upper[j] = other;
        lp.set_bound(j, other, other)?;
        for &i in peers.iter().filter(|&&i| i != j && bounds.upper[i] > 0.) {
            alternate.upper[i] = 0.;
            lp.set_bound(i, 0., 0.)?;
        }
        let settings = NativeOptions {
            iteration_limit: Some(
                total_cap.min(
                    budget
                        .settings
                        .iteration_limit
                        .unwrap_or(u64::MAX)
                        .min(budget.pivots.saturating_add(64)),
                ),
            ),
            ..budget.settings.clone()
        };
        let mut attempt = Budget {
            settings: &settings,
            ..*budget
        };
        let outcome = lp.solve(&mut attempt, false)?;
        *nodes += 1;
        stats.tests += 1;
        stats.pivots += attempt.pivots - budget.pivots;
        budget.pivots = attempt.pivots;
        let excluded = match outcome {
            Status::Infeasible => lp.infeasibility_verified(),
            Status::Optimal => node_dual_bound(model, &alternate, &lp.duals(model), false)?
                .is_some_and(|b| b >= upper),
            _ => false,
        };
        for &i in peers.iter().filter(|&&i| i != j && bounds.upper[i] > 0.) {
            alternate.upper[i] = bounds.upper[i];
            lp.set_bound(i, bounds.lower[i], bounds.upper[i])?;
        }
        if excluded {
            bounds.lower[j] = seed[j];
            bounds.upper[j] = seed[j];
            tightened.push(j);
        }
        alternate.lower[j] = bounds.lower[j];
        alternate.upper[j] = bounds.upper[j];
        lp.set_bound(j, bounds.lower[j], bounds.upper[j])?;
        lp.restore(&basis);
    }
    if tightened.is_empty() {
        return Ok(None);
    }
    let mut domain = propagate::Domain::new(model, true, 0.);
    if !domain.apply(&mut bounds, &mut tightened, budget)
        || seed
            .iter()
            .enumerate()
            .any(|(j, &v)| v < bounds.lower[j] || v > bounds.upper[j])
    {
        lp.set_bounds(&model.variables().lower, &model.variables().upper)?;
        return Ok(None);
    }
    stats.fixed += tightened.len() as u64;
    Ok(Some(bounds))
}

#[cfg(test)]
mod tests {
    use super::*;
    use lp_ip_craft::{CsrMatrix, ModelData, VariableKind};

    #[test]
    fn proof_keeps_a_mixed_incumbent_and_its_improving_branches() {
        let data = ModelData {
            sense: Sense::Minimize,
            objective: vec![1. / 8., 0., 0.5],
            objective_offset: 0.25,
            variables: Bounds::new(vec![0.; 3], vec![1., 1., 2.]),
            kinds: vec![
                VariableKind::Binary,
                VariableKind::Binary,
                VariableKind::Continuous,
            ],
            rows: Bounds::new(vec![1.], vec![1.]),
            matrix: CsrMatrix::from_dense(1, 3, &[1., 1., 0.]).unwrap(),
        };
        let model = Model::new(data).unwrap();
        let duals = Duals {
            row_duals: vec![0.],
            reduced_costs: model.objective().to_vec(),
        };
        let settings = NativeOptions::default();
        let cancel = CancellationToken::default();
        let budget = Budget {
            start: Instant::now(),
            settings: &settings,
            cancel: &cancel,
            pivots: 0,
        };
        let mut stats = Stats::default();
        let bounds = narrow(&model, &[0., 1., 0.], 0.25, &duals, &budget, &mut stats)
            .unwrap()
            .unwrap();
        assert_eq!(bounds.upper, [0., 1., 2.]);
        assert_eq!(bounds.lower, [0., 1., 0.]);
        assert_eq!(stats.certified, 2);
        assert!(
            narrow(
                &model,
                &[1., 0., 0.],
                0.375,
                &duals,
                &budget,
                &mut Stats::default()
            )
            .unwrap()
            .is_none()
        );
    }
}
