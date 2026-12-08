//! Exact GMI/MIR derivation. Numerical multipliers are advice, not an equality.
//!
//! Every derivation is carried out in exact dyadic arithmetic
//! ([`crate::dyadic`]). Aggregation, anchoring and substitution only add and
//! multiply binary64 data, so they stay dyadic. The GMI and MIR rounding
//! functions are applied to the equation scaled to integers at a common
//! exponent, where `frac(a/p)` is the integer remainder `(a mod p)/p`; the
//! resulting inequality is multiplied through by its positive denominators,
//! so it, too, has integer coefficients. No gcd is ever needed.
use crate::{
    Budget,
    cut_effort::Work,
    dyadic::{Dy, Int, Multiplier, Wide, exponent_of},
    lp::Lp,
    path_cmir::{self, MAX_PATH_ROWS},
    rational,
    transform::{
        Accumulator, BoundSlack, SimpleBound, Substitution, VariableBound as Vub, cut_row_view,
        flow_bounds as variable_bounds, integer_activity, substitute_columns,
        substitute_columns_by,
    },
};
use lp_ip_craft::{Model, Result};
use std::cmp::Ordering;
#[derive(Clone, Debug)]
pub(crate) struct Cut {
    pub terms: Vec<(usize, f64)>,
    pub rhs: f64,
    pub family: &'static str,
}
#[derive(Default)]
pub(crate) struct Stats {
    pub candidates: u64,
    pub rejected: u64,
    pub work: u64,
    pub gmi_work: u64,
    pub affine_gmi_rows: u64,
    pub affine_gmi_slacks: u64,
    pub probe_affine_selected: u64,
    pub flow_work: u64,
    pub tableau_solves: u64,
    pub selection_seconds: f64,
    pub vubs: u64,
    pub path: PathStats,
    pub family_work: Work,
    pub family_yield: [Yield; crate::cut_effort::FAMILIES.len()],
}

#[derive(Clone, Copy, Default)]
pub(crate) struct Yield {
    pub attempts: u64,
    pub offered: u64,
    pub enclosure_calls: u64,
    pub enclosure_rejections: u64,
    pub work_limit_hits: u64,
    pub conditioning_triggers: u64,
    pub conditioning_recoveries: u64,
    pub support_compensations: u64,
    rejection_counts: [u64; EnclosureRejection::NAMES.len()],
    recover_conditioning: bool,
    recover_gmi_support: bool,
}

#[derive(Clone, Copy, Debug)]
enum EnclosureRejection {
    Empty,
    SupportLimit,
    CoefficientRange,
    UnboundedCompensation,
    Arithmetic,
}

impl EnclosureRejection {
    const NAMES: [&str; 5] = [
        "empty",
        "support_limit",
        "coefficient_range",
        "unbounded_compensation",
        "arithmetic",
    ];
}

impl Yield {
    pub fn add(&mut self, other: Self) {
        self.attempts += other.attempts;
        self.offered += other.offered;
        self.enclosure_calls += other.enclosure_calls;
        self.enclosure_rejections += other.enclosure_rejections;
        self.work_limit_hits += other.work_limit_hits;
        self.conditioning_triggers += other.conditioning_triggers;
        self.conditioning_recoveries += other.conditioning_recoveries;
        self.support_compensations += other.support_compensations;
        for (left, right) in self.rejection_counts.iter_mut().zip(other.rejection_counts) {
            *left += right;
        }
    }

    pub fn rejection_reasons(&self) -> impl Iterator<Item = (&'static str, u64)> {
        EnclosureRejection::NAMES
            .into_iter()
            .zip(self.rejection_counts)
    }

    pub fn enclose(
        &mut self,
        model: &Model,
        coefficients: Vec<(usize, Dy)>,
        rhs: &Dy,
        family: &'static str,
    ) -> Option<Cut> {
        self.enclose_at(model, coefficients, rhs, family, None, 0.)
    }

    /// Enclose a derivation valid over the feasibility-expanded column box.
    pub fn enclose_with_bound_margin(
        &mut self,
        model: &Model,
        coefficients: Vec<(usize, Dy)>,
        rhs: &Dy,
        family: &'static str,
        bound_margin: f64,
    ) -> Option<Cut> {
        self.enclose_at(model, coefficients, rhs, family, None, bound_margin)
    }

    #[allow(clippy::too_many_arguments)]
    fn enclose_at(
        &mut self,
        model: &Model,
        coefficients: Vec<(usize, Dy)>,
        rhs: &Dy,
        family: &'static str,
        at: Option<&[f64]>,
        bound_margin: f64,
    ) -> Option<Cut> {
        self.enclosure_calls += 1;
        match enclose_observed(model, coefficients, rhs, family, self, at, bound_margin) {
            Ok(cut) => Some(cut),
            Err(reason) => {
                self.enclosure_rejections += 1;
                self.rejection_counts[reason as usize] += 1;
                None
            }
        }
    }
}

#[derive(Default)]
pub(crate) struct PathStats {
    pub aggregates: u64,
    pub affine_slacks: u64,
    pub complements: u64,
    pub cover_candidates: u64,
    pub work: u64,
}

impl PathStats {
    pub fn add(&mut self, other: &Self) {
        self.aggregates += other.aggregates;
        self.affine_slacks += other.affine_slacks;
        self.complements += other.complements;
        self.cover_candidates += other.cover_candidates;
        self.work += other.work;
    }
}

fn exact(v: f64) -> Option<Dy> {
    Dy::from_f64(v)
}

/// Magnitudes below 2^-37 (about 7e-12) of the largest coefficient may be
/// dropped, when the box allows compensating for them.
const TINY_TOP: i64 = -36;
const MAX_SUPPORT: usize = 1024;

fn enclosing_endpoint(model: &Model, j: usize, upper: bool, margin: f64) -> f64 {
    if upper {
        let endpoint = model.variables().upper[j];
        if margin == 0. {
            endpoint
        } else {
            crate::root::up(endpoint + margin)
        }
    } else {
        let endpoint = model.variables().lower[j];
        if margin == 0. {
            endpoint
        } else {
            crate::root::down(endpoint - margin)
        }
    }
}

fn sparsify(
    model: &Model,
    terms: &mut Vec<(usize, f64)>,
    bound: &mut Dy,
    at: &[f64],
    bound_margin: f64,
) -> std::result::Result<(), EnclosureRejection> {
    let excess = terms.len() - MAX_SUPPORT;
    let mut eligible = Vec::new();
    for (i, &(j, q)) in terms.iter().enumerate() {
        let endpoint = enclosing_endpoint(model, j, q < 0., bound_margin);
        // This floating-point loss only ranks terms. The actual adjustment
        // uses the exact minimum over a valid bound, independently of `at`.
        let loss = q * (at[j] - endpoint);
        if endpoint.is_finite() && loss.is_finite() {
            eligible.push((i, loss.max(0.), endpoint));
        }
    }
    if eligible.len() < excess {
        return Err(EnclosureRejection::SupportLimit);
    }
    eligible.select_nth_unstable_by(excess - 1, |a, b| {
        a.1.total_cmp(&b.1).then_with(|| a.0.cmp(&b.0))
    });
    for &(i, _, endpoint) in &eligible[..excess] {
        let minimum = exact(terms[i].1)
            .zip(exact(endpoint))
            .and_then(|(coefficient, endpoint)| coefficient.mul(&endpoint))
            .ok_or(EnclosureRejection::Arithmetic)?;
        *bound = bound.sub(&minimum).ok_or(EnclosureRejection::Arithmetic)?;
        terms[i].1 = 0.;
    }
    terms.retain(|&(_, q)| q != 0.);
    Ok(())
}

/// Converts the exact inequality `Σ c_j x_j <= rhs` to binary64.
///
/// The row is first scaled by a power of two (exactly) so its largest
/// coefficient lies in [1, 2). Each coefficient c then becomes a binary64
/// value q, either neighbour of c or zero for a tiny term, and the RHS grows
/// by the exact maximum of `(q - c) x` over the root box `[l, u]`: that is
/// `(q - c) u` for `q > c` and `(q - c) l` for `q < c`. Of the admissible
/// choices (finite endpoint) the one with the smallest compensation is kept.
/// Every point satisfying the exact row then satisfies the converted row.
pub(crate) fn enclose(
    model: &Model,
    coefficients: Vec<(usize, Dy)>,
    rhs: &Dy,
    family: &'static str,
) -> Option<Cut> {
    enclose_observed(
        model,
        coefficients,
        rhs,
        family,
        &mut Yield::default(),
        None,
        0.,
    )
    .ok()
}

fn enclose_observed(
    model: &Model,
    coefficients: Vec<(usize, Dy)>,
    rhs: &Dy,
    family: &'static str,
    measured: &mut Yield,
    at: Option<&[f64]>,
    bound_margin: f64,
) -> std::result::Result<Cut, EnclosureRejection> {
    use EnclosureRejection::*;
    let top = coefficients.iter().map(|c| c.1.top()).max().ok_or(Empty)?;
    let scale = 1 - top;
    let mut bound = rhs.scale2(scale);
    let mut terms = Vec::new();
    let (lower, upper) = (&model.variables().lower, &model.variables().upper);
    for (j, c) in coefficients {
        let c = c.scale2(scale);
        let compensation = |q: f64| -> std::result::Result<Dy, EnclosureRejection> {
            let delta = exact(q).and_then(|value| value.sub(&c)).ok_or(Arithmetic)?;
            if delta.is_zero() {
                return Ok(Dy::zero());
            }
            let endpoint = enclosing_endpoint(model, j, delta.is_positive(), bound_margin);
            let endpoint = exact(endpoint).ok_or(UnboundedCompensation)?;
            delta.mul(&endpoint).ok_or(Arithmetic)
        };
        let mut choice = None;
        if c.top() < TINY_TOP {
            choice = compensation(0.).ok().map(|d| (0., d));
        }
        if choice.is_none() && bound_margin == 0. && (lower[j] == 0. || upper[j] == 0.) {
            // Rounding toward a zero bound needs no compensation; the other
            // neighbour's is nonnegative (the other bound has that sign).
            let (down, up) = c.bracket().ok_or(Arithmetic)?;
            choice = Some((if lower[j] == 0. { down } else { up }, Dy::zero()));
        }
        if choice.is_none() {
            let (down, up) = c.bracket().ok_or(Arithmetic)?;
            let mut failure = UnboundedCompensation;
            for q in [down, up] {
                match compensation(q) {
                    Ok(d)
                        if choice.as_ref().is_none_or(|(_, old): &(f64, Dy)| {
                            d.cmp(old) == Some(Ordering::Less)
                        }) =>
                    {
                        choice = Some((q, d))
                    }
                    Err(Arithmetic) => failure = Arithmetic,
                    _ => {}
                }
            }
            if choice.is_none() {
                return Err(failure);
            }
        }
        let (q, d) = choice.ok_or(Arithmetic)?;
        bound = bound.add(&d).ok_or(Arithmetic)?;
        if q != 0. {
            terms.push((j, q));
        }
    }
    if terms.is_empty() {
        return Err(Empty);
    }
    if terms.len() > MAX_SUPPORT {
        let at = at
            .filter(|_| measured.recover_gmi_support)
            .ok_or(SupportLimit)?;
        sparsify(model, &mut terms, &mut bound, at, bound_margin)?;
        measured.support_compensations += 1;
    }
    let max = terms.iter().map(|t| t.1.abs()).fold(0., f64::max);
    let min = terms
        .iter()
        .map(|t| t.1.abs())
        .fold(f64::INFINITY, f64::min);
    if max / min > 1e6 {
        measured.conditioning_triggers += 1;
        if !measured.recover_conditioning {
            return Err(CoefficientRange);
        }
        let small = |q: f64| max / q.abs() > 1e6;
        for &(j, coefficient) in terms.iter().filter(|&&(_, q)| small(q)) {
            // Dropping q*x increases the RHS by -min(q*x) over the box.
            let adverse = exact(enclosing_endpoint(model, j, coefficient < 0., bound_margin))
                .ok_or(UnboundedCompensation)?;
            let adjustment = exact(coefficient)
                .and_then(|coefficient| coefficient.mul(&adverse))
                .ok_or(Arithmetic)?;
            bound = bound.sub(&adjustment).ok_or(Arithmetic)?;
        }
        terms.retain(|&(_, coefficient)| !small(coefficient));
        let rhs = bound.upper().ok_or(Arithmetic)?;
        measured.conditioning_recoveries += 1;
        return Ok(Cut { terms, rhs, family });
    }
    Ok(Cut {
        terms,
        rhs: bound.upper().ok_or(Arithmetic)?,
        family,
    })
}
pub(crate) fn append(model: &mut Model, cuts: &[Cut]) -> Result<()> {
    let mut data = model.data().clone();
    for cut in cuts {
        for &(j, c) in &cut.terms {
            data.matrix.pattern.indices.push(j);
            data.matrix.values.push(c);
        }
        data.matrix.pattern.indptr.push(data.matrix.values.len());
        data.matrix.pattern.rows += 1;
        data.rows.lower.push(f64::NEG_INFINITY);
        data.rows.upper.push(cut.rhs);
    }
    *model = Model::new(data)?;
    Ok(())
}
pub(crate) fn efficacy(c: &Cut, x: &[f64]) -> f64 {
    #[cfg(feature = "work-budget")]
    if !crate::work_budget::charge(crate::WorkKind::CutScore, 1) {
        return f64::NEG_INFINITY;
    }
    unmetered_efficacy(c, x)
}

pub(crate) fn unmetered_efficacy(c: &Cut, x: &[f64]) -> f64 {
    let violation = c.terms.iter().map(|&(j, v)| v * x[j]).sum::<f64>() - c.rhs;
    violation
        / c.terms
            .iter()
            .map(|t| t.1 * t.1)
            .sum::<f64>()
            .sqrt()
            .max(1e-30)
}
fn cosine(a: &Cut, b: &Cut) -> f64 {
    #[cfg(feature = "work-budget")]
    if !crate::work_budget::charge(crate::WorkKind::CutScore, 1) {
        return 1.;
    }
    let (mut i, mut j, mut dot) = (0, 0, 0.);
    while i < a.terms.len() && j < b.terms.len() {
        match a.terms[i].0.cmp(&b.terms[j].0) {
            Ordering::Less => i += 1,
            Ordering::Greater => j += 1,
            Ordering::Equal => {
                dot += a.terms[i].1 * b.terms[j].1;
                i += 1;
                j += 1;
            }
        }
    }
    dot.abs()
        / (a.terms.iter().map(|t| t.1 * t.1).sum::<f64>()
            * b.terms.iter().map(|t| t.1 * t.1).sum::<f64>())
        .sqrt()
        .max(1e-30)
}
/// Keeps the most efficacious, pairwise non-parallel cuts, at most `limit`,
/// with at most `max_terms` terms each.
pub(crate) fn select(
    model: &Model,
    cuts: Vec<Cut>,
    x: &[f64],
    limit: usize,
    max_terms: usize,
) -> Vec<Cut> {
    select_with_quota(model, cuts, x, limit, max_terms, false)
}

fn select_with_quota(
    model: &Model,
    cuts: Vec<Cut>,
    x: &[f64],
    limit: usize,
    max_terms: usize,
    reserve: bool,
) -> Vec<Cut> {
    let mut ranked: Vec<_> = cuts
        .into_iter()
        .filter_map(|c| {
            if c.terms.len() > max_terms {
                return None;
            }
            let score = efficacy(&c, x);
            (score > 1e-6).then_some((c, score))
        })
        .collect();
    let matrix = model.matrix();
    let row = |i: usize| {
        let range = matrix.pattern.indptr[i]..matrix.pattern.indptr[i + 1];
        matrix.pattern.indices[range.clone()]
            .iter()
            .copied()
            .zip(matrix.values[range].iter().copied())
    };
    let identical = |i: usize, cut: &Cut| {
        let terms = row(i);
        model.rows().upper[i] <= cut.rhs
            && terms.len() == cut.terms.len()
            && terms.eq(cut.terms.iter().copied())
    };
    if model.m() >= 256 && ranked.len() >= 8 {
        // Hashes narrow the search. Every hit is checked against the
        // original coefficients and row side before dropping a cut.
        use std::hash::{DefaultHasher, Hash, Hasher};
        fn signature(terms: impl Iterator<Item = (usize, f64)>) -> u64 {
            let mut hash = DefaultHasher::new();
            for (column, a) in terms {
                (column, if a == 0. { 0 } else { a.to_bits() }).hash(&mut hash);
            }
            hash.finish()
        }
        let mut index = std::collections::HashMap::<_, Vec<usize>>::new();
        for i in 0..model.m() {
            let terms = row(i);
            if terms.len() <= max_terms && model.rows().upper[i].is_finite() {
                index.entry(signature(terms)).or_default().push(i);
            }
        }
        ranked.retain(|(c, _)| {
            !index
                .get(&signature(c.terms.iter().copied()))
                .is_some_and(|rows| rows.iter().any(|&i| identical(i, c)))
        });
    } else {
        ranked.retain(|(c, _)| !(0..model.m()).any(|i| identical(i, c)));
    }
    // Stable ties preserve the original generation order.
    ranked.sort_by(|a, b| b.1.total_cmp(&a.1));
    let mut out = Vec::new();
    if reserve {
        let families: &[&str] = if ranked
            .iter()
            .any(|(cut, _)| cut.family == "single_row_cover")
        {
            &["single_row_cover", "gmi", "mir"]
        } else {
            &["gmi", "mir"]
        };
        let quota = limit / (families.len() + 1);
        for &family in families {
            let target = out.len() + quota;
            for (cut, _) in ranked.iter().filter(|(cut, _)| cut.family == family) {
                if out.len() >= target {
                    break;
                }
                if out.iter().all(|old| cosine(cut, old) < 0.95) {
                    out.push(cut.clone());
                }
            }
        }
    }
    for (c, _) in ranked {
        if out.len() >= limit {
            break;
        }
        if out.iter().all(|old| cosine(&c, old) < 0.95) {
            out.push(c);
        }
    }
    out
}
/// Converts all values to integers at their smallest common exponent.
fn integers(values: &[&Dy]) -> Option<Vec<Int>> {
    let e = values
        .iter()
        .filter(|v| !v.is_zero())
        .map(|v| v.exponent())
        .min()
        .unwrap_or(0);
    values.iter().map(|v| v.int_at(e)).collect()
}
/// `0.005 <= f / d <= 0.995`, exactly.
fn usable_fraction(f: &Int, d: &Int) -> Option<bool> {
    let f200 = f.mul(&Int::from_u64(200))?;
    Some(
        f200.cmp(d) != Ordering::Less
            && f200.cmp(&d.mul(&Int::from_u64(199))?) != Ordering::Greater,
    )
}
/// Rounds advisory multipliers to integers on a grid relative to the
/// largest one. Any multipliers give a valid aggregation; the grid only
/// keeps the exact integers short.
fn integer_weights(weights: &[f64]) -> Option<Vec<i64>> {
    let largest = weights.iter().fold(0f64, |m, w| m.max(w.abs()));
    if !(largest > 0. && largest.is_finite()) {
        return None;
    }
    // largest lies in [2^(top-1), 2^top); scale it to [2^52, 2^53).
    let shift = 53 - exact(largest)?.top();
    let (a, b) = (shift / 2, shift - shift / 2);
    let factor = |k: i64| 2f64.powi(k as i32);
    Some(
        weights
            .iter()
            .map(|&w| {
                let k = (w * factor(a) * factor(b)).round();
                if k.is_finite() && k.abs() <= 9_007_199_254_740_992. {
                    k as i64
                } else {
                    0
                }
            })
            .collect(),
    )
}
enum Anchored {
    Column(usize, SimpleBound),
    Row(usize, SimpleBound),
    Slack(BoundSlack),
}
#[allow(clippy::too_many_arguments)]
/// Exact column sums `Σ k v` for integer k and binary64 v: in place when they
/// fit [`Wide`], otherwise in [`Dy`]. Both are exact, so the result does not
/// depend on which one was used.
/// Each term `(j, k, v)` adds `multipliers[k] * v` to column j.
fn column_sums(
    terms: &[(usize, usize, f64)],
    multipliers: &[Multiplier],
    wide: &mut Wide,
    acc: &mut Accumulator,
) -> Option<Vec<(usize, Dy)>> {
    let base = terms
        .iter()
        .filter_map(|t| exponent_of(t.2))
        .min()
        .unwrap_or(0);
    wide.reset(base);
    if terms
        .iter()
        .all(|&(j, k, v)| wide.add_int_scaled(j, &multipliers[k], v))
    {
        return Some(wide.drain());
    }
    wide.reset(base);
    acc.clear();
    for &(j, k, v) in terms {
        acc.add(
            j,
            &Dy::from_int(multipliers[k].value.clone()).mul(&exact(v)?)?,
        )?;
    }
    Some(acc.drain())
}
#[allow(clippy::too_many_arguments)]
fn gmi(
    model: &Model,
    pivot: usize,
    weights: &[f64],
    x: &[f64],
    budget: &Budget<'_>,
    cap: u64,
    acc: &mut Accumulator,
    wide: &mut Wide,
    affine_bounds: Option<&[Option<Vub>]>,
    measured: &mut Yield,
) -> Option<(Cut, usize)> {
    let a = model.matrix();
    acc.clear();
    let stopped = || budget.stop().is_some() || rational::work() >= cap;
    // Exact identity Σ_j (Σ_i k_i a_ij) x_j - Σ_i k_i s_i = 0, s = A x.
    let mut used = Vec::new();
    let mut products = Vec::new();
    let mut multipliers = Vec::new();
    for (i, k) in integer_weights(weights)?.into_iter().enumerate() {
        if k == 0 {
            continue;
        }
        if stopped() {
            return None;
        }
        let w = Int::from_i64(k);
        let index = multipliers.len();
        for t in a.pattern.indptr[i]..a.pattern.indptr[i + 1] {
            products.push((a.pattern.indices[t], index, a.values[t]));
        }
        used.push((i, Dy::from_int(w.clone())));
        multipliers.push(Multiplier::new(w));
    }
    let aggregate = column_sums(&products, &multipliers, wide, acc)?;
    let mut beta = Dy::zero();
    let mut terms: Vec<(Dy, bool, Anchored)> = Vec::new();
    let mut affine_slacks = 0;
    let aggregate = if let Some(links) =
        affine_bounds.filter(|links| aggregate.iter().any(|(j, _)| links[*j].is_some()))
    {
        let parts = substitute_columns(&aggregate, beta, links, None, acc)?;
        beta = parts.side;
        affine_slacks = parts.slacks.len();
        terms.extend(
            parts
                .slacks
                .into_iter()
                .map(|(c, slack)| (c, false, Anchored::Slack(slack))),
        );
        for (_, weight) in &mut used {
            *weight = weight.mul_int(&parts.scale)?;
        }
        parts.columns
    } else {
        aggregate
    };
    let p = aggregate
        .iter()
        .find(|t| t.0 == pivot)
        .map(|t| t.1.clone())?;
    // Anchor every other column and row activity: p x_p + Σ c z = beta.
    for (j, c) in aggregate {
        if j == pivot {
            continue;
        }
        let integer = model.kinds()[j].is_integral();
        let (coordinate, fixed) = SimpleBound::closest(
            model.variables().lower[j],
            model.variables().upper[j],
            x[j],
            integer,
        )?;
        let (coefficient, offset) = coordinate.substitute(c)?;
        beta = beta.sub(&offset)?;
        if !fixed {
            terms.push((coefficient, integer, Anchored::Column(j, coordinate)));
        }
    }
    for (i, w) in used {
        let range = a.pattern.indptr[i]..a.pattern.indptr[i + 1];
        let integer = integer_activity(model, i);
        let activity = range.map(|t| a.values[t] * x[a.pattern.indices[t]]).sum();
        let (coordinate, fixed) = SimpleBound::closest(
            model.rows().lower[i],
            model.rows().upper[i],
            activity,
            integer,
        )?;
        let (coefficient, offset) = coordinate.substitute(w.neg())?;
        beta = beta.sub(&offset)?;
        if !fixed {
            terms.push((coefficient, integer, Anchored::Row(i, coordinate)));
        }
    }
    let mut values: Vec<&Dy> = vec![&p, &beta];
    values.extend(terms.iter().map(|t| &t.0));
    let mut ints = integers(&values)?;
    if ints[0].is_negative() {
        ints.iter_mut().for_each(|v| *v = v.neg());
    }
    let (p, beta) = (ints[0].clone(), ints[1].clone());
    // x_p + Σ (c/p) z = beta/p with f0/p = frac(beta/p).
    let (_, f0) = beta.div_rem_euclid(&p)?;
    if !usable_fraction(&f0, &p)? {
        return None;
    }
    let g0 = p.sub(&f0)?;
    // GMI Σ g z >= 1 times f0 g0: integer z gets r g0 (r <= f0) or
    // (p - r) f0, continuous z gets c g0 (c > 0) or -c f0, with r = c mod p.
    let mut rhs = Dy::from_int(f0.mul(&g0)?.neg());
    products.clear();
    multipliers.clear();
    let mut expanded = Vec::new();
    for ((_, integer, term), c) in terms.into_iter().zip(&ints[2..]) {
        if stopped() {
            return None;
        }
        let g = if integer {
            let (_, r) = c.div_rem_euclid(&p)?;
            if r.cmp(&f0) != Ordering::Greater {
                r.mul(&g0)?
            } else {
                p.sub(&r)?.mul(&f0)?
            }
        } else if c.is_positive() {
            c.mul(&g0)?
        } else {
            c.neg().mul(&f0)?
        };
        if g.is_zero() {
            continue;
        }
        // -g z <= ..., z = sign (v - bound).
        match term {
            Anchored::Column(j, coordinate) => {
                let (coefficient, offset) = coordinate.expand_integer(g.neg())?;
                rhs = rhs.sub(&offset)?;
                products.push((j, multipliers.len(), 1.));
                multipliers.push(Multiplier::new(coefficient));
            }
            Anchored::Row(i, coordinate) => {
                let (coefficient, offset) = coordinate.expand_integer(g.neg())?;
                rhs = rhs.sub(&offset)?;
                for t in a.pattern.indptr[i]..a.pattern.indptr[i + 1] {
                    products.push((a.pattern.indices[t], multipliers.len(), a.values[t]));
                }
                multipliers.push(Multiplier::new(coefficient));
            }
            Anchored::Slack(slack) => {
                let (column, binary, offset) = slack.expand(&Dy::from_int(g.neg()))?;
                rhs = rhs.sub(&offset)?;
                expanded.extend([(slack.column, column), (slack.binary, binary)]);
            }
        }
    }
    let terms = column_sums(&products, &multipliers, wide, acc)?;
    let terms = if expanded.is_empty() {
        terms
    } else {
        acc.clear();
        for (j, c) in terms.into_iter().chain(expanded) {
            acc.add(j, &c)?;
        }
        acc.drain()
    };
    Some((
        measured.enclose_at(model, terms, &rhs, "gmi", Some(x), 0.)?,
        affine_slacks,
    ))
}
struct FlowArc {
    flow: usize,
    gate: usize,
    weight: f64,
    lower: f64,
    flow_limit: Dy,
    off_reduction: Dy,
    capacity: f64,
    capacity_reduction: f64,
    activity: f64,
}

/// A row and its VUBs imply `Σ w ≤ d + s`, with `s ≥ 0` and
/// `0 ≤ w_j ≤ U_j − D_j (1 − y_j)`. For a cover C with `λ = Σ_C U - d > 0`,
/// `Σ_C w + Σ_C (D_j - λ)^+ (1 - y_j) ≤ d + s`. If any positive lifting
/// term is active, the sum of the remaining capacity reductions pays for
/// at least one λ. With no active lifting, the capacity row suffices.
/// Arbitrary nonnegative, possibly unbounded capacity slack is allowed.
#[allow(clippy::too_many_arguments)]
fn flow_covers(
    model: &Model,
    x: &[f64],
    vubs: &[Option<Vub>],
    budget: &Budget<'_>,
    cap: u64,
    acc: &mut Accumulator,
    output: &mut Vec<Cut>,
    stats: &mut Stats,
) {
    let matrix = model.matrix();
    let lower = &model.variables().lower;
    for i in 0..model.m() {
        if budget.stop().is_some() || rational::work() >= cap {
            break;
        }
        let row = matrix.pattern.indptr[i]..matrix.pattern.indptr[i + 1];
        if !(2..=64).contains(&row.len()) {
            continue;
        }
        for (sign, rhs) in [(1., model.rows().upper[i]), (-1., -model.rows().lower[i])] {
            let Some(mut available) = exact(rhs) else {
                continue;
            };
            let mut arcs = Vec::new();
            let mut slack = Vec::new();
            let mut slack_at_x = 0.;
            let mut valid = true;
            for k in row.clone() {
                let j = matrix.pattern.indices[k];
                let c = sign * matrix.values[k];
                if c == 0. {
                    continue;
                }
                if let Some(link) = vubs[j].as_ref().filter(|_| c > 0. && lower[j] >= 0.) {
                    if let Some(upper) = crate::root::quotient(link.coefficient, link.slope, false)
                    {
                        if let Some(flow_limit) = exact(c).and_then(|c| c.mul(&exact(upper)?)) {
                            let capacity = c * upper;
                            if capacity.is_finite() && capacity > 0. {
                                arcs.push(FlowArc {
                                    flow: j,
                                    gate: link.binary,
                                    weight: c,
                                    lower: 0.,
                                    off_reduction: flow_limit.clone(),
                                    flow_limit,
                                    capacity,
                                    capacity_reduction: capacity,
                                    activity: c * x[j],
                                });
                                continue;
                            }
                        }
                    }
                }
                let Some(base) = exact(c)
                    .and_then(|c| SimpleBound::lower(lower[j])?.substitute(c))
                    .and_then(|(_, offset)| available.sub(&offset))
                else {
                    valid = false;
                    break;
                };
                available = base;
                if c < 0. {
                    slack.push((j, c));
                    slack_at_x += -c * (x[j] - lower[j]);
                }
            }
            if !valid || arcs.len() < 2 || !available.is_positive() {
                continue;
            }
            let Some(d) = available.upper() else { continue };
            let mut order: Vec<_> = (0..arcs.len()).collect();
            // Different greedy orders expose different covers in degenerate
            // relaxations. Exact validation below is independent of the sort.
            for mode in 0..4 {
                if budget.stop().is_some() || rational::work() >= cap {
                    return;
                }
                let key = |a: &FlowArc| match mode {
                    0 => 1. - a.activity / a.capacity,
                    1 => 1. - x[a.gate],
                    2 => a.capacity,
                    _ => -a.capacity,
                };
                order.sort_by(|&a, &b| key(&arcs[a]).total_cmp(&key(&arcs[b])).then(a.cmp(&b)));
                let mut capacity = 0.;
                let Some(last) = order.iter().position(|&j| {
                    capacity += arcs[j].capacity;
                    capacity > d
                }) else {
                    continue;
                };
                let cover = &order[..=last];
                let violation = cover
                    .iter()
                    .map(|&j| {
                        let a = &arcs[j];
                        a.activity
                            + (a.capacity_reduction - (capacity - d)).max(0.) * (1. - x[a.gate])
                    })
                    .sum::<f64>()
                    - d
                    - slack_at_x;
                if violation <= 1e-7 || !violation.is_finite() {
                    continue;
                }
                stats.candidates += 1;
                let measured = &mut stats.family_yield[3];
                measured.attempts += 1;
                if let Some(cut) =
                    flow_cover_row(model, &arcs, cover, &slack, &available, acc, measured)
                {
                    output.push(cut);
                } else {
                    stats.rejected += 1;
                }
            }
        }
    }
}

fn flow_cover_row(
    model: &Model,
    arcs: &[FlowArc],
    cover: &[usize],
    slack: &[(usize, f64)],
    available: &Dy,
    acc: &mut Accumulator,
    measured: &mut Yield,
) -> Option<Cut> {
    let excess = cover
        .iter()
        .try_fold(available.neg(), |sum, &j| sum.add(&arcs[j].flow_limit))?;
    if !excess.is_positive() {
        return None;
    }
    acc.clear();
    let mut rhs = available.clone();
    for &(j, c) in slack {
        let (coefficient, offset) =
            SimpleBound::lower(model.variables().lower[j])?.expand(exact(c)?)?;
        acc.add(j, &coefficient)?;
        rhs = rhs.sub(&offset)?;
    }
    let mut lifted = false;
    for &j in cover {
        let arc = &arcs[j];
        let weight = exact(arc.weight)?;
        if arc.lower != 0. {
            let (coefficient, offset) = SimpleBound::lower(arc.lower)?.expand(weight)?;
            acc.add(arc.flow, &coefficient)?;
            rhs = rhs.sub(&offset)?;
        } else {
            acc.add(arc.flow, &weight)?;
        }
        let lifting = arc.off_reduction.sub(&excess)?;
        if lifting.is_positive() {
            acc.add(arc.gate, &lifting.neg())?;
            rhs = rhs.sub(&lifting)?;
            lifted = true;
        }
    }
    if lifted {
        measured.enclose(model, acc.drain(), &rhs, "flow_cover")
    } else {
        None
    }
}
enum MirTerm {
    Column(usize, SimpleBound),
    Slack(BoundSlack),
}
/// One row side `Σ a x <= beta`, scaled by `scale` > 0 and with VUB
/// substitutions, anchored to `Σ c z <= beta` over nonnegative z.
struct MirBase {
    terms: Vec<(Dy, bool, MirTerm)>,
    beta: Dy,
    scale: Int,
    /// Coefficients (unscaled) that substituted VUBs give their binaries,
    /// for binaries fractional at the LP point.
    vub_divisors: Vec<f64>,
}
fn mir_base(
    model: &Model,
    row: usize,
    sign: f64,
    x: &[f64],
    vubs: &[Option<Vub>],
    acc: &mut Accumulator,
) -> Option<MirBase> {
    let a = model.matrix();
    let range = a.pattern.indptr[row]..a.pattern.indptr[row + 1];
    let side = if sign > 0. {
        model.rows().upper[row]
    } else {
        -model.rows().lower[row]
    };
    let mut row_terms = Vec::with_capacity(range.len());
    for t in range {
        row_terms.push((a.pattern.indices[t], exact(sign * a.values[t])?));
    }
    mir_base_terms(model, &row_terms, exact(side)?, x, vubs, acc)
}
/// [`mir_base`] for an exact row side `Σ c_j x_j <= side`, such as an
/// aggregation of several rows.
fn mir_base_terms(
    model: &Model,
    row_terms: &[(usize, Dy)],
    side: Dy,
    x: &[f64],
    vubs: &[Option<Vub>],
    acc: &mut Accumulator,
) -> Option<MirBase> {
    mir_base_image(
        model,
        x,
        substitute_columns(row_terms, side, vubs, Some(x), acc)?,
    )
}

fn mir_base_image(model: &Model, x: &[f64], image: Substitution) -> Option<MirBase> {
    let Substitution {
        columns,
        slacks,
        side: mut beta,
        scale,
        binary_scales,
    } = image;
    let mut terms = Vec::new();
    for (j, c) in columns {
        let integer = model.kinds()[j].is_integral();
        let (coordinate, fixed) = SimpleBound::closest(
            model.variables().lower[j],
            model.variables().upper[j],
            x[j],
            integer,
        )?;
        let (coefficient, offset) = coordinate.substitute(c)?;
        beta = beta.sub(&offset)?;
        if !fixed {
            terms.push((coefficient, integer, MirTerm::Column(j, coordinate)));
        }
    }
    if !terms.iter().any(|t| t.1) {
        return None;
    }
    terms.extend(
        slacks
            .into_iter()
            .map(|(c, slack)| (c, false, MirTerm::Slack(slack))),
    );
    Some(MirBase {
        terms,
        beta,
        scale,
        vub_divisors: binary_scales,
    })
}
fn mir(
    model: &Model,
    base: &MirBase,
    divisor: f64,
    budget: &Budget<'_>,
    cap: u64,
    acc: &mut Accumulator,
    measured: &mut Yield,
) -> Option<Cut> {
    acc.clear();
    let d = exact(divisor)?.mul_int(&base.scale)?;
    let mut values: Vec<&Dy> = vec![&d, &base.beta];
    values.extend(base.terms.iter().map(|t| &t.0));
    let ints = integers(&values)?;
    let (d, beta) = (&ints[0], &ints[1]);
    let (q0, f0) = beta.div_rem_euclid(d)?;
    if !usable_fraction(&f0, d)? {
        return None;
    }
    let g0 = d.sub(&f0)?;
    // MIR times g0 = d (1 - f): integer c -> floor(c/d) g0 + max(0, r - f0),
    // continuous c -> min(0, c), RHS floor(beta/d) g0.
    let mut rhs = Dy::from_int(q0.mul(&g0)?);
    for ((_, integer, term), c) in base.terms.iter().zip(&ints[2..]) {
        if budget.stop().is_some() || rational::work() >= cap {
            return None;
        }
        let h = if *integer {
            let (q, r) = c.div_rem_euclid(d)?;
            let extra = r.sub(&f0)?;
            let rounded = q.mul(&g0)?;
            if extra.is_positive() {
                rounded.add(&extra)?
            } else {
                rounded
            }
        } else if c.is_negative() {
            c.clone()
        } else {
            continue;
        };
        if h.is_zero() {
            continue;
        }
        let h = Dy::from_int(h);
        match term {
            MirTerm::Column(j, coordinate) => {
                let (coefficient, offset) = coordinate.expand(h)?;
                acc.add(*j, &coefficient)?;
                rhs = rhs.sub(&offset)?;
            }
            MirTerm::Slack(slack) => {
                let (column, binary, offset) = slack.expand(&h)?;
                acc.add(slack.binary, &binary)?;
                acc.add(slack.column, &column)?;
                rhs = rhs.sub(&offset)?;
            }
        }
    }
    measured.enclose(model, acc.drain(), &rhs, "mir")
}
impl MirBase {
    /// Replace z by width - z in an integer coordinate with two finite
    /// bounds. All arithmetic, including the width, is exact.
    fn complement(&mut self, model: &Model, index: usize) -> Option<()> {
        let (coefficient, true, MirTerm::Column(j, coordinate)) = &mut self.terms[index] else {
            return None;
        };
        let bounds = model.variables();
        let (opposite, width) = coordinate.complement(bounds.lower[*j], bounds.upper[*j])?;
        self.beta = self.beta.sub(&coefficient.mul(&width)?)?;
        *coefficient = coefficient.neg();
        *coordinate = opposite;
        Some(())
    }
}

/// Rank divisors on the transformed integer coefficients. Each row
/// contributes its strongest violated cut among the tested scales and
/// single-coordinate complements. The LP point only orders candidates.
#[allow(clippy::too_many_arguments)]
fn transformed_path_cuts(
    model: &Model,
    x: &[f64],
    budget: &Budget<'_>,
    cap: u64,
    acc: &mut Accumulator,
    output: &mut Vec<Cut>,
    stats: &mut Stats,
    probe_bounds: &[(usize, Vub)],
    feasibility: f64,
) {
    let before = rational::work();
    let settings = budget.settings;
    let widened = settings.tolerance_aware_path_cuts();
    let margin = widened.then(|| exact(feasibility)).flatten();
    if widened && margin.is_none() {
        return;
    }
    let links = crate::transform::closest_bounds(model, x, budget, cap, probe_bounds);
    if let Some(mut links) = links {
        if !probe_bounds.is_empty() {
            stats.probe_affine_selected += links
                .iter()
                .flatten()
                .filter(|link| link.from_probe)
                .count() as u64;
        }
        stats.vubs = links.iter().filter(|bound| bound.is_some()).count() as u64;
        if widened {
            for link in &mut links {
                *link = relaxed_bound(*link, feasibility);
            }
        }
        path_cmir::visit(
            model,
            x,
            &links,
            budget,
            cap,
            margin.as_ref(),
            |terms, side, depth| {
                if budget.stop().is_some() || rational::work() >= cap {
                    return;
                }
                stats.path.aggregates += u64::from(depth > 1);
                let Some(image) = substitute_columns(terms, side.clone(), &links, Some(x), acc)
                else {
                    return;
                };
                let mut best = None::<(Cut, f64)>;
                if settings.path_cover_cuts && depth > 1 && rational::work() < cap {
                    let measured = &mut stats.family_yield[2];
                    for project in [false, true] {
                        if budget.stop().is_some() || rational::work() >= cap {
                            break;
                        }
                        if let Some(mut cut) = crate::mixed_cover::transformed_cover(
                            model, x, &image, project, acc, measured,
                        ) {
                            stats.path.cover_candidates += 1;
                            let score = efficacy(&cut, x);
                            if best.as_ref().is_none_or(|(_, old)| score > *old) {
                                cut.family = "path";
                                best = Some((cut, score));
                            }
                        }
                    }
                }
                let Some(mut base) = mir_base_image(model, x, image) else {
                    if let Some((cut, _)) = best {
                        output.push(cut);
                    }
                    return;
                };
                stats.path.affine_slacks += base
                    .terms
                    .iter()
                    .filter(|(_, _, term)| matches!(term, MirTerm::Slack(_)))
                    .count() as u64;
                let Some(scale) = Dy::from_int(base.scale.clone()).upper() else {
                    return;
                };
                let mut candidates: Vec<_> = base
                    .terms
                    .iter()
                    .enumerate()
                    .filter_map(|(index, (c, integer, term))| {
                        let MirTerm::Column(j, _) = term else {
                            return None;
                        };
                        let fraction = (x[*j] - x[*j].round()).abs();
                        let d = c.upper()?.abs() / scale;
                        (*integer && fraction > 1e-6 && d.is_finite() && d > 1e-6).then_some((
                            index,
                            d,
                            fraction * d,
                        ))
                    })
                    .collect();
                candidates.sort_by(|a, b| b.2.total_cmp(&a.2).then(a.0.cmp(&b.0)));
                let mut divisors = vec![1.];
                for d in candidates
                    .iter()
                    .map(|&(_, d, _)| d)
                    .chain(base.vub_divisors.iter().copied())
                {
                    if !divisors.contains(&d) {
                        divisors.push(d);
                        if divisors.len() == 6 {
                            break;
                        }
                    }
                }
                let mut preferred = divisors.get(1).copied().unwrap_or(1.);
                let mut attempt = |base: &MirBase, divisor: f64| {
                    if budget.stop().is_some() || rational::work() >= cap {
                        return false;
                    }
                    stats.candidates += 1;
                    let measured = &mut stats.family_yield[2];
                    measured.attempts += 1;
                    let Some(mut cut) = mir(model, base, divisor, budget, cap, acc, measured)
                    else {
                        stats.rejected += 1;
                        return false;
                    };
                    let score = efficacy(&cut, x);
                    if score > 1e-6 && best.as_ref().is_none_or(|(_, old)| score > *old) {
                        cut.family = "path";
                        best = Some((cut, score));
                        true
                    } else {
                        false
                    }
                };
                for divisor in divisors {
                    if attempt(&base, divisor) {
                        preferred = divisor;
                    }
                }
                for (index, _, _) in candidates.into_iter().take(4) {
                    if budget.stop().is_some() || rational::work() >= cap {
                        break;
                    }
                    if base.complement(model, index).is_some() {
                        stats.path.complements += 1;
                        attempt(&base, preferred);
                        if base.complement(model, index).is_none() {
                            break;
                        }
                    }
                }
                if let Some((cut, _)) = best {
                    output.push(cut);
                }
            },
        );
    }
    stats.path.work = rational::work() - before;
}

/// Path aggregation after HiGHS (`HighsPathSeparator`): starting from a row
/// side with a fractional integer column, repeatedly cancel a continuous
/// column strictly inside its bounds with another row that contains it,
/// up to [`MAX_PATH_ROWS`] rows, and try c-MIR on each aggregate. Both rows
/// are multiplied by the magnitude of the other's coefficient, so the
/// cancellation is exact; an equality row may be used with either sign and
/// an inequality only in its own direction, so every aggregate is a
/// nonnegative combination of valid row sides. Cuts are derived exactly by
/// [`mir`] and carry the family `path`.
#[allow(clippy::too_many_arguments)]
fn path_cuts(
    model: &Model,
    x: &[f64],
    vubs: &[Option<Vub>],
    budget: &Budget<'_>,
    cap: u64,
    acc: &mut Accumulator,
    output: &mut Vec<Cut>,
    stats: &mut Stats,
) {
    let a = model.matrix();
    let vars = model.variables();
    let rows = model.rows();
    let mut by_column: Vec<Vec<(usize, f64)>> = vec![Vec::new(); model.n()];
    for i in 0..model.m() {
        for t in a.pattern.indptr[i]..a.pattern.indptr[i + 1] {
            by_column[a.pattern.indices[t]].push((i, a.values[t]));
        }
    }
    let inside = |j: usize| {
        !model.kinds()[j].is_integral()
            && x[j] - vars.lower[j] > 1e-6
            && vars.upper[j] - x[j] > 1e-6
    };
    let fractional =
        |j: usize| model.kinds()[j].is_integral() && (x[j] - x[j].round()).abs() > 1e-6;
    let length = |i: usize| a.pattern.indptr[i + 1] - a.pattern.indptr[i];
    let terms_of = |i: usize| a.pattern.indptr[i]..a.pattern.indptr[i + 1];
    'starts: for start in 0..model.m() {
        let range = terms_of(start);
        let columns = &a.pattern.indices[range.clone()];
        if !columns.iter().any(|&j| inside(j)) || !columns.iter().any(|&j| fractional(j)) {
            continue;
        }
        for sign in [1., -1.] {
            if budget.stop().is_some() || rational::work() >= cap {
                break 'starts;
            }
            let side = if sign > 0. {
                rows.upper[start]
            } else {
                -rows.lower[start]
            };
            if !side.is_finite() {
                continue;
            }
            let mut aggregate = std::collections::BTreeMap::new();
            let mut ok = true;
            for t in range.clone() {
                match exact(sign * a.values[t]) {
                    Some(v) => {
                        aggregate.insert(a.pattern.indices[t], v);
                    }
                    None => ok = false,
                }
            }
            let Some(mut beta) = exact(side).filter(|_| ok) else {
                continue;
            };
            let mut used = vec![start];
            while used.len() < MAX_PATH_ROWS {
                if budget.stop().is_some() || rational::work() >= cap {
                    break 'starts;
                }
                // The continuous column farthest inside its bounds, weighted
                // by its coefficient, is the arc to follow.
                let arc = aggregate
                    .iter()
                    .filter(|(j, v)| !v.is_zero() && inside(**j))
                    .map(|(&j, v)| {
                        let slack = (x[j] - vars.lower[j]).min(vars.upper[j] - x[j]);
                        (j, v.clone(), slack * v.upper().unwrap_or(0.).abs())
                    })
                    .max_by(|p, q| p.2.total_cmp(&q.2).then(q.0.cmp(&p.0)));
                let Some((c, g, _)) = arc else {
                    break;
                };
                // The shortest unused row side whose coefficient on c has
                // the opposite sign.
                let next = by_column[c]
                    .iter()
                    .filter(|(r, _)| !used.contains(r))
                    .filter_map(|&(r, v)| {
                        let s = if (v > 0.) == g.is_positive() { -1. } else { 1. };
                        let rside = if s > 0. {
                            rows.upper[r]
                        } else {
                            -rows.lower[r]
                        };
                        rside.is_finite().then_some((r, v, s, rside))
                    })
                    .min_by_key(|&(r, ..)| (length(r), r));
                let Some((r, v, s, rside)) = next else {
                    break;
                };
                let (Some(wa), Some(rside)) = (exact(v.abs()), exact(rside)) else {
                    break;
                };
                let wb = if g.is_negative() { g.neg() } else { g };
                // aggregate := |v| · aggregate + |g| · (s · row r).
                let mut failed = false;
                for value in aggregate.values_mut() {
                    match value.mul(&wa) {
                        Some(p) => *value = p,
                        None => failed = true,
                    }
                }
                // `rside` is already the side of `s · row r`.
                let next_beta = beta.mul(&wa).and_then(|b| b.add(&wb.mul(&rside)?));
                for t in terms_of(r) {
                    let add = exact(s * a.values[t]).and_then(|e| e.mul(&wb));
                    let entry = aggregate
                        .entry(a.pattern.indices[t])
                        .or_insert_with(Dy::zero);
                    match add.and_then(|add| entry.add(&add)) {
                        Some(sum) => *entry = sum,
                        None => failed = true,
                    }
                }
                let Some(next_beta) = next_beta.filter(|_| !failed) else {
                    break;
                };
                beta = next_beta;
                aggregate.retain(|_, v| !v.is_zero());
                used.push(r);
                let terms: Vec<(usize, Dy)> =
                    aggregate.iter().map(|(&j, v)| (j, v.clone())).collect();
                let Some(base) = mir_base_terms(model, &terms, beta.clone(), x, vubs, acc) else {
                    continue;
                };
                let mut divisors = vec![1.];
                for (j, v) in &terms {
                    let d = v.upper().unwrap_or(0.).abs();
                    if fractional(*j) && d > 1e-6 && d.is_finite() && !divisors.contains(&d) {
                        divisors.push(d);
                    }
                }
                divisors.truncate(6);
                for &d in base.vub_divisors.iter().take(4) {
                    if !divisors.contains(&d) {
                        divisors.push(d);
                    }
                }
                for divisor in divisors {
                    if budget.stop().is_some() || rational::work() >= cap {
                        break 'starts;
                    }
                    stats.candidates += 1;
                    let measured = &mut stats.family_yield[2];
                    measured.attempts += 1;
                    match mir(model, &base, divisor, budget, cap, acc, measured) {
                        Some(mut c) => {
                            c.family = "path";
                            output.push(c);
                        }
                        None => stats.rejected += 1,
                    }
                }
            }
        }
    }
}
fn mir_divisors(model: &Model, row: usize, integer_first: bool) -> Vec<f64> {
    let matrix = model.matrix();
    let entries = matrix.pattern.indptr[row]..matrix.pattern.indptr[row + 1];
    let mut divisors = vec![1.];
    if integer_first {
        let bounds = model.variables();
        let mut best = [0.; 2];
        for k in entries.clone() {
            let j = matrix.pattern.indices[k];
            let value = matrix.values[k].abs();
            if model.kinds()[j].is_integral()
                && bounds.upper[j].floor() - bounds.lower[j].ceil() >= 2.
                && value > 1e-6
                && value != 1.
                && !best.contains(&value)
            {
                if value > best[0] {
                    best = [value, best[0]];
                } else if value > best[1] {
                    best[1] = value;
                }
            }
        }
        divisors.extend(best.into_iter().filter(|&value| value > 0.));
    }
    for &value in &matrix.values[entries] {
        let coefficient = value.abs();
        if coefficient > 1e-6 && !divisors.contains(&coefficient) {
            divisors.push(coefficient);
            if divisors.len() == 6 {
                break;
            }
        }
    }
    divisors
}

#[allow(clippy::too_many_arguments)]
fn mir_rows(
    model: &Model,
    x: &[f64],
    budget: &Budget<'_>,
    vubs: &[Option<Vub>],
    cap: u64,
    acc: &mut Accumulator,
    output: &mut Vec<Cut>,
    stats: &mut Stats,
) {
    'rows: for i in 0..model.m() {
        for sign in [1., -1.] {
            let side = if sign > 0. {
                model.rows().upper[i]
            } else {
                -model.rows().lower[i]
            };
            if !side.is_finite() {
                continue;
            }
            let mut divisors = mir_divisors(model, i, budget.settings.mir_integer_divisors);
            if budget.stop().is_some() || rational::work() >= cap {
                break 'rows;
            }
            let base = mir_base(model, i, sign, x, vubs, acc);
            // c-MIR also divides by the coefficients that VUB
            // substitution gives fractional binaries, which yields
            // flow-cover-type cuts on fixed-charge rows (Marchand and
            // Wolsey). Rows without a substituted VUB are unaffected.
            if let Some(b) = &base {
                for &d in b.vub_divisors.iter().take(4) {
                    if !divisors.contains(&d) {
                        divisors.push(d);
                    }
                }
            }
            for divisor in divisors {
                if budget.stop().is_some() || rational::work() >= cap {
                    break 'rows;
                }
                stats.candidates += 1;
                let measured = &mut stats.family_yield[1];
                measured.attempts += 1;
                match base
                    .as_ref()
                    .and_then(|b| mir(model, b, divisor, budget, cap, acc, measured))
                {
                    Some(c) => output.push(c),
                    None => stats.rejected += 1,
                }
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn single_row_mir(
    model: &Model,
    row: usize,
    point: &[f64],
    mut base: MirBase,
    budget: &Budget<'_>,
    cap: u64,
    acc: &mut Accumulator,
    measured: &mut Yield,
) -> Option<Cut> {
    let scale = Dy::from_int(base.scale.clone()).upper()?;
    let mut ranked: Vec<_> = base
        .terms
        .iter()
        .enumerate()
        .filter_map(|(k, (weight, integer, term))| {
            let MirTerm::Column(j, _) = term else {
                return None;
            };
            let fraction = (point[*j] - point[*j].round()).abs();
            let divisor = weight.upper()?.abs() / scale;
            (*integer && fraction > 1e-6 && divisor.is_finite() && divisor > 1e-6).then_some((
                k,
                divisor,
                fraction * divisor,
            ))
        })
        .collect();
    ranked.sort_by(|a, b| b.2.total_cmp(&a.2).then(a.0.cmp(&b.0)));
    let raw = mir_divisors(model, row, true);
    let mut divisors = vec![1.];
    let transformed = ranked.iter().take(4).map(|entry| entry.1);
    let rescaled = ranked
        .iter()
        .take(2)
        .flat_map(|entry| [entry.1 / 2., entry.1 * 2.]);
    for d in transformed
        .chain(base.vub_divisors.iter().take(3).copied())
        .chain(rescaled)
        .chain(raw)
    {
        if d.is_finite() && d > 1e-6 && !divisors.contains(&d) && divisors.len() < 12 {
            divisors.push(d);
        }
    }
    let mut best = None::<(Cut, f64, f64)>;
    let mut attempt = |base: &MirBase, divisor: f64, best: &mut Option<(Cut, f64, f64)>| {
        if budget.stop().is_some() || rational::work() >= cap {
            return;
        }
        measured.attempts += 1;
        if let Some(cut) = mir(model, base, divisor, budget, cap, acc, measured) {
            let score = efficacy(&cut, point);
            if score > 1e-6 && best.as_ref().is_none_or(|(_, old, _)| score > *old) {
                *best = Some((cut, score, divisor));
            }
        }
    };
    for divisor in divisors {
        attempt(&base, divisor, &mut best);
    }
    let preferred = best
        .as_ref()
        .map_or_else(|| ranked.first().map_or(1., |entry| entry.1), |v| v.2);
    for (k, _, _) in ranked.into_iter().take(2) {
        if base.complement(model, k).is_some() {
            attempt(&base, preferred, &mut best);
            if base.complement(model, k).is_none() {
                break;
            }
        }
    }
    best.map(|(cut, _, _)| cut)
}

fn relaxed_bound(link: Option<Vub>, feasibility: f64) -> Option<Vub> {
    let mut link = link?;
    link.offset = crate::root::up(link.offset + feasibility);
    link.offset.is_finite().then_some(link)
}

/// Compare a lifted cover with c-MIR on each oriented source row. The cover
/// also tries a projection onto the bound sides leaving nonnegative residuals.
#[allow(clippy::too_many_arguments)]
pub(crate) fn single_row_cuts(
    model: &Model,
    x: &[f64],
    budget: &Budget<'_>,
    cap: u64,
    feasibility: f64,
    source_only: bool,
    acc: &mut Accumulator,
    probe_bounds: &[(usize, Vub)],
    measured: &mut Yield,
    output: &mut Vec<Cut>,
) {
    let links = if source_only {
        crate::transform::source_bound_sides(model, x, budget, cap, feasibility)
    } else {
        crate::transform::closest_bound_sides(model, x, budget, cap, probe_bounds)
    };
    let Some(links) = links else { return };
    let Some(row_margin) = exact(feasibility) else {
        return;
    };
    let relaxed_link = |link| relaxed_bound(link, feasibility);
    let a = model.matrix();
    let mut terms = Vec::new();
    let fractional: Vec<_> = x
        .iter()
        .enumerate()
        .map(|(j, &value)| model.kinds()[j].is_integral() && (value - value.round()).abs() > 1e-9)
        .collect();
    for i in 0..model.m() {
        if budget.stop().is_some() || rational::work() >= cap {
            break;
        }
        let range = a.pattern.indptr[i]..a.pattern.indptr[i + 1];
        if range.is_empty() || range.len() > 1_024 {
            continue;
        }
        // Integer rounding cannot strengthen this LP point when all the
        // integer coordinates of its bound-substituted row are integral.
        if !range.clone().any(|k| {
            let j = a.pattern.indices[k];
            fractional[j]
                || [links.lower[j], links.upper[j]]
                    .into_iter()
                    .flatten()
                    .any(|link| fractional[link.binary])
        }) {
            rational::charge(range.len());
            continue;
        }
        for (sign, rhs) in [(1., model.rows().upper[i]), (-1., -model.rows().lower[i])] {
            // The public checker accepts rows within the feasibility
            // tolerance. Relax each input side before an exact cover or
            // rounding step can magnify a tolerated activity difference.
            let Some(side) = exact(rhs).and_then(|value| value.add(&row_margin)) else {
                continue;
            };
            if budget.stop().is_some() || rational::work() >= cap {
                return;
            }
            rational::charge(range.len());
            terms.clear();
            terms.extend(range.clone().filter_map(|k| {
                let value = a.values[k];
                (value != 0.)
                    .then(|| exact(sign * value).map(|c| (a.pattern.indices[k], c)))
                    .flatten()
            }));
            let mut best = None::<(Cut, f64)>;
            let mut consider = |c: Option<Cut>| {
                if let Some(mut cut) = c {
                    let score = efficacy(&cut, x);
                    if score > 1e-6 && best.as_ref().is_none_or(|(_, old)| score > *old) {
                        if !source_only {
                            cut.family = "single_row_cover";
                        }
                        best = Some((cut, score));
                    }
                }
            };
            if let Some(image) = substitute_columns_by(
                &terms,
                side.clone(),
                |j, coefficient| {
                    let link = if source_only {
                        links.source_link(model, x, j, coefficient, feasibility)
                    } else {
                        links.closest[j]
                    };
                    relaxed_link(link)
                },
                Some(x),
                acc,
            ) {
                if source_only {
                    measured.attempts += 1;
                    consider(crate::mixed_cover::source_binary_cover(
                        model,
                        x,
                        &image,
                        feasibility,
                        acc,
                        measured,
                    ));
                } else {
                    consider(crate::mixed_cover::transformed_cover(
                        model, x, &image, false, acc, measured,
                    ));
                    consider(mir_base_image(model, x, image).and_then(|base| {
                        single_row_mir(model, i, x, base, budget, cap, acc, measured)
                    }));
                }
            }
            if !source_only && budget.stop().is_none() && rational::work() < cap {
                if let Some(image) = substitute_columns_by(
                    &terms,
                    side,
                    |j, c| {
                        relaxed_link(if c.is_positive() {
                            links.lower[j]
                        } else {
                            links.upper[j]
                        })
                    },
                    Some(x),
                    acc,
                ) {
                    consider(crate::mixed_cover::transformed_cover(
                        model, x, &image, true, acc, measured,
                    ));
                    consider(mir_base_image(model, x, image).and_then(|base| {
                        single_row_mir(model, i, x, base, budget, cap, acc, measured)
                    }));
                }
            }
            if let Some((cut, _)) = best {
                #[cfg(feature = "decision-capture")]
                if source_only {
                    crate::decision_capture::stage4_source(&[(i, sign, 1.)], &cut);
                }
                output.push(cut);
            }
        }
    }
}

pub(crate) fn node_mir(
    model: &Model,
    x: &[f64],
    budget: &Budget<'_>,
    cap: u64,
    feasibility: f64,
) -> (Vec<Cut>, u64) {
    let Some(rows) = cut_row_view(model, feasibility) else {
        return (Vec::new(), 0);
    };
    let model = rows.as_ref();
    rational::reset_work();
    let mut output = Vec::new();
    mir_rows(
        model,
        x,
        budget,
        &variable_bounds(model),
        cap,
        &mut Accumulator::new(model.n()),
        &mut output,
        &mut Stats::default(),
    );
    // Limit retained candidates before they reach the persistent pool.
    let cuts = select(model, output, x, 16, 128);
    (cuts, rational::work())
}

pub(crate) struct Separation<'a> {
    pub families: [bool; 2],
    pub max_terms: usize,
    pub cap: u64,
    pub cut_limit: usize,
    pub probe_bounds: &'a [(usize, Vub)],
    pub feasibility: f64,
    pub allocations: Option<Work>,
    pub aggregate_eligible: bool,
}

/// Separates GMI cuts from the optimal tableau and MIR cuts from every row,
/// including earlier cuts (rank-2 MIR closes most of gt2's root gap).
/// Separates the active families, `[gmi, mir]`. With both active, GMI may
/// use half the work budget, so it cannot starve MIR.
pub(crate) fn separate(
    model: &Model,
    lp: &mut Lp,
    x: &[f64],
    budget: &Budget<'_>,
    separation: Separation<'_>,
) -> (Vec<Cut>, Stats) {
    let Separation {
        families,
        max_terms,
        cap,
        cut_limit,
        probe_bounds,
        feasibility,
        allocations,
        aggregate_eligible,
    } = separation;
    let Some(rows) = cut_row_view(model, feasibility) else {
        return (Vec::new(), Stats::default());
    };
    let model = rows.as_ref();
    rational::reset_work();
    let mut stats = Stats::default();
    let mut output = Vec::new();
    let settings = budget.settings;
    stats.family_yield[2].recover_conditioning =
        settings.path_cut_range_recovery && settings.path_cut_strategy == "transformed";
    stats.family_yield[0].recover_gmi_support = settings.gmi_support_recovery;
    let active = |family: usize, enabled: bool| {
        enabled && allocations.is_none_or(|allocations| allocations[family] > 0)
    };
    let limit = |family: usize, legacy: u64| {
        allocations.map_or(legacy, |allocations| {
            rational::work()
                .saturating_add(allocations[family])
                .min(cap)
        })
    };
    let families = [active(0, families[0]), active(1, families[1])];
    let path = active(2, settings.path_cuts);
    let flow = active(3, settings.flow_cover_cuts);
    let mixed = active(4, settings.mixed_integer_cover_cuts);
    let single_row = active(5, settings.single_row_cover_cuts);
    let cover_supported = feasibility < crate::cut_effort::STAGE4_FEASIBILITY_LIMIT;
    let source = cover_supported && active(6, settings.source_binary_cover_cuts);
    let aggregated = aggregate_eligible && active(7, settings.aggregated_cover_cuts);
    let mut acc = Accumulator::new(model.n());
    let mut wide = Wide::new(model.n());
    let legacy_families = [families[0], families[1], path, flow, mixed, single_row]
        .into_iter()
        .filter(|&enabled| enabled)
        .count() as u64;
    let mut remaining_families = legacy_families + u64::from(source) + u64::from(aggregated);
    for (family, enabled) in [(6, source), (7, aggregated)] {
        if !enabled || budget.stop().is_some() {
            continue;
        }
        let before = rational::work();
        let first = output.len();
        let cover_cap = limit(
            family,
            before + cap.saturating_sub(before) / remaining_families,
        );
        remaining_families -= 1;
        if cover_cap <= before {
            continue;
        }
        if family == 6 {
            single_row_cuts(
                model,
                x,
                budget,
                cover_cap,
                feasibility,
                true,
                &mut acc,
                &[],
                &mut stats.family_yield[family],
                &mut output,
            );
        } else {
            stats.family_yield[family] = crate::mixed_cover::separate_aggregation(
                model,
                x,
                budget,
                cover_cap,
                feasibility,
                &mut output,
            );
        }
        stats.family_yield[family].offered = (output.len() - first) as u64;
        stats.family_yield[family].work_limit_hits = stats.family_yield[family]
            .work_limit_hits
            .max(u64::from(rational::work() >= cover_cap));
        stats.family_work[family] = rational::work() - before;
        stats.candidates += stats.family_yield[family].attempts;
    }
    if single_row {
        let combined = path || flow || mixed || families.iter().any(|&v| v);
        let before = rational::work();
        let cover_cap = limit(
            5,
            if combined {
                before + cap.saturating_sub(before) / 4
            } else {
                cap
            },
        );
        single_row_cuts(
            model,
            x,
            budget,
            cover_cap,
            feasibility,
            false,
            &mut acc,
            probe_bounds,
            &mut stats.family_yield[5],
            &mut output,
        );
        stats.family_yield[5].work_limit_hits += u64::from(rational::work() >= cover_cap);
        stats.family_work[5] = rational::work() - before;
        stats.candidates += stats.family_yield[5].attempts;
    }
    let ordinary_cap =
        if mixed && allocations.is_none() && (path || flow || families.iter().any(|&v| v)) {
            cap - cap / 5
        } else {
            cap
        };
    let generic_cap = if settings.flow_cover_cuts {
        ordinary_cap - ordinary_cap / 4
    } else {
        ordinary_cap
    };
    let transformed = path && settings.path_cut_strategy == "transformed";
    if transformed && generic_cap > 0 && path_cmir::eligible(model, x) {
        let before = rational::work();
        let path_cap = if families.iter().any(|&active| active) {
            before + generic_cap.saturating_sub(before) / 3
        } else {
            generic_cap
        };
        let path_cap = limit(2, path_cap);
        transformed_path_cuts(
            model,
            x,
            budget,
            path_cap,
            &mut acc,
            &mut output,
            &mut stats,
            probe_bounds,
            feasibility,
        );
        stats.family_yield[2].work_limit_hits += u64::from(rational::work() >= path_cap);
        stats.family_work[2] = rational::work() - before;
    }
    let before_gmi = rational::work();
    if families[0] {
        let legacy = if families[1] {
            before_gmi + generic_cap.saturating_sub(before_gmi) / 2
        } else {
            generic_cap
        };
        let gmi_cap = limit(0, legacy);
        let affine_bounds = if settings.gmi_affine_bounds && path_cmir::eligible(model, x) {
            crate::transform::closest_bounds(model, x, budget, gmi_cap, probe_bounds)
        } else {
            None
        };
        if !probe_bounds.is_empty() {
            stats.probe_affine_selected += affine_bounds
                .iter()
                .flatten()
                .flatten()
                .filter(|link| link.from_probe)
                .count() as u64;
        }
        let candidates = lp.tableau_order(model, cut_limit * 4);
        for (row, pivot) in candidates {
            if budget.stop().is_some() || rational::work() >= gmi_cap {
                break;
            }
            stats.tableau_solves += 1;
            let Some(weights) = lp.tableau_weights(model, row) else {
                continue;
            };
            stats.candidates += 1;
            let measured = &mut stats.family_yield[0];
            measured.attempts += 1;
            if let Some((c, slacks)) = gmi(
                model,
                pivot,
                &weights,
                x,
                budget,
                gmi_cap,
                &mut acc,
                &mut wide,
                affine_bounds.as_deref(),
                measured,
            ) {
                stats.affine_gmi_rows += u64::from(slacks > 0);
                stats.affine_gmi_slacks += slacks as u64;
                output.push(c);
            } else {
                stats.rejected += 1;
            }
        }
        stats.family_yield[0].work_limit_hits += u64::from(rational::work() >= gmi_cap);
    }
    stats.gmi_work = rational::work() - before_gmi;
    stats.family_work[0] = stats.gmi_work;
    let vubs = (families[1] || flow || (path && !transformed)).then(|| variable_bounds(model));
    if let Some(vubs) = &vubs {
        stats.vubs = stats
            .vubs
            .max(vubs.iter().filter(|v| v.is_some()).count() as u64);
    }
    let before_mir = rational::work();
    let mir_cap = limit(1, generic_cap);
    if families[1] && before_mir < mir_cap {
        let vubs = vubs.as_ref().unwrap();
        mir_rows(
            model,
            x,
            budget,
            vubs,
            mir_cap,
            &mut acc,
            &mut output,
            &mut stats,
        );
        stats.family_yield[1].work_limit_hits += u64::from(rational::work() >= mir_cap);
        stats.family_work[1] = rational::work() - before_mir;
    }
    let before_path = rational::work();
    let path_cap = limit(2, generic_cap);
    if path && !transformed && before_path < path_cap {
        path_cuts(
            model,
            x,
            vubs.as_ref()
                .expect("path_cuts computes the variable bounds"),
            budget,
            path_cap,
            &mut acc,
            &mut output,
            &mut stats,
        );
        stats.family_yield[2].work_limit_hits += u64::from(rational::work() >= path_cap);
        stats.family_work[2] = rational::work() - before_path;
    }
    if flow {
        let before = rational::work();
        let flow_cap = limit(3, ordinary_cap);
        flow_covers(
            model,
            x,
            vubs.as_ref().unwrap(),
            budget,
            flow_cap,
            &mut acc,
            &mut output,
            &mut stats,
        );
        stats.family_yield[3].work_limit_hits += u64::from(rational::work() >= flow_cap);
        stats.flow_work = rational::work() - before;
        stats.family_work[3] = stats.flow_work;
    }
    if mixed {
        let before = rational::work();
        let mixed_cap = limit(4, cap);
        let cover = crate::mixed_cover::separate(
            model,
            x,
            budget,
            feasibility,
            mixed_cap,
            &mut acc,
            &mut stats.family_yield[4],
        );
        stats.family_yield[4].work_limit_hits += u64::from(rational::work() >= mixed_cap);
        stats.candidates += cover.len() as u64;
        stats.family_work[4] = rational::work() - before;
        output.extend(cover);
    }
    stats.work = rational::work();
    if settings.mip_diagnostics {
        for cut in &output {
            if let Some(index) = crate::cut_effort::FAMILIES
                .iter()
                .position(|&f| f == cut.family)
                .filter(|&index| index < 6)
            {
                stats.family_yield[index].offered += 1;
            }
        }
    }
    #[cfg(feature = "decision-capture")]
    if settings.source_binary_cover_cuts || settings.aggregated_cover_cuts {
        crate::decision_capture::stage4_cuts("offered", &output, x);
    }
    let selection = settings.mip_diagnostics.then(std::time::Instant::now);
    let chosen = if settings.root_cut_family_quota && families == [true, true] {
        select_with_quota(model, output, x, cut_limit, max_terms, true)
    } else {
        select(model, output, x, cut_limit, max_terms)
    };
    stats.selection_seconds = selection.map_or(0., |t| t.elapsed().as_secs_f64());
    (chosen, stats)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::*;
    use lp_ip_craft::{Bounds, CsrMatrix, ModelData, VariableKind};

    #[test]
    fn single_row_cover_keeps_a_point_with_a_tolerated_mixed_row_residual() {
        let m = Model::new(ModelData {
            objective: vec![0., -1., 0., 0.],
            objective_offset: 0.,
            sense: Sense::Minimize,
            variables: Bounds::new(vec![0., 0., 0., 3.5], vec![1., 4., 3., 5.]),
            rows: Bounds::new(vec![f64::NEG_INFINITY], vec![14. - 1e-9]),
            matrix: CsrMatrix::from_dense(1, 4, &[-9., 8., -5., 6.]).unwrap(),
            kinds: vec![
                VariableKind::Binary,
                VariableKind::Integer,
                VariableKind::Continuous,
                VariableKind::Continuous,
            ],
        })
        .unwrap();
        let options = Options::default();
        let witness = [0., 1., 3., 3.5];
        assert!(
            check::evaluate(&m, &witness, &options.tolerances)
                .unwrap()
                .feasible_candidate
        );
        let settings = NativeOptions::default();
        let cancel = CancellationToken::default();
        let budget = Budget {
            settings: &settings,
            cancel: &cancel,
            start: Instant::now(),
            pivots: 0,
        };
        rational::reset_work();
        let mut cuts = Vec::new();
        single_row_cuts(
            &m,
            &[0., 0.5, 3., 3.6],
            &budget,
            settings.cut_exact_work,
            options.tolerances.feasibility,
            false,
            &mut Accumulator::new(m.n()),
            &[],
            &mut Yield::default(),
            &mut cuts,
        );
        for cut in cuts {
            let activity: f64 = cut.terms.iter().map(|&(j, a)| a * witness[j]).sum();
            assert!(activity <= cut.rhs + 1e-10, "{cut:?}");
        }
    }

    #[test]
    fn single_row_cover_preserves_small_affine_and_mixed_slices() {
        use crate::{CancellationToken, NativeOptions, local_mip::Rng};
        use std::time::Instant;

        let options = NativeOptions::default();
        let cancel = CancellationToken::default();
        let mut rng = Rng(0xf3a7_6212);
        let weights = [-4., -2., -1., 1., 2., 4.];
        let mut generated = 0;
        for _ in 0..1_500 {
            let coeff: [f64; 4] = std::array::from_fn(|_| weights[rng.index(weights.len())]);
            let side = rng.index(24) as f64 - 9.;
            let slope = (rng.index(4) + 1) as f64;
            let offset = rng.index(3) as f64;
            let m = Model::new(ModelData {
                sense: lp_ip_craft::Sense::Minimize,
                objective: vec![0.; 4],
                objective_offset: 0.,
                variables: Bounds::new(vec![0.; 4], vec![1., 1., 3., 5.]),
                kinds: vec![
                    VariableKind::Binary,
                    VariableKind::Binary,
                    VariableKind::Integer,
                    VariableKind::Continuous,
                ],
                matrix: CsrMatrix::from_dense(
                    2,
                    4,
                    &[coeff[0], coeff[1], coeff[2], coeff[3], -slope, 0., 0., 1.],
                )
                .unwrap(),
                rows: Bounds::new(vec![f64::NEG_INFINITY; 2], vec![side, offset]),
            })
            .unwrap();
            let interval = |x: [f64; 3]| {
                let remaining = side - (coeff[0] * x[0] + coeff[1] * x[1] + coeff[2] * x[2]);
                let cap = (slope * x[0] + offset).min(5.);
                if coeff[3] > 0. {
                    (0., cap.min(remaining / coeff[3]))
                } else {
                    (0_f64.max(remaining / coeff[3]), cap)
                }
            };
            let sample = [
                (rng.index(3) + 1) as f64 / 4.,
                (rng.index(3) + 1) as f64 / 4.,
                (rng.index(11) + 1) as f64 / 4.,
            ];
            let (low, high) = interval(sample);
            if high < low {
                continue;
            }
            let point = [sample[0], sample[1], sample[2], (low + high) * 0.5];
            let budget = Budget {
                settings: &options,
                cancel: &cancel,
                start: Instant::now(),
                pivots: 0,
            };
            rational::reset_work();
            let mut cuts = Vec::new();
            single_row_cuts(
                &m,
                &point,
                &budget,
                500_000,
                Options::default().tolerances.feasibility,
                false,
                &mut Accumulator::new(m.n()),
                &[],
                &mut Yield::default(),
                &mut cuts,
            );
            generated += cuts.len();
            for a in [0., 1.] {
                for b in [0., 1.] {
                    for c in [0., 1., 2., 3.] {
                        let (lo, hi) = interval([a, b, c]);
                        if hi < lo {
                            continue;
                        }
                        for d in [lo, hi] {
                            let p = [a, b, c, d];
                            for cut in &cuts {
                                let sum = cut.terms.iter().fold(Dy::zero(), |sum, &(j, value)| {
                                    sum.add(
                                        &exact(value).unwrap().mul(&exact(p[j]).unwrap()).unwrap(),
                                    )
                                    .unwrap()
                                });
                                assert_ne!(
                                    sum.cmp(&exact(cut.rhs).unwrap()),
                                    Some(Ordering::Greater)
                                );
                            }
                        }
                    }
                }
            }
        }
        assert!(generated >= 20, "checked {generated} cuts");
    }

    #[test]
    fn mir_divisor_selection_reaches_late_integer_slack_within_the_same_cap() {
        let mut kinds = vec![VariableKind::Binary; 7];
        kinds[6] = VariableKind::Integer;
        let model = Model::new(ModelData {
            sense: Sense::Minimize,
            objective: vec![0.; 7],
            objective_offset: 0.,
            variables: Bounds::new(vec![0.; 7], vec![1., 1., 1., 1., 1., 1., 50.]),
            kinds,
            matrix: CsrMatrix::from_dense(1, 7, &[2., 3., 4., 5., 6., 7., -100.]).unwrap(),
            rows: Bounds::new(vec![f64::NEG_INFINITY], vec![4.]),
        })
        .unwrap();
        assert_eq!(mir_divisors(&model, 0, false), [1., 2., 3., 4., 5., 6.]);
        assert_eq!(mir_divisors(&model, 0, true), [1., 100., 2., 3., 4., 5.]);
    }

    #[test]
    fn hashed_cut_selection_keeps_stable_ties_and_checks_the_row_side() {
        let n = 10;
        let m = 260;
        let mut dense = vec![0.; n * m];
        dense[0] = 1.;
        dense[n + 1] = 1.;
        let mut upper = vec![f64::INFINITY; m];
        upper[0] = 0.;
        upper[1] = 0.5;
        let model = Model::new(ModelData {
            sense: Sense::Maximize,
            objective: vec![1.; n],
            objective_offset: 0.,
            variables: Bounds::new(vec![0.; n], vec![1.; n]),
            kinds: vec![VariableKind::Binary; n],
            matrix: CsrMatrix::from_dense(m, n, &dense).unwrap(),
            rows: Bounds::new(vec![f64::NEG_INFINITY; m], upper),
        })
        .unwrap();
        let cuts = (0..n)
            .map(|j| Cut {
                terms: vec![(j, 1.)],
                rhs: 0.,
                family: "mir",
            })
            .collect();
        let kept = select_with_quota(&model, cuts, &[1.; 10], 20, 1, true);
        assert_eq!(
            kept.iter().map(|c| c.terms[0].0).collect::<Vec<_>>(),
            (1..n).collect::<Vec<_>>()
        );
    }

    #[test]
    fn flow_cover_with_unbounded_capacity_slack_preserves_each_gate_assignment() {
        // x_i <= 6 y_i, x1 + x2 - s <= 10, with s >= 0 and no upper bound.
        let model = Model::new(ModelData {
            sense: Sense::Minimize,
            objective: vec![1., 1., 0., 0., 10.],
            objective_offset: 0.,
            variables: Bounds::new(vec![0.; 5], vec![1., 1., 6., 6., f64::INFINITY]),
            kinds: vec![
                VariableKind::Binary,
                VariableKind::Binary,
                VariableKind::Continuous,
                VariableKind::Continuous,
                VariableKind::Continuous,
            ],
            matrix: CsrMatrix::from_dense(
                3,
                5,
                &[
                    -6., 0., 1., 0., 0., 0., -6., 0., 1., 0., 0., 0., 1., 1., -1.,
                ],
            )
            .unwrap(),
            rows: Bounds::new(vec![f64::NEG_INFINITY; 3], vec![0., 0., 10.]),
        })
        .unwrap();
        let settings = NativeOptions {
            flow_cover_cuts: true,
            ..Default::default()
        };
        let cancel = CancellationToken::default();
        let budget = Budget {
            start: Instant::now(),
            settings: &settings,
            cancel: &cancel,
            pivots: 0,
        };
        let fractional = [5. / 6., 5. / 6., 5., 5., 0.];
        let mut cuts = Vec::new();
        rational::reset_work();
        flow_covers(
            &model,
            &fractional,
            &variable_bounds(&model),
            &budget,
            10_000,
            &mut Accumulator::new(5),
            &mut cuts,
            &mut Stats::default(),
        );
        assert!(!cuts.is_empty());
        let violation = |cut: &Cut, point: &[f64]| {
            cut.terms.iter().map(|&(j, c)| c * point[j]).sum::<f64>() - cut.rhs
        };
        for cut in cuts {
            assert!(violation(&cut, &fractional) > 0.);
            for y1 in 0..=1 {
                for y2 in 0..=1 {
                    for x1 in 0..=12 * y1 {
                        for x2 in 0..=12 * y2 {
                            let (x1, x2) = (x1 as f64 / 2., x2 as f64 / 2.);
                            let s = (x1 + x2 - 10.).max(0.);
                            assert!(violation(&cut, &[y1 as f64, y2 as f64, x1, x2, s]) <= 0.);
                        }
                    }
                }
            }
        }
    }

    /// The 0.27.0 derivation in gcd-normalized rationals, kept as an
    /// independent oracle for the dyadic implementation.
    #[allow(clippy::too_many_arguments)]
    mod reference {
        use super::super::Cut;
        use crate::{
            Budget,
            rational::{self, Rat},
        };
        use lp_ip_craft::Model;
        use std::cmp::Ordering;
        fn r(v: f64) -> Option<Rat> {
            Rat::from(v)
        }
        fn positive(v: &Rat) -> Option<bool> {
            Some(v.cmp(&Rat::zero())? == Ordering::Greater)
        }
        /// Relax every coefficient conversion over the finite root box, exactly.
        pub(super) fn enclose(
            model: &Model,
            coefficients: &[Rat],
            rhs: &Rat,
            family: &'static str,
        ) -> Option<Cut> {
            let mut bound = rhs.clone();
            let mut terms = Vec::new();
            for (j, c) in coefficients.iter().enumerate() {
                if c.is_zero() {
                    continue;
                }
                let v = c.upper()?;
                let v = if v.abs() < 1e-11 { 0. } else { v };
                let delta = r(v)?.sub(c)?;
                if !delta.is_zero() {
                    let endpoint = if positive(&delta)? {
                        model.variables().upper[j]
                    } else {
                        model.variables().lower[j]
                    };
                    bound = bound.add(&delta.mul(&r(endpoint)?)?)?;
                }
                if v != 0. {
                    terms.push((j, v));
                }
            }
            if terms.is_empty() || terms.len() > 1024 {
                return None;
            }
            let max = terms.iter().map(|t| t.1.abs()).fold(0., f64::max);
            let min = terms
                .iter()
                .map(|t| t.1.abs())
                .fold(f64::INFINITY, f64::min);
            if max / min > 1e6 {
                return None;
            }
            Some(Cut {
                terms,
                rhs: bound.upper()?,
                family,
            })
        }
        /// An affine nonnegative variable z = sum terms*x + constant.
        #[derive(Clone)]
        struct Term {
            coefficients: Vec<(usize, Rat)>,
            constant: Rat,
            integer: bool,
        }
        fn anchor(lo: f64, hi: f64, value: f64, integer: bool) -> Option<(f64, f64)> {
            let (lo, hi) = if integer {
                (lo.ceil(), hi.floor())
            } else {
                (lo, hi)
            };
            if lo > hi {
                return None;
            }
            if lo.is_finite() && (!hi.is_finite() || value - lo <= hi - value) {
                Some((lo, 1.))
            } else if hi.is_finite() {
                Some((hi, -1.))
            } else {
                None
            }
        }
        pub(super) fn gmi(
            model: &Model,
            pivot: usize,
            weights: &[f64],
            x: &[f64],
            budget: &Budget<'_>,
            cap: u64,
        ) -> Option<Cut> {
            let a = model.matrix();
            let mut aggregate = vec![Rat::zero(); model.n()];
            for (i, &weight) in weights.iter().enumerate() {
                if weight == 0. {
                    continue;
                }
                if budget.stop().is_some() || rational::work() >= cap {
                    return None;
                }
                let w = r(weight)?;
                for k in a.pattern.indptr[i]..a.pattern.indptr[i + 1] {
                    let j = a.pattern.indices[k];
                    aggregate[j] = aggregate[j].add(&w.mul(&r(a.values[k])?)?)?;
                }
            }
            let pivot_a = aggregate[pivot].clone();
            if pivot_a.is_zero() {
                return None;
            }
            let mut b = Rat::zero();
            let mut transformed = Vec::new();
            for (j, c) in aggregate.iter().enumerate() {
                if j == pivot || c.is_zero() {
                    continue;
                }
                let (bound, sign) = anchor(
                    model.variables().lower[j],
                    model.variables().upper[j],
                    x[j],
                    model.kinds()[j].is_integral(),
                )?;
                let c = c.div(&pivot_a)?;
                b = b.sub(&c.mul(&r(bound)?)?)?;
                transformed.push((
                    c.mul(&r(sign)?)?,
                    Term {
                        coefficients: vec![(j, r(sign)?)],
                        constant: r(-sign * bound)?,
                        integer: model.kinds()[j].is_integral(),
                    },
                ));
            }
            for (i, &weight) in weights.iter().enumerate() {
                if weight == 0. {
                    continue;
                }
                let integer = (a.pattern.indptr[i]..a.pattern.indptr[i + 1]).all(|k| {
                    a.values[k].fract() == 0. && model.kinds()[a.pattern.indices[k]].is_integral()
                });
                let activity = (a.pattern.indptr[i]..a.pattern.indptr[i + 1])
                    .map(|k| a.values[k] * x[a.pattern.indices[k]])
                    .sum();
                let (bound, sign) = anchor(
                    model.rows().lower[i],
                    model.rows().upper[i],
                    activity,
                    integer,
                )?;
                let c = r(-weight)?.div(&pivot_a)?;
                b = b.sub(&c.mul(&r(bound)?)?)?;
                let coefficients = (a.pattern.indptr[i]..a.pattern.indptr[i + 1])
                    .map(|k| Some((a.pattern.indices[k], r(sign)?.mul(&r(a.values[k])?)?)))
                    .collect::<Option<Vec<_>>>()?;
                transformed.push((
                    c.mul(&r(sign)?)?,
                    Term {
                        coefficients,
                        constant: r(-sign * bound)?,
                        integer,
                    },
                ));
            }
            let f = b.frac()?;
            let fv = f.upper()?;
            if !(0.005..=0.995).contains(&fv) {
                return None;
            }
            let one = r(1.)?;
            let om = one.sub(&f)?;
            let mut coefficients = vec![Rat::zero(); model.n()];
            let mut rhs = r(-1.)?;
            for (c, term) in transformed {
                if budget.stop().is_some() || rational::work() >= cap {
                    return None;
                }
                let g = if term.integer {
                    let fj = c.frac()?;
                    if fj.cmp(&f)? != Ordering::Greater {
                        fj.div(&f)?
                    } else {
                        one.sub(&fj)?.div(&om)?
                    }
                } else if positive(&c)? {
                    c.div(&f)?
                } else {
                    c.neg().div(&om)?
                };
                // sum g*z >=1 -> -sum g*affine <= -1 + sum g*constant.
                for (j, v) in term.coefficients {
                    coefficients[j] = coefficients[j].sub(&g.mul(&v)?)?;
                }
                rhs = rhs.add(&g.mul(&term.constant)?)?;
            }
            enclose(model, &coefficients, &rhs, "gmi")
        }
        #[derive(Clone)]
        pub(super) struct Vub {
            binary: usize,
            factor: Rat,
        }
        pub(super) fn variable_bounds(model: &Model) -> Vec<Option<Vub>> {
            let mut out: Vec<Option<Vub>> = vec![None; model.n()];
            let a = model.matrix();
            for i in 0..model.m() {
                let range = a.pattern.indptr[i]..a.pattern.indptr[i + 1];
                if range.len() != 2 {
                    continue;
                }
                for (sign, bound) in [(1., model.rows().upper[i]), (-1., -model.rows().lower[i])] {
                    if bound != 0. {
                        continue;
                    }
                    for (k, l) in [
                        (range.start, range.start + 1),
                        (range.start + 1, range.start),
                    ] {
                        let j = a.pattern.indices[k];
                        let y = a.pattern.indices[l];
                        let (c, d) = (sign * a.values[k], sign * a.values[l]);
                        if !model.kinds()[j].is_integral()
                            && model.kinds()[y].is_integral()
                            && model.variables().lower[y] == 0.
                            && model.variables().upper[y] == 1.
                            && c > 0.
                            && d < 0.
                        {
                            if let Some(factor) = r(-d).and_then(|v| v.div(&r(c)?)) {
                                out[j] = Some(Vub { binary: y, factor });
                            }
                        }
                    }
                }
            }
            out
        }
        #[allow(clippy::too_many_arguments)]
        pub(super) fn mir(
            model: &Model,
            row: usize,
            sign: f64,
            divisor: f64,
            x: &[f64],
            vubs: &[Option<Vub>],
            budget: &Budget<'_>,
            cap: u64,
        ) -> Option<Cut> {
            let a = model.matrix();
            let bound = if sign > 0. {
                model.rows().upper[row]
            } else {
                -model.rows().lower[row]
            };
            let d = r(divisor)?;
            let mut b = r(bound)?;
            let mut coeff = vec![Rat::zero(); model.n()];
            let mut substitutions = Vec::new();
            for k in a.pattern.indptr[row]..a.pattern.indptr[row + 1] {
                coeff[a.pattern.indices[k]] = r(sign * a.values[k])?;
            }
            // Replace continuous x by d*y-z for a certified nonnegative VUB slack.
            for (j, vub) in vubs.iter().enumerate() {
                if let Some(v) = vub {
                    if !coeff[j].is_zero() {
                        let c = coeff[j].clone();
                        coeff[v.binary] = coeff[v.binary].add(&c.mul(&v.factor)?)?;
                        coeff[j] = Rat::zero();
                        substitutions.push((
                            c.neg(),
                            Term {
                                coefficients: vec![(v.binary, v.factor.clone()), (j, r(-1.)?)],
                                constant: Rat::zero(),
                                integer: false,
                            },
                        ));
                    }
                }
            }
            for (j, c) in coeff.iter().enumerate() {
                if c.is_zero() {
                    continue;
                }
                let (bound, sgn) = anchor(
                    model.variables().lower[j],
                    model.variables().upper[j],
                    x[j],
                    model.kinds()[j].is_integral(),
                )?;
                b = b.sub(&c.mul(&r(bound)?)?)?;
                substitutions.push((
                    c.mul(&r(sgn)?)?,
                    Term {
                        coefficients: vec![(j, r(sgn)?)],
                        constant: r(-sgn * bound)?,
                        integer: model.kinds()[j].is_integral(),
                    },
                ));
            }
            b = b.div(&d)?;
            let f = b.frac()?;
            let fv = f.upper()?;
            if !(0.005..=0.995).contains(&fv) {
                return None;
            }
            let om = r(1.)?.sub(&f)?;
            let mut rhs = b.floor();
            let mut result = vec![Rat::zero(); model.n()];
            for (c, t) in substitutions {
                if budget.stop().is_some() || rational::work() >= cap {
                    return None;
                }
                let c = c.div(&d)?;
                let rounded = if t.integer {
                    let base = c.floor();
                    let fraction = c.frac()?;
                    if fraction.cmp(&f)? == Ordering::Greater {
                        base.add(&fraction.sub(&f)?.div(&om)?)?
                    } else {
                        base
                    }
                } else if positive(&c)? {
                    Rat::zero()
                } else {
                    c.div(&om)?
                };
                for (j, v) in t.coefficients {
                    result[j] = result[j].add(&rounded.mul(&v)?)?;
                }
                rhs = rhs.sub(&rounded.mul(&t.constant)?)?;
            }
            enclose(model, &result, &rhs, "mir")
        }
    }

    pub fn model(
        c: Vec<f64>,
        kinds: Vec<VariableKind>,
        lo: Vec<f64>,
        up: Vec<f64>,
        a: Vec<f64>,
        rl: Vec<f64>,
        ru: Vec<f64>,
    ) -> Model {
        let n = c.len();
        Model::new(ModelData {
            sense: Sense::Maximize,
            objective: c,
            objective_offset: 0.,
            variables: Bounds::new(lo, up),
            kinds,
            matrix: CsrMatrix::from_dense(rl.len(), n, &a).unwrap(),
            rows: Bounds::new(rl, ru),
        })
        .unwrap()
    }
    fn optimum(m: &Model, s: &NativeOptions) -> (Lp, Vec<f64>) {
        let cancel = CancellationToken::default();
        let options = Options::default();
        let mut budget = Budget {
            start: Instant::now(),
            settings: s,
            cancel: &cancel,
            pivots: 0,
        };
        let mut lp = Lp::new(
            m,
            &vec![true; m.m()],
            &vec![true; m.n()],
            controls(m, &options, s),
        )
        .unwrap();
        assert_eq!(lp.solve(&mut budget, true).unwrap(), Status::Optimal);
        let x = lp.point();
        (lp, x)
    }
    fn separate_at_optimum(m: &Model, s: &NativeOptions) -> Vec<Cut> {
        let cancel = CancellationToken::default();
        let (mut lp, x) = optimum(m, s);
        let budget = Budget {
            start: Instant::now(),
            settings: s,
            cancel: &cancel,
            pivots: 0,
        };
        separate(
            m,
            &mut lp,
            &x,
            &budget,
            Separation {
                families: [s.gmi_cuts, s.mir_cuts],
                max_terms: usize::MAX,
                cap: s.cut_exact_work,
                cut_limit: s.mip_cut_limit,
                probe_bounds: &[],
                feasibility: Options::default().tolerances.feasibility,
                allocations: None,
                aggregate_eligible: false,
            },
        )
        .0
    }
    fn feasible(m: &Model, x: &[f64]) -> bool {
        check::evaluate(m, x, &Options::default().tolerances)
            .unwrap()
            .feasible_candidate
    }
    fn valid(m: &Model, cuts: &[Cut], grid: usize) {
        let n = m.n();
        for mask in 0..grid.pow(n as u32) {
            let mut index = mask;
            let mut x = Vec::new();
            for j in 0..n {
                let k = index % grid;
                index /= grid;
                x.push(if m.kinds()[j].is_integral() {
                    m.variables().lower[j] + k as f64
                } else {
                    m.variables().lower[j]
                        + (m.variables().upper[j] - m.variables().lower[j]) * k as f64
                            / (grid - 1) as f64
                });
            }
            if !feasible(m, &x) {
                continue;
            }
            for c in cuts {
                let lhs = c.terms.iter().map(|&(j, a)| a * x[j]).sum::<f64>();
                assert!(
                    lhs <= c.rhs + 1e-9 * (1. + c.rhs.abs()),
                    "invalid {c:?} at {x:?}"
                );
            }
        }
    }
    #[test]
    fn gmi_cuts_a_fractional_integer_tableau_and_survives_negative_bounds() {
        for lower in [0., -2.] {
            let m = model(
                vec![1., 1.],
                vec![VariableKind::Integer; 2],
                vec![lower; 2],
                vec![lower + 2.; 2],
                vec![2., 2.],
                vec![f64::NEG_INFINITY],
                vec![4. * lower + 3.],
            );
            let s = NativeOptions {
                gmi_cuts: true,
                ..Default::default()
            };
            let cuts = separate_at_optimum(&m, &s);
            assert!(!cuts.is_empty());
            valid(&m, &cuts, 3);
            let mut cut = m.clone();
            append(&mut cut, &cuts).unwrap();
            let mut d = cut.data().clone();
            d.kinds.fill(VariableKind::Continuous);
            let r = NativeSolver::default()
                .solve(
                    &Model::new(d).unwrap(),
                    &Options::default(),
                    None,
                    &CancellationToken::default(),
                )
                .unwrap();
            assert!((r.evaluation.unwrap().objective - (2. * lower + 1.)).abs() < 1e-7);
        }
    }
    #[test]
    fn arbitrary_dyadic_btran_residuals_remain_in_the_exact_equality() {
        let m = model(
            vec![1., 1.],
            vec![VariableKind::Integer; 2],
            vec![0.; 2],
            vec![2.; 2],
            vec![2., 2., 1., 0.],
            vec![f64::NEG_INFINITY; 2],
            vec![3., 2.],
        );
        let s = NativeOptions::default();
        let cancel = CancellationToken::default();
        let budget = Budget {
            start: Instant::now(),
            settings: &s,
            cancel: &cancel,
            pivots: 0,
        };
        let mut acc = Accumulator::new(m.n());
        let mut found = 0;
        for noise in [0., 1e-12, -1e-12, 0.125, 1e-30] {
            rational::reset_work();
            if let Some((c, _)) = gmi(
                &m,
                0,
                &[0.5, noise],
                &[1.5, 0.],
                &budget,
                4_000_000,
                &mut acc,
                &mut Wide::new(m.n()),
                None,
                &mut Yield::default(),
            ) {
                valid(&m, &[c], 3);
                found += 1;
            }
        }
        assert!(found >= 3);
    }
    #[test]
    fn gmi_checks_nonunit_upper_and_lower_affine_slacks() {
        use VariableKind::{Binary, Continuous, Integer};
        let s = NativeOptions::default();
        let cancel = CancellationToken::default();
        let budget = Budget {
            start: Instant::now(),
            settings: &s,
            cancel: &cancel,
            pivots: 0,
        };
        let x = [1.3125, 0.625, 0.125];
        for (coefficient, rhs) in [(3., 0.75), (-3., -3.)] {
            let m = model(
                vec![1., 0., 0.],
                vec![Integer, Continuous, Binary],
                vec![0.; 3],
                vec![2., 2., 1.],
                vec![2., 1., 0., 0., coefficient, -9.],
                vec![f64::NEG_INFINITY; 2],
                vec![3.25, rhs],
            );
            rational::reset_work();
            let links = crate::transform::closest_bounds(&m, &x, &budget, 4_000_000, &[]).unwrap();
            let (cut, slacks) = gmi(
                &m,
                0,
                &[1., 0.],
                &x,
                &budget,
                4_000_000,
                &mut Accumulator::new(3),
                &mut Wide::new(3),
                Some(&links),
                &mut Yield::default(),
            )
            .unwrap();
            assert_eq!(slacks, 1);
            assert!(efficacy(&cut, &x) > 1e-6);
            valid(&m, &[cut], 9);
        }
    }

    #[test]
    fn vub_mir_preserves_continuous_slices_and_generates_real_cuts() {
        let mut total = 0;
        // Unit and non-dyadic VUB coefficients (3 x <= 12 y has a/c = 1/3).
        for coefficient in [1., 3., 0.75] {
            for capacity in [1.5, 2.5, 3.5, 5.5, 6.5] {
                let m = model(
                    vec![1., 1., -0.5, -0.5],
                    vec![
                        VariableKind::Continuous,
                        VariableKind::Continuous,
                        VariableKind::Binary,
                        VariableKind::Binary,
                    ],
                    vec![0.; 4],
                    vec![4., 4., 1., 1.],
                    vec![
                        1.,
                        1.,
                        0.,
                        0.,
                        coefficient,
                        0.,
                        -4. * coefficient,
                        0.,
                        0.,
                        coefficient,
                        0.,
                        -4. * coefficient,
                    ],
                    vec![f64::NEG_INFINITY; 3],
                    vec![capacity, 0., 0.],
                );
                let s = NativeOptions {
                    mir_cuts: true,
                    ..Default::default()
                };
                let cuts = separate_at_optimum(&m, &s);
                total += cuts.len();
                valid(&m, &cuts, 5);
            }
        }
        assert!(total > 0);
    }
    #[test]
    fn vub_slope_divisors_give_flow_cover_cuts_on_a_fixed_charge_node() {
        // Demand d at a node fed by two arcs x_e <= 10 y_e. Every row
        // coefficient is 1 or 10 and VUB rows reduce to t >= 0, so only the
        // VUB slope as divisor yields a cut (y1 + y2 >= ceil(d / 10)).
        let mut separated = 0;
        for demand in [3., 4., 7., 13., 17.] {
            let m = model(
                vec![-0.01, -0.01, -1., -1.],
                vec![
                    VariableKind::Continuous,
                    VariableKind::Continuous,
                    VariableKind::Binary,
                    VariableKind::Binary,
                ],
                vec![0.; 4],
                vec![10., 10., 1., 1.],
                vec![
                    1., 1., 0., 0., //
                    1., 0., -10., 0., //
                    0., 1., 0., -10.,
                ],
                vec![demand, f64::NEG_INFINITY, f64::NEG_INFINITY],
                vec![f64::INFINITY, 0., 0.],
            );
            let s = NativeOptions {
                mir_cuts: true,
                ..Default::default()
            };
            let (_, x) = optimum(&m, &s);
            let cuts = separate_at_optimum(&m, &s);
            valid(&m, &cuts, 5);
            if cuts
                .iter()
                .any(|c| c.terms.iter().map(|&(j, a)| a * x[j]).sum::<f64>() > c.rhs + 1e-3)
            {
                separated += 1;
            }
        }
        assert_eq!(separated, 5);
    }

    #[test]
    fn transformed_path_rounds_a_fixed_charge_balance_with_affine_links() {
        use VariableKind::{Binary, Continuous};
        // Amounts a and b cover two demands, with t transferred between
        // them. The linking rows have nonunit scales and nonzero offsets.
        let m = model(
            vec![-0.2, 0., 0., -1., -1.],
            vec![Continuous, Continuous, Continuous, Binary, Binary],
            vec![0.; 5],
            vec![12., 12., 12., 1., 1.],
            vec![
                1., 0., 1., 0., 0., //
                0., 1., -1., 0., 0., //
                3., 0., 0., -30., 0., //
                0., 3., 0., 0., -30.,
            ],
            vec![4., 4., f64::NEG_INFINITY, f64::NEG_INFINITY],
            vec![f64::INFINITY, f64::INFINITY, 0.75, 0.75],
        );
        let s = NativeOptions {
            path_cuts: true,
            path_cut_strategy: "transformed".into(),
            ..Default::default()
        };
        let (mut lp, x) = optimum(&m, &s);
        let cancel = CancellationToken::default();
        let budget = Budget {
            start: Instant::now(),
            settings: &s,
            cancel: &cancel,
            pivots: 0,
        };
        let (cuts, stats) = separate(
            &m,
            &mut lp,
            &x,
            &budget,
            Separation {
                families: [false; 2],
                max_terms: 64,
                cap: s.cut_exact_work,
                cut_limit: s.mip_cut_limit,
                probe_bounds: &[],
                feasibility: Options::default().tolerances.feasibility,
                allocations: None,
                aggregate_eligible: false,
            },
        );
        assert!(stats.path.aggregates > 0 && stats.path.affine_slacks > 0);
        assert!(stats.path.complements > 0);
        assert!(
            cuts.iter()
                .any(|c| c.family == "path" && efficacy(c, &x) > 1e-6)
        );
        valid(&m, &cuts, 7);
    }

    #[test]
    fn random_small_gmi_and_mir_cuts_preserve_every_integer_point() {
        let mut rng = 19u64;
        let mut total = 0;
        for _ in 0..80 {
            let mut next = || {
                rng = rng.wrapping_mul(6364136223846793005).wrapping_add(1);
                rng >> 32
            };
            let a = (0..18).map(|_| (next() % 9) as f64 - 4.).collect();
            let c = (0..6).map(|_| (next() % 9) as f64 - 4.).collect();
            let upper = (0..3).map(|_| (next() % 8) as f64 + 0.5).collect();
            let m = model(
                c,
                vec![VariableKind::Integer; 6],
                vec![0.; 6],
                vec![2.; 6],
                a,
                vec![f64::NEG_INFINITY; 3],
                upper,
            );
            let s = NativeOptions {
                gmi_cuts: true,
                mir_cuts: true,
                ..Default::default()
            };
            let cuts = separate_at_optimum(&m, &s);
            total += cuts.len();
            valid(&m, &cuts, 3);
        }
        assert!(total > 20);
    }
    /// Mixed models with fractional coefficients, negative and complemented
    /// bounds, equality and ranged rows, fixed columns and VUB rows.
    fn random_mixed(seed: u64) -> Model {
        let mut rng = seed;
        let mut next = || {
            rng ^= rng << 13;
            rng ^= rng >> 7;
            rng ^= rng << 17;
            rng
        };
        let n = 5;
        let kinds: Vec<_> = (0..n)
            .map(|j| match (next() + j as u64) % 3 {
                0 => VariableKind::Continuous,
                1 => VariableKind::Binary,
                _ => VariableKind::Integer,
            })
            .collect();
        let mut lo = Vec::new();
        let mut up = Vec::new();
        for kind in &kinds {
            let (l, u) = match kind {
                VariableKind::Binary => (0., if next() % 9 == 0 { 0. } else { 1. }),
                VariableKind::Integer => {
                    let l = (next() % 4) as f64 - 2.;
                    (l, l + (next() % 3) as f64)
                }
                VariableKind::Continuous => {
                    let l = (next() % 5) as f64 * 0.5 - 1.;
                    (l, l + 0.75 + (next() % 4) as f64 * 0.5)
                }
            };
            lo.push(l);
            up.push(u);
        }
        let mut a = Vec::new();
        let mut rl = Vec::new();
        let mut ru = Vec::new();
        for _ in 0..3 {
            let mut activity = [0f64; 2];
            for j in 0..n {
                let v = match next() % 6 {
                    0 | 1 => 0.,
                    2 => (next() % 7) as f64 - 3.,
                    3 => ((next() % 13) as f64 - 6.) * 0.375,
                    4 => ((next() % 11) as f64 - 5.) / 3.,
                    _ => ((next() % 9) as f64 - 4.) * 1.25,
                };
                a.push(v);
                activity[0] += (v * lo[j]).min(v * up[j]);
                activity[1] += (v * lo[j]).max(v * up[j]);
            }
            let mid = activity[0] + (activity[1] - activity[0]) * ((next() % 5) as f64 + 1.) / 7.;
            match next() % 4 {
                0 => {
                    rl.push(f64::NEG_INFINITY);
                    ru.push(mid);
                }
                1 => {
                    rl.push(mid);
                    ru.push(f64::INFINITY);
                }
                2 => {
                    rl.push(mid - 0.5);
                    ru.push(mid + 0.25);
                }
                _ => {
                    rl.push(f64::NEG_INFINITY);
                    ru.push(mid + 0.1);
                }
            }
        }
        // A VUB row on the first continuous column, when a binary exists.
        if let (Some(x), Some(y)) = (
            kinds.iter().position(|k| *k == VariableKind::Continuous),
            kinds.iter().position(|k| *k == VariableKind::Binary),
        ) {
            if lo[x] >= 0. && up[y] == 1. {
                let c = [1., 3., 0.5][(next() % 3) as usize];
                let mut row = vec![0.; n];
                row[x] = c;
                row[y] = -c * up[x];
                a.extend(row);
                rl.push(f64::NEG_INFINITY);
                ru.push(0.);
            }
        }
        let c = (0..n).map(|_| (next() % 9) as f64 - 4.).collect();
        model(c, kinds, lo, up, a, rl, ru)
    }
    #[test]
    fn random_mixed_cuts_preserve_every_feasible_grid_point() {
        let mut total = [0usize; 2];
        for seed in 1..400u64 {
            let m = random_mixed(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1);
            let lp_model = {
                let mut d = m.data().clone();
                d.kinds.fill(VariableKind::Continuous);
                Model::new(d).unwrap()
            };
            let cancel = CancellationToken::default();
            let s = NativeOptions {
                gmi_cuts: true,
                mir_cuts: true,
                ..Default::default()
            };
            let r = NativeSolver::default()
                .solve(&lp_model, &Options::default(), None, &cancel)
                .unwrap();
            if r.status != Status::Optimal {
                continue;
            }
            let cuts = separate_at_optimum(&m, &s);
            for c in &cuts {
                total[usize::from(c.family == "mir")] += 1;
            }
            valid(&m, &cuts, 5);
        }
        assert!(total[0] > 20 && total[1] > 20, "{total:?}");
    }
    /// Same base equation and rounding function as the rational 0.27.0 code:
    /// both cuts must agree up to a positive factor, apart from rounding.
    fn proportional(a: &Cut, b: &Cut) {
        let scale = |c: &Cut| c.terms.iter().map(|t| t.1.abs()).fold(0., f64::max);
        let (sa, sb) = (scale(a), scale(b));
        let dense = |c: &Cut, s: f64| {
            let mut v = std::collections::BTreeMap::new();
            for &(j, x) in &c.terms {
                if (x / s).abs() > 1e-9 {
                    v.insert(j, x / s);
                }
            }
            v
        };
        let (da, db) = (dense(a, sa), dense(b, sb));
        assert_eq!(
            da.keys().collect::<Vec<_>>(),
            db.keys().collect::<Vec<_>>(),
            "{a:?} {b:?}"
        );
        for (j, x) in &da {
            assert!((x - db[j]).abs() <= 1e-9, "{a:?} {b:?}");
        }
        assert!(
            (a.rhs / sa - b.rhs / sb).abs() <= 1e-8 * (1. + (a.rhs / sa).abs()),
            "{a:?} {b:?}"
        );
    }
    #[test]
    fn dyadic_derivation_matches_the_rational_reference() {
        let s = NativeOptions::default();
        let cancel = CancellationToken::default();
        let budget = Budget {
            start: Instant::now(),
            settings: &s,
            cancel: &cancel,
            pivots: 0,
        };
        let mut compared = [0usize; 2];
        let mut rng = 7u64;
        for case in 0..300 {
            let mut next = || {
                rng = rng
                    .wrapping_mul(6364136223846793005)
                    .wrapping_add(1442695040888963407);
                rng >> 33
            };
            // Inequality rows and unfixed boxes only: there both derivations
            // keep exactly the same terms.
            let kinds = (0..5)
                .map(|j| {
                    if (j + case) % 4 == 0 {
                        VariableKind::Continuous
                    } else {
                        VariableKind::Integer
                    }
                })
                .collect();
            let a = (0..15)
                .map(|_| ((next() % 17) as f64 - 8.) * 0.75)
                .collect();
            let rhs = (0..3).map(|_| (next() % 9) as f64 + 0.3).collect();
            let m = model(
                (0..5).map(|_| (next() % 7) as f64 - 2.).collect(),
                kinds,
                vec![-1.; 5],
                vec![2.; 5],
                a,
                vec![f64::NEG_INFINITY; 3],
                rhs,
            );
            let (mut lp, x) = optimum(&m, &s);
            let mut acc = Accumulator::new(m.n());
            for (row, pivot) in lp.tableau_order(&m, 8) {
                let Some(weights) = lp.tableau_weights(&m, row) else {
                    continue;
                };
                rational::reset_work();
                let theirs = reference::gmi(&m, pivot, &weights, &x, &budget, 100_000_000);
                rational::reset_work();
                let ours = gmi(
                    &m,
                    pivot,
                    &weights,
                    &x,
                    &budget,
                    100_000_000,
                    &mut acc,
                    &mut Wide::new(m.n()),
                    None,
                    &mut Yield::default(),
                )
                .map(|(cut, _)| cut);
                if let Some(theirs) = theirs {
                    proportional(ours.as_ref().expect("dyadic GMI rejected"), &theirs);
                    compared[0] += 1;
                }
            }
            let vubs = variable_bounds(&m);
            let old_vubs = reference::variable_bounds(&m);
            for row in 0..m.m() {
                let base = mir_base(&m, row, 1., &x, &vubs, &mut acc);
                for divisor in [1., 0.75, 1.5, 3.] {
                    rational::reset_work();
                    let theirs =
                        reference::mir(&m, row, 1., divisor, &x, &old_vubs, &budget, 100_000_000);
                    let ours = base.as_ref().and_then(|b| {
                        mir(
                            &m,
                            b,
                            divisor,
                            &budget,
                            100_000_000,
                            &mut acc,
                            &mut Yield::default(),
                        )
                    });
                    if let Some(theirs) = theirs {
                        proportional(ours.as_ref().expect("dyadic MIR rejected"), &theirs);
                        compared[1] += 1;
                    }
                }
            }
        }
        assert!(compared[0] > 100 && compared[1] > 100, "{compared:?}");
    }
    #[test]
    fn in_place_column_sums_equal_dyadic_sums_and_fall_back_when_too_wide() {
        let mut seed = 0x9E37_79B9_7F4A_7C15u64;
        let mut next = || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed
        };
        let (mut wide, mut acc) = (Wide::new(6), Accumulator::new(6));
        for case in 0..400 {
            let mut terms = Vec::new();
            for _ in 0..(next() % 40) {
                let j = (next() % 6) as usize;
                // Big multipliers on the inline/limb boundary and beyond.
                let mut k = Int::from_i64((next() as i64) >> (next() % 60));
                for _ in 0..(next() % 4) {
                    k = k.shl(60).unwrap().add(&Int::from_u64(next())).unwrap();
                }
                let spread = if case % 10 == 0 { 1500 } else { 60 };
                let v = f64::from_bits(next() >> 2) * 2f64.powi((next() % spread) as i32 - 30);
                let v = if next() % 2 == 0 { v } else { -v };
                if v.is_finite() {
                    terms.push((j, k, v));
                }
            }
            let mut expected = Accumulator::new(6);
            for (j, k, v) in &terms {
                expected
                    .add(
                        *j,
                        &Dy::from_int(k.clone())
                            .mul(&Dy::from_f64(*v).unwrap())
                            .unwrap(),
                    )
                    .unwrap();
            }
            let multipliers: Vec<_> = terms.iter().map(|t| Multiplier::new(t.1.clone())).collect();
            let indexed: Vec<_> = terms
                .iter()
                .enumerate()
                .map(|(k, t)| (t.0, k, t.2))
                .collect();
            let got = column_sums(&indexed, &multipliers, &mut wide, &mut acc).unwrap();
            assert_eq!(got, expected.drain(), "case {case}");
        }
        // Cancellation to exactly zero leaves no column.
        let one = Int::from_u64(1);
        let multipliers = [Multiplier::new(one.clone()), Multiplier::new(one.neg())];
        let terms = vec![(2, 0, 0.75), (2, 1, 0.75), (3, 0, 1e-300)];
        assert_eq!(
            column_sums(&terms, &multipliers, &mut wide, &mut acc).unwrap(),
            vec![(3, Dy::from_f64(1e-300).unwrap())]
        );
    }
    #[test]
    fn enclosure_counts_one_terminal_reason_per_failed_candidate() {
        let n = 1_025;
        let mut lower = vec![0.; n];
        let mut upper = vec![1.; n];
        lower[0] = f64::NEG_INFINITY;
        upper[0] = f64::INFINITY;
        let m = model(
            vec![0.; n],
            vec![VariableKind::Continuous; n],
            lower,
            upper,
            vec![],
            vec![],
            vec![],
        );
        let one = exact(1.).unwrap();
        let mut stats = Yield::default();
        let inexact = one.add(&one.scale2(-60)).unwrap();
        let inputs = [
            (vec![], one.clone()),
            ((0..n).map(|j| (j, one.clone())).collect(), one.clone()),
            (vec![(1, one.clone()), (2, one.scale2(-24))], one.clone()),
            (vec![(0, inexact)], one.clone()),
            (vec![(1, one.clone())], one.scale2(9_000)),
        ];
        for (terms, rhs) in inputs {
            assert!(stats.enclose(&m, terms, &rhs, "gmi").is_none());
        }
        assert!(
            stats
                .enclose(&m, vec![(0, one.clone())], &one, "gmi")
                .is_some()
        );
        let mut total = Yield::default();
        total.add(stats);
        assert_eq!((total.enclosure_calls, total.enclosure_rejections), (6, 5));
        assert_eq!(
            total
                .rejection_reasons()
                .map(|(_, value)| value)
                .collect::<Vec<_>>(),
            [1; 5]
        );
    }

    #[test]
    fn conditioning_recovery_preserves_the_exact_adverse_box_endpoint() {
        let small = 2_f64.powi(-24);
        for upper in [2., f64::INFINITY] {
            let m = model(
                vec![0.; 2],
                vec![VariableKind::Continuous; 2],
                vec![0.; 2],
                vec![2., upper],
                vec![],
                vec![],
                vec![],
            );
            let coefficients = vec![(0, exact(1.).unwrap()), (1, exact(-small).unwrap())];
            let rhs = exact(1. - 2. * small).unwrap();
            assert!(enclose(&m, coefficients.clone(), &rhs, "gmi").is_none());
            let mut measured = Yield {
                recover_conditioning: true,
                ..Yield::default()
            };
            let cut = measured.enclose(&m, coefficients, &rhs, "gmi");
            assert_eq!(measured.conditioning_triggers, 1);
            if upper.is_finite() {
                let cut = cut.unwrap();
                assert_eq!(cut.terms, [(0, 1.)]);
                assert_eq!(cut.rhs, 1.);
                assert!(efficacy(&cut, &[1., 2.]) <= 0.);
                assert_eq!(measured.conditioning_recoveries, 1);
            } else {
                assert!(cut.is_none());
                assert_eq!(measured.conditioning_recoveries, 0);
            }
        }
    }

    #[test]
    fn dense_gmi_recovery_drops_only_terms_with_finite_exact_compensation() {
        let n = MAX_SUPPORT + 2;
        let mut lower = vec![0.; n];
        let mut upper = vec![4.; n];
        lower[0] = f64::NEG_INFINITY;
        lower[1] = 2.;
        upper[2] = 3.;
        let m = model(
            vec![0.; n],
            vec![VariableKind::Continuous; n],
            lower,
            upper,
            vec![],
            vec![],
            vec![],
        );
        let coefficients: Vec<_> = (0..n)
            .map(|j| (j, exact(if j == 2 { -1. } else { 1. }).unwrap()))
            .collect();
        let rhs = exact(5.).unwrap();
        let mut point = vec![1.; n];
        point[0] = 0.;
        point[1] = 2.;
        point[2] = 3.;
        assert!(enclose(&m, coefficients.clone(), &rhs, "gmi").is_none());
        let mut measured = Yield {
            recover_gmi_support: true,
            ..Yield::default()
        };
        let row = measured
            .enclose_at(&m, coefficients, &rhs, "gmi", Some(&point), 0.)
            .unwrap();
        assert_eq!(measured.support_compensations, 1);
        assert_eq!(measured.enclosure_rejections, 0);
        assert_eq!(row.terms.len(), MAX_SUPPORT);
        assert_eq!(row.terms[0], (0, 1.));
        assert_eq!(row.terms[1], (3, 1.));
        assert_eq!(row.rhs, 6.);
    }

    #[test]
    fn exact_box_compensation_protects_tiny_dropped_terms_and_negative_variables() {
        let m = model(
            vec![0., 0.],
            vec![VariableKind::Continuous; 2],
            vec![-2., -1e12],
            vec![3., 1e12],
            vec![],
            vec![],
            vec![],
        );
        let d = |v: f64| Dy::from_f64(v).unwrap();
        // 1 + 2^-60 is not representable; 1e-13 is dropped against |x| <= 1e12.
        let coefficients = vec![(0, d(1.).add(&d(2f64.powi(-60))).unwrap()), (1, d(1e-13))];
        let cut = enclose(&m, coefficients, &d(4.), "test").unwrap();
        assert_eq!(cut.terms.len(), 1);
        assert!(cut.rhs >= 4.1);
        // With a one-sided box only the admissible neighbour is used.
        let m = model(
            vec![0.],
            vec![VariableKind::Continuous],
            vec![0.],
            vec![f64::INFINITY],
            vec![],
            vec![],
            vec![],
        );
        let c = d(1.).add(&d(2f64.powi(-60))).unwrap();
        let cut = enclose(&m, vec![(0, c)], &d(4.), "test").unwrap();
        assert_eq!(cut.terms, vec![(0, 1.)]);
        assert_eq!(cut.rhs, 4.);
        let m = model(
            vec![0.],
            vec![VariableKind::Continuous],
            vec![f64::NEG_INFINITY],
            vec![f64::INFINITY],
            vec![],
            vec![],
            vec![],
        );
        let c = d(1.).add(&d(2f64.powi(-60))).unwrap();
        assert!(enclose(&m, vec![(0, c)], &d(4.), "test").is_none());
    }
}
