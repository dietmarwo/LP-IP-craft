use crate::{dyadic::Dy, *};

const SNAPSHOTS: usize = 8;
const ROUNDS: usize = 32;
const TESTS: usize = 65_536;
const EXACT_INTEGER: f64 = 4_503_599_627_370_496.;

#[derive(Clone, Copy, Debug)]
pub enum DeductionReason {
    Integrality,
    ReducedCost(usize),
    Row(usize),
    Implication,
    Clique,
    Objective,
    ObjectiveClique,
}

#[derive(Clone, Debug)]
pub struct Deduction {
    pub column: usize,
    pub lower: f64,
    pub upper: f64,
    pub reason: DeductionReason,
    pub cutoff: f64,
}

pub(crate) struct DeductionRound {
    pub bounds: Bounds,
    pub changes: Vec<Deduction>,
    pub complete: bool,
    pub conflict: Option<DeductionReason>,
    pub cutoff: f64,
    pub tests: usize,
}

struct Snapshot {
    serial: usize,
    source: Bounds,
    cutoff: Option<f64>,
    duals: Vec<f64>,
    sides: Vec<(usize, bool)>,
}

#[derive(Default)]
pub(crate) struct RootDeductions {
    snapshots: Vec<Snapshot>,
    observed: usize,
}

fn proof_work(budget: &Budget<'_>) -> bool {
    let available = budget.stop().is_none();
    #[cfg(feature = "work-budget")]
    let available = available && crate::work_budget::charge(crate::WorkKind::Propagation, 1);
    available
}

/// Every improving solution is in the restricted box. Solutions omitted by
/// the box have objective at least the cutoff, in minimization orientation.
pub(crate) fn cutoff_bound(restricted: f64, cutoff: f64, upper: f64) -> Option<f64> {
    (restricted.is_finite() && cutoff.is_finite() && upper.is_finite())
        .then(|| restricted.min(cutoff).min(upper))
}

fn lattice_offset(model: &Model, lattice: bool) -> Option<f64> {
    (lattice
        && model
            .objective()
            .iter()
            .zip(model.kinds())
            .all(|(&cost, kind)| cost == 0. || (kind.is_integral() && cost.fract() == 0.)))
    .then(|| oriented(model, model.objective_offset()))
}

/// Round a verified minimization-oriented bound in an actual objective lattice.
/// Every integral-coefficient objective term is an integer even on an open
/// domain. Only the endpoint calculation needs a representable local band.
pub(crate) fn lattice_bound(model: &Model, bound: f64, lattice: bool) -> f64 {
    let Some(offset) = lattice_offset(model, lattice).and_then(Dy::from_f64) else {
        return bound;
    };
    let rounded = Dy::from_f64(bound)
        .and_then(|b| b.sub(&offset))
        .and_then(|b| b.bracket())
        .filter(|(l, _)| l.abs() < EXACT_INTEGER)
        .and_then(|(l, _)| Dy::from_f64(l.ceil()))
        .and_then(|c| c.add(&offset))
        .and_then(|c| c.bracket())
        .map_or(bound, |(lower, _)| lower);
    bound.max(rounded)
}

/// When every feasible objective is offset + integer, compute the smallest
/// representable threshold above the largest strictly improving lattice point.
pub(crate) fn improving_cutoff(model: &Model, upper: f64, lattice: bool) -> f64 {
    let Some(offset) = lattice_offset(model, lattice) else {
        return upper;
    };
    let Some((lower, high)) = Dy::from_f64(upper)
        .and_then(|u| u.sub(&Dy::from_f64(offset)?))
        .and_then(|d| d.bracket())
    else {
        return upper;
    };
    if high.abs() >= EXACT_INTEGER || lower.ceil() != high.ceil() {
        return upper;
    }
    let Some(last) = Dy::from_f64(high.ceil() - 1.)
        .and_then(|i| i.add(&Dy::from_f64(offset)?))
        .and_then(|v| v.upper())
    else {
        return upper;
    };
    root::up(last).min(upper)
}

impl RootDeductions {
    pub(crate) fn observe(
        &mut self,
        model: &Model,
        domain: &Bounds,
        x: &[f64],
        duals: &Duals,
        inherited_cutoff: Option<f64>,
        budget: &Budget<'_>,
    ) -> Result<Option<f64>> {
        if !proof_work(budget) {
            return Ok(None);
        }
        domain.validate(model.n(), "root snapshot box")?;
        if x.len() != model.n()
            || duals.reduced_costs.len() != model.n()
            || inherited_cutoff.is_some_and(|cutoff| !cutoff.is_finite())
            || (0..model.n()).any(|j| {
                domain.lower[j] < model.variables().lower[j]
                    || domain.upper[j] > model.variables().upper[j]
            })
        {
            return Err(lp_ip_craft::Error::InvalidInput(
                "invalid root LP snapshot".into(),
            ));
        }
        let prepared = lp_ip_craft::PreparedDualBound::new(model, domain, &duals.row_duals)?;
        let bound = prepared.bound().bound.map(|b| oriented(model, b));
        let mut sides = Vec::new();
        for (j, &kind) in model.kinds().iter().enumerate() {
            if !kind.is_integral() || domain.lower[j].ceil() >= domain.upper[j].floor() {
                continue;
            }
            let Some((rl, ru)) = prepared.residual_interval(j) else {
                continue;
            };
            if rl > 0. {
                sides.push((j, true));
            } else if ru < 0. {
                sides.push((j, false));
            }
        }
        if sides.is_empty() {
            return Ok(bound);
        }
        if self.snapshots.iter().any(|s| {
            s.duals == duals.row_duals
                && s.cutoff == inherited_cutoff
                && s.source.lower == domain.lower
                && s.source.upper == domain.upper
        }) {
            return Ok(bound);
        }
        if self.snapshots.len() >= SNAPSHOTS {
            // Keep the earliest broad-box certificate and the recent prices.
            self.snapshots.remove(1);
        }
        self.snapshots.push(Snapshot {
            serial: self.observed,
            source: domain.clone(),
            cutoff: inherited_cutoff,
            duals: duals.row_duals.clone(),
            sides,
        });
        self.observed += 1;
        Ok(bound)
    }

    pub(crate) fn apply(
        &mut self,
        model: &Model,
        domain: &Bounds,
        incumbent: Option<&[f64]>,
        cutoff: f64,
        budget: &Budget<'_>,
    ) -> Result<DeductionRound> {
        self.apply_with_implications(model, domain, incumbent, cutoff, None, budget)
    }

    pub(crate) fn apply_with_implications(
        &mut self,
        model: &Model,
        domain: &Bounds,
        incumbent: Option<&[f64]>,
        cutoff: f64,
        mut implications: Option<&mut implications::Store>,
        budget: &Budget<'_>,
    ) -> Result<DeductionRound> {
        domain.validate(model.n(), "root replay box")?;
        let mut round = DeductionRound {
            bounds: domain.clone(),
            changes: Vec::new(),
            complete: false,
            conflict: None,
            cutoff,
            tests: 0,
        };
        if !cutoff.is_finite()
            || incumbent.is_some_and(|x| !preserves(domain, x))
            || !presolve::supported_arithmetic()
            || !proof_work(budget)
        {
            return Ok(round);
        }
        for (j, kind) in model.kinds().iter().enumerate() {
            if !kind.is_integral() {
                continue;
            }
            if !proof_work(budget) {
                return Ok(round);
            }
            let l = round.bounds.lower[j].ceil();
            let u = round.bounds.upper[j].floor();
            if l > u {
                round.conflict = Some(DeductionReason::Integrality);
                round.complete = true;
                return Ok(round);
            }
            if incumbent.is_none_or(|x| l <= x[j] && x[j] <= u) {
                round.tighten(j, l, u, DeductionReason::Integrality);
            }
        }
        let cliques = cliques::Table::extract(model, 0., budget);
        let objective: (Vec<_>, Vec<_>) = model
            .objective()
            .iter()
            .enumerate()
            .filter(|&(_, c)| *c != 0.)
            .map(|(j, &c)| (j, oriented(model, c)))
            .unzip();
        let objective_rhs = Dy::from_f64(cutoff)
            .and_then(|c| c.sub(&Dy::from_f64(oriented(model, model.objective_offset()))?));
        for _ in 0..ROUNDS {
            let before = round.changes.len();
            for snapshot in &self.snapshots {
                if snapshot.cutoff.is_some_and(|c| cutoff > c)
                    || !(0..model.n()).all(|j| {
                        round.bounds.lower[j] >= snapshot.source.lower[j]
                            && round.bounds.upper[j] <= snapshot.source.upper[j]
                    })
                {
                    continue;
                }
                if !proof_work(budget) {
                    return Ok(round);
                }
                let mut proof =
                    lp_ip_craft::PreparedDualBound::new(model, &round.bounds, &snapshot.duals)?;
                if proof
                    .bound()
                    .bound
                    .is_some_and(|b| oriented(model, b) >= cutoff)
                {
                    round.conflict = Some(DeductionReason::ReducedCost(snapshot.serial));
                    round.complete = true;
                    return Ok(round);
                }
                for &(j, upper) in &snapshot.sides {
                    if !search_face(
                        model,
                        &mut round,
                        &mut proof,
                        j,
                        upper,
                        incumbent.map(|x| x[j]),
                        snapshot.serial,
                        budget,
                    )? {
                        return Ok(round);
                    }
                }
            }
            if let Some(rhs) = &objective_rhs {
                if !propagate_side(
                    model,
                    &mut round,
                    incumbent,
                    &objective.0,
                    &objective.1,
                    1.,
                    rhs,
                    DeductionReason::Objective,
                    budget,
                ) {
                    return Ok(round);
                }
            }
            if !propagate_rows(model, &mut round, incumbent, budget) {
                return Ok(round);
            }
            if let Some(store) = &mut implications {
                if !propagate_links(
                    &mut round,
                    incumbent,
                    DeductionReason::Implication,
                    |b, c| store.apply(b, c, budget),
                ) {
                    return Ok(round);
                }
            }
            if !propagate_links(&mut round, incumbent, DeductionReason::Clique, |b, c| {
                cliques.propagate(b, c, budget)
            }) {
                return Ok(round);
            }
            if !objective_cliques(model, &cliques, &mut round, incumbent, budget) {
                return Ok(round);
            }
            if before == round.changes.len() {
                round.complete = budget.stop().is_none();
                break;
            }
        }
        Ok(round)
    }
}

fn preserves(box_: &Bounds, x: &[f64]) -> bool {
    x.len() == box_.lower.len()
        && x.iter().enumerate().all(|(j, &value)| {
            value.is_finite() && value >= box_.lower[j] && value <= box_.upper[j]
        })
}

impl DeductionRound {
    fn tighten(&mut self, j: usize, l: f64, u: f64, reason: DeductionReason) {
        if l > self.bounds.lower[j] || u < self.bounds.upper[j] {
            self.bounds.lower[j] = l;
            self.bounds.upper[j] = u;
            self.changes.push(Deduction {
                column: j,
                lower: l,
                upper: u,
                reason,
                cutoff: self.cutoff,
            });
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn search_face(
    model: &Model,
    round: &mut DeductionRound,
    proof: &mut lp_ip_craft::PreparedDualBound,
    j: usize,
    upper: bool,
    kept: Option<f64>,
    serial: usize,
    budget: &Budget<'_>,
) -> Result<bool> {
    let (l, u) = (round.bounds.lower[j], round.bounds.upper[j]);
    let sign = if upper { 1. } else { -1. };
    let target = if upper { u.floor() } else { -l.ceil() };
    let start = if upper { l } else { -u };
    let base = kept
        .map_or(start, |x| sign * x)
        .ceil()
        .max(-EXACT_INTEGER + 1.);
    if target <= base || !base.is_finite() || base.abs() >= EXACT_INTEGER {
        return Ok(true);
    }
    let end = target.min(EXACT_INTEGER - 1.) as i64;
    let mut left = base as i64 + 1;
    let mut right = end;
    let mut excluded = None;
    while left <= right {
        if round.tests >= TESTS || !proof_work(budget) {
            proof.set_bound(j, l, u)?;
            return Ok(false);
        }
        let mid = left + (right - left) / 2;
        let endpoint = sign * mid as f64;
        let (tl, tu) = if upper { (endpoint, u) } else { (l, endpoint) };
        proof.set_bound(j, tl, tu)?;
        round.tests += 1;
        if proof
            .bound()
            .bound
            .is_some_and(|b| oriented(model, b) >= round.cutoff)
        {
            excluded = Some(mid);
            right = mid - 1;
        } else {
            left = mid + 1;
        }
    }
    let (l, u) = match excluded {
        Some(at) if upper => (l, (at - 1) as f64),
        Some(at) => (-((at - 1) as f64), u),
        None => (l, u),
    };
    proof.set_bound(j, l, u)?;
    round.tighten(j, l, u, DeductionReason::ReducedCost(serial));
    Ok(true)
}

fn propagate_links(
    round: &mut DeductionRound,
    incumbent: Option<&[f64]>,
    reason: DeductionReason,
    propagate: impl FnOnce(&mut Bounds, &mut Vec<usize>) -> bool,
) -> bool {
    let mut bounds = round.bounds.clone();
    let mut columns: Vec<_> = (0..bounds.lower.len())
        .filter(|&j| implications::fixed_literal(&bounds, j).is_some())
        .collect();
    if !propagate(&mut bounds, &mut columns) {
        round.conflict = Some(reason);
        round.complete = true;
        return false;
    }
    if incumbent.is_some_and(|x| !preserves(&bounds, x)) {
        return false;
    }
    columns.sort_unstable();
    columns.dedup();
    for j in columns {
        round.tighten(j, bounds.lower[j], bounds.upper[j], reason);
    }
    true
}

fn propagate_rows(
    model: &Model,
    round: &mut DeductionRound,
    incumbent: Option<&[f64]>,
    budget: &Budget<'_>,
) -> bool {
    let matrix = model.matrix();
    for i in 0..model.m() {
        let range = matrix.pattern.indptr[i]..matrix.pattern.indptr[i + 1];
        let columns = &matrix.pattern.indices[range.clone()];
        let coefficients = &matrix.values[range];
        for (side, sign) in [(model.rows().upper[i], 1.), (model.rows().lower[i], -1.)] {
            let Some(rhs) = Dy::from_f64(sign * side) else {
                continue;
            };
            if !propagate_side(
                model,
                round,
                incumbent,
                columns,
                coefficients,
                sign,
                &rhs,
                DeductionReason::Row(i),
                budget,
            ) {
                return false;
            }
        }
    }
    true
}

#[allow(clippy::too_many_arguments)]
fn propagate_side(
    model: &Model,
    round: &mut DeductionRound,
    incumbent: Option<&[f64]>,
    columns: &[usize],
    coefficients: &[f64],
    sign: f64,
    rhs: &Dy,
    reason: DeductionReason,
    budget: &Budget<'_>,
) -> bool {
    let mut minimum = Dy::zero();
    let mut infinite = 0;
    let mut terms = Vec::with_capacity(columns.len());
    for (&j, &a) in columns.iter().zip(coefficients) {
        if !proof_work(budget) {
            return false;
        }
        let coefficient = sign * a;
        let contribution = if coefficient == 0. {
            Some(Dy::zero())
        } else {
            let b = if coefficient > 0. {
                round.bounds.lower[j]
            } else {
                round.bounds.upper[j]
            };
            if b.is_finite() {
                let Some(p) = Dy::from_f64(b).and_then(|d| d.mul(&Dy::from_f64(coefficient)?))
                else {
                    return true;
                };
                Some(p)
            } else {
                None
            }
        };
        if let Some(t) = &contribution {
            let Some(sum) = minimum.add(t) else {
                return true;
            };
            minimum = sum;
        } else {
            infinite += 1;
            if infinite > 1 {
                return true;
            }
        }
        terms.push(contribution);
    }
    if infinite == 0
        && minimum.cmp(rhs).is_some_and(|order| {
            order.is_gt() || (order.is_eq() && matches!(reason, DeductionReason::Objective))
        })
    {
        round.conflict = Some(reason);
        round.complete = true;
        return false;
    }
    for ((&j, &a), term) in columns.iter().zip(coefficients).zip(terms) {
        if !proof_work(budget) {
            return false;
        }
        if a == 0. || (infinite == 1 && term.is_some()) {
            continue;
        }
        let Some(other) = minimum.sub(&term.unwrap_or_else(Dy::zero)) else {
            continue;
        };
        let coefficient = sign * a;
        let Some(remaining) = rhs.sub(&other) else {
            continue;
        };
        let Some(mut endpoint) = outward_quotient(&remaining, coefficient) else {
            continue;
        };
        let (mut l, mut u) = (round.bounds.lower[j], round.bounds.upper[j]);
        if coefficient > 0. {
            if model.kinds()[j].is_integral() {
                endpoint = endpoint.floor();
            }
            u = u.min(endpoint);
        } else {
            if model.kinds()[j].is_integral() {
                endpoint = endpoint.ceil();
            }
            l = l.max(endpoint);
        }
        if l > u {
            round.conflict = Some(reason);
            round.complete = true;
            return false;
        }
        if incumbent.is_none_or(|x| l <= x[j] && x[j] <= u) {
            round.tighten(j, l, u, reason);
        }
    }
    true
}

fn outward_quotient(value: &Dy, coefficient: f64) -> Option<f64> {
    if let Some(quotient) = value.div_exact(&Dy::from_f64(coefficient)?) {
        let (l, u) = quotient.bracket()?;
        return Some(if coefficient > 0. { u } else { l });
    }
    let (_, upper) = value.bracket()?;
    let quotient = upper / coefficient;
    if !quotient.is_finite() {
        return None;
    }
    Some(if coefficient > 0. {
        root::up(quotient)
    } else {
        root::down(quotient)
    })
}

// Select disjoint cliques of cost-improving binary literals. Within each
// clique, the objective gains of all preferred values cannot be combined.
// Commit only the exclusion of a value whose exact residual objective bound
// reaches the cutoff. No row prices or heuristic LP bounds enter this proof.
fn objective_cliques(
    model: &Model,
    cliques: &cliques::Table,
    round: &mut DeductionRound,
    incumbent: Option<&[f64]>,
    budget: &Budget<'_>,
) -> bool {
    let costs: Vec<_> = model
        .objective()
        .iter()
        .map(|&c| oriented(model, c))
        .collect();
    let mut used = vec![false; model.n()];
    let mut groups = Vec::new();
    for row in cliques.literals() {
        let mut group = Vec::new();
        for &l in row {
            if !proof_work(budget) {
                return false;
            }
            let j = l / 2;
            if !used[j] && ((l % 2 == 0 && costs[j] < 0.) || (l % 2 == 1 && costs[j] > 0.)) {
                group.push(j);
            }
        }
        if group.len() < 2 {
            continue;
        }
        for &j in &group {
            used[j] = true;
        }
        groups.push(group);
    }
    if groups.is_empty() {
        return true;
    }
    let result = (|| {
        let cutoff = Dy::from_f64(round.cutoff)?;
        let mut total = Dy::from_f64(oriented(model, model.objective_offset()))?;
        for (j, &cost) in costs.iter().enumerate() {
            if !proof_work(budget) {
                return Some(false);
            }
            if !used[j] && cost != 0. {
                let side = if cost > 0. {
                    round.bounds.lower[j]
                } else {
                    round.bounds.upper[j]
                };
                total = total.add(&Dy::from_f64(cost)?.mul(&Dy::from_f64(side)?)?)?;
            }
        }
        let mut gains = Vec::with_capacity(groups.len());
        for group in &groups {
            let mut best = (0., None);
            let mut second = 0.;
            for &j in group {
                let cost = costs[j];
                if cost > 0. {
                    total = total.add(&Dy::from_f64(cost)?)?;
                }
                let preferred = f64::from(u8::from(cost < 0.));
                if round.bounds.lower[j] <= preferred && preferred <= round.bounds.upper[j] {
                    let gain = cost.abs();
                    if gain > best.0 {
                        second = best.0;
                        best = (gain, Some(j));
                    } else if gain > second {
                        second = gain;
                    }
                }
            }
            total = total.sub(&Dy::from_f64(best.0)?)?;
            gains.push((best, second));
        }
        if total.cmp(&cutoff)?.is_ge() {
            round.conflict = Some(DeductionReason::ObjectiveClique);
            round.complete = true;
            return Some(false);
        }
        for (group, ((gain, first), second)) in groups.iter().zip(gains) {
            let outside = total.add(&Dy::from_f64(gain)?)?;
            for &j in group {
                if !proof_work(budget) {
                    return Some(false);
                }
                let preferred = f64::from(u8::from(costs[j] < 0.));
                if round.bounds.lower[j] == round.bounds.upper[j] {
                    continue;
                }
                let alternatives = [
                    (1. - preferred, costs[j].abs()),
                    (preferred, if first == Some(j) { second } else { gain }),
                ];
                for (keep, face_gain) in alternatives {
                    if incumbent.is_some_and(|x| x[j] != keep) {
                        continue;
                    }
                    let face = outside.sub(&Dy::from_f64(face_gain)?)?;
                    if face.cmp(&cutoff)?.is_ge() {
                        round.tighten(j, keep, keep, DeductionReason::ObjectiveClique);
                        break;
                    }
                }
            }
        }
        Some(true)
    })();
    result.unwrap_or(true)
}

/// Result of replaying original-coordinate LP prices at an improving cutoff.
pub struct RootDeductionReplay {
    /// Conservative lower bound in minimization orientation over the input box.
    pub safe_bound: Option<f64>,
    /// The subset of the input box that covers every improving solution.
    pub bounds: Bounds,
    /// Bound changes in deterministic order.
    pub changes: Vec<Deduction>,
    /// Whether propagation reached a fixed point within the work allowance.
    pub complete: bool,
    /// A checked contradiction within the strict cutoff scope.
    pub conflict: Option<DeductionReason>,
    /// Number of independent reduced-cost proof checks.
    pub tests: usize,
}

/// Replay one frozen LP price vector and propagate the cutoff-conditioned box.
/// The snapshot, incumbent, and cutoff belong to the passed model coordinates.
/// The cutoff is expressed in minimization orientation.
#[allow(clippy::too_many_arguments)]
pub fn replay_root_deductions(
    model: &Model,
    domain: &Bounds,
    x: &[f64],
    duals: &Duals,
    incumbent: Option<&[f64]>,
    cutoff: f64,
    settings: &NativeOptions,
    cancel: &CancellationToken,
) -> Result<RootDeductionReplay> {
    let budget = Budget {
        start: Instant::now(),
        settings,
        cancel,
        pivots: 0,
    };
    let mut deductions = RootDeductions::default();
    let safe_bound = deductions.observe(model, domain, x, duals, None, &budget)?;
    let round = deductions.apply(model, domain, incumbent, cutoff, &budget)?;
    Ok(RootDeductionReplay {
        safe_bound,
        bounds: round.bounds,
        changes: round.changes,
        complete: round.complete,
        conflict: round.conflict,
        tests: round.tests,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use lp_ip_craft::VariableKind;

    #[test]
    fn distinct_prices_survive_and_tighten_only_eligible_scopes() {
        let model = Model::new(lp_ip_craft::ModelData {
            sense: Sense::Minimize,
            objective: vec![0., 0., 1.],
            objective_offset: 0.25,
            variables: Bounds::new(vec![0.; 3], vec![10.; 3]),
            kinds: vec![
                VariableKind::Integer,
                VariableKind::Integer,
                VariableKind::Continuous,
            ],
            rows: Bounds::new(vec![0.; 2], vec![f64::INFINITY; 2]),
            matrix: lp_ip_craft::CsrMatrix::from_dense(2, 3, &[-2., 0., 1., 0., -2., 1.]).unwrap(),
        })
        .unwrap();
        let settings = NativeOptions::default();
        let cancel = CancellationToken::default();
        let budget = Budget {
            start: Instant::now(),
            settings: &settings,
            cancel: &cancel,
            pivots: 0,
        };
        let mut deductions = RootDeductions::default();
        for (row_duals, scope) in [(vec![1., 0.], None), (vec![0., 1.], Some(6.))] {
            let multipliers = Duals {
                row_duals,
                reduced_costs: vec![0.; 3],
            };
            assert_eq!(
                deductions
                    .observe(
                        &model,
                        model.variables(),
                        &[0.; 3],
                        &multipliers,
                        scope,
                        &budget
                    )
                    .unwrap(),
                Some(0.25)
            );
        }
        let weak = deductions
            .apply(&model, model.variables(), None, 7., &budget)
            .unwrap();
        assert!(
            weak.changes
                .iter()
                .any(|c| matches!(c.reason, DeductionReason::ReducedCost(0)))
        );
        assert!(
            !weak
                .changes
                .iter()
                .any(|c| matches!(c.reason, DeductionReason::ReducedCost(1)))
        );
        let stronger = deductions
            .apply(&model, &weak.bounds, None, 5., &budget)
            .unwrap();
        assert_eq!(stronger.bounds.upper, [2., 2., 4.75]);
        assert!(
            stronger
                .changes
                .iter()
                .any(|c| matches!(c.reason, DeductionReason::ReducedCost(1)))
        );
        assert!(stronger.changes.iter().all(|c| c.cutoff == 5.));
        assert!(stronger.complete);
        assert!(stronger.conflict.is_none());
        assert_eq!(cutoff_bound(123., 5., 7.), Some(5.));
    }

    #[test]
    fn objective_cutoff_and_original_rows_reach_the_mixed_fixed_point() {
        let model = Model::new(lp_ip_craft::ModelData {
            sense: Sense::Minimize,
            objective: vec![0., 0., 1.],
            objective_offset: 3.,
            variables: Bounds::new(vec![0.; 3], vec![1., 1., f64::INFINITY]),
            kinds: vec![
                VariableKind::Binary,
                VariableKind::Binary,
                VariableKind::Continuous,
            ],
            rows: Bounds::new(vec![1., 0.], vec![1., f64::INFINITY]),
            matrix: lp_ip_craft::CsrMatrix::from_dense(2, 3, &[1., 1., 0., -6., 0., 1.]).unwrap(),
        })
        .unwrap();
        let settings = NativeOptions::default();
        let cancel = CancellationToken::default();
        let budget = Budget {
            start: Instant::now(),
            settings: &settings,
            cancel: &cancel,
            pivots: 0,
        };
        let round = RootDeductions::default()
            .apply(&model, model.variables(), None, 8., &budget)
            .unwrap();
        assert_eq!(round.bounds.lower, [0., 1., 0.]);
        assert_eq!(round.bounds.upper, [0., 1., 5.]);
        assert!(round.complete && round.conflict.is_none());
        assert!(matches!(
            round.changes[0].reason,
            DeductionReason::Objective
        ));
        assert!(matches!(round.changes[1].reason, DeductionReason::Row(1)));
        assert!(matches!(round.changes[2].reason, DeductionReason::Clique));
        let protected = RootDeductions::default()
            .apply(&model, model.variables(), Some(&[1., 0., 6.]), 8., &budget)
            .unwrap();
        assert!(preserves(&protected.bounds, &[1., 0., 6.]));
        cancel.cancel();
        let stopped = RootDeductions::default()
            .apply(&model, model.variables(), None, 8., &budget)
            .unwrap();
        assert!(!stopped.complete && stopped.conflict.is_none());
        assert_eq!(&stopped.bounds, model.variables());
    }

    #[test]
    fn objective_clique_excludes_the_cheaper_literal_via_disjoint_groups() {
        let model = Model::new(lp_ip_craft::ModelData {
            sense: Sense::Maximize,
            objective: vec![6., 3., 6., 6.],
            objective_offset: 0.25,
            variables: Bounds::new(vec![0.; 4], vec![1.; 4]),
            kinds: vec![VariableKind::Binary; 4],
            rows: Bounds::new(vec![f64::NEG_INFINITY; 2], vec![1.; 2]),
            matrix: lp_ip_craft::CsrMatrix::from_dense(2, 4, &[1., 1., 0., 0., 0., 0., 1., 1.])
                .unwrap(),
        })
        .unwrap();
        let settings = NativeOptions::default();
        let cancel = CancellationToken::default();
        let budget = Budget {
            start: Instant::now(),
            settings: &settings,
            cancel: &cancel,
            pivots: 0,
        };
        let cutoff = improving_cutoff(&model, -10.25, true);
        assert_eq!(cutoff, root::up(-11.25));
        assert_eq!(lattice_bound(&model, cutoff, true), -10.25);
        let round = RootDeductions::default()
            .apply(&model, model.variables(), None, cutoff, &budget)
            .unwrap();
        assert_eq!(round.bounds.lower[0], 1.);
        assert_eq!(round.bounds.upper[1], 0.);
        assert!(
            round
                .changes
                .iter()
                .any(|c| matches!(c.reason, DeductionReason::ObjectiveClique))
        );
        let failed = RootDeductions::default()
            .apply(&model, model.variables(), None, -12.25, &budget)
            .unwrap();
        assert!(failed.conflict.is_some());
    }
}
