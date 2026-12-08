//! Single-row propagation from HiGHS HighsDomain. See LICENSE-HiGHS.
use super::compensated::Compensated;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum BoundSide {
    Lower,
    Upper,
}

#[derive(Clone, Copy, Debug)]
pub struct DomainBox {
    pub lower: f64,
    pub upper: f64,
    pub integral: bool,
}

#[derive(Clone, Copy, Debug)]
pub struct BoundChange {
    pub column: usize,
    pub side: BoundSide,
    pub value: f64,
}

#[derive(Clone, Copy, Debug)]
pub struct PropagationOptions {
    pub feasibility: f64,
    pub epsilon: f64,
}

#[derive(Debug)]
pub struct Propagation {
    pub finite_activity: f64,
    pub infinite: usize,
    pub changes: Vec<BoundChange>,
}

fn contribution_bound(columns: &[DomainBox], j: usize, a: f64, minimum: bool) -> f64 {
    if (a > 0.) == minimum {
        columns[j].lower
    } else {
        columns[j].upper
    }
}

pub(super) fn row_activity(
    columns: &[DomainBox],
    entries: &[(usize, f64)],
    minimum: bool,
) -> (Compensated, usize) {
    let mut activity = Compensated::new(0.);
    let mut infinite = 0;
    for &(j, a) in entries {
        let bound = contribution_bound(columns, j, a, minimum);
        if bound.is_finite() {
            activity.add_product(a, bound);
        } else {
            infinite += 1;
        }
    }
    let normalized = activity.value();
    activity.lo -= normalized - activity.hi;
    activity.hi = normalized;
    (activity, infinite)
}

pub fn row_propagation(
    columns: &[DomainBox],
    entries: &[(usize, f64)],
    rhs: f64,
    side: BoundSide,
    options: PropagationOptions,
) -> Propagation {
    let upper = side == BoundSide::Upper;
    let (activity, infinite) = row_activity(columns, entries, upper);
    let mut changes = Vec::new();
    if infinite <= 1 && rhs.is_finite() {
        for &(j, a) in entries {
            let bound = contribution_bound(columns, j, a, upper);
            let mut residual = activity;
            if infinite == 1 {
                if bound.is_finite() {
                    continue;
                }
            } else {
                residual.add_product(-a, bound);
            }
            residual.hi = -residual.hi;
            residual.lo = -residual.lo;
            residual.add(rhs);
            let candidate = residual.divide(a);
            if candidate.value().abs() * 1e-14 > options.feasibility {
                continue;
            }
            let side = if (a > 0.) == upper {
                BoundSide::Upper
            } else {
                BoundSide::Lower
            };
            if let Some(value) = adjust(columns[j], side, candidate, options) {
                changes.push(BoundChange {
                    column: j,
                    side,
                    value,
                });
            }
        }
    }
    Propagation {
        finite_activity: activity.value(),
        infinite,
        changes,
    }
}

fn adjust(
    column: DomainBox,
    side: BoundSide,
    mut candidate: Compensated,
    options: PropagationOptions,
) -> Option<f64> {
    let upper = side == BoundSide::Upper;
    let direction = if upper { -1. } else { 1. };
    let (current, opposite) = if upper {
        (column.upper, column.lower)
    } else {
        (column.lower, column.upper)
    };
    let mut bound = candidate.value();
    if column.integral {
        candidate.add(-direction * options.feasibility);
        bound = round_bound(candidate, upper);
        let improvement = direction * (bound - current);
        return (improvement > 0. && improvement > 1000. * options.feasibility * bound.abs())
            .then_some(bound);
    }
    if opposite.is_finite() {
        candidate.add(-opposite);
        if candidate.value().abs() <= options.epsilon {
            bound = opposite;
        }
    }
    if current.is_infinite() {
        return Some(bound);
    }
    let improvement = direction * (bound - current);
    let scale = if opposite.is_finite() {
        column.upper - column.lower
    } else {
        current.abs().max(bound.abs())
    };
    (direction * (bound - direction * 1000. * options.feasibility) > direction * current
        && improvement / scale >= 0.3)
        .then_some(bound)
}

pub(super) fn round_bound(mut value: Compensated, upper: bool) -> f64 {
    let operation = if upper { f64::floor } else { f64::ceil };
    let integral = operation(value.value());
    value.add(-integral);
    // Converting the two rounded components yields positive zero.
    (integral + operation(value.value())) + 0.
}
