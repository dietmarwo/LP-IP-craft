//! Certification for the serial MIP tree with one-sided continuous domains.
use crate::{Budget, Lp, NativeOptions, controls, dyadic::Dy, oriented, presolve, rational, root};
use lp_ip_craft::{
    BackendReport, Bounds, Error, Model, Options, PreparedDualBound, PreparedDualPrices, Result,
    SafeBoundStatus, Status, safe_dual_bound_with_bounds, safe_farkas_margin,
};

pub(crate) const MAX_FINITE_BOUND: f64 = 9_007_199_254_740_991.;

pub(crate) fn open_sides(model: &Model) -> usize {
    model
        .variables()
        .lower
        .iter()
        .chain(&model.variables().upper)
        .filter(|v| !v.is_finite())
        .count()
}

pub(crate) const FINITE_BOX_REQUIRED: &str =
    "native MIP requires finite variable bounds of magnitude <= 2^53-1";

pub(crate) fn admitted(model: &Model, settings: &NativeOptions) -> Result<bool> {
    if !model.is_mip() || !root::needs_finite_bounds(model) {
        return Ok(false);
    }
    if !settings.one_sided_mip {
        return Err(Error::Unsupported(FINITE_BOX_REQUIRED.into()));
    }
    if !presolve::supported_arithmetic() {
        return Err(Error::Unsupported(
            "one_sided_mip requires binary64 arithmetic with gradual underflow".into(),
        ));
    }
    for (j, kind) in model.kinds().iter().enumerate() {
        let (l, u) = (model.variables().lower[j], model.variables().upper[j]);
        let valid = [l, u]
            .iter()
            .all(|b| !b.is_finite() || b.abs() <= MAX_FINITE_BOUND)
            && if kind.is_integral() {
                l.is_finite() && u.is_finite()
            } else {
                l.is_finite() || u.is_finite()
            };
        if !valid {
            return Err(Error::Unsupported(format!(
                "one_sided_mip requires boxed discrete and at least one finite side per continuous column, with finite bounds of magnitude <= 2^53-1 (column {j})"
            )));
        }
    }
    if settings.mixed_root_rounds > 0
        || settings.root_probe_limit > 0
        || settings.root_refit_sweeps > 0
        || settings.choice_tree_cut_limit > 0
    {
        return Err(Error::Unsupported(
            "improving-domain root probing/refit and dynamic choice-tree cuts require finite MIP bounds".into(),
        ));
    }
    Ok(true)
}

pub(crate) struct Node<'a> {
    pub model: &'a Model,
    pub bounds: &'a Bounds,
    #[cfg(feature = "decision-capture")]
    pub index: u64,
    pub depth: usize,
}

#[derive(Default)]
pub(crate) struct Certificates {
    root_prices: Option<std::sync::Arc<CheckedPrices>>,
    last_prices: Option<std::sync::Arc<CheckedPrices>>,
    cached_checks: u64,
    finite: u64,
    inherited: u64,
    missing: u64,
    blends: u64,
    exact: u64,
    margin_calls: u64,
    margin_pivots: u64,
    pub farkas_verified: u64,
    pub farkas_rejected: u64,
    farkas_repair_checks: u64,
    farkas_repaired: u64,
    pub unresolved_nodes: u64,
    first_failure: Option<String>,
    root_source: Option<&'static str>,
}

struct CheckedPrices {
    prices: Vec<f64>,
    prepared: PreparedDualPrices,
}

impl Certificates {
    fn repair_farkas(
        &mut self,
        node: &Node<'_>,
        prices: &[f64],
        budget: &Budget<'_>,
    ) -> Result<bool> {
        const CHECK_LIMIT: u64 = 128;
        let size = node
            .model
            .n()
            .saturating_add(node.model.m())
            .saturating_add(node.model.nnz());
        if size > 32_768 || self.farkas_repair_checks >= CHECK_LIMIT || budget.stop().is_some() {
            return Ok(false);
        }
        let maximum = prices.iter().map(|x| x.abs()).fold(0., f64::max);
        if maximum == 0. {
            return Ok(false);
        }
        let rows = node.model.rows();
        let mut repaired = vec![0.; prices.len()];
        // Each grid only proposes multipliers. The verifier still determines
        // their sign on open endpoints and the exact/conservative margin.
        for grid in [1., 16., 256., 65_536., 4_294_967_296.] {
            for sign in [1., -1.] {
                if self.farkas_repair_checks >= CHECK_LIMIT || budget.stop().is_some() {
                    return Ok(false);
                }
                let mut nonzero = false;
                for (i, (target, price)) in repaired.iter_mut().zip(prices).enumerate() {
                    let y = ((sign * price / maximum) * grid).round() / grid;
                    *target = if (y > 0. && rows.lower[i].is_finite())
                        || (y < 0. && rows.upper[i].is_finite())
                    {
                        nonzero = true;
                        y
                    } else {
                        0.
                    };
                }
                if !nonzero {
                    continue;
                }
                self.farkas_repair_checks += 1;
                if let Some(bound) = checked_farkas(node, &repaired, budget)? {
                    self.farkas_repaired += 1;
                    #[cfg(feature = "decision-capture")]
                    capture(node, bound, "farkas", &repaired);
                    let _ = bound;
                    return Ok(true);
                }
            }
        }
        Ok(false)
    }

    /// Prices from an auxiliary objective are advice. Every candidate is
    /// evaluated against this node's actual objective and original-unit box.
    pub fn bound(
        &mut self,
        node: &Node<'_>,
        prices: &[f64],
        inherited: Option<f64>,
        objective: Option<f64>,
        options: &Options,
        budget: &mut Budget<'_>,
    ) -> Result<Option<f64>> {
        let Node { model, bounds, .. } = *node;
        let mut best = (inherited, "inherited");
        let valid = |prices: &[f64]| prices.iter().all(|p| p.is_finite());
        let prepare = |prices: &[f64]| PreparedDualPrices::new(model, prices);
        let near = |bound: Option<f64>| {
            bound
                .zip(objective)
                .is_some_and(|(b, z)| b >= z - 1e-9 * (1. + z.abs()))
        };
        let can_shrink = || {
            model.objective().iter().enumerate().all(|(j, &c)| {
                let c = oriented(model, c);
                (bounds.upper[j].is_finite() || c > 0.) && (bounds.lower[j].is_finite() || c < 0.)
            })
        };
        if budget.settings.one_sided_shrink_first
            && objective.is_some()
            && valid(prices)
            && can_shrink()
            && budget.stop().is_none()
        {
            self.blends += 1;
            let adjusted: Vec<_> = prices.iter().map(|&y| (1. - 1e-11) * y).collect();
            let prepared = prepare(&adjusted)?;
            let bound = prepared.bound(bounds)?.bound.map(|v| oriented(model, v));
            if let Some(value) = bound.filter(|&v| near(Some(v))) {
                if self.record(node, value, &adjusted, "blend", &mut best) {
                    self.remember(node.depth, &adjusted, prepared);
                }
                return Ok(self.finish(node.depth, best));
            }
        }
        if valid(prices) {
            let prepared = prepare(prices)?;
            let current = prepared.bound(bounds)?;
            if let Some(value) = current.bound {
                let value = oriented(model, value);
                if self.record(node, value, prices, "lp", &mut best) {
                    self.remember(node.depth, prices, prepared);
                }
                return Ok(self.finish(node.depth, best));
            }
            if current.status == SafeBoundStatus::UnboundedVariable && budget.stop().is_none() {
                if let Some((adjusted, value)) = grid_dual_bound(model, bounds, prices)? {
                    let value = oriented(model, value);
                    if self.record(node, value, &adjusted, "dyadic_grid", &mut best) {
                        let prepared = prepare(&adjusted)?;
                        self.remember(node.depth, &adjusted, prepared);
                    }
                    if near(best.0) {
                        return Ok(self.finish(node.depth, best));
                    }
                }
            }
            if self.first_failure.is_none() && budget.settings.mip_diagnostics {
                let residual = if current.status == SafeBoundStatus::UnboundedVariable {
                    let j = current.index.unwrap();
                    let interval =
                        PreparedDualBound::new(model, bounds, prices)?.residual_interval(j);
                    let exact = exact_residual(model, prices, j).map(|r| {
                        if (bounds.upper[j].is_infinite() && r.is_negative())
                            || (bounds.lower[j].is_infinite() && r.is_positive())
                        {
                            "wrong_sign"
                        } else {
                            "enclosure"
                        }
                    });
                    format!(", residual {interval:?}, exact {exact:?}")
                } else {
                    String::new()
                };
                self.first_failure = Some(format!(
                    "{} at {:?}{residual}",
                    current.status.as_str(),
                    current.index
                ));
            }
        } else if self.first_failure.is_none() && budget.settings.mip_diagnostics {
            self.first_failure = Some("nonfinite_row_duals".into());
        }
        for cached in [self.last_prices.as_deref(), self.root_prices.as_deref()]
            .into_iter()
            .flatten()
        {
            self.cached_checks += 1;
            if let Some(b) = cached.prepared.bound(bounds)?.bound {
                self.record(
                    node,
                    oriented(model, b),
                    &cached.prices,
                    "cached",
                    &mut best,
                );
            }
            if near(best.0) {
                break;
            }
        }
        if objective.is_some() && valid(prices) && budget.stop().is_none() && !near(best.0) {
            // Shrink toward zero when the oriented objective already points
            // into the finite ends. Otherwise try a previously checked dual.
            let can_shrink = can_shrink();
            let anchor = self.root_prices.as_ref().map(|cache| &cache.prices);
            if can_shrink || anchor.is_some() {
                let mut repaired = Vec::with_capacity(prices.len());
                for weight in [1e-11, 1e-9, 1e-7] {
                    self.blends += 1;
                    repaired.clear();
                    repaired.extend(prices.iter().enumerate().map(|(i, &y)| {
                        let target = if can_shrink { 0. } else { anchor.unwrap()[i] };
                        (1. - weight) * y + weight * target
                    }));
                    let prepared = prepare(&repaired)?;
                    if let Some(b) = prepared.bound(bounds)?.bound {
                        if self.record(node, oriented(model, b), &repaired, "blend", &mut best) {
                            self.remember(node.depth, &repaired, prepared);
                        }
                        break;
                    }
                }
            }
            if !near(best.0) && budget.stop().is_none() {
                if let Some(b) = exact_bound(node, prices, false, budget) {
                    self.exact += 1;
                    if self.record(node, b, prices, "dyadic", &mut best) {
                        self.remember(node.depth, prices, prepare(prices)?);
                    }
                }
            }
        }
        if objective.is_some() && !near(best.0) {
            for delta in [1e-7, 1e-5, 1e-3] {
                let allowance = 8192_u64.saturating_sub(self.margin_pivots).min(1024);
                if allowance == 0 || self.margin_calls >= 32 || budget.stop().is_some() {
                    break;
                }
                let before = budget.pivots;
                self.margin_calls += 1;
                let advice = shifted_prices(node, options, budget, delta, allowance)?;
                self.margin_pivots += budget.pivots - before;
                if let Some(advice) = advice {
                    let prepared = prepare(&advice)?;
                    if let Some(b) = prepared.bound(bounds)?.bound {
                        if self.record(node, oriented(model, b), &advice, "margin_lp", &mut best) {
                            self.remember(node.depth, &advice, prepared);
                        }
                        // A larger margin can only be worth testing if this
                        // one failed to certify a useful bound.
                        if best.0.zip(objective).is_some_and(|(b, z)| b >= z - 0.2) {
                            break;
                        }
                    }
                }
            }
        }
        // A root zero-price certificate is inherited by every descendant.
        // If the root test failed, a descendant box may make it usable.
        if best.0.is_none() {
            let zero = vec![0.; model.m()];
            if let Some(b) = prepare(&zero)?.bound(bounds)?.bound {
                self.record(node, oriented(model, b), &zero, "zero", &mut best);
            }
        }
        Ok(self.finish(node.depth, best))
    }

    fn remember(&mut self, depth: usize, prices: &[f64], prepared: PreparedDualPrices) {
        // This tree has a fixed matrix, objective and row bounds. Dynamic row
        // insertion is excluded by one-sided admission.
        let next = std::sync::Arc::new(CheckedPrices {
            prices: prices.to_vec(),
            prepared,
        });
        if depth == 0 && self.root_prices.is_none() {
            self.root_prices = Some(next.clone());
        }
        self.last_prices = Some(next);
    }

    fn record(
        &self,
        _node: &Node<'_>,
        value: f64,
        _prices: &[f64],
        source: &'static str,
        best: &mut (Option<f64>, &'static str),
    ) -> bool {
        if best.0.is_some_and(|b| b >= value) {
            return false;
        }
        *best = (Some(value), source);
        #[cfg(feature = "decision-capture")]
        capture(_node, value, source, _prices);
        true
    }

    fn finish(&mut self, depth: usize, best: (Option<f64>, &'static str)) -> Option<f64> {
        if depth == 0 {
            self.root_source = best.0.map(|_| best.1);
        }
        if best.0.is_some() {
            self.finite += 1;
            self.inherited += u64::from(best.1 == "inherited");
        } else {
            self.missing += 1;
        }
        best.0
    }

    pub fn report(self, report: &mut BackendReport, original: &Model, working: &Model) {
        report.effective_options.extend(
            [
                ("raw_open_sides", open_sides(original) as u64),
                ("cached_checks", self.cached_checks),
                ("tree_open_sides", open_sides(working) as u64),
                ("finite_bounds", self.finite),
                ("missing_bounds", self.missing),
                ("inherited_bounds", self.inherited),
                ("blend_attempts", self.blends),
                ("dyadic_successes", self.exact),
                ("margin_lps", self.margin_calls),
                ("margin_pivots", self.margin_pivots),
                ("farkas_verified", self.farkas_verified),
                ("farkas_rejected", self.farkas_rejected),
                ("farkas_repair_checks", self.farkas_repair_checks),
                ("farkas_repaired", self.farkas_repaired),
                ("unresolved_nodes", self.unresolved_nodes),
            ]
            .map(|(key, value)| (format!("diagnostics.one_sided_{key}"), value.to_string())),
        );
        for (key, value) in [
            ("root_bound_source", self.root_source.map(str::to_owned)),
            ("first_bound_failure", self.first_failure),
        ] {
            if let Some(value) = value {
                report
                    .effective_options
                    .push((format!("diagnostics.one_sided_{key}"), value));
            }
        }
    }
}

fn shifted_prices(
    node: &Node<'_>,
    options: &Options,
    budget: &mut Budget<'_>,
    delta: f64,
    allowance: u64,
) -> Result<Option<Vec<f64>>> {
    let mut data = node.model.data().clone();
    data.variables = node.bounds.clone();
    for (j, c) in data.objective.iter_mut().enumerate() {
        if !data.variables.upper[j].is_finite() {
            *c -= oriented(node.model, delta);
        } else if !data.variables.lower[j].is_finite() {
            *c += oriented(node.model, delta);
        }
    }
    let shifted = Model::new(data)?;
    let settings = NativeOptions {
        iteration_limit: Some(
            budget
                .settings
                .iteration_limit
                .unwrap_or(u64::MAX)
                .min(budget.pivots.saturating_add(allowance)),
        ),
        ..budget.settings.clone()
    };
    let mut attempt = Budget {
        settings: &settings,
        ..*budget
    };
    let Ok(mut lp) = Lp::new(
        &shifted,
        &vec![true; shifted.m()],
        &presolve::kept_columns(&shifted, node.bounds, &settings),
        controls(&shifted, options, &settings),
    ) else {
        return Ok(None);
    };
    let status = lp.solve(&mut attempt, true);
    budget.pivots = attempt.pivots;
    let prices = status
        .ok()
        .filter(|&s| s == Status::Optimal)
        .map(|_| lp.duals(node.model).row_duals)
        .filter(|y| y.iter().all(|p| p.is_finite()));
    Ok(prices)
}

/// Round a numerical price proposal to a fine dyadic grid. Only the original
/// strict verifier can accept it. Keep supplied free-column stationarity
/// exact, so the repair cannot mask a wrong multiplier on an open equality.
pub(crate) fn grid_dual_bound(
    model: &Model,
    bounds: &Bounds,
    prices: &[f64],
) -> Result<Option<(Vec<f64>, f64)>> {
    const GRID: f64 = (1u64 << 44) as f64;
    if model.nnz() > 100_000 || prices.iter().any(|p| !p.is_finite()) {
        return Ok(None);
    }
    let free_columns =
        (0..model.n()).filter(|&j| !bounds.lower[j].is_finite() && !bounds.upper[j].is_finite());
    for (k, j) in free_columns.enumerate() {
        if k >= 4 || exact_residual(model, prices, j).is_none_or(|r| !r.is_zero()) {
            return Ok(None);
        }
    }
    let repaired: Vec<_> = prices
        .iter()
        .map(|&p| {
            // Above this range a binary64 value is already on the grid.
            if p.abs() >= 512. {
                p
            } else {
                (p * GRID).round() / GRID
            }
        })
        .collect();
    if repaired == prices {
        return Ok(None);
    }
    let verified = safe_dual_bound_with_bounds(model, bounds, &repaired)?;
    Ok(verified
        .bound
        .filter(|b| b.is_finite())
        .map(|b| (repaired, b)))
}

fn exact_residual(model: &Model, prices: &[f64], j: usize) -> Option<Dy> {
    let matrix = model.matrix();
    let mut residual = Dy::from_f64(oriented(model, model.objective()[j]))?;
    for (i, &price) in prices.iter().enumerate().filter(|(_, y)| **y != 0.) {
        let row = matrix.pattern.indptr[i]..matrix.pattern.indptr[i + 1];
        if let Ok(k) = matrix.pattern.indices[row.clone()].binary_search(&j) {
            residual = residual.sub(
                &Dy::from_f64(oriented(model, price))?
                    .mul(&Dy::from_f64(matrix.values[row.start + k])?)?,
            )?;
        }
    }
    Some(residual)
}

// A bounded exact retry resolves cancellation at an infinite endpoint. It
// also handles a Farkas multiplier with an interval straddling exact zero.
fn exact_bound(node: &Node<'_>, prices: &[f64], farkas: bool, budget: &Budget<'_>) -> Option<f64> {
    let Node { model, bounds, .. } = *node;
    if model
        .n()
        .saturating_add(model.m())
        .saturating_add(model.nnz())
        > 32_768
    {
        return None;
    }
    let orient = |v| if farkas { v } else { oriented(model, v) };
    let mut total = Dy::from_f64(if farkas {
        0.
    } else {
        orient(model.objective_offset())
    })?;
    let mut residual: Vec<_> = if farkas {
        vec![Dy::zero(); model.n()]
    } else {
        model
            .objective()
            .iter()
            .map(|&c| Dy::from_f64(orient(c)))
            .collect::<Option<_>>()?
    };
    let work = rational::work();
    let matrix = model.matrix();
    for (i, &price) in prices.iter().enumerate() {
        if i % 16 == 0
            && (budget.stop().is_some() || rational::work().saturating_sub(work) > 1_000_000)
        {
            return None;
        }
        if price == 0. {
            continue;
        }
        let y = orient(price);
        let side = if y > 0. {
            model.rows().lower[i]
        } else {
            model.rows().upper[i]
        };
        let y = Dy::from_f64(y)?;
        total = total.add(&y.mul(&Dy::from_f64(side)?)?)?;
        for k in matrix.pattern.indptr[i]..matrix.pattern.indptr[i + 1] {
            let r = &mut residual[matrix.pattern.indices[k]];
            *r = r.sub(&y.mul(&Dy::from_f64(matrix.values[k])?)?)?;
        }
    }
    for (j, r) in residual.iter().enumerate().filter(|(_, r)| !r.is_zero()) {
        let endpoint = if r.is_positive() {
            bounds.lower[j]
        } else {
            bounds.upper[j]
        };
        total = total.add(&r.mul(&Dy::from_f64(endpoint)?)?)?;
    }
    total.bracket().map(|v| v.0)
}

/// A checked finite bound rules out an unbounded LP below it. Prices remain
/// advice, and an open endpoint must pass the same exact check as usual.
pub(crate) fn checked_recession_bound(
    node: &Node<'_>,
    prices: &[f64],
    budget: &Budget<'_>,
) -> Result<Option<f64>> {
    if prices.iter().any(|price| !price.is_finite()) || budget.stop().is_some() {
        return Ok(None);
    }
    let report = safe_dual_bound_with_bounds(node.model, node.bounds, prices)?;
    let bound = report.bound.map(|value| oriented(node.model, value));
    let checked = if report.status == SafeBoundStatus::UnboundedVariable {
        bound.or_else(|| exact_bound(node, prices, false, budget))
    } else {
        bound
    };
    Ok(checked.filter(|value| value.is_finite()))
}

fn checked_farkas(node: &Node<'_>, prices: &[f64], budget: &Budget<'_>) -> Result<Option<f64>> {
    let margin = safe_farkas_margin(node.model, node.bounds, prices)?;
    let exact = (margin.status == SafeBoundStatus::UnboundedVariable && budget.stop().is_none())
        .then(|| exact_bound(node, prices, true, budget))
        .flatten();
    Ok(margin.bound.or(exact).filter(|&b| b > 0.))
}

/// Row prices whose Farkas margin is verified positive, with that margin.
pub(crate) fn verified_farkas(
    node: &Node<'_>,
    lp: &Lp,
    budget: &Budget<'_>,
) -> Result<Option<(Vec<f64>, f64)>> {
    let Some(mut prices) = lp.infeasibility_prices(node.model) else {
        return Ok(None);
    };
    for _ in 0..2 {
        if let Some(bound) = checked_farkas(node, &prices, budget)? {
            return Ok(Some((prices, bound)));
        }
        prices.iter_mut().for_each(|y| *y = -*y);
    }
    Ok(None)
}

pub(crate) fn infeasible(
    node: &Node<'_>,
    lp: &Lp,
    budget: &Budget<'_>,
    recovery: Option<&mut Certificates>,
) -> Result<bool> {
    let Some(mut prices) = lp.infeasibility_prices(node.model) else {
        return Ok(false);
    };
    for _ in 0..2 {
        if let Some(bound) = checked_farkas(node, &prices, budget)? {
            #[cfg(feature = "decision-capture")]
            capture(node, bound, "farkas", &prices);
            let _ = bound;
            return Ok(true);
        }
        prices.iter_mut().for_each(|y| *y = -*y);
    }
    if let Some(recovery) = recovery.filter(|_| budget.settings.one_sided_farkas_repair) {
        recovery.repair_farkas(node, &prices, budget)
    } else {
        Ok(false)
    }
}

/// Verify a binary64 recession vector without ignoring tiny adverse terms.
/// The caller also needs a certified integer-feasible base point.
pub(crate) fn improving_direction(model: &Model, direction: &[f64], budget: &Budget<'_>) -> bool {
    if direction.len() != model.n() || budget.stop().is_some() {
        return false;
    }
    let Some(d): Option<Vec<_>> = direction.iter().map(|&v| Dy::from_f64(v)).collect() else {
        return false;
    };
    let b = model.variables();
    for (j, value) in d.iter().enumerate() {
        if !value.is_zero()
            && (model.kinds()[j].is_integral()
                || (value.is_positive() && b.upper[j].is_finite())
                || (value.is_negative() && b.lower[j].is_finite()))
        {
            return false;
        }
    }
    let a = model.matrix();
    for i in 0..model.m() {
        if i % 16 == 0 && budget.stop().is_some() {
            return false;
        }
        let terms = a.pattern.indptr[i]..a.pattern.indptr[i + 1];
        let Some(activity) = exact_dot(&d, terms.map(|k| (a.pattern.indices[k], a.values[k])))
        else {
            return false;
        };
        if (activity.is_positive() && model.rows().upper[i].is_finite())
            || (activity.is_negative() && model.rows().lower[i].is_finite())
        {
            return false;
        }
    }
    exact_dot(
        &d,
        model
            .objective()
            .iter()
            .enumerate()
            .map(|(j, &c)| (j, oriented(model, c))),
    )
    .is_some_and(|z| z.is_negative())
}

fn exact_dot(point: &[Dy], mut terms: impl Iterator<Item = (usize, f64)>) -> Option<Dy> {
    terms.try_fold(Dy::zero(), |sum, (j, c)| {
        sum.add(&point[j].mul(&Dy::from_f64(c)?)?)
    })
}

#[cfg(feature = "decision-capture")]
fn capture(node: &Node<'_>, bound: f64, source: &str, prices: &[f64]) {
    use crate::decision_capture as capture;
    if capture::enabled() {
        capture::write(
            "one_sided_bound",
            format!(
                "\"node\":{},\"depth\":{},\"rows\":{},\"source\":\"{}\",\"box\":{},\"bound\":{},\"row_duals\":{}",
                node.index,
                node.depth,
                node.model.m(),
                source,
                capture::boxed(node.bounds),
                capture::hex(bound),
                capture::floats(prices),
            ),
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use lp_ip_craft::{CancellationToken, CsrMatrix, ModelData, Sense, VariableKind};
    use std::time::Instant;

    #[test]
    fn only_a_checked_finite_bound_can_contradict_recession() {
        let model = Model::new(ModelData {
            sense: Sense::Minimize,
            objective: vec![-1., 0.],
            objective_offset: 0.,
            variables: Bounds::new(vec![0.; 2], vec![f64::INFINITY, 1.]),
            kinds: vec![VariableKind::Continuous, VariableKind::Binary],
            matrix: CsrMatrix::from_dense(1, 2, &[1., 0.]).unwrap(),
            rows: Bounds::new(vec![f64::NEG_INFINITY], vec![10.]),
        })
        .unwrap();
        let budget = Budget {
            start: Instant::now(),
            settings: &NativeOptions::default(),
            cancel: &CancellationToken::default(),
            pivots: 0,
        };
        let node = Node {
            model: &model,
            bounds: model.variables(),
            #[cfg(feature = "decision-capture")]
            index: 0,
            depth: 0,
        };
        assert_eq!(
            checked_recession_bound(&node, &[0.], &budget).unwrap(),
            None
        );
        assert_eq!(
            checked_recession_bound(&node, &[f64::NAN], &budget).unwrap(),
            None
        );
        let bound = checked_recession_bound(&node, &[-1.], &budget)
            .unwrap()
            .expect("the row price cancels the open column's reduced cost");
        assert!(bound <= -10. && bound > -10.000001);
    }

    #[test]
    fn rounded_dual_proposal_must_retain_free_column_stationarity() {
        let model = Model::new(ModelData {
            sense: Sense::Minimize,
            objective: vec![0., 0.],
            objective_offset: 0.,
            variables: Bounds::new(vec![f64::NEG_INFINITY, 0.], vec![f64::INFINITY; 2]),
            kinds: vec![VariableKind::Continuous; 2],
            matrix: CsrMatrix::from_dense(3, 2, &[0., 1., 0., 1., 1., 0.]).unwrap(),
            rows: Bounds::new(
                vec![4., f64::NEG_INFINITY, 0.],
                vec![f64::INFINITY, 4., f64::INFINITY],
            ),
        })
        .unwrap();
        let price = 1. + f64::EPSILON;
        let prices = [price, -1., 0.];
        let bounds = model.variables();
        assert_eq!(
            safe_dual_bound_with_bounds(&model, bounds, &prices)
                .unwrap()
                .status,
            SafeBoundStatus::UnboundedVariable
        );
        let (adjusted, bound) = grid_dual_bound(&model, bounds, &prices).unwrap().unwrap();
        assert_eq!(adjusted, [1., -1., 0.]);
        assert!(bound <= 0. && bound > -1e-10);
        let altered = [price, -1., 2f64.powi(-40)];
        assert_eq!(grid_dual_bound(&model, bounds, &altered).unwrap(), None);
    }

    #[test]
    fn rounded_farkas_prices_require_a_positive_checked_margin() {
        let cancel = CancellationToken::default();
        let settings = NativeOptions {
            one_sided_farkas_repair: true,
            ..Default::default()
        };
        let budget = Budget {
            start: Instant::now(),
            settings: &settings,
            cancel: &cancel,
            pivots: 0,
        };
        for extra_side in [true, false] {
            for upper in [1., 2.] {
                let (lower_side, upper_side) = if extra_side {
                    (f64::NEG_INFINITY, 4.)
                } else {
                    (0., f64::INFINITY)
                };
                let model = Model::new(ModelData {
                    sense: Sense::Minimize,
                    objective: vec![0.; 2],
                    objective_offset: 0.,
                    variables: Bounds::new(vec![0.; 2], vec![f64::INFINITY, 1.]),
                    kinds: vec![VariableKind::Continuous, VariableKind::Binary],
                    matrix: CsrMatrix::from_dense(3, 2, &[1., 0., 1., 0., 1., 1.]).unwrap(),
                    rows: Bounds::new(
                        vec![2., f64::NEG_INFINITY, lower_side],
                        vec![f64::INFINITY, upper, upper_side],
                    ),
                })
                .unwrap();
                let node = Node {
                    model: &model,
                    bounds: model.variables(),
                    #[cfg(feature = "decision-capture")]
                    index: 0,
                    depth: 0,
                };
                let prices = [1., -1., f64::EPSILON];
                assert_eq!(checked_farkas(&node, &prices, &budget).unwrap(), None);
                let mut certs = Certificates::default();
                assert_eq!(
                    certs.repair_farkas(&node, &prices, &budget).unwrap(),
                    upper == 1.
                );
                assert_eq!(certs.farkas_repaired, u64::from(upper == 1.));
                assert!(certs.farkas_repair_checks > 0);
            }
        }
    }
}
