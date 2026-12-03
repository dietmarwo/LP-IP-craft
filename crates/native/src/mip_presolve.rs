//! Opt-in primal reductions and optimum-preserving objective fixes.
use crate::{certified_cuts, dyadic::Dy, rational, *};
#[derive(Default)]
pub(crate) struct Stats {
    pub rounds: u64,
    pub parallel_rows: u64,
    pub implied_integers: u64,
    pub changes: domain::Changes,
    pub monotone_fixed: u64,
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
}
fn dy(v: f64) -> Option<Dy> {
    Dy::from_f64(v)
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
fn tighten_row(model: &Model, i: usize, sign: f64) -> Option<certified_cuts::Cut> {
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
    let delta = maximum.sub(&dy(bound)?)?;
    if !delta.is_positive() {
        return None;
    }
    for &(j, c) in &row {
        if !model.kinds()[j].is_integral()
            || model.variables().lower[j] != 0.
            || model.variables().upper[j] != 1.
            || dy(c.abs())?.cmp(&delta)? != std::cmp::Ordering::Greater
        {
            continue;
        }
        let (replacement, rhs) = if c > 0. {
            (delta.clone(), maximum.sub(&dy(c)?)?)
        } else {
            (delta.neg(), dy(bound)?)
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
    let binaries: Vec<usize> = (0..model.n())
        .filter(|&j| model.kinds()[j].is_integral() && base.lower[j] == 0. && base.upper[j] == 1.)
        .take(if implications.is_some() {
            crate::implications::PROBES
        } else {
            PROBES
        })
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
    // Reuse the direct index when two probe trails are large enough to make
    // repeated scans expensive. Each probed binary is visited once.
    let mut last = Vec::<[(usize, f64, f64); 2]>::new();
    for j in binaries {
        if budget.stop().is_some() {
            break;
        }
        if base.lower[j] == base.upper[j] {
            continue;
        }
        stats.probed += 1;
        let mut outcome: [Option<Vec<(usize, f64, f64)>>; 2] = [None, None];
        for (side, value) in [0., 1.].into_iter().enumerate() {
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
        for &k in &tightened {
            kept.lower[k] = base.lower[k];
            kept.upper[k] = base.upper[k];
        }
        if patience > 0 {
            inactive = if new_affine { 0 } else { inactive + 1 };
            if inactive >= patience {
                stats.affine_patience_stops += 1;
                break;
            }
        }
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
    for _ in 0..settings.mip_presolve_rounds {
        if budget.stop().is_some() {
            break;
        }
        stats.rounds += 1;
        let before = model.clone();
        if settings.mip_presolve {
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
                if let Some(p) = probe(
                    &Model::new(d)?,
                    options.tolerances.feasibility,
                    &budget,
                    &mut stats,
                    None,
                    false,
                    None,
                ) {
                    b = p;
                }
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
                if let Some(cut) = tighten_row(model, i, sign) {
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
        if settings.monotone_dual_fixing
            && !postsolve::requires_original_layout(settings)
            && !root::needs_finite_bounds(model)
        {
            let fixed = monotone_fix(model)?;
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
fn monotone_fix(model: &mut Model) -> Result<u64> {
    let mut allowed = vec![[true; 2]; model.n()];
    let a = model.matrix();
    for i in 0..model.m() {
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
        let (lo, hi) = (bounds.lower[j], bounds.upper[j]);
        if lo >= hi {
            continue;
        }
        let cost = oriented(model, model.objective()[j]);
        let target = if down && cost >= 0. {
            if model.kinds()[j].is_integral() {
                lo.ceil()
            } else {
                lo
            }
        } else if up && cost <= 0. {
            if model.kinds()[j].is_integral() {
                hi.floor()
            } else {
                hi
            }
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
