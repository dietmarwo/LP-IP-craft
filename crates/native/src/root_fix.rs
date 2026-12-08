//! Mixed binary fixings proven by an alternate-domain dual bound.
use crate::*;

#[derive(Default)]
pub(crate) struct Stats {
    pub tests: u64,
    pub certified: u64,
    pub implied: u64,
    pub applied: u64,
}

/// Cached opposite-face certificates from the first checked root LP.
/// Their boxes cover the global tree domain at construction time.
pub(crate) struct RetainedBounds {
    exclusions: Vec<(usize, f64, f64)>,
    last_cutoff: f64,
    pub tests: u64,
    pub sweeps: u64,
    pub applied: u64,
}

impl RetainedBounds {
    pub fn prepare(
        model: &Model,
        domain: &Bounds,
        x: &[f64],
        duals: &Duals,
        budget: &Budget<'_>,
    ) -> Result<Self> {
        let mut candidates: Vec<_> = x
            .iter()
            .enumerate()
            .filter_map(|(j, &value)| {
                let gain = oriented(model, duals.reduced_costs[j]) * (1. - 2. * value);
                (model.kinds()[j].is_integral()
                    && domain.lower[j] == 0.
                    && domain.upper[j] == 1.
                    && matches!(value, 0. | 1.)
                    && gain.is_finite()
                    && gain > 0.)
                    .then_some((j, value, gain))
            })
            .collect();
        candidates.sort_unstable_by(|a, b| b.2.total_cmp(&a.2).then(a.0.cmp(&b.0)));
        let mut retained = Self {
            exclusions: Vec::new(),
            last_cutoff: f64::INFINITY,
            tests: 0,
            sweeps: 0,
            applied: 0,
        };
        if candidates.is_empty() || budget.stop().is_some() {
            return Ok(retained);
        }
        let mut prepared = lp_ip_craft::PreparedDualBound::new(model, domain, &duals.row_duals)?;
        for (j, kept, _) in candidates.into_iter().take(2048) {
            if budget.stop().is_some() {
                break;
            }
            let opposite = 1. - kept;
            prepared.set_bound(j, opposite, opposite)?;
            retained.tests += 1;
            if let Some(bound) = prepared.bound().bound {
                retained.exclusions.push((j, kept, oriented(model, bound)));
            }
            prepared.set_bound(j, domain.lower[j], domain.upper[j])?;
        }
        retained
            .exclusions
            .sort_unstable_by(|a, b| b.2.total_cmp(&a.2).then(a.0.cmp(&b.0)));
        Ok(retained)
    }

    pub fn tighten(&mut self, domain: &Bounds, incumbent: &[f64], cutoff: f64) -> Option<Bounds> {
        if !cutoff.is_finite() || cutoff >= self.last_cutoff || self.exclusions.is_empty() {
            return None;
        }
        self.last_cutoff = cutoff;
        self.sweeps += 1;
        let mut tightened = None;
        for &(j, kept, bound) in &self.exclusions {
            if bound < cutoff {
                break;
            }
            if domain.lower[j] < domain.upper[j]
                && domain.lower[j] <= kept
                && kept <= domain.upper[j]
                && incumbent[j] == kept
            {
                let next = tightened.get_or_insert_with(|| domain.clone());
                next.lower[j] = kept;
                next.upper[j] = kept;
                self.applied += 1;
            }
        }
        tightened
    }

    pub fn certificates(&self) -> usize {
        self.exclusions.len()
    }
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
        #[cfg(feature = "work-budget")]
        if !crate::work_budget::charge(crate::WorkKind::Probe, 1) {
            break;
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
#[test]
fn retained_root_bounds_follow_the_certified_cutoff_in_both_senses() {
    let settings = NativeOptions::default();
    assert!(settings.retained_root_fixing);
    let cancel = CancellationToken::default();
    let budget = Budget {
        start: Instant::now(),
        settings: &settings,
        cancel: &cancel,
        pivots: 0,
    };
    for (sense, sign) in [(Sense::Minimize, 1.), (Sense::Maximize, -1.)] {
        let model = Model::new(lp_ip_craft::ModelData {
            sense,
            objective: vec![10. * sign, sign],
            objective_offset: 0.,
            variables: Bounds::new(vec![0.; 2], vec![1.; 2]),
            kinds: vec![lp_ip_craft::VariableKind::Binary; 2],
            matrix: lp_ip_craft::CsrMatrix::new(0, 2, vec![0], vec![], vec![]),
            rows: Bounds::new(Vec::new(), Vec::new()),
        })
        .unwrap();
        let duals = Duals {
            row_duals: Vec::new(),
            reduced_costs: model.objective().to_vec(),
        };
        let mut bounds =
            RetainedBounds::prepare(&model, model.variables(), &[0., 0.], &duals, &budget).unwrap();
        assert_eq!(bounds.certificates(), 2);
        assert!(bounds.tighten(model.variables(), &[0., 1.], 11.).is_none());
        let tightened = bounds.tighten(model.variables(), &[0., 1.], 1.).unwrap();
        assert_eq!(tightened.lower, [0., 0.]);
        assert_eq!(tightened.upper, [0., 1.]);
        assert_eq!(bounds.applied, 1);
        assert!(bounds.tighten(&tightened, &[0., 1.], 1.).is_none());
    }
}

// The opt-in root path works in original column and objective coordinates. A
// retained dual can be checked again on any descendant of its source box,
// provided that the current cutoff is no weaker than its source cutoff.
mod scoped;
pub use scoped::{Deduction, DeductionReason, RootDeductionReplay, replay_root_deductions};
pub(crate) use scoped::{RootDeductions, cutoff_bound, improving_cutoff, lattice_bound};
