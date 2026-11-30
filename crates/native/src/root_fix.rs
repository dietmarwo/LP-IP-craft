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
        if peers.iter().any(|&i| i != j && bounds.lower[i] == 1.) {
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
