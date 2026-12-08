//! Serial randomized rounding from HiGHS 1.16.0. See LICENSE-HiGHS.
use super::highs_hash::tie_hash;
use super::{BoundChange, BoundSide, DomainReason, DomainRecord, HighsRandom, ModelDomain};

#[derive(Clone, Copy)]
pub struct RoundCandidate {
    pub column: usize,
    pub locks: [usize; 2],
    pub implications: [usize; 2],
}

pub struct RoundStep<'a> {
    pub column: usize,
    pub value: f64,
    pub infeasible: bool,
    pub changes: &'a [DomainRecord],
}

pub fn rounding_order(domain: &ModelDomain, tolerance: f64) -> Vec<RoundCandidate> {
    let mut locks = vec![[0, 0]; domain.columns.len()];
    for row in domain.rows() {
        for &(column, a) in &row.entries {
            if row.upper.is_finite() {
                locks[column][usize::from(a < 0.)] += 1;
            }
            if row.lower.is_finite() {
                locks[column][usize::from(a > 0.)] += 1;
            }
        }
    }
    let mut order: Vec<_> = domain
        .columns
        .iter()
        .enumerate()
        .filter(|(_, column)| column.integral)
        .map(|(column, _)| RoundCandidate {
            column,
            locks: locks[column],
            implications: [
                domain.binary_degree(column, true),
                domain.binary_degree(column, false),
            ],
        })
        .collect();
    let score = |[up, down]: [usize; 2]| (tolerance + up as f64) * (tolerance + down as f64);
    order.sort_unstable_by(|a, b| {
        score(b.locks)
            .total_cmp(&score(a.locks))
            .then_with(|| score(b.implications).total_cmp(&score(a.implications)))
            .then_with(|| tie_hash(0, b.column).cmp(&tie_hash(0, a.column)))
            .then_with(|| b.column.cmp(&a.column))
    });
    order
}

pub fn randomized_rounding(
    domain: &mut ModelDomain,
    point: &[f64],
    order: &[RoundCandidate],
    random: &mut HighsRandom,
    tolerance: f64,
    mut observe: impl FnMut(RoundStep<'_>),
) -> bool {
    if domain.conflict.is_some() {
        return false;
    }
    for &RoundCandidate {
        column,
        locks: [up, down],
        ..
    } in order
    {
        let bounds = domain.columns[column];
        let value = if up == 0 {
            (point[column] - tolerance).ceil()
        } else if down == 0 {
            (point[column] + tolerance).floor()
        } else {
            (point[column] + random.real(0.1, 0.9)).floor()
        };
        let value = value.min(bounds.upper).max(bounds.lower);
        let start = domain.changes.len();
        fix_rounding_column(domain, column, value);
        let infeasible = domain.conflict.is_some();
        observe(RoundStep {
            column,
            value,
            infeasible,
            changes: &domain.changes[start..],
        });
        if infeasible {
            return false;
        }
    }
    true
}

pub fn central_rounding(
    point: &[f64],
    center: &[f64],
    order: &[RoundCandidate],
    tolerance: f64,
    mut try_point: impl FnMut(f64, &[f64]) -> bool,
) {
    assert_eq!(point.len(), center.len());
    let mut rounded = vec![0.; point.len()];
    let mut alpha = 0.;
    while alpha < 1. {
        let mut next_alpha = 1.;
        let mut reached_center = true;
        for &RoundCandidate {
            column,
            locks: [up, down],
            ..
        } in order
        {
            let from = point[column];
            let to = center[column];
            rounded[column] = if up == 0 {
                (from.max(to) - tolerance).ceil()
            } else if down == 0 {
                (from.min(to) + tolerance).floor()
            } else {
                let value = ((1. - alpha) * from + alpha * to + 0.5).floor();
                if value != (to + 0.5).floor() {
                    reached_center = false;
                    let change = (value + 0.5 + tolerance - from) / (to - from).abs();
                    if change < next_alpha && change > alpha + 1e-2 {
                        next_alpha = change;
                    }
                }
                value
            };
        }
        if try_point(alpha, &rounded) || reached_center {
            break;
        }
        alpha = next_alpha;
    }
}

pub fn fix_rounding_column(domain: &mut ModelDomain, column: usize, value: f64) {
    let bounds = domain.columns[column];
    let value = value.min(bounds.upper).max(bounds.lower);
    if bounds.lower < value {
        domain.change_bound(
            BoundChange {
                column,
                side: BoundSide::Lower,
                value,
            },
            DomainReason::Branch,
        );
        domain.propagate();
    }
    if domain.conflict.is_none() && domain.columns[column].upper > value {
        domain.change_bound(
            BoundChange {
                column,
                side: BoundSide::Upper,
                value,
            },
            DomainReason::Branch,
        );
    }
    domain.propagate();
}
