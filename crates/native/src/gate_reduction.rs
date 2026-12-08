//! Certify increasing objective-free binary children to their gate variable.

use crate::{Budget, dyadic::Dy};
use lp_ip_craft::{Model, Tolerances};

const MAX_SCAN_ENTRIES: usize = 2_000_000;
const MAX_GATE_ROW: usize = 1_024;

#[derive(Clone, Copy)]
enum BlockingRows {
    None,
    Single(usize),
    Multiple,
}

fn scan_row(entries: usize, budget: &Budget<'_>) -> bool {
    if budget.stop().is_some() {
        return false;
    }
    #[cfg(feature = "work-budget")]
    if !crate::work_budget::charge(crate::WorkKind::Propagation, entries as u64 + 1) {
        return false;
    }
    let _ = entries;
    true
}

/// Return disjoint substitutions `child = parent`. Every returned child
/// appears positively in one upper gate row and can increase in every other
/// row. The gate admits all children at one when the parent is one, and
/// forces them to zero when the parent is zero.
pub(crate) fn pairs(
    model: &Model,
    tolerances: &Tolerances,
    budget: &Budget<'_>,
) -> Vec<(usize, usize)> {
    if model
        .nnz()
        .saturating_add(model.m())
        .saturating_mul(2)
        .saturating_add(model.n())
        > MAX_SCAN_ENTRIES
        || !scan_row(model.n(), budget)
    {
        return Vec::new();
    }
    let Some((feasibility, integrality)) =
        Dy::from_f64(tolerances.feasibility).zip(Dy::from_f64(tolerances.integrality))
    else {
        return Vec::new();
    };
    let Some(child_min) = Dy::from_f64(1.)
        .and_then(|one| one.sub(&integrality))
        .and_then(|low| low.add(&feasibility))
    else {
        return Vec::new();
    };
    let matrix = model.matrix();
    let rows = model.rows();
    let bounds = model.variables();
    let mut blocking = vec![BlockingRows::None; model.n()];
    for i in 0..model.m() {
        let range = matrix.pattern.indptr[i]..matrix.pattern.indptr[i + 1];
        if !scan_row(range.len(), budget) {
            return Vec::new();
        }
        for (entry, k) in range.enumerate() {
            if entry & 4095 == 0 && budget.stop().is_some() {
                return Vec::new();
            }
            let j = matrix.pattern.indices[k];
            let a = matrix.values[k];
            if (a > 0. && rows.upper[i].is_finite()) || (a < 0. && rows.lower[i].is_finite()) {
                blocking[j] = match blocking[j] {
                    BlockingRows::None => BlockingRows::Single(i),
                    _ => BlockingRows::Multiple,
                };
            }
        }
    }
    let bounded_binary =
        |j: usize| model.kinds()[j].is_integral() && bounds.lower[j] >= 0. && bounds.upper[j] <= 1.;
    let free_binary =
        |j: usize| bounded_binary(j) && bounds.lower[j] == 0. && bounds.upper[j] == 1.;
    let mut parents = vec![false; model.n()];
    let mut pairs = Vec::new();
    for i in 0..model.m() {
        let range = matrix.pattern.indptr[i]..matrix.pattern.indptr[i + 1];
        if !scan_row(range.len(), budget) {
            return Vec::new();
        }
        if rows.lower[i].is_finite()
            || rows.upper[i] != 0.
            || !(2..=MAX_GATE_ROW).contains(&range.len())
        {
            continue;
        }
        let terms = range.map(|k| (matrix.pattern.indices[k], matrix.values[k]));
        let gate = terms.clone().try_fold(
            (None, Dy::zero(), Dy::zero()),
            |(parent, total, positive), (j, a)| {
                if a == 0. {
                    Some((parent, total, positive))
                } else if a > 0. && bounded_binary(j) {
                    let upper = Dy::from_f64(bounds.upper[j])?;
                    let a = Dy::from_f64(a)?;
                    Some((parent, total.add(&a.mul(&upper)?)?, positive.add(&a)?))
                } else if a < 0. && parent.is_none() && free_binary(j) {
                    Some((Some((j, Dy::from_f64(-a)?)), total, positive))
                } else {
                    None
                }
            },
        );
        let Some((Some((parent, capacity)), total, positive)) = gate else {
            continue;
        };
        if !total.cmp(&capacity).is_some_and(|order| order.is_le()) {
            continue;
        }
        // A near-integral parent at zero and child at one must also
        // violate this gate under the original feasibility tolerance.
        // Other gate columns can be as low as -feasibility.
        let Some(required) = capacity
            .mul(&integrality)
            .and_then(|loss| loss.add(&positive.mul(&feasibility)?))
            .and_then(|loss| loss.add(&feasibility))
        else {
            continue;
        };
        parents[parent] = true;
        pairs.extend(terms.filter_map(|(child, a)| {
            (a > 0.
                && free_binary(child)
                && model.objective()[child] == 0.
                && matches!(blocking[child], BlockingRows::Single(row) if row == i)
                && Dy::from_f64(a)
                    .and_then(|a| a.mul(&child_min)?.cmp(&required))
                    .is_some_and(|order| order.is_gt()))
            .then_some((parent, child))
        }));
    }
    // Keep every parent in original coordinates so each mapped child depends
    // on a surviving integral column.
    pairs.retain(|&(_, child)| !parents[child]);
    pairs
}
