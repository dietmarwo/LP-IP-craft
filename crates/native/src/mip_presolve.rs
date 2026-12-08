//! Opt-in primal reductions and optimum-preserving objective fixes.
use crate::{certified_cuts, dyadic::Dy, rational, *};
#[derive(Default)]
pub(crate) struct Stats {
    pub rounds: u64,
    pub parallel_rows: u64,
    pub implied_integers: u64,
    pub changes: domain::Changes,
    pub monotone_fixed: u64,
    pub monotone_capped: u64,
    pub bounds: u64,
    pub redundant: u64,
    pub forcing: u64,
    pub coefficients: u64,
    pub dual_fixed: u64,
    pub work: u64,
    pub conflicts: u64,
    pub probed: u64,
    pub probe_fixed: u64,
    pub probe_tightened: u64,
    pub affine_patience_stops: u64,
    pub probe_terms: u64,
    pub probe_term_limit: u64,
    pub probe_no_fixing_limit: u64,
    pub probe_seconds: f64,
    pub probe_cliques: probing_cliques::Stats,
    pub probe_clique_cuts: Vec<certified_cuts::Cut>,
    pub enumeration: binary_enumeration::Enumeration,
    pub folded_fixed_rows: u64,
    pub row_clique_fixed: u64,
}

/// Recover singleton rows exposed by fixed columns. Both the shifted side
/// and the variable bound must be represented exactly before freeing a row.
pub(crate) fn fold_fixed_singletons(model: &mut Model, budget: &Budget<'_>) -> Result<u64> {
    let matrix = model.matrix();
    let mut bounds = model.variables().clone();
    let mut rows = model.rows().clone();
    let started = Instant::now();
    #[cfg(feature = "work-budget")]
    let deterministic = crate::work_budget::active();
    #[cfg(not(feature = "work-budget"))]
    let deterministic = false;
    let mut reduced = 0;
    'passes: loop {
        let mut fixed = false;
        for i in 0..model.m() {
            if budget.stop().is_some() || (!deterministic && started.elapsed().as_secs_f64() > 0.25)
            {
                break 'passes;
            }
            let (lo, hi) = (rows.lower[i], rows.upper[i]);
            let range = matrix.pattern.indptr[i]..matrix.pattern.indptr[i + 1];
            #[cfg(feature = "work-budget")]
            if !crate::work_budget::charge(crate::WorkKind::Propagation, 1 + range.len() as u64) {
                break 'passes;
            }
            if !lo.is_finite() && !hi.is_finite() {
                continue;
            }
            let mut live = range.clone().filter(|&k| {
                let j = matrix.pattern.indices[k];
                matrix.values[k] != 0. && bounds.lower[j] != bounds.upper[j]
            });
            let Some(k) = live.next() else { continue };
            if live.next().is_some() || range.len() == 1 {
                continue;
            }
            let (j, coefficient) = (matrix.pattern.indices[k], matrix.values[k]);
            let side = |rhs: f64| -> Option<f64> {
                if !rhs.is_finite() {
                    return Some(rhs / coefficient);
                }
                let (l, u) = incumbent::dot(
                    range
                        .clone()
                        .filter(|&p| p != k && matrix.values[p] != 0.)
                        .map(|p| (-matrix.values[p], bounds.lower[matrix.pattern.indices[p]])),
                    rhs,
                )?;
                let quotient = l / coefficient;
                (l == u && root::exact_product(coefficient, quotient, l)).then_some(quotient)
            };
            let Some((l, u)) = side(lo).zip(side(hi)) else {
                continue;
            };
            let (l, u) = if coefficient > 0. { (l, u) } else { (u, l) };
            let l = l.max(bounds.lower[j]);
            let u = u.min(bounds.upper[j]);
            if l <= u {
                fixed |= l == u;
                bounds.lower[j] = l;
                bounds.upper[j] = u;
                rows.lower[i] = f64::NEG_INFINITY;
                rows.upper[i] = f64::INFINITY;
                reduced += 1;
            }
        }
        // A bound change can expose an earlier singleton only by fixing a
        // column. Row removals and narrower open intervals cannot do that.
        if !fixed {
            break;
        }
    }
    if reduced > 0 {
        let mut data = model.data().clone();
        data.variables = bounds;
        data.rows = rows;
        *model = Model::new(data)?;
    }
    Ok(reduced)
}

fn dy(v: f64) -> Option<Dy> {
    Dy::from_f64(v)
}

/// Shift out fixed columns without changing the column or row order.
/// Both finite sides of a row must be exactly representable after shifting.
pub(crate) fn fold_fixed_rows(model: &mut Model, budget: &Budget<'_>) -> Result<u64> {
    fold_fixed_rows_recording(model, budget, &mut [])
}

fn fold_fixed_rows_recording(
    model: &mut Model,
    budget: &Budget<'_>,
    shifted_rows: &mut [bool],
) -> Result<u64> {
    let bounds = model.variables();
    let fixed = |j: usize| {
        let value = bounds.lower[j];
        let integral = !model.kinds()[j].is_integral() || value.fract() == 0.;
        (value == bounds.upper[j] && value.is_finite() && integral).then_some(value)
    };
    if !(0..model.n()).any(|j| fixed(j).is_some()) {
        return Ok(0);
    }
    let matrix = model.matrix();
    // Keep most of the joint exact-work allowance for subsequent reductions.
    let cap = budget.settings.cut_exact_work;
    let pass_cap = rational::work().saturating_add(cap / 4).min(cap);
    let mut data = model.data().clone();
    data.matrix.pattern.indptr.truncate(1);
    data.matrix.pattern.indices.clear();
    data.matrix.values.clear();
    let mut folded = 0;
    for i in 0..model.m() {
        let range = matrix.pattern.indptr[i]..matrix.pattern.indptr[i + 1];
        let (lo, hi) = (model.rows().lower[i], model.rows().upper[i]);
        let mut removed = false;
        let sides = if (lo.is_finite() || hi.is_finite())
            && budget.stop().is_none()
            && rational::work() < pass_cap
        {
            let shift = range.clone().try_fold(Dy::zero(), |shift, k| {
                let j = matrix.pattern.indices[k];
                if let Some(value) = fixed(j) {
                    removed = true;
                    if value == 0. {
                        Some(shift)
                    } else {
                        shift.add(&dy(matrix.values[k])?.mul(&dy(value)?)?)
                    }
                } else {
                    Some(shift)
                }
            });
            shift.filter(|_| removed).and_then(|shift| {
                if shift.is_zero() {
                    return Some((lo, hi));
                }
                let translate = |side: f64| {
                    if !side.is_finite() {
                        return Some(side);
                    }
                    let (down, up) = dy(side)?.sub(&shift)?.bracket()?;
                    (down == up).then_some(down)
                };
                let sides = translate(lo).zip(translate(hi))?;
                if let Some(shifted) = shifted_rows.get_mut(i) {
                    *shifted = true;
                }
                Some(sides)
            })
        } else {
            None
        };
        if let Some((lo, hi)) = sides {
            data.rows.lower[i] = lo;
            data.rows.upper[i] = hi;
            folded += 1;
        }
        for k in range {
            let j = matrix.pattern.indices[k];
            if sides.is_none() || fixed(j).is_none() {
                data.matrix.pattern.indices.push(j);
                data.matrix.values.push(matrix.values[k]);
            }
        }
        data.matrix.pattern.indptr.push(data.matrix.values.len());
    }
    if folded > 0 {
        *model = Model::new(data)?;
    }
    Ok(folded)
}

/// Exact i128 fast path; every emitted integer is exactly representable in f64.
fn tighten_integral(model: &Model, i: usize, sign: f64) -> Option<certified_cuts::Cut> {
    let a = model.matrix();
    let rhs = if sign > 0. {
        model.rows().upper[i]
    } else {
        -model.rows().lower[i]
    };
    let exact = |v: f64| v.is_finite() && v.fract() == 0. && v.abs() <= 2_147_483_648.;
    if !exact(rhs) {
        return None;
    }
    let mut terms = Vec::new();
    let mut maximum = 0i128;
    for k in a.pattern.indptr[i]..a.pattern.indptr[i + 1] {
        let j = a.pattern.indices[k];
        let c = sign * a.values[k];
        let bound = if c > 0. {
            model.variables().upper[j]
        } else {
            model.variables().lower[j]
        };
        if !exact(c) || !exact(bound) {
            return None;
        }
        let c = c as i128;
        maximum = maximum.checked_add(c.checked_mul(bound as i128)?)?;
        terms.push((j, c));
    }
    let mut bound = rhs as i128;
    let delta = maximum.checked_sub(bound)?;
    if delta <= 0 {
        return None;
    }
    let mut changed = false;
    for (j, c) in &mut terms {
        if model.kinds()[*j].is_integral()
            && model.variables().lower[*j] == 0.
            && model.variables().upper[*j] == 1.
            && c.abs() > delta
        {
            if *c > 0 {
                bound = maximum.checked_sub(*c)?;
                maximum = bound.checked_add(delta)?;
                *c = delta;
            } else {
                *c = -delta;
            }
            changed = true;
        }
    }
    if !changed
        || bound.abs() > 9_007_199_254_740_991
        || terms.iter().any(|t| t.1.abs() > 9_007_199_254_740_991)
    {
        return None;
    }
    Some(certified_cuts::Cut {
        terms: terms
            .into_iter()
            .filter(|t| t.1 != 0)
            .map(|(j, c)| (j, c as f64))
            .collect(),
        rhs: bound as f64,
        family: "tightening",
    })
}
fn tighten_row(
    model: &Model,
    i: usize,
    sign: f64,
    feasibility: f64,
    require_endpoint_gain: bool,
) -> Option<certified_cuts::Cut> {
    if let Some(cut) = tighten_integral(model, i, sign) {
        return Some(cut);
    }
    // Exact dyadic fallback: the maximum activity, its excess over the side
    // and the replacement coefficient/RHS are sums and products of binary64
    // data, so no division is needed.
    let a = model.matrix();
    let bound = if sign > 0. {
        model.rows().upper[i]
    } else {
        -model.rows().lower[i]
    };
    let mut maximum = Dy::zero();
    let mut row = Vec::new();
    for k in a.pattern.indptr[i]..a.pattern.indptr[i + 1] {
        let j = a.pattern.indices[k];
        let c = sign * a.values[k];
        let b = if c > 0. {
            model.variables().upper[j]
        } else {
            model.variables().lower[j]
        };
        maximum = maximum.add(&dy(c)?.mul(&dy(b)?)?)?;
        row.push((j, c));
    }
    row.sort_by_key(|t| t.0);
    // Folding may expose a decimal side whose tolerance admits another
    // activity. For an integer side and integer activity, a tolerance below
    // one cannot admit another level. Keep those rows exact so propagation
    // and probing can continue to use them.
    let mut side = dy(bound)?;
    if feasibility > 0.
        && !(feasibility < 1. && bound.fract() == 0. && transform::integer_activity(model, i))
    {
        side = side.add(&dy(feasibility)?)?;
    }
    let delta = maximum.sub(&side)?;
    // On a folded row, the coefficient gain must exceed any side widening
    // so the replacement improves at least one binary endpoint.
    let threshold = if require_endpoint_gain {
        delta.add(&side.sub(&dy(bound)?)?)?
    } else {
        delta.clone()
    };
    if !delta.is_positive() {
        return None;
    }
    for &(j, c) in &row {
        if !model.kinds()[j].is_integral()
            || model.variables().lower[j] != 0.
            || model.variables().upper[j] != 1.
            || dy(c.abs())?.cmp(&threshold)? != std::cmp::Ordering::Greater
        {
            continue;
        }
        let (replacement, rhs) = if c > 0. {
            (delta.clone(), maximum.sub(&dy(c)?)?)
        } else {
            (delta.neg(), side.clone())
        };
        let coefficients = row
            .iter()
            .map(|&(k, v)| Some((k, if k == j { replacement.clone() } else { dy(v)? })))
            .collect::<Option<Vec<_>>>()?;
        return certified_cuts::enclose(model, coefficients, &rhs, "tightening");
    }
    None
}
/// Binaries probed per presolve call, at most.
const PROBES: usize = 2000;
/// Probing on binaries with exact integer propagation. For each unfixed
/// binary, both values are propagated on a copy of the bounds. A value that
/// propagates to a conflict cannot occur in any feasible point, so the
/// binary is fixed to the other one. Otherwise every feasible point lies in
/// one of the two propagated boxes, so each column's bounds may shrink to
/// the hull of its two propagated intervals. Returns the new bounds, or
/// `None` when the model's own bounds conflict (left to the checked LP).
fn probe(
    model: &Model,
    feasibility: f64,
    budget: &Budget<'_>,
    stats: &mut Stats,
    mut implications: Option<&mut crate::implications::Store>,
    mixed_rows: bool,
    root_point: Option<&[f64]>,
) -> Option<Bounds> {
    let mut base = model.variables().clone();
    let mut domain = propagate::Domain::new(model, true, feasibility);
    // Implication collection and affine-cut probing retain their controls.
    let presolve_probing = implications.is_none() && !mixed_rows;
    let term_limit = if presolve_probing {
        budget.settings.mip_probe_terms
    } else {
        0
    };
    let fixing_patience = if presolve_probing {
        budget.settings.mip_probe_patience
    } else {
        0
    };
    if term_limit > 0 {
        domain.enable_statistics();
    }
    let mut mixed = mixed_rows.then(|| mixed::Domain::new(model, true, feasibility));
    let mut propagate = |domain: &mut propagate::Domain, bounds: &mut Bounds, cols: &mut Vec<_>| {
        let Some(mixed) = &mut mixed else {
            return domain.apply(bounds, cols, budget);
        };
        for _ in 0..2 {
            let previous = cols.len();
            if !domain.apply(bounds, cols, budget) || !mixed.apply(model, bounds, cols, budget) {
                return false;
            }
            if previous == cols.len() {
                break;
            }
        }
        true
    };
    let mut changed = Vec::new();
    if !propagate(&mut domain, &mut base, &mut changed) {
        return None;
    }
    let cap = if implications.is_some() {
        crate::implications::PROBES
    } else {
        PROBES
    };
    let binaries: Vec<_> = (0..model.n())
        .filter(|&j| model.kinds()[j].is_integral() && base.lower[j] == 0. && base.upper[j] == 1.)
        .take(cap)
        .collect();
    // Trials run in place on `base` and are undone from `kept`, a copy of
    // `base` between probes, over the columns they changed only; a probe
    // costs its propagation, not a copy of every bound.
    let mut kept = base.clone();
    let patience = if mixed_rows {
        budget.settings.probing_affine_patience
    } else {
        0
    };
    let mut closest = root_point.filter(|_| patience > 0).map(|point| {
        let mut choice = transform::ClosestBounds::new(model.variables(), point);
        for (column, bound) in transform::row_bounds(model) {
            if budget.stop().is_some() {
                break;
            }
            choice.offer(model.variables(), point, column, bound);
        }
        choice
    });
    let mut inactive = 0;
    let mut no_fixing = 0;
    // Reuse the direct index when two probe trails are large enough to make
    // repeated scans expensive. Each probed binary is visited once.
    let mut last = Vec::<[(usize, f64, f64); 2]>::new();
    for j in binaries {
        if let Some(work) = domain.statistics() {
            stats.probe_terms = work.terms_examined;
            if stats.probe_terms >= term_limit {
                stats.probe_term_limit += 1;
                break;
            }
        }
        if budget.stop().is_some() {
            break;
        }
        if base.lower[j] == base.upper[j] {
            continue;
        }
        stats.probed += 1;
        let mut outcome: [Option<Vec<(usize, f64, f64)>>; 2] = [None, None];
        for (side, value) in [0., 1.].into_iter().enumerate() {
            #[cfg(feature = "work-budget")]
            if !crate::work_budget::charge(crate::WorkKind::Probe, 1) {
                return Some(kept);
            }
            base.lower[j] = value;
            base.upper[j] = value;
            let mut columns = vec![j];
            let feasible = propagate(&mut domain, &mut base, &mut columns);
            if feasible {
                outcome[side] = Some(
                    columns
                        .iter()
                        .map(|&k| (k, base.lower[k], base.upper[k]))
                        .collect(),
                );
            }
            for &k in &columns {
                base.lower[k] = kept.lower[k];
                base.upper[k] = kept.upper[k];
            }
            domain.reset(&base, &columns);
        }
        let mut tightened = Vec::new();
        let mut new_affine = false;
        match outcome {
            [None, None] => return None,
            [Some(_), None] | [None, Some(_)] => {
                let value = if outcome[0].is_some() { 0. } else { 1. };
                base.lower[j] = value;
                base.upper[j] = value;
                tightened.push(j);
                stats.probe_fixed += 1;
            }
            [Some(zero), Some(one)] => {
                if let Some(store) = implications.as_deref_mut() {
                    store.record(j, [&zero, &one], &kept);
                    if patience > 0 {
                        let mut links = store.affine_bounds_for(model, j);
                        if let Some((choice, point)) = closest.as_mut().zip(root_point) {
                            for (column, bound) in links {
                                new_affine |= choice.offer(model.variables(), point, column, bound);
                            }
                        } else {
                            new_affine = links.next().is_some();
                        }
                    }
                }
                // A column one trial did not change keeps its bounds there.
                let indexed = zero.len() + one.len() >= 32;
                let stamp = j + 1;
                if indexed {
                    last.resize(model.n(), [(0, 0., 0.); 2]);
                    for (side, trial) in [&zero, &one].into_iter().enumerate() {
                        for &(k, lo, hi) in trial {
                            last[k][side] = (stamp, lo, hi);
                        }
                    }
                }
                let at = |trial: &[(usize, f64, f64)], side: usize, k: usize| {
                    if indexed {
                        let (seen, lo, hi) = last[k][side];
                        if seen == stamp {
                            (lo, hi)
                        } else {
                            (kept.lower[k], kept.upper[k])
                        }
                    } else {
                        trial
                            .iter()
                            .rev()
                            .find(|t| t.0 == k)
                            .map_or((kept.lower[k], kept.upper[k]), |t| (t.1, t.2))
                    }
                };
                for &(k, _, _) in zero.iter().chain(&one) {
                    let (l0, u0) = at(&zero, 0, k);
                    let (l1, u1) = at(&one, 1, k);
                    let (lo, hi) = (l0.min(l1), u0.max(u1));
                    if lo > base.lower[k] || hi < base.upper[k] {
                        base.lower[k] = base.lower[k].max(lo);
                        base.upper[k] = base.upper[k].min(hi);
                        tightened.push(k);
                        stats.probe_tightened += 1;
                    }
                }
            }
        }
        if !tightened.is_empty() && !propagate(&mut domain, &mut base, &mut tightened) {
            return None;
        }
        if fixing_patience > 0 {
            let fixed = tightened
                .iter()
                .any(|&k| kept.lower[k] != kept.upper[k] && base.lower[k] == base.upper[k]);
            no_fixing = if fixed { 0 } else { no_fixing + 1 };
        }
        for &k in &tightened {
            kept.lower[k] = base.lower[k];
            kept.upper[k] = base.upper[k];
        }
        if fixing_patience > 0 && no_fixing >= fixing_patience {
            stats.probe_no_fixing_limit += 1;
            break;
        }
        if patience > 0 {
            inactive = if new_affine { 0 } else { inactive + 1 };
            if inactive >= patience {
                stats.affine_patience_stops += 1;
                break;
            }
        }
    }
    if let Some(work) = domain.statistics() {
        stats.probe_terms = work.terms_examined;
    }
    Some(base)
}
pub(crate) fn implications(
    model: &Model,
    feasibility: f64,
    budget: &Budget<'_>,
) -> crate::implications::Store {
    let mut store = crate::implications::Store::new(model.n());
    let mut stats = Stats::default();
    let Some(tightened) = probe(
        model,
        feasibility,
        budget,
        &mut stats,
        Some(&mut store),
        false,
        None,
    ) else {
        return crate::implications::Store::new(model.n());
    };
    store.set_global(model.variables(), &tightened);
    store.probes = stats.probed;
    if budget.settings.implied_bound_cuts {
        store.prepare_cuts(model, budget);
    }
    store
}

pub(crate) struct AffineProbe {
    pub links: Vec<(usize, crate::transform::VariableBound)>,
    pub probes: u64,
    pub patience_stops: u64,
}

pub(crate) fn probing_affine_bounds(
    model: &Model,
    feasibility: f64,
    budget: &Budget<'_>,
    point: Option<&[f64]>,
) -> AffineProbe {
    let mut store = crate::implications::Store::new(model.n());
    let mut stats = Stats::default();
    let tightened = probe(
        model,
        feasibility,
        budget,
        &mut stats,
        Some(&mut store),
        true,
        point,
    );
    AffineProbe {
        links: tightened.map_or_else(Vec::new, |_| store.affine_bounds(model, budget)),
        probes: stats.probed,
        patience_stops: stats.affine_patience_stops,
    }
}

#[test]
fn affine_patience_is_local_and_stops_an_unproductive_prefix() {
    use lp_ip_craft::{CsrMatrix, ModelData, VariableKind};
    let model = Model::new(ModelData {
        sense: Sense::Minimize,
        objective: vec![0.; 6],
        objective_offset: 0.,
        variables: Bounds::new(vec![0.; 6], vec![1., 1., 1., 1., 1., 10.]),
        kinds: [
            vec![VariableKind::Binary; 5],
            vec![VariableKind::Continuous],
        ]
        .concat(),
        matrix: CsrMatrix::from_dense(1, 6, &[0., 0., 0., 0., -4., 1.]).unwrap(),
        rows: Bounds::new(vec![f64::NEG_INFINITY], vec![4.]),
    })
    .unwrap();
    let cancel = CancellationToken::default();
    let started = Instant::now();
    let settings = NativeOptions {
        probing_affine_patience: 2,
        ..Default::default()
    };
    let budget = Budget {
        start: started,
        settings: &settings,
        cancel: &cancel,
        pivots: 0,
    };
    let short = probing_affine_bounds(&model, 1e-7, &budget, None);
    assert_eq!((short.probes, short.patience_stops), (2, 1));
    assert!(short.links.is_empty());
    let full = NativeOptions::default();
    let full_budget = Budget {
        settings: &full,
        ..budget
    };
    let complete = probing_affine_bounds(&model, 1e-7, &full_budget, None);
    assert_eq!((complete.probes, complete.patience_stops), (5, 0));
    assert!(
        complete
            .links
            .iter()
            .any(|(j, link)| *j == 5 && link.binary == 4)
    );

    // The separate exact-implication pass keeps its established probe order.
    let implications = implications(&model, 1e-7, &budget);
    assert_eq!(implications.probes, 5);
}

#[test]
fn affine_patience_ignores_a_link_dominated_at_the_current_root() {
    use lp_ip_craft::{CsrMatrix, ModelData, VariableKind};
    let model = Model::new(ModelData {
        sense: Sense::Minimize,
        objective: vec![0.; 2],
        objective_offset: 0.,
        variables: Bounds::new(vec![0.; 2], vec![1., 10.]),
        kinds: vec![VariableKind::Binary, VariableKind::Continuous],
        matrix: CsrMatrix::from_dense(1, 2, &[-4., 1.]).unwrap(),
        rows: Bounds::new(vec![f64::NEG_INFINITY], vec![4.]),
    })
    .unwrap();
    let settings = NativeOptions {
        probing_affine_patience: 1,
        ..Default::default()
    };
    let cancel = CancellationToken::default();
    let budget = Budget {
        start: Instant::now(),
        settings: &settings,
        cancel: &cancel,
        pivots: 0,
    };
    let nominal = probing_affine_bounds(&model, 1e-7, &budget, None);
    let relevant = probing_affine_bounds(&model, 1e-7, &budget, Some(&[0.5, 6.]));
    assert_eq!(nominal.patience_stops, 0);
    assert_eq!(relevant.patience_stops, 1);
    assert!(!relevant.links.is_empty());
}

#[test]
fn affine_bounds_probe_through_integer_and_mixed_rows() {
    use lp_ip_craft::{CsrMatrix, ModelData, VariableKind};
    let model = Model::new(ModelData {
        sense: Sense::Maximize,
        objective: vec![0., 0., 0., 1.],
        objective_offset: 0.,
        variables: Bounds::new(vec![0.; 4], vec![1., 1., 1., 8.]),
        kinds: vec![
            VariableKind::Binary,
            VariableKind::Binary,
            VariableKind::Binary,
            VariableKind::Continuous,
        ],
        matrix: CsrMatrix::from_dense(3, 4, &[1., 1., 0., 0., -1., 0., 1., 0., 0., 3., 2., 1.])
            .unwrap(),
        rows: Bounds::new(vec![1., 0., f64::NEG_INFINITY], vec![1., f64::INFINITY, 7.]),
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
    assert!(transform::row_bounds(&model).next().is_none());
    let links = probing_affine_bounds(&model, 1e-7, &budget, None).links;
    let (_, bound) = links
        .iter()
        .find(|(column, link)| *column == 3 && link.binary == 0 && link.coefficient > 0.)
        .expect("bound propagated through the binary equalities and the mixed row");
    assert_eq!((bound.offset, bound.slope), (4., 1.));
    for b in [0., 1.] {
        for d in [0., 1.] {
            if d >= b {
                let x = 7. - 3. * (1. - b) - 2. * d;
                assert!(x <= bound.offset + bound.slope * b);
            }
        }
    }
    rational::reset_work();
    let picked =
        transform::closest_bounds(&model, &[0.5, 0.5, 0.5, 4.25], &budget, 4096, &links).unwrap();
    assert!(picked[3].is_some_and(|link| link.from_probe));
}

pub(crate) fn run(
    model: &mut Model,
    original_rows: &[usize],
    settings: &NativeOptions,
    options: &Options,
    cancel: &CancellationToken,
    began: Instant,
) -> Result<Stats> {
    let mut stats = Stats::default();
    rational::reset_work();
    let budget = Budget {
        start: began,
        settings,
        cancel,
        pivots: 0,
    };
    if settings.parallel_row_presolve {
        stats.parallel_rows = parallel_rows::merge(model, &budget)?;
    }
    if settings.implied_integer_presolve
        && !postsolve::requires_original_layout(settings)
        && !root::needs_finite_bounds(model)
    {
        stats.implied_integers = mark_implied_integer(model, &budget)?;
    }
    let stage3_enumeration = settings.effective_stage3_presolve().enumeration()
        && !postsolve::requires_original_layout(settings);
    if stage3_enumeration && settings.mip_presolve_rounds > 0 {
        if let Some((bounded, count)) = root::cap_monotone_upper_bounds(model, &budget, true)? {
            *model = bounded;
            stats.monotone_capped = count as u64;
            stats.changes.record(domain::Reason::Dual, count as u64);
        }
    }
    let stage3_fold = settings.effective_stage3_presolve().fold();
    let mut shifted_rows = if stage3_fold && !settings.fixed_column_row_folding {
        vec![false; model.m()]
    } else {
        Vec::new()
    };
    for _ in 0..settings.mip_presolve_rounds {
        if budget.stop().is_some() {
            break;
        }
        stats.rounds += 1;
        let before = model.clone();
        if settings.mip_presolve {
            if settings.fixed_column_row_folding || stage3_fold {
                stats.folded_fixed_rows +=
                    fold_fixed_rows_recording(model, &budget, &mut shifted_rows)?;
            }
            let mut b = model.variables().clone();
            let mut changed = Vec::new();
            let mut exact = propagate::Domain::with_equalities(
                model,
                true,
                options.tolerances.feasibility,
                settings
                    .integer_equality_presolve
                    .then_some(&options.tolerances),
            );
            let mut mixed = mixed::Domain::new(model, true, options.tolerances.feasibility);
            for _ in 0..4 {
                let prev = changed.len();
                if !exact.apply(&mut b, &mut changed, &budget)
                    || !mixed.apply(model, &mut b, &mut changed, &budget)
                {
                    stats.conflicts += 1;
                    break;
                }
                if prev == changed.len() {
                    break;
                }
            }
            if stats.rounds == 1 && (0..model.n()).all(|j| b.lower[j] <= b.upper[j]) {
                let mut d = model.data().clone();
                d.variables = b.clone();
                let mut bounded = Model::new(d)?;
                if settings.effective_stage3_presolve().probe()
                    && !postsolve::requires_original_layout(settings)
                {
                    stats.row_clique_fixed = stage3_row_cliques::fix(
                        &mut bounded,
                        original_rows,
                        options.tolerances.feasibility,
                        &budget,
                    )?;
                    if stats.row_clique_fixed > 0 {
                        b = bounded.variables().clone();
                    }
                }
                let started = Instant::now();
                let limited = settings
                    .time_limit_seconds
                    .filter(|_| settings.mip_probe_time_share > 0.)
                    .map(|total| {
                        let mut local = settings.clone();
                        local.time_limit_seconds = Some(total.min(
                            began.elapsed().as_secs_f64() + total * settings.mip_probe_time_share,
                        ));
                        local
                    });
                let probe_budget = Budget {
                    settings: limited.as_ref().unwrap_or(settings),
                    ..budget
                };
                if let Some(p) = probe(
                    &bounded,
                    options.tolerances.feasibility,
                    &probe_budget,
                    &mut stats,
                    None,
                    false,
                    None,
                ) {
                    b = p;
                }
                stats.probe_seconds = started.elapsed().as_secs_f64();
            }
            if stats.rounds == 1
                && settings.propagated_row_enumeration
                && !stage3_enumeration
                && b.lower.iter().zip(&b.upper).all(|(l, u)| l <= u)
            {
                let mut data = model.data().clone();
                data.variables = b.clone();
                let (tightened, enumeration, _) = binary_enumeration::propagate_rows(
                    &Model::new(data)?,
                    options.tolerances.feasibility,
                    &budget,
                );
                if enumeration.bound_changes > 0 {
                    b = tightened;
                }
                stats.enumeration = enumeration;
            }
            if (0..model.n()).all(|j| b.lower[j] <= b.upper[j]) {
                let bound_changes = (0..model.n())
                    .filter(|&j| {
                        b.lower[j] != model.variables().lower[j]
                            || b.upper[j] != model.variables().upper[j]
                    })
                    .count() as u64;
                stats.bounds += bound_changes;
                stats.changes.record(domain::Reason::Primal, bound_changes);
                let mut d = model.data().clone();
                d.variables = b;
                *model = Model::new(d)?;
            }
            let a = model.matrix();
            let mut d = model.data().clone();
            let active = presolve::active_rows(model, model.variables(), true);
            for (i, &keep) in active.iter().enumerate() {
                if !keep && (d.rows.lower[i].is_finite() || d.rows.upper[i].is_finite()) {
                    d.rows.lower[i] = f64::NEG_INFINITY;
                    d.rows.upper[i] = f64::INFINITY;
                    stats.redundant += 1;
                }
                let terms = (a.pattern.indptr[i]..a.pattern.indptr[i + 1]).map(|k| {
                    let j = a.pattern.indices[k];
                    let c = a.values[k];
                    (
                        c,
                        if c > 0. {
                            model.variables().upper[j]
                        } else {
                            model.variables().lower[j]
                        },
                    )
                });
                if let Some((l, u)) = incumbent::dot(terms, 0.) {
                    if l == u && l == model.rows().lower[i] {
                        stats.forcing += 1;
                    }
                }
            }
            *model = Model::new(d)?;
        }
        if settings.coefficient_tightening {
            // Each rewrite depends only on its own row and the column bounds,
            // so one pass collects them and rebuilds the matrix once.
            let mut rewrites = Vec::new();
            // Tolerance-aware tightening follows an actual change to this
            // row's side. Untouched rows keep the regular tightening path.
            for i in 0..model.m() {
                if budget.stop().is_some() || rational::work() >= settings.cut_exact_work {
                    break;
                }
                let sign = if model.rows().lower[i] == f64::NEG_INFINITY
                    && model.rows().upper[i].is_finite()
                {
                    1.
                } else if model.rows().upper[i] == f64::INFINITY
                    && model.rows().lower[i].is_finite()
                {
                    -1.
                } else {
                    continue;
                };
                let shifted = shifted_rows.get(i).copied().unwrap_or(false);
                let feasibility = if shifted || settings.fixed_column_row_folding {
                    options.tolerances.feasibility
                } else {
                    0.
                };
                if let Some(cut) = tighten_row(model, i, sign, feasibility, shifted) {
                    rewrites.push((i, sign, cut));
                }
            }
            if !rewrites.is_empty() {
                let mut data = model.data().clone();
                let a = model.matrix();
                let mut indices = Vec::new();
                let mut values = Vec::new();
                let mut ptr = vec![0];
                let mut next = rewrites.iter().peekable();
                for row in 0..model.m() {
                    match next.next_if(|r| r.0 == row) {
                        Some((_, sign, cut)) => {
                            for &(j, v) in &cut.terms {
                                indices.push(j);
                                values.push(sign * v);
                            }
                            if *sign > 0. {
                                data.rows.upper[row] = cut.rhs;
                            } else {
                                data.rows.lower[row] = -cut.rhs;
                            }
                        }
                        None => {
                            let range = a.pattern.indptr[row]..a.pattern.indptr[row + 1];
                            indices.extend_from_slice(&a.pattern.indices[range.clone()]);
                            values.extend_from_slice(&a.values[range]);
                        }
                    }
                    ptr.push(values.len());
                }
                data.matrix.pattern.indptr = ptr;
                data.matrix.pattern.indices = indices;
                data.matrix.values = values;
                *model = Model::new(data)?;
                stats.coefficients += rewrites.len() as u64;
            }
        }
        if (settings.monotone_dual_fixing || stage3_enumeration)
            && !postsolve::requires_original_layout(settings)
        {
            let fixed = monotone_fix(model, &budget)?;
            stats.monotone_fixed += fixed;
            stats.changes.record(domain::Reason::Dual, fixed);
        }
        if settings.dual_presolve {
            let mut count = vec![0; model.n()];
            let mut only = vec![(0, 0.); model.n()];
            let a = model.matrix();
            for i in 0..model.m() {
                if !model.rows().lower[i].is_finite() && !model.rows().upper[i].is_finite() {
                    continue;
                }
                for k in a.pattern.indptr[i]..a.pattern.indptr[i + 1] {
                    if a.values[k] != 0. {
                        let j = a.pattern.indices[k];
                        count[j] += 1;
                        only[j] = (i, a.values[k]);
                    }
                }
            }
            let mut d = model.data().clone();
            for j in 0..model.n() {
                if count[j] > 1 || d.variables.lower[j] == d.variables.upper[j] {
                    continue;
                }
                let cost = oriented(model, model.objective()[j]);
                let down = count[j] == 0 || {
                    let (i, c) = only[j];
                    if c > 0. {
                        model.rows().lower[i] == f64::NEG_INFINITY
                    } else {
                        model.rows().upper[i] == f64::INFINITY
                    }
                };
                let up = count[j] == 0 || {
                    let (i, c) = only[j];
                    if c > 0. {
                        model.rows().upper[i] == f64::INFINITY
                    } else {
                        model.rows().lower[i] == f64::NEG_INFINITY
                    }
                };
                let target = if cost >= 0. && down {
                    d.variables.lower[j]
                } else if cost <= 0. && up {
                    d.variables.upper[j]
                } else {
                    continue;
                };
                let target = if model.kinds()[j].is_integral() {
                    if cost >= 0. && down {
                        target.ceil()
                    } else {
                        target.floor()
                    }
                } else {
                    target
                };
                if target.is_finite()
                    && target >= d.variables.lower[j]
                    && target <= d.variables.upper[j]
                {
                    d.variables.lower[j] = target;
                    d.variables.upper[j] = target;
                    stats.dual_fixed += 1;
                }
            }
            *model = Model::new(d)?;
        }
        if *model == before {
            break;
        }
    }
    if stage3_enumeration && stats.rounds > 0 && budget.stop().is_none() {
        let (bounds, enumeration, rows) =
            binary_enumeration::propagate_rows(model, options.tolerances.feasibility, &budget);
        if enumeration.bound_changes > 0 || !rows.is_empty() {
            let mut data = model.data().clone();
            let changes = (0..model.n())
                .filter(|&j| {
                    bounds.lower[j] != data.variables.lower[j]
                        || bounds.upper[j] != data.variables.upper[j]
                })
                .count() as u64;
            stats.bounds += changes;
            stats.changes.record(domain::Reason::Primal, changes);
            data.variables = bounds;
            for row in &rows {
                row.append(&mut data);
            }
            *model = Model::new(data)?;
        }
        stats.enumeration = enumeration;
    }
    if settings.effective_stage3_presolve().probe()
        && !postsolve::requires_original_layout(settings)
    {
        (stats.probe_clique_cuts, stats.probe_cliques) =
            probing_cliques::run(model, options.tolerances.feasibility, &budget);
    }
    stats.work = rational::work();
    let _ = options;
    Ok(stats)
}
/// A single continuous column in an exact equality is integral when
/// dividing by its coefficient leaves integral data on every other term.
fn mark_implied_integer(model: &mut Model, budget: &Budget<'_>) -> Result<u64> {
    fn integral_ratio(value: f64, pivot: &Dy) -> bool {
        dy(value)
            .and_then(|v| v.div_exact(pivot))
            .is_some_and(|v| v.exponent() >= 0)
    }
    let matrix = model.matrix();
    let mut kinds = model.kinds().to_vec();
    let mut count = 0;
    for i in 0..model.m() {
        if budget.stop().is_some() {
            break;
        }
        let rhs = model.rows().lower[i];
        if !rhs.is_finite() || rhs != model.rows().upper[i] {
            continue;
        }
        let mut range = matrix.pattern.indptr[i]..matrix.pattern.indptr[i + 1];
        let mut continuous = range
            .clone()
            .filter(|&k| matrix.values[k] != 0. && !kinds[matrix.pattern.indices[k]].is_integral());
        let Some(k) = continuous.next() else {
            continue;
        };
        if continuous.next().is_some() {
            continue;
        }
        let Some(pivot) = dy(matrix.values[k]) else {
            continue;
        };
        if integral_ratio(rhs, &pivot)
            && range.all(|i| i == k || integral_ratio(matrix.values[i], &pivot))
        {
            kinds[matrix.pattern.indices[k]] = lp_ip_craft::VariableKind::Integer;
            count += 1;
        }
    }
    if count > 0 {
        let mut data = model.data().clone();
        data.kinds = kinds;
        *model = Model::new(data)?;
    }
    Ok(count)
}

/// A profitable direction must be allowed by every row that contains
/// the column. Moving all such columns to their preferred bounds preserves
/// an optimum and can reduce multirow columns.
fn monotone_fix(model: &mut Model, budget: &Budget<'_>) -> Result<u64> {
    let mut allowed = vec![[true; 2]; model.n()];
    let a = model.matrix();
    for i in 0..model.m() {
        if budget.stop().is_some() {
            return Ok(0);
        }
        for k in a.pattern.indptr[i]..a.pattern.indptr[i + 1] {
            let c = a.values[k];
            if c == 0. {
                continue;
            }
            let entry = &mut allowed[a.pattern.indices[k]];
            let lower = model.rows().lower[i].is_finite();
            let upper = model.rows().upper[i].is_finite();
            entry[usize::from(c < 0.)] &= !lower;
            entry[usize::from(c > 0.)] &= !upper;
        }
    }
    let mut fixed = 0;
    let mut bounds = model.variables().clone();
    for (j, [down, up]) in allowed.into_iter().enumerate() {
        if budget.stop().is_some() {
            break;
        }
        let (lower, upper) = (bounds.lower[j], bounds.upper[j]);
        if lower >= upper {
            continue;
        }
        let (lo, hi) = if model.kinds()[j].is_integral() {
            (lower.ceil(), upper.floor())
        } else {
            (lower, upper)
        };
        let cost = oriented(model, model.objective()[j]);
        let target = if down && cost >= 0. && lo.is_finite() {
            lo
        } else if up && cost <= 0. && hi.is_finite() {
            hi
        } else {
            continue;
        };
        if lo <= target && target <= hi {
            bounds.lower[j] = target;
            bounds.upper[j] = target;
            fixed += 1;
        }
    }
    if fixed > 0 {
        let mut data = model.data().clone();
        data.variables = bounds;
        *model = Model::new(data)?;
    }
    Ok(fixed)
}

#[cfg(test)]
mod tests {
    use super::*;
    use lp_ip_craft::{CsrMatrix, ModelData};

    #[test]
    fn stage3_caps_an_open_mixed_column_before_enumeration() {
        let model = Model::new(ModelData {
            sense: Sense::Minimize,
            objective: vec![0., 0., 1.],
            objective_offset: 0.,
            variables: Bounds::new(vec![0.; 3], vec![1., 1., f64::INFINITY]),
            kinds: vec![
                VariableKind::Binary,
                VariableKind::Binary,
                VariableKind::Continuous,
            ],
            matrix: CsrMatrix::from_dense(3, 3, &[1., 1., 0., 1., 0., -1., 0., 1., -1.]).unwrap(),
            rows: Bounds::new(
                vec![1., f64::NEG_INFINITY, f64::NEG_INFINITY],
                vec![1., 0., 0.],
            ),
        })
        .unwrap();
        let mut reduced = model.clone();
        let stats = run(
            &mut reduced,
            &[0, 1, 2],
            &NativeOptions {
                stage3_presolve: Stage3Presolve::Enumeration,
                ..Default::default()
            },
            &Options::default(),
            &CancellationToken::default(),
            Instant::now(),
        )
        .unwrap();
        assert_eq!(stats.monotone_capped, 1);
        assert!(reduced.variables().lower[2] > 0.99999);
        assert_eq!(reduced.variables().upper[2], 1.);
        for point in [[0., 1., 1.], [1., 0., 1.]] {
            assert!(
                check::evaluate(&model, &point, &Options::default().tolerances)
                    .unwrap()
                    .feasible_candidate
            );
            assert!(
                check::evaluate(&reduced, &point, &Options::default().tolerances)
                    .unwrap()
                    .feasible_candidate
            );
        }
    }

    #[test]
    fn fixed_column_folding_keeps_both_exact_sides_and_skips_unrepresentable_rows() {
        let mut model = Model::new(ModelData {
            sense: Sense::Minimize,
            objective: vec![2., 3., 1.],
            objective_offset: 0.,
            variables: Bounds::new(vec![1., -2., 0.], vec![1., -2., 4.]),
            kinds: vec![
                VariableKind::Binary,
                VariableKind::Continuous,
                VariableKind::Integer,
            ],
            matrix: CsrMatrix::from_dense(2, 3, &[3., -0.5, 2., 0.1, 0., 1.]).unwrap(),
            rows: Bounds::new(vec![6., f64::NEG_INFINITY], vec![9., 2.]),
        })
        .unwrap();
        let original = model.clone();
        let budget = Budget {
            start: Instant::now(),
            settings: &NativeOptions::default(),
            cancel: &CancellationToken::default(),
            pivots: 0,
        };
        rational::reset_work();
        assert_eq!(fold_fixed_rows(&mut model, &budget).unwrap(), 1);
        assert_eq!(model.objective(), original.objective());
        assert_eq!(model.variables(), original.variables());
        assert_eq!(model.matrix().values, [2., 0.1, 1.]);
        assert_eq!(model.rows().lower, [2., f64::NEG_INFINITY]);
        assert_eq!(model.rows().upper, [5., 2.]);
        for z in 0..=4 {
            let point = [1., -2., f64::from(z)];
            let eval =
                |model| check::evaluate(model, &point, &Options::default().tolerances).unwrap();
            assert_eq!(
                eval(&model).feasible_candidate,
                eval(&original).feasible_candidate
            );
        }
        assert_eq!(fold_fixed_rows(&mut model, &budget).unwrap(), 0);
    }

    #[test]
    fn stage3_fold_keeps_standard_tightening_on_a_row_with_no_shift() {
        let original = Model::new(ModelData {
            sense: Sense::Minimize,
            objective: vec![1., 0.],
            objective_offset: 0.,
            variables: Bounds::new(vec![0., 0.], vec![1., 1.]),
            kinds: vec![VariableKind::Binary, VariableKind::Continuous],
            matrix: CsrMatrix::from_dense(1, 2, &[2., 1.]).unwrap(),
            rows: Bounds::new(vec![f64::NEG_INFINITY], vec![2.4]),
        })
        .unwrap();
        let options = Options::default();
        let cancel = CancellationToken::default();
        let mut settings = NativeOptions {
            mip_presolve_rounds: 1,
            ..NativeOptions::default()
        };
        let mut standard = original.clone();
        let baseline = run(
            &mut standard,
            &[0],
            &settings,
            &options,
            &cancel,
            Instant::now(),
        )
        .unwrap();
        let mut folded = original;
        settings.stage3_presolve = Stage3Presolve::Fold;
        let stats = run(
            &mut folded,
            &[0],
            &settings,
            &options,
            &cancel,
            Instant::now(),
        )
        .unwrap();
        assert_eq!(baseline.coefficients, 1);
        assert_eq!(stats.folded_fixed_rows, 0);
        assert_eq!(folded, standard);
    }

    #[test]
    fn fixed_column_folding_preserves_the_tolerated_binary_activity() {
        let model = Model::new(ModelData {
            sense: Sense::Maximize,
            objective: vec![-8., -5., 4., -6., 4., -1.],
            objective_offset: 0.,
            variables: Bounds::new(vec![0.; 6], vec![1., 1., 1., 1., 4., 3.]),
            kinds: vec![
                VariableKind::Binary,
                VariableKind::Binary,
                VariableKind::Binary,
                VariableKind::Binary,
                VariableKind::Integer,
                VariableKind::Integer,
            ],
            matrix: CsrMatrix::from_dense(
                5,
                6,
                &[
                    -9., 3., 0., 3., 1., -8., 0., -1., 6., 0., 0., -2., 5., 6., 0., 2., 0., -9.,
                    0., 4., 1., 0., 0., 0., 0., 0., -4., -8., 0., 0.,
                ],
            )
            .unwrap(),
            rows: Bounds::new(
                vec![f64::NEG_INFINITY, 1., -8., f64::NEG_INFINITY, -12.],
                vec![
                    -15.,
                    f64::INFINITY,
                    f64::INFINITY,
                    4.999999999,
                    f64::INFINITY,
                ],
            ),
        })
        .unwrap();
        let options = Options::default();
        let optimum = [1., 1., 1., 0., 4., 2.];
        assert!(
            check::evaluate(&model, &optimum, &options.tolerances)
                .unwrap()
                .feasible_candidate
        );
        let controls = NativeOptions {
            fixed_column_row_folding: true,
            ..Default::default()
        };
        let solved = NativeSolver::new(controls)
            .solve(&model, &options, None, &CancellationToken::default())
            .unwrap();
        assert_eq!(solved.status, Status::Optimal);
        assert_eq!(solved.evaluation.unwrap().objective, 5.);
    }

    #[test]
    fn fixed_singleton_folding_matches_exact_enumeration_without_fallback() {
        let original = Model::new(lp_ip_craft::ModelData {
            sense: Sense::Minimize,
            objective: vec![1.; 3],
            objective_offset: 0.,
            variables: Bounds::new(vec![1., 0., 0.], vec![1.; 3]),
            kinds: vec![lp_ip_craft::VariableKind::Binary; 3],
            matrix: lp_ip_craft::CsrMatrix::from_dense(2, 3, &[3., -2., 0., 1., 0., 3.]).unwrap(),
            rows: Bounds::new(vec![f64::NEG_INFINITY; 2], vec![1., 2.]),
        })
        .unwrap();
        let settings = NativeOptions::default();
        let options = Options::default();
        let cancel = CancellationToken::default();
        let budget = Budget {
            start: Instant::now(),
            settings: &settings,
            cancel: &cancel,
            pivots: 0,
        };
        let mut reduced = original.clone();
        assert_eq!(fold_fixed_singletons(&mut reduced, &budget).unwrap(), 1);
        assert_eq!(reduced.variables().lower[1], 1.);
        assert_eq!(reduced.rows().upper, [f64::INFINITY, 2.]);
        for a in [0., 1.] {
            for b in [0., 1.] {
                let x = [1., a, b];
                let expected = a == 1. && b == 0.;
                for model in [&original, &reduced] {
                    assert_eq!(
                        check::evaluate(model, &x, &options.tolerances)
                            .unwrap()
                            .feasible_candidate,
                        expected
                    );
                }
            }
        }
    }

    #[test]
    fn singleton_folding_revisits_rows_exposed_by_later_fixings() {
        let mut m = model(
            vec![0.; 3],
            vec![VariableKind::Binary; 3],
            vec![1., 0., 0.],
            vec![1.; 3],
            vec![0., -1., 1., 1., -1., 0.],
            vec![0., 0.],
            vec![0., 0.],
        );
        let budget = Budget {
            start: Instant::now(),
            settings: &NativeOptions::default(),
            cancel: &CancellationToken::default(),
            pivots: 0,
        };
        assert_eq!(fold_fixed_singletons(&mut m, &budget).unwrap(), 2);
        assert_eq!(m.variables().lower, vec![1.; 3]);
        assert_eq!(m.variables().upper, vec![1.; 3]);
        assert_eq!(m.rows().upper, vec![f64::INFINITY; 2]);
    }

    #[test]
    fn monotone_fixing_on_open_boxes_requires_a_finite_legal_endpoint() {
        let mut m = model(
            // The shared fixture builder maximizes this objective.
            vec![-1., 1., 0., -1.],
            vec![VariableKind::Continuous; 4],
            vec![2., f64::NEG_INFINITY, f64::NEG_INFINITY, f64::NEG_INFINITY],
            vec![f64::INFINITY, 4., 3., 7.],
            vec![1., -1., 0., 1.],
            vec![f64::NEG_INFINITY],
            vec![5.],
        );
        let budget = Budget {
            start: Instant::now(),
            settings: &NativeOptions::default(),
            cancel: &CancellationToken::default(),
            pivots: 0,
        };
        assert_eq!(monotone_fix(&mut m, &budget).unwrap(), 3);
        assert_eq!(m.variables().lower, [2., 4., 3., f64::NEG_INFINITY]);
        assert_eq!(m.variables().upper, [2., 4., 3., 7.]);
    }
    use crate::certified_cuts::tests::model;
    use lp_ip_craft::VariableKind;
    #[test]
    fn binary_big_m_tightening_is_exactly_integer_equivalent_in_mixed_rows() {
        for sign in [-1., 1.] {
            let m = model(
                vec![10., 1.],
                vec![VariableKind::Binary, VariableKind::Continuous],
                vec![0., 0.],
                vec![1., 10.],
                vec![100. * sign, sign],
                vec![if sign > 0. { 5. } else { f64::NEG_INFINITY }],
                vec![if sign < 0. { -5. } else { f64::INFINITY }],
            );
            let mut reduced = m.clone();
            let s = NativeOptions {
                coefficient_tightening: true,
                ..Default::default()
            };
            let stats = run(
                &mut reduced,
                &[0],
                &s,
                &Options::default(),
                &CancellationToken::default(),
                Instant::now(),
            )
            .unwrap();
            assert!(stats.coefficients > 0);
            assert!(reduced.matrix().values[0].abs() < 100.);
            for binary in [0., 1.] {
                for k in 0..=40 {
                    let x = [binary, k as f64 / 4.];
                    assert_eq!(
                        check::evaluate(&m, &x, &Options::default().tolerances)
                            .unwrap()
                            .feasible_candidate,
                        check::evaluate(&reduced, &x, &Options::default().tolerances)
                            .unwrap()
                            .feasible_candidate
                    );
                }
            }
        }
    }
    #[test]
    fn folded_profile_leaves_exact_integer_clique_rows_available_to_probing() {
        let m = model(
            vec![1.; 2],
            vec![VariableKind::Binary; 2],
            vec![0.; 2],
            vec![1.; 2],
            vec![1., 1., -1., -1.],
            vec![f64::NEG_INFINITY, -1.],
            vec![1., f64::INFINITY],
        );
        assert!(tighten_row(&m, 0, 1., 1e-7, false).is_none());
        assert!(tighten_row(&m, 1, -1., 1e-7, false).is_none());
    }
    #[test]
    fn one_pass_rewrites_every_big_m_row_and_keeps_the_integer_set() {
        // x0 binary, x1 x2 continuous in [0, 10]; one upper and one lower
        // big-M row, plus an untouched row between them.
        let m = model(
            vec![1., 1., 1.],
            vec![
                VariableKind::Binary,
                VariableKind::Continuous,
                VariableKind::Continuous,
            ],
            vec![0., 0., 0.],
            vec![1., 10., 10.],
            vec![-100., 1., 0., 1., 1., 1., 100., 0., -1.],
            vec![f64::NEG_INFINITY, f64::NEG_INFINITY, -5.],
            vec![2., 15., f64::INFINITY],
        );
        let mut reduced = m.clone();
        let s = NativeOptions {
            coefficient_tightening: true,
            ..Default::default()
        };
        let stats = run(
            &mut reduced,
            &[0, 1, 2],
            &s,
            &Options::default(),
            &CancellationToken::default(),
            Instant::now(),
        )
        .unwrap();
        assert!(stats.coefficients >= 2, "{}", stats.coefficients);
        let a = reduced.matrix();
        assert!(a.values[a.pattern.indptr[0]].abs() < 100.);
        assert!(a.values[a.pattern.indptr[2]].abs() < 100.);
        for b in [0., 1.] {
            for p in 0..=20 {
                for q in 0..=20 {
                    let x = [b, p as f64 / 2., q as f64 / 2.];
                    let f = |m: &Model| {
                        check::evaluate(m, &x, &Options::default().tolerances)
                            .unwrap()
                            .feasible_candidate
                    };
                    assert_eq!(f(&m), f(&reduced), "{x:?}");
                }
            }
        }
    }
    // One probe trail holds a binary and the columns it moves. Two trails of
    // at least 32 entries use the stamped index, shorter ones the scan. The
    // second binary moves half of the columns on one side only, so its other
    // side must read the kept bound and not the entry of the first probe.
    #[test]
    fn long_probe_trails_give_the_bounds_of_short_ones() {
        for k in [8usize, 64] {
            let n = k + 2;
            let (mut a, mut ru) = (Vec::new(), Vec::new());
            let mut row = |terms: &[(usize, f64)], upper: f64| {
                let mut dense = vec![0.; n];
                for &(j, v) in terms {
                    dense[j] = v;
                }
                a.extend(dense);
                ru.push(upper);
            };
            for i in 0..k {
                row(&[(2 + i, 1.), (0, -3.)], 5.);
                row(&[(2 + i, 1.), (0, 1.)], 7.);
                if i % 2 == 0 {
                    row(&[(2 + i, 1.), (1, 2.)], 7.);
                }
            }
            let mut kinds = vec![VariableKind::Integer; n];
            kinds[0] = VariableKind::Binary;
            kinds[1] = VariableKind::Binary;
            let mut up = vec![8.; n];
            up[0] = 1.;
            up[1] = 1.;
            let rl = vec![f64::NEG_INFINITY; ru.len()];
            let m = model(vec![1.; n], kinds, vec![0.; n], up, a, rl, ru);
            let s = NativeOptions::default();
            let cancel = CancellationToken::default();
            let budget = Budget {
                start: Instant::now(),
                settings: &s,
                cancel: &cancel,
                pivots: 0,
            };
            let mut stats = Stats::default();
            let b = probe(&m, 1e-7, &budget, &mut stats, None, false, None).unwrap();
            assert_eq!((stats.probed, stats.probe_tightened), (2, k as u64));
            // x <= 5 + 3 b and x <= 7 - b: 5 at b = 0 and 6 at b = 1. The
            // second binary allows 6 at 0 and 5 at 1, which removes nothing.
            for j in 2..n {
                assert_eq!((b.lower[j], b.upper[j]), (0., 6.), "k = {k}, column {j}");
            }
            assert_eq!(
                (&b.lower[..2], &b.upper[..2]),
                (&[0., 0.][..], &[1., 1.][..])
            );
        }
    }
    #[test]
    fn probing_keeps_every_feasible_binary_point_and_finds_fixings() {
        let mut rng = 0x2545_F491_4F6C_DD1Du64;
        let mut next = || {
            rng ^= rng << 13;
            rng ^= rng >> 7;
            rng ^= rng << 17;
            rng
        };
        let (mut fixed, mut tightened) = (0, 0);
        for _ in 0..300 {
            let n = 6;
            let a: Vec<f64> = (0..3 * n).map(|_| (next() % 9) as f64 - 4.).collect();
            let rl: Vec<f64> = (0..3).map(|_| -((next() % 6) as f64)).collect();
            let ru: Vec<f64> = (0..3).map(|_| (next() % 5) as f64).collect();
            let kinds = (0..n)
                .map(|j| {
                    if j < 5 {
                        VariableKind::Binary
                    } else {
                        VariableKind::Integer
                    }
                })
                .collect();
            let mut up = vec![1.; n];
            up[5] = 3.;
            let m = model(vec![1.; n], kinds, vec![0.; n], up, a, rl, ru);
            let s = NativeOptions::default();
            let cancel = CancellationToken::default();
            let budget = Budget {
                start: Instant::now(),
                settings: &s,
                cancel: &cancel,
                pivots: 0,
            };
            let mut stats = Stats::default();
            let Some(b) = probe(&m, 1e-7, &budget, &mut stats, None, false, None) else {
                continue;
            };
            fixed += stats.probe_fixed;
            tightened += stats.probe_tightened;
            for mask in 0..(32 * 4) {
                let x: Vec<f64> = (0..5)
                    .map(|j| ((mask >> j) & 1) as f64)
                    .chain([(mask >> 5) as f64])
                    .collect();
                if check::evaluate(&m, &x, &Options::default().tolerances)
                    .unwrap()
                    .feasible_candidate
                {
                    for j in 0..n {
                        assert!(b.lower[j] <= x[j] && x[j] <= b.upper[j], "{x:?} {b:?}");
                    }
                }
            }
        }
        assert!(fixed > 0 && tightened > 0, "{fixed} {tightened}");
    }
    #[test]
    fn singleton_dual_fixing_is_sense_aware_and_general_integer_safe() {
        let mut m = model(
            vec![-1., 1.],
            vec![VariableKind::Integer; 2],
            vec![0.; 2],
            vec![3.; 2],
            vec![1., 0.],
            vec![f64::NEG_INFINITY],
            vec![5.],
        );
        let s = NativeOptions {
            dual_presolve: true,
            ..Default::default()
        };
        run(
            &mut m,
            &[0],
            &s,
            &Options::default(),
            &CancellationToken::default(),
            Instant::now(),
        )
        .unwrap();
        assert_eq!(m.variables().lower[0], 0.);
        assert_eq!(m.variables().upper[0], 0.);
        assert_eq!(m.variables().lower[1], 3.);
    }
}
