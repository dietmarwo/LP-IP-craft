//! Lifted mixed-integer cover cuts from HiGHS 1.16.0. See LICENSE-HiGHS.
use super::HighsRandom;
use super::compensated::Compensated;
use super::highs_hash::tie_hash;
use super::mip_transformed::TableauInequality;
use super::pdq_order;

pub(super) fn lift_cover(
    row: &TableauInequality,
    rng: &mut HighsRandom,
    tolerance: f64,
    epsilon: f64,
) -> Option<TableauInequality> {
    if row.unbounded_integers || row.rhs <= 10. * tolerance {
        return None;
    }
    let terms = &row.terms;
    let mut cover: Vec<_> = (0..terms.len())
        .filter(|&j| terms[j].integral && terms[j].point > tolerance)
        .collect();
    let at_upper = |j: usize| terms[j].point >= terms[j].upper - tolerance;
    let seed = rng.integer() as usize;
    // Match the bidirectional partition used before HiGHS sorts the tail.
    let mut first = 0;
    let mut last = cover.len();
    while first < last {
        if at_upper(cover[first]) {
            first += 1;
            continue;
        }
        last -= 1;
        if at_upper(cover[last]) {
            cover.swap(first, last);
            first += 1;
        }
    }
    cover[first..].sort_by(|&i, &j| {
        let (a, b) = (terms[i], terms[j]);
        let order = (b.upper < 1.5).cmp(&(a.upper < 1.5));
        if !order.is_eq() {
            return order;
        }
        let difference = a.point * a.coefficient - b.point * b.coefficient;
        if difference.abs() > tolerance {
            return difference.total_cmp(&0.).reverse();
        }
        if (a.coefficient - b.coefficient).abs() <= tolerance {
            return tie_hash(b.index, seed).cmp(&tie_hash(a.index, seed));
        }
        b.coefficient.total_cmp(&a.coefficient)
    });
    let mut weight = Compensated::new(0.);
    let minimum_excess = (10. * tolerance).max(row.rhs.abs() * tolerance);
    let mut size = 0;
    for &j in &cover {
        if size >= first && difference(weight, row.precise_rhs).value() > minimum_excess {
            break;
        }
        weight.add(terms[j].upper * terms[j].coefficient);
        size += 1;
    }
    let excess = difference(weight, row.precise_rhs);
    if size == 0 || excess.value() <= minimum_excess {
        return None;
    }
    cover.truncate(size);
    pdq_order::sort_indices(&mut cover, |i, j| {
        terms[i].coefficient > terms[j].coefficient
    });
    if row.general_integers {
        lift_mixed_integer_cover(row, cover, excess, tolerance)
    } else if !row.continuous {
        Some(lift_binary_cover(row, &cover, excess, tolerance, epsilon))
    } else {
        lift_mixed_binary_cover(row, &cover, excess, epsilon)
    }
}

fn lift_mixed_binary_cover(
    row: &TableauInequality,
    cover: &[usize],
    excess: Compensated,
    epsilon: f64,
) -> Option<TableauInequality> {
    let lambda = excess.value();
    let mut covered = vec![false; row.terms.len()];
    let mut sum = Compensated::new(0.);
    let mut weights = Vec::with_capacity(cover.len());
    for &j in cover {
        covered[j] = true;
        let coefficient = row.terms[j].coefficient;
        if coefficient - lambda > epsilon {
            sum.add(coefficient);
            weights.push(sum.value());
        }
    }
    let &last_weight = weights.last()?;
    let lift = |coefficient: f64| {
        let interpolate = |weight: f64, count: usize| {
            let mut value = Compensated::new(coefficient);
            value.add(-weight);
            add(&mut value, excess.multiply(count as f64));
            value.value()
        };
        for (i, &weight) in weights.iter().enumerate() {
            if coefficient <= weight - lambda {
                return excess.multiply(i as f64).value();
            }
            if coefficient <= weight {
                return interpolate(weight, i + 1);
            }
        }
        interpolate(last_weight, weights.len())
    };
    let mut cut = row.clone();
    let mut rhs = difference(Compensated::new(0.), excess);
    for (j, term) in cut.terms.iter_mut().enumerate() {
        if !term.integral {
            term.coefficient = term.coefficient.min(0.);
        } else if covered[j] {
            term.coefficient = term.coefficient.min(lambda);
            rhs.add(term.coefficient);
        } else {
            term.coefficient = lift(term.coefficient);
        }
    }
    cut.rhs = rhs.value();
    cut.precise_rhs = rhs;
    cut.integral_coefficients = false;
    Some(cut)
}

fn lift_mixed_integer_cover(
    row: &TableauInequality,
    mut cover: Vec<usize>,
    excess: Compensated,
    tolerance: f64,
) -> Option<TableauInequality> {
    let terms = &row.terms;
    let at_upper = |j: usize| terms[j].point >= terms[j].upper - tolerance;
    let mut is_cover = vec![false; terms.len()];
    for &j in &cover {
        is_cover[j] = true;
    }
    let mut sums = vec![Compensated::new(0.); cover.len() + 1];
    let mut multiplicities = vec![0.; cover.len() + 1];
    for (i, &j) in cover.iter().enumerate() {
        sums[i + 1] = sums[i];
        sums[i + 1].add_product(terms[j].coefficient, terms[j].upper);
        multiplicities[i + 1] = multiplicities[i] + terms[j].upper;
    }

    let mut best = None;
    let mut best_score = 0.;
    let mut best_at_upper = true;
    for (i, &j) in cover.iter().enumerate() {
        let at_upper = at_upper(j);
        let a = terms[j].coefficient;
        if (at_upper && !best_at_upper) || a.abs() < 1000. * tolerance {
            continue;
        }
        let contribution = terms[j].upper * a;
        let mu = negative(excess, contribution);
        if mu.value() <= 10. * tolerance {
            continue;
        }
        let ratio = mu.divide(a).value();
        if (ratio - ratio.round()).abs() <= tolerance {
            continue;
        }
        let eta = ratio.ceil();
        let threshold = Compensated::product(terms[j].upper - eta + 1., a).value();
        let end = cover.partition_point(|&k| terms[k].coefficient >= threshold);
        let mut score = sums[end];
        if i < end {
            score.add(-contribution);
        }
        score.add_product(a, eta);
        if score.value() > best_score || (!at_upper && best_at_upper) {
            best = Some((i, end));
            best_score = score.value();
            best_at_upper = at_upper;
        }
    }
    let (pivot, end) = best?;
    let pivot_term = terms[cover[pivot]];
    let a = pivot_term.coefficient;
    let upper = pivot_term.upper;
    let mut mu = Compensated::product(upper, a);
    subtract(&mut mu, excess);
    let ratio = mu.divide(a).value();
    let eta = ratio.ceil();
    let mut remainder = mu;
    remainder.add_product(-ratio.floor(), a);
    if remainder.value() < 0. {
        remainder = Compensated::new(0.);
    }
    let a_minus_remainder = negative(remainder, a);
    let upper_shift = upper - eta + 1.;
    let threshold = Compensated::product(upper_shift, a);
    let first_k = (eta - upper - 0.5).floor() as i64;
    let final_k = (upper - eta + 0.5).floor() as i64;
    if pivot < end {
        cover.remove(pivot);
        sums.remove(pivot + 1);
        multiplicities.remove(pivot + 1);
        let contribution = Compensated::product(upper, a);
        for index in pivot + 1..end {
            subtract(&mut sums[index], contribution);
            multiplicities[index] -= upper;
        }
    }
    let end = end - usize::from(pivot < end);

    let phi = |z: f64| {
        let mut k = ((z / a) as i64).min(-1);
        while k >= first_k {
            let ka = Compensated::product(k as f64, a);
            let mut boundary = ka;
            add(&mut boundary, remainder);
            if z >= boundary.value() {
                return negative(remainder.multiply((k + 1) as f64), z).value();
            }
            if z >= ka.value() {
                return a_minus_remainder.multiply(k as f64).value();
            }
            k -= 1;
        }
        a_minus_remainder.multiply(first_k as f64).value()
    };
    let gamma = |z: f64| {
        for i in 0..end {
            let other = terms[cover[i]];
            for h in 0..=other.upper as i64 {
                let mut weight = sums[i];
                weight.add_product(h as f64, other.coefficient);
                let multiplicity = multiplicities[i] + h as f64;
                let mut boundary = weight;
                boundary.add(other.coefficient);
                subtract(&mut boundary, threshold);
                if z <= boundary.value() {
                    return a_minus_remainder
                        .multiply(multiplicity * upper_shift)
                        .value();
                }
                let mut k = (negative(boundary, z).divide(a).value() as i64) - 1;
                while k <= final_k {
                    let mut low = boundary;
                    low.add_product(k as f64, a);
                    add(&mut low, remainder);
                    if z <= low.value() {
                        return a_minus_remainder
                            .multiply(multiplicity * upper_shift + k as f64)
                            .value();
                    }
                    let mut high = boundary;
                    high.add_product((k + 1) as f64, a);
                    if z <= high.value() {
                        let mut coefficient =
                            a_minus_remainder.multiply(multiplicity * upper_shift);
                        coefficient.add(z);
                        subtract(&mut coefficient, weight);
                        coefficient.add(-other.coefficient);
                        add(&mut coefficient, threshold);
                        subtract(&mut coefficient, remainder.multiply((k + 1) as f64));
                        return coefficient.value();
                    }
                    k += 1;
                }
            }
        }
        let mut p = (negative(sums[end], z).divide(a).value() as i64) - 1;
        loop {
            let mut low = sums[end];
            low.add_product(p as f64, a);
            add(&mut low, remainder);
            if z <= low.value() {
                return a_minus_remainder
                    .multiply(multiplicities[end] * upper_shift + p as f64)
                    .value();
            }
            let mut high = sums[end];
            high.add_product((p + 1) as f64, a);
            if z <= high.value() {
                let mut coefficient = a_minus_remainder.multiply(multiplicities[end] * upper_shift);
                coefficient.add(z);
                subtract(&mut coefficient, sums[end]);
                subtract(&mut coefficient, remainder.multiply((p + 1) as f64));
                return coefficient.value();
            }
            p += 1;
        }
    };

    let mut cut = row.clone();
    let mut rhs = remainder.multiply(upper - eta);
    subtract(&mut rhs, excess);
    for (j, term) in cut.terms.iter_mut().enumerate() {
        if term.coefficient == 0. {
            continue;
        }
        if !term.integral {
            term.coefficient = term.coefficient.min(0.);
        } else if is_cover[j] {
            term.coefficient = -phi(-term.coefficient);
            rhs.add(term.coefficient * term.upper);
        } else {
            term.coefficient = gamma(term.coefficient);
        }
    }
    cut.rhs = rhs.value();
    cut.precise_rhs = rhs;
    Some(cut)
}

fn lift_binary_cover(
    row: &TableauInequality,
    cover: &[usize],
    mut excess: Compensated,
    tolerance: f64,
    epsilon: f64,
) -> TableauInequality {
    let mut abar = Compensated::new(row.terms[cover[0]].coefficient);
    for (i, &j) in cover.iter().enumerate().skip(1) {
        let mut difference = abar;
        difference.add(-row.terms[j].coefficient);
        let delta = difference.multiply(i as f64);
        if delta.value() < excess.value() {
            abar = Compensated::new(row.terms[j].coefficient);
            subtract(&mut excess, delta);
        } else {
            subtract(&mut abar, excess.multiply(1. / i as f64));
            excess = Compensated::new(0.);
            break;
        }
    }
    if excess.value() > 0. {
        abar = row.precise_rhs.divide(cover.len() as f64);
    }
    let abar = abar.value();
    let mut sum = Compensated::new(0.);
    let mut partial = Vec::with_capacity(cover.len());
    let mut large_count = 0;
    let mut small = vec![false; row.terms.len()];
    for &j in cover {
        let a = row.terms[j].coefficient;
        sum.add(abar.min(a));
        partial.push(sum.value());
        small[j] = a <= abar + tolerance;
        large_count += usize::from(!small[j]);
    }
    let mut cut = row.clone();
    let mut half = false;
    for (j, term) in cut.terms.iter_mut().enumerate() {
        let a = term.coefficient;
        if a == 0. {
            continue;
        }
        if small[j] {
            term.coefficient = 1.;
            continue;
        }
        let ratio = a / abar;
        let h = (ratio + 0.5).floor() as usize;
        let fractional =
            h > 0 && h < large_count && (ratio - h as f64).abs() * abar.max(1.) <= epsilon;
        half |= fractional;
        let mut index = h.saturating_sub(1);
        while index < partial.len() && a > partial[index] + tolerance {
            index += 1;
        }
        term.coefficient = index as f64 + if fractional { 0.5 } else { 0. };
    }
    let scale = if half { 2. } else { 1. };
    for term in &mut cut.terms {
        term.coefficient *= scale;
    }
    cut.rhs = (cover.len() - 1) as f64 * scale;
    cut.precise_rhs = Compensated::new(cut.rhs);
    cut.integral_coefficients = true;
    cut
}

fn add(sum: &mut Compensated, value: Compensated) {
    sum.add(value.hi);
    sum.lo += value.lo;
}

fn subtract(sum: &mut Compensated, value: Compensated) {
    sum.add(-value.hi);
    sum.lo -= value.lo;
}

fn difference(mut sum: Compensated, value: Compensated) -> Compensated {
    subtract(&mut sum, value);
    sum
}

fn negative(value: Compensated, from: f64) -> Compensated {
    let mut result = Compensated::new(from);
    subtract(&mut result, value);
    result
}
