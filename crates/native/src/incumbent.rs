//! Conservative incumbent checks used for pruning, separate from tolerance
//! acceptance. Equality rows may prevent certification; that disables pruning.
use lp_ip_craft::{Model, Sense};
#[inline]
fn down(v: f64) -> f64 {
    if v == 0.0 {
        -f64::from_bits(1)
    } else if v > 0.0 {
        f64::from_bits(v.to_bits() - 1)
    } else {
        f64::from_bits(v.to_bits() + 1)
    }
}
#[inline]
fn enclose(v: f64, exact: bool) -> Option<(f64, f64)> {
    let pair = if exact { (v, v) } else { (down(v), -down(-v)) };
    (pair.0.is_finite() && pair.1.is_finite()).then_some(pair)
}
/// An integer of magnitude at most 2^50. For such |v| the i64 conversion is
/// exact truncation, so this equals `v.fract() == 0.0` without a libm call
/// (baseline x86-64 has no rounding instruction); NaN and infinities fail.
#[inline]
fn small_integer(v: f64) -> bool {
    v.abs() <= 1_125_899_906_842_624.0 && (v as i64) as f64 == v
}
/// `v.fract() == 0.0` for finite `v`, without the libm call: every binary64
/// of magnitude at least 2^52 is an integer, and below that the i64
/// conversion is exact truncation.
#[inline]
pub(crate) fn is_integer(v: f64) -> bool {
    v.abs() >= 4_503_599_627_370_496.0 || (v as i64) as f64 == v
}

/// Suggest an integer vertex for a nearly integral continuous completion.
/// The caller independently checks feasibility and the objective.
pub(crate) fn near_integer_point(point: &[f64], tolerance: f64) -> Option<Vec<f64>> {
    let mut rounded = Vec::with_capacity(point.len());
    for &value in point {
        let integer = value.round();
        if !value.is_finite() || (value - integer).abs() > tolerance.min(1e-7) {
            return None;
        }
        rounded.push(integer);
    }
    Some(rounded)
}
/// Outward enclosure of `a * b`; None if not finite.
#[inline]
pub(crate) fn product(a: f64, b: f64) -> Option<(f64, f64)> {
    let v = a * b;
    enclose(
        v,
        a == 0.0
            || b == 0.0
            || a.abs() == 1.0
            || b.abs() == 1.0
            || (small_integer(a) && small_integer(b) && small_integer(v)),
    )
}
/// Outward enclosure of `a + b`; None if not finite.
#[inline]
pub(crate) fn add(a: f64, b: f64) -> Option<(f64, f64)> {
    let v = a + b;
    enclose(
        v,
        a == 0.0
            || b == 0.0
            || a == -b
            || (small_integer(a) && small_integer(b) && small_integer(v)),
    )
}
#[inline]
pub(crate) fn dot(terms: impl Iterator<Item = (f64, f64)>, offset: f64) -> Option<(f64, f64)> {
    let (mut lo, mut hi) = (offset, offset);
    for (a, b) in terms {
        let (l, u) = product(a, b)?;
        lo = add(lo, l)?.0;
        hi = add(hi, u)?.1;
    }
    Some((lo, hi))
}
/// A conservative objective upper endpoint in minimization orientation, only
/// if all original constraints are satisfied by the entire activity enclosure.
pub(crate) fn upper(model: &Model, x: &[f64]) -> Option<f64> {
    upper_with_bounds(model, model.variables(), x)
}
pub(crate) fn upper_with_bounds(
    model: &Model,
    bounds: &lp_ip_craft::Bounds,
    x: &[f64],
) -> Option<f64> {
    for (j, &v) in x.iter().enumerate() {
        if !v.is_finite()
            || v < bounds.lower[j]
            || v > bounds.upper[j]
            || (model.kinds()[j].is_integral() && !is_integer(v))
        {
            return None;
        }
    }
    // A zero entry of x contributes the exact product ±0 (model data are
    // finite), which leaves both endpoints unchanged, so it is skipped. Sparse
    // points such as packing incumbents then cost little more than a scan.
    let a = model.matrix();
    for i in 0..model.m() {
        let (lo, hi) = dot(
            (a.pattern.indptr[i]..a.pattern.indptr[i + 1])
                .map(|k| (a.values[k], x[a.pattern.indices[k]]))
                .filter(|&(_, v)| v != 0.0),
            0.0,
        )?;
        if lo < model.rows().lower[i] || hi > model.rows().upper[i] {
            return None;
        }
    }
    let s = if model.sense() == Sense::Minimize {
        1.0
    } else {
        -1.0
    };
    Some(
        dot(
            model
                .objective()
                .iter()
                .zip(x)
                .filter(|&(_, &v)| v != 0.0)
                .map(|(&c, &v)| (s * c, v)),
            s * model.objective_offset(),
        )?
        .1,
    )
}
/// Rounds an oriented objective bound up to the integer lattice.
///
/// A bound within `1e-6` above an integer stays at that integer. The search
/// reads the model's doubles exactly, while the result check accepts a point
/// that misses a row by the feasibility tolerance. With a right-hand side
/// such as `3.0000000000000004` the relaxation's value sits a few units in
/// the last place above the objective of the accepted integer point; a plain
/// `ceil` would then report a bound one above the optimum. The weaker
/// rounding is valid whenever the plain one is.
pub(crate) fn lattice_ceil(bound: f64) -> f64 {
    (bound - 1e-6).ceil()
}
/// Round a verified lower endpoint on a coarser, zero-offset integer lattice.
/// Within this range both neighboring integer multiples are represented exactly.
pub(crate) fn coarse_lattice_ceil(bound: f64, step: f64) -> f64 {
    const SAFE_MAGNITUDE: f64 = (1_u64 << 49) as f64;
    if !bound.is_finite() || bound.abs() + step >= SAFE_MAGNITUDE {
        return bound;
    }
    let screened = down(bound - 1e-6);
    let next = (screened / step).ceil() * step;
    if next - step < screened {
        bound.max(next)
    } else {
        bound
    }
}
/// The smallest unrounded lower bound worth verifying for cutoff pruning.
pub(crate) fn cutoff_screen(upper: f64, lattice: bool) -> f64 {
    if lattice {
        upper.ceil() - 1. + 1e-6
    } else {
        upper
    }
}
/// Sufficient conditions for an exactly representable integral objective.
/// Continuous columns can participate in constraints when their cost is zero.
pub(crate) fn integer_lattice(model: &Model) -> bool {
    model.objective_offset() == 0.0
        && model.is_mip()
        && model
            .objective()
            .iter()
            .zip(model.kinds())
            .all(|(&c, k)| c == 0. || k.is_integral())
        && model.objective().iter().all(|&v| small_integer(v))
        && model
            .objective()
            .iter()
            .enumerate()
            .map(|(j, &c)| {
                c.abs()
                    * model.variables().lower[j]
                        .abs()
                        .max(model.variables().upper[j].abs())
            })
            .sum::<f64>()
            < 562_949_953_421_312.0
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn elementary_enclosures() {
        assert_eq!(product(3., 7.), Some((21., 21.)));
        let x = product(0.1, 0.2).unwrap();
        assert!(x.0 <= 0.02 && x.1 >= 0.02 && x.0 < x.1);
        assert!(product(f64::MAX, 2.).is_none());
        assert_eq!(add(2., -2.), Some((0., 0.)));
    }
}

#[cfg(test)]
mod lattice_tests {
    use super::{coarse_lattice_ceil, lattice_ceil};

    #[test]
    fn coarse_lattice_rounds_verified_gaps_and_respects_old_endpoints() {
        assert_eq!(coarse_lattice_ceil(11., 5.), 15.);
        assert_eq!(coarse_lattice_ceil(-11., 5.), -10.);
        assert_eq!(coarse_lattice_ceil(-10., 5.), -10.);
        assert_eq!(coarse_lattice_ceil(10. + 1e-10, 5.), 10. + 1e-10);
        assert_eq!(coarse_lattice_ceil(1e16, 5.), 1e16);
    }

    #[test]
    fn bounds_a_hair_above_an_integer_stay_at_it() {
        for (bound, rounded) in [
            (35.13479829452206, 36.),
            (36., 36.),
            (36.0000000000001, 36.),
            (36.00001, 37.),
            (-43.00000000000016, -43.),
            (-42.9999, -42.),
            (-0.4, 0.),
        ] {
            assert_eq!(lattice_ceil(bound), rounded, "{bound}");
        }
    }
}
#[cfg(test)]
mod small_integer_tests {
    use super::{is_integer, small_integer};
    #[test]
    fn matches_fract_definition() {
        let limit = 1_125_899_906_842_624.0;
        let mut values = vec![
            0.0,
            -0.0,
            0.5,
            -0.5,
            1.0,
            -1.0,
            limit,
            -limit,
            limit + 1.0,
            limit - 0.5,
            limit * 2.0,
            9.007_199_254_740_993e15,
            f64::MIN_POSITIVE,
            f64::from_bits(1),
            f64::MAX,
            f64::INFINITY,
            f64::NEG_INFINITY,
            f64::NAN,
        ];
        let mut seed = 5u64;
        for _ in 0..20000 {
            seed = seed
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            let v = f64::from_bits(seed);
            values.push(v);
            values.push(((seed >> 11) % 4096) as f64 / 8.0 - 256.0);
            values.push((seed >> 13) as f64);
        }
        for v in values {
            assert_eq!(
                small_integer(v),
                v.fract() == 0.0 && v.abs() <= limit,
                "{v:e}"
            );
            if v.is_finite() {
                assert_eq!(is_integer(v), v.fract() == 0.0, "{v:e}");
            }
        }
        for v in [
            4503599627370495.5,
            4503599627370496.0,
            -4503599627370495.5,
            1e300,
        ] {
            assert_eq!(is_integer(v), v.fract() == 0.0, "{v:e}");
        }
    }
}
