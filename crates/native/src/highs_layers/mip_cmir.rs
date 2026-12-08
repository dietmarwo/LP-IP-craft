//! Complemented mixed-integer rounding from HiGHS 1.16.0. See LICENSE-HiGHS.
use super::HighsRandom;
use super::compensated::Compensated;
use super::mip_lifted_cover::lift_cover;
use super::mip_presolve::lattice_scale;
use super::mip_transformed::{TableauInequality, TableauTerm, flip};

const TINY: f64 = 1e-14;

pub fn select_tableau_cut(
    row: &TableauInequality,
    rng: &mut HighsRandom,
    tolerance: f64,
    epsilon: f64,
) -> Option<TableauInequality> {
    select_cut(row, rng, tolerance, epsilon, false)
}

pub(super) fn select_cut(
    row: &TableauInequality,
    rng: &mut HighsRandom,
    tolerance: f64,
    epsilon: f64,
    only_initial_scale: bool,
) -> Option<TableauInequality> {
    let minimum = 10. * tolerance;
    let cover = lift_cover(row, rng, tolerance, epsilon).and_then(|cut| {
        let (mut violation, mut squared_norm) = (-cut.rhs, 0.);
        for term in &cut.terms {
            update_norm(
                term,
                term.coefficient,
                tolerance,
                &mut violation,
                &mut squared_norm,
            );
        }
        let efficacy = violation / squared_norm.sqrt();
        (efficacy > minimum).then_some((cut, efficacy))
    });
    let target = minimum + cover.as_ref().map_or(0., |(_, score)| *score);
    cmir(row.clone(), target, tolerance, only_initial_scale).or_else(|| cover.map(|(cut, _)| cut))
}

fn cmir(
    mut row: TableauInequality,
    minimum: f64,
    tolerance: f64,
    only_initial: bool,
) -> Option<TableauInequality> {
    let mut rhs = row.precise_rhs;
    let mut continuous = (0., 0.);
    let mut deltas = Vec::new();
    let mut integers = Vec::new();
    let mut max_delta: f64 = 0.;
    for (i, term) in row.terms.iter_mut().enumerate() {
        if term.integral {
            integers.push(i);
            if term.upper < 2. * term.point {
                flip(term, &mut rhs);
            }
            if !only_initial && term.point > tolerance {
                let delta = term.coefficient.abs();
                if delta > 1e-4 && delta != max_delta {
                    max_delta = max_delta.max(delta);
                    deltas.push(delta);
                }
            }
        } else {
            update_norm(
                term,
                term.coefficient,
                tolerance,
                &mut continuous.0,
                &mut continuous.1,
            );
        }
    }
    if continuous.1 == 0. && deltas.len() > 1 {
        let reversed: Vec<_> = deltas.iter().copied().rev().enumerate().collect();
        if let Some(scale) = lattice_scale(&reversed, tolerance, TINY).filter(|&s| s <= 1e4) {
            let fraction = (rhs.value() * scale).fract();
            let fraction = if fraction < 0. {
                1. + fraction
            } else {
                fraction
            };
            if (0.005..=0.995).contains(&fraction) {
                deltas.push(1. / scale);
            }
        }
    }
    deltas.push(row.initial_scale.min(1.));
    if !only_initial {
        deltas.push(max_delta + row.initial_scale.min(1.));
    }
    deltas.sort_unstable_by(f64::total_cmp);
    let mut last = 0.;
    deltas.retain(|&delta| {
        if last != 0. && delta - last <= 10. * tolerance {
            return false;
        }
        last = delta;
        true
    });

    let evaluate = |terms: &[TableauTerm], rhs: Compensated, delta: f64| -> f64 {
        let scale = 1. / delta;
        let scaled_rhs = rhs.value() * scale;
        let floor_rhs = scaled_rhs.floor();
        let fraction = scaled_rhs - floor_rhs;
        if !(0.005..=0.995).contains(&fraction) {
            return f64::NEG_INFINITY;
        }
        let factor = 1. / (1. - fraction);
        let continuous_scale = scale * factor;
        let mut squared_norm = continuous_scale * continuous_scale * continuous.1;
        let mut violation = continuous_scale * continuous.0 - floor_rhs;
        for &i in &integers {
            let term = &terms[i];
            let scaled = term.coefficient * scale;
            let floored = (scaled + TINY).floor();
            let coefficient = floored + ((scaled - floored - fraction) * factor).max(0.);
            update_norm(
                term,
                coefficient,
                tolerance,
                &mut violation,
                &mut squared_norm,
            );
        }
        violation / squared_norm.sqrt()
    };
    let mut best = 0.;
    let mut best_score = minimum;
    for delta in deltas {
        let efficacy = evaluate(&row.terms, rhs, delta);
        if efficacy > best_score {
            best = delta;
            best_score = efficacy;
        }
    }
    if best == 0. {
        return None;
    }
    for k in [2., 4., 8.].into_iter().filter(|_| !only_initial) {
        let trial = best * k;
        let efficacy = evaluate(&row.terms, rhs, trial);
        if efficacy > best_score {
            best = trial;
            best_score = efficacy;
        }
    }
    for &i in &integers {
        if !row.terms[i].upper.is_finite() || row.terms[i].point <= tolerance {
            continue;
        }
        flip(&mut row.terms[i], &mut rhs);
        let efficacy = evaluate(&row.terms, rhs, best);
        if efficacy > best_score {
            best_score = efficacy;
        } else {
            flip(&mut row.terms[i], &mut rhs);
        }
    }
    let scale = Compensated::new(1.).divide(best);
    let mut scaled_rhs = multiply(rhs, scale);
    let floor_rhs = scaled_rhs.value().floor();
    scaled_rhs.add(-floor_rhs);
    let mut denominator = Compensated::new(1.);
    subtract(&mut denominator, scaled_rhs);
    let factor = divide(Compensated::new(1.), denominator);
    for term in &mut row.terms {
        let a = term.coefficient;
        if a == 0. {
            continue;
        }
        if term.integral {
            let mut fraction = scale.multiply(a);
            let mut rounded = fraction;
            rounded.add(TINY);
            let floor_a = rounded.value().floor();
            fraction.add(-floor_a);
            let mut coefficient = Compensated::new(floor_a);
            if fraction.value() > scaled_rhs.value() {
                subtract(&mut fraction, scaled_rhs);
                let add = multiply(fraction, factor);
                coefficient.add(add.hi);
                coefficient.lo += add.lo;
            }
            term.coefficient = coefficient.multiply(best).value();
        } else {
            term.coefficient = if a > 0. {
                0.
            } else {
                factor.multiply(a).value()
            };
        }
    }
    row.rhs = floor_rhs * best;
    row.precise_rhs = Compensated::new(row.rhs);
    Some(row)
}

fn update_norm(term: &TableauTerm, a: f64, tolerance: f64, violation: &mut f64, norm: &mut f64) {
    *violation += a * term.point;
    if !(a > 0. && term.point <= tolerance || a < 0. && term.point >= term.upper - tolerance) {
        *norm += a * a;
    }
}

fn subtract(sum: &mut Compensated, subtrahend: Compensated) {
    sum.add(-subtrahend.hi);
    sum.lo -= subtrahend.lo;
}

fn multiply(a: Compensated, b: Compensated) -> Compensated {
    let mut product = a.multiply(b.hi);
    product.add(a.hi * b.lo);
    product
}

fn divide(a: Compensated, b: Compensated) -> Compensated {
    let value = b.value();
    let mut quotient = Compensated {
        hi: a.hi / value,
        lo: a.lo / value,
    };
    let mut error = multiply(quotient, b);
    subtract(&mut error, a);
    quotient.add(-error.hi / value);
    quotient.lo -= error.lo / value;
    quotient
}
