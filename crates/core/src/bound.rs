//! Conservative Lagrangian bounds for the exact model represented by binary64
//! inputs. Unlike residual checks, these computations enclose rounding error.
//!
//! The derivation, assumptions and limitations are in
//! [`docs/safe-dual-bounds.md`](https://github.com/dietmarwo/LP-IP-craft/blob/main/docs/safe-dual-bounds.md).
//! This module neither validates an incumbent exactly nor certifies a solver's
//! search tree. It does not change the floating-point environment.

use crate::error::{Result, ensure, ensure_finite};
use crate::{Model, Sense};

/// Outcome of an independent dual-bound calculation, not a solver status.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum SafeBoundStatus {
    /// A finite conservative bound was computed.
    Finite,
    /// A nonzero multiplier selects an infinite row bound.
    UnboundedRow,
    /// The residual enclosure cannot be bounded over an infinite variable side.
    UnboundedVariable,
    /// An intermediate enclosure or outward sum was not finite.
    ArithmeticOverflow,
    /// The current arithmetic environment fails the gradual-underflow probes.
    UnsupportedArithmetic,
}

impl SafeBoundStatus {
    /// Stable lowercase name used by the Python API.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Finite => "finite",
            Self::UnboundedRow => "unbounded_row",
            Self::UnboundedVariable => "unbounded_variable",
            Self::ArithmeticOverflow => "arithmetic_overflow",
            Self::UnsupportedArithmetic => "unsupported_arithmetic",
        }
    }
}

/// Result of [`safe_dual_bound`]. An unavailable bound is never an assertion
/// that the optimization problem is unbounded or infeasible.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SafeDualBound {
    /// Lower bound for minimization, upper bound for maximization, including
    /// the objective offset. Present exactly when status is `Finite`.
    pub bound: Option<f64>,
    /// Why the calculation succeeded or could not supply a finite bound.
    pub status: SafeBoundStatus,
    /// Zero-based row/variable index for `UnboundedRow`/`UnboundedVariable`;
    /// `None` for all other outcomes.
    pub index: Option<usize>,
}

/// Computes a conservative bound from arbitrary finite row multipliers in
/// the [`crate::Duals`] original-sense convention. No primal point, reduced
/// costs, solver status or feasibility tolerance is needed.
///
/// For minimization, with `r = c - A^T y`, the bound is an outward-rounded
/// lower enclosure of `c0 + sum inf(y[i] * row[i]) + sum inf(r[j] * x[j])`,
/// where each infimum uses the model's row or variable interval. Maximization
/// is handled by exact sign reversal. Integrality is relaxed, so the bound
/// is also valid for every feasible integer point of a MIP.
///
/// Validity refers to the exact real model whose coefficients are the stored
/// binary64 values. Standard IEEE binary64 arithmetic with gradual underflow
/// is required; do not build with fast-math or change that environment during
/// the call. Lightweight probes reject flush-to-zero/denormals-are-zero modes.
/// This is not an exact primal certificate or a safe pruning decision.
///
/// Bounds may be weak or unavailable. With duals from an LP solver, a column
/// with an infinite bound usually makes the result `UnboundedVariable`: its
/// exact residual must have the safe sign (be exactly zero for a free column),
/// and solver duals meet that only to the solver's tolerance, so the exact
/// Lagrangian bound of those duals is often infinite itself. Request the duals
/// from an LP whose one-sided costs are shifted by a small margin (see
/// [`docs/safe-dual-bounds.md`](https://github.com/dietmarwo/LP-IP-craft/blob/main/docs/safe-dual-bounds.md)), or give free columns finite bounds.
///
/// Runs in O(nnz + n + m) time and O(n) extra memory. Invalid multiplier
/// length/nonfinite entries return [`crate::Error::InvalidInput`]. Arithmetic
/// failure instead returns a typed result without a bound.
pub fn safe_dual_bound(model: &Model, row_duals: &[f64]) -> Result<SafeDualBound> {
    safe_dual_bound_with_bounds(model, model.variables(), row_duals)
}

/// Conservative dual bound using replacement variable bounds. The matrix,
/// objective and rows are borrowed unchanged; bounds are validated first.
pub fn safe_dual_bound_with_bounds(
    model: &Model,
    bounds: &crate::Bounds,
    row_duals: &[f64],
) -> Result<SafeDualBound> {
    checked_bound(model, bounds, row_duals, false)
}

/// Enclose the minimum of `yᵀ(s - A x)` over the given column bounds and
/// the model's row bounds on `s`. Any strictly positive returned value
/// proves a contradiction, since a feasible point has `s = A x`.
///
/// Multipliers use minimization signs regardless of the model's objective.
/// A nonpositive or unavailable margin gives no infeasibility conclusion.
pub fn safe_farkas_margin(
    model: &Model,
    bounds: &crate::Bounds,
    multipliers: &[f64],
) -> Result<SafeDualBound> {
    checked_bound(model, bounds, multipliers, true)
}

fn checked_bound(
    model: &Model,
    bounds: &crate::Bounds,
    row_duals: &[f64],
    farkas: bool,
) -> Result<SafeDualBound> {
    bounds.validate(model.n(), "replacement variable bounds")?;

    validate_prices(model, row_duals)?;
    if !gradual_underflow() {
        return Ok(unavailable(SafeBoundStatus::UnsupportedArithmetic, None));
    }
    Ok(match compute(model, bounds, row_duals, farkas) {
        Ok(bound) => SafeDualBound {
            bound: Some(bound),
            status: SafeBoundStatus::Finite,
            index: None,
        },
        Err((status, index)) => unavailable(status, index),
    })
}

/// Reusable row-price enclosures for verifying arbitrary boxes of one model.
/// Construct new prices after changing the objective, rows, or multipliers.
/// Rechecking costs O(n) and uses the same summation order as a fresh check.
pub struct PreparedDualPrices {
    sense: Sense,
    columns: usize,
    constant: std::result::Result<f64, Failure>,
    residual: Vec<Interval>,
}

impl PreparedDualPrices {
    /// Prepare the immutable part of the bound in original model units.
    pub fn new(model: &Model, row_duals: &[f64]) -> Result<Self> {
        validate_prices(model, row_duals)?;
        let (constant, residual) = if gradual_underflow() {
            prepare(model, row_duals, false)
                .map_or_else(|failure| (Err(failure), Vec::new()), |(c, r)| (Ok(c), r))
        } else {
            (
                Err((SafeBoundStatus::UnsupportedArithmetic, None)),
                Vec::new(),
            )
        };
        Ok(Self {
            sense: model.sense(),
            columns: model.n(),
            constant,
            residual,
        })
    }

    /// Check the replacement box, which must belong to the prepared model.
    pub fn bound(&self, bounds: &crate::Bounds) -> Result<SafeDualBound> {
        bounds.validate(self.columns, "replacement variable bounds")?;
        let constant = match self.constant {
            Ok(c) => c,
            Err((status, index)) => return Ok(unavailable(status, index)),
        };
        if !gradual_underflow() {
            return Ok(unavailable(SafeBoundStatus::UnsupportedArithmetic, None));
        }
        Ok(match sum_terms(constant, &self.residual, bounds) {
            Ok(bound) => SafeDualBound {
                bound: Some(if self.sense == Sense::Minimize {
                    bound
                } else {
                    -bound
                }),
                status: SafeBoundStatus::Finite,
                index: None,
            },
            Err((status, index)) => unavailable(status, index),
        })
    }
}

fn validate_prices(model: &Model, prices: &[f64]) -> Result<()> {
    ensure(prices.len() == model.m(), || {
        format!(
            "row duals: expected {} entries, got {}",
            model.m(),
            prices.len()
        )
    })?;
    ensure_finite(prices, "row duals")
}

/// Reusable conservative Lagrangian bound for fixed matrix, objective, rows and
/// multipliers, with independently mutable variable intervals.
///
/// Construction costs O(nnz+n+m); [`Self::set_bound`] costs O(log n), and
/// [`Self::bound`] costs O(1). Storage is O(n). Every residual interval and
/// partial sum encloses rounding error, just as in [`safe_dual_bound`]. A balanced
/// sum tree uses a different addition order, so last bits and failure precedence
/// can differ from the fresh calculation. Neither result dominates the other.
/// Infinite/overflowing variable contributions can recover after a bound update;
/// failure while preparing the immutable row terms cannot recover.
///
/// The IEEE environment must remain unchanged throughout this object's lifetime;
/// do not use fast-math. Probes reject unsupported arithmetic, without changing
/// the environment. This object owns its data; modifying the source model or
/// multipliers does not modify it. Construct a new object for new coefficients.
pub struct PreparedDualBound {
    sense: Sense,
    residual: Vec<Interval>,
    constant: std::result::Result<f64, Failure>,
    leaves: usize,
    tree: Vec<std::result::Result<f64, Failure>>,
}

impl PreparedDualBound {
    /// Validate inputs and prepare outward-rounded residuals and bound terms.
    pub fn new(model: &Model, bounds: &crate::Bounds, row_duals: &[f64]) -> Result<Self> {
        bounds.validate(model.n(), "replacement variable bounds")?;
        validate_prices(model, row_duals)?;
        let prepared = if gradual_underflow() {
            prepare(model, row_duals, false)
        } else {
            Err((SafeBoundStatus::UnsupportedArithmetic, None))
        };
        let (constant, residual) = match prepared {
            Ok((constant, residual)) => (Ok(constant), residual),
            Err(failure) => (Err(failure), vec![Interval::point(0.); model.n()]),
        };
        let leaves = model
            .n()
            .max(1)
            .checked_next_power_of_two()
            .ok_or_else(|| crate::Error::InvalidInput("too many bound contributions".into()))?;
        let slots = leaves
            .checked_mul(2)
            .ok_or_else(|| crate::Error::InvalidInput("too many bound contributions".into()))?;
        let mut tree = vec![Ok(0.); slots];
        if constant.is_ok() {
            for j in 0..model.n() {
                tree[leaves + j] = variable_term(j, residual[j], bounds.lower[j], bounds.upper[j]);
            }
            for at in (1..leaves).rev() {
                tree[at] = combine(tree[2 * at], tree[2 * at + 1]);
            }
        }
        Ok(Self {
            sense: model.sense(),
            residual,
            constant,
            leaves,
            tree,
        })
    }

    /// Replace one variable interval. Invalid inputs leave the object unchanged.
    /// Arithmetic failures are reported by [`Self::bound`], not as input errors.
    pub fn set_bound(&mut self, j: usize, lower: f64, upper: f64) -> Result<()> {
        ensure(j < self.residual.len(), || {
            format!("bound variable {j} out of range")
        })?;
        ensure(
            !lower.is_nan()
                && !upper.is_nan()
                && lower != f64::INFINITY
                && upper != f64::NEG_INFINITY
                && lower <= upper,
            || format!("replacement variable bounds: entry {j} has lower={lower}, upper={upper}"),
        )?;
        if !gradual_underflow() {
            self.constant = Err((SafeBoundStatus::UnsupportedArithmetic, None));
        }
        if self.constant.is_ok() {
            let mut at = self.leaves + j;
            self.tree[at] = variable_term(j, self.residual[j], lower, upper);
            while at > 1 {
                at /= 2;
                self.tree[at] = combine(self.tree[2 * at], self.tree[2 * at + 1]);
            }
        }
        Ok(())
    }

    /// Read the current conservative bound, including its typed failure reason.
    pub fn bound(&self) -> SafeDualBound {
        if !gradual_underflow() {
            return unavailable(SafeBoundStatus::UnsupportedArithmetic, None);
        }
        match combine(self.constant, self.tree[1]) {
            Ok(total) => SafeDualBound {
                bound: Some(if self.sense == Sense::Minimize {
                    total
                } else {
                    -total
                }),
                status: SafeBoundStatus::Finite,
                index: None,
            },
            Err((status, index)) => unavailable(status, index),
        }
    }

    /// Residual enclosure in minimization orientation, including for a column
    /// whose infinite side prevents a finite bound. Unavailable if the row
    /// terms or residuals could not be prepared.
    pub fn residual_interval(&self, j: usize) -> Option<(f64, f64)> {
        self.constant.ok()?;
        self.residual.get(j).map(|r| (r.lo, r.hi))
    }
}

fn combine(
    a: std::result::Result<f64, Failure>,
    b: std::result::Result<f64, Failure>,
) -> std::result::Result<f64, Failure> {
    Ok(addition(a?, b?).ok_or(OVERFLOW)?.lo)
}

fn unavailable(status: SafeBoundStatus, index: Option<usize>) -> SafeDualBound {
    SafeDualBound {
        bound: None,
        status,
        index,
    }
}

type Failure = (SafeBoundStatus, Option<usize>);
const OVERFLOW: Failure = (SafeBoundStatus::ArithmeticOverflow, None);

fn prepare(
    model: &Model,
    y: &[f64],
    farkas: bool,
) -> std::result::Result<(f64, Vec<Interval>), Failure> {
    let orient = |v: f64| {
        if farkas || model.sense() == Sense::Minimize {
            v
        } else {
            -v
        }
    };
    let (mut total, mut residual) = if farkas {
        (0., vec![Interval::point(0.); model.n()])
    } else {
        (
            orient(model.objective_offset()),
            model
                .objective()
                .iter()
                .map(|&c| Interval::point(orient(c)))
                .collect(),
        )
    };
    let matrix = model.matrix();
    for (i, &original) in y.iter().enumerate() {
        let v = orient(original);
        if v == 0.0 {
            continue; // Includes free rows with zero multipliers, no 0 * inf.
        }
        let selected = if v > 0.0 {
            model.rows().lower[i]
        } else {
            model.rows().upper[i]
        };
        if !selected.is_finite() {
            return Err((SafeBoundStatus::UnboundedRow, Some(i)));
        }
        let row_term = product(v, selected).ok_or(OVERFLOW)?.lo;
        total = addition(total, row_term).ok_or(OVERFLOW)?.lo;
        for k in matrix.pattern.indptr[i]..matrix.pattern.indptr[i + 1] {
            let j = matrix.pattern.indices[k];
            let a = matrix.values[k];
            let p = product(a, v).ok_or(OVERFLOW)?;
            residual[j] = residual[j].subtract(p).ok_or(OVERFLOW)?;
        }
    }
    Ok((total, residual))
}

fn variable_term(j: usize, r: Interval, l: f64, u: f64) -> std::result::Result<f64, Failure> {
    if (l == f64::NEG_INFINITY && r.hi > 0.0) || (u == f64::INFINITY && r.lo < 0.0) {
        return Err((SafeBoundStatus::UnboundedVariable, Some(j)));
    }
    // A bilinear function attains its minimum at a corner of a finite
    // rectangle. Above, all unbounded directions with negative infimum
    // have been excluded. A wholly free box is possible only for r=[0,0].
    let mut term = f64::INFINITY;
    for x in [l, u].into_iter().filter(|x| x.is_finite()) {
        for coefficient in [r.lo, r.hi] {
            term = term.min(product(coefficient, x).ok_or(OVERFLOW)?.lo);
        }
    }
    if term == f64::INFINITY {
        debug_assert!(r.lo == 0.0 && r.hi == 0.0);
        term = 0.0;
    }
    Ok(term)
}

fn compute(
    model: &Model,
    bounds: &crate::Bounds,
    y: &[f64],
    farkas: bool,
) -> std::result::Result<f64, Failure> {
    let (constant, residual) = prepare(model, y, farkas)?;
    let total = sum_terms(constant, &residual, bounds)?;
    Ok(if farkas || model.sense() == Sense::Minimize {
        total
    } else {
        -total
    })
}

fn sum_terms(
    mut total: f64,
    residual: &[Interval],
    bounds: &crate::Bounds,
) -> std::result::Result<f64, Failure> {
    for (j, &r) in residual.iter().enumerate() {
        let term = variable_term(j, r, bounds.lower[j], bounds.upper[j])?;
        total = addition(total, term).ok_or(OVERFLOW)?.lo;
    }
    Ok(total)
}

#[derive(Clone, Copy, Debug)]
struct Interval {
    lo: f64,
    hi: f64,
}

impl Interval {
    fn point(v: f64) -> Self {
        Self { lo: v, hi: v }
    }

    fn subtract(self, other: Self) -> Option<Self> {
        Some(Self {
            lo: addition(self.lo, -other.hi)?.lo,
            hi: addition(self.hi, -other.lo)?.hi,
        })
    }
}

// Preserve only elementary exact identities. In every other case the two
// adjacent floats enclose the exact result, including a product rounded to 0.
// Reject nonfinite endpoints rather than claim a finite bound after overflow.
fn addition(a: f64, b: f64) -> Option<Interval> {
    if a == 0.0 {
        Some(Interval::point(b))
    } else if b == 0.0 {
        Some(Interval::point(a))
    } else if a == -b {
        Some(Interval::point(0.0))
    } else {
        enclose(a + b)
    }
}

fn product(a: f64, b: f64) -> Option<Interval> {
    if a == 0.0 || b == 0.0 {
        Some(Interval::point(0.0))
    } else if a == 1.0 {
        Some(Interval::point(b))
    } else if b == 1.0 {
        Some(Interval::point(a))
    } else if a == -1.0 {
        Some(Interval::point(-b))
    } else if b == -1.0 {
        Some(Interval::point(-a))
    } else {
        enclose(a * b)
    }
}

fn enclose(v: f64) -> Option<Interval> {
    if !v.is_finite() {
        return None;
    }
    let (lo, hi) = (next_down(v), -next_down(-v));
    (lo.is_finite() && hi.is_finite()).then_some(Interval { lo, hi })
}

// f64::next_down requires Rust 1.86; the crate supports 1.85. Input is finite.
fn next_down(v: f64) -> f64 {
    if v == 0.0 {
        -f64::from_bits(1)
    } else if v > 0.0 {
        f64::from_bits(v.to_bits() - 1)
    } else {
        f64::from_bits(v.to_bits() + 1)
    }
}

fn gradual_underflow() -> bool {
    // black_box prevents constant-folding the probes. No unsafe access to
    // thread-local hardware control words, and no environment mutation.
    use std::hint::black_box as bb;
    let normal_to_subnormal = bb(f64::MIN_POSITIVE) * bb(0.5);
    let tiny = bb(f64::from_bits(1));
    normal_to_subnormal.to_bits() == (1_u64 << 51)
        && (tiny + tiny).to_bits() == 2
        && (tiny * bb(2.0)).to_bits() == 2
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn neighbours_cover_zero_subnormal_and_extremes() {
        assert_eq!(next_down(0.0).to_bits(), (-f64::from_bits(1)).to_bits());
        assert_eq!(next_down(-0.0), -f64::from_bits(1));
        assert_eq!(next_down(f64::from_bits(1)), 0.0);
        assert_eq!(next_down(-f64::from_bits(1)), -f64::from_bits(2));
        assert_eq!(next_down(1.0).to_bits(), 1.0_f64.to_bits() - 1);
        assert_eq!(next_down(-1.0).to_bits(), (-1.0_f64).to_bits() + 1);
        assert_eq!(next_down(-f64::MAX), f64::NEG_INFINITY);
        assert!(gradual_underflow());
    }

    #[test]
    fn exact_identities_and_rounded_underflow() {
        let tiny = f64::from_bits(1);
        assert_eq!(addition(1.0, -1.0).unwrap().lo, 0.0);
        assert_eq!(product(tiny, -1.0).unwrap().lo, -tiny);
        let p = product(tiny, 0.5).unwrap();
        assert_eq!((p.lo, p.hi), (-tiny, tiny));
        assert!(product(f64::MAX, 2.0).is_none());
        assert!(addition(f64::MAX, f64::MAX).is_none());
        assert!(enclose(f64::MAX).is_none());
    }
}

#[cfg(test)]
mod prepared_price_tests {
    use super::*;
    use crate::{Bounds, CsrMatrix, ModelData, VariableKind};

    #[test]
    fn cached_prices_match_fresh_checks_across_sibling_boxes() {
        for sense in [Sense::Minimize, Sense::Maximize] {
            let orientation = if sense == Sense::Minimize { 1. } else { -1. };
            let model = Model::new(ModelData {
                sense,
                objective: vec![0.125 * orientation, orientation],
                objective_offset: 0.5,
                variables: Bounds::new(vec![0., 0.], vec![1., f64::INFINITY]),
                rows: Bounds::new(vec![2.], vec![f64::INFINITY]),
                matrix: CsrMatrix::from_dense(1, 2, &[3., 1.]).unwrap(),
                kinds: vec![VariableKind::Binary, VariableKind::Continuous],
            })
            .unwrap();
            for price in [0., 0.3, 1., 1.1, -1.] {
                let prices = [price * orientation];
                let prepared = PreparedDualPrices::new(&model, &prices).unwrap();
                for (a, b) in [(0., 1.), (1., 1.), (0., 0.), (0., 1.)] {
                    for upper in [2., f64::INFINITY] {
                        let bounds = Bounds::new(vec![a, 0.], vec![b, upper]);
                        assert_eq!(
                            prepared.bound(&bounds).unwrap(),
                            safe_dual_bound_with_bounds(&model, &bounds, &prices).unwrap()
                        );
                    }
                }
            }
        }
    }
}
