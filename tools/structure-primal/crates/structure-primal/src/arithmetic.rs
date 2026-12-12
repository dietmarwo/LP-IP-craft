/// Error-free decomposition when the rounded sum is finite.
pub(crate) fn two_sum(left: f64, right: f64) -> Option<(f64, f64)> {
    let sum = left + right;
    if !sum.is_finite() {
        return None;
    }
    let right_rounded = sum - left;
    let left_rounded = sum - right_rounded;
    let error = (left - left_rounded) + (right - right_rounded);
    error.is_finite().then_some((sum, error))
}

pub(crate) fn exact_sum(left: f64, right: f64) -> Option<f64> {
    let (sum, error) = two_sum(left, right)?;
    (error == 0.0).then_some(sum)
}

fn significand_and_exponent(value: f64) -> (u64, i32) {
    let bits = value.to_bits();
    let biased_exponent = ((bits >> 52) & 0x7ff) as i32;
    let fraction = bits & ((1u64 << 52) - 1);
    if biased_exponent == 0 {
        (fraction, -1074)
    } else {
        ((1u64 << 52) | fraction, biased_exponent - 1075)
    }
}

/// Check the exponent and significand directly, including subnormal products.
pub(crate) fn exact_product(left: f64, right: f64) -> Option<f64> {
    let product = left * right;
    if !product.is_finite() {
        return None;
    }
    if left == 0.0 || right == 0.0 {
        return Some(product);
    }
    let (left_bits, left_exponent) = significand_and_exponent(left);
    let (right_bits, right_exponent) = significand_and_exponent(right);
    let significand = u128::from(left_bits) * u128::from(right_bits);
    let trailing = significand.trailing_zeros();
    let width = 128 - significand.leading_zeros() - trailing;
    let exponent = left_exponent + right_exponent + trailing as i32;
    (exponent >= -1074 && width <= 53).then_some(product)
}

pub(crate) fn exact_divide(value: f64, divisor: f64) -> Option<f64> {
    let quotient = value / divisor;
    (exact_product(quotient, divisor)? == value).then_some(quotient)
}

fn exact_integer(value: f64) -> Option<i128> {
    let limit = -(i128::MIN as f64);
    (value >= -limit && value < limit && value.trunc() == value).then(|| value as i128)
}

#[derive(Clone, Copy, Debug)]
pub(crate) enum Evaluation {
    Integral(i128),
    Compensated { total: f64, uncertainty: f64 },
}

impl Evaluation {
    pub(crate) fn total(self) -> f64 {
        match self {
            Self::Integral(value) => value as f64,
            Self::Compensated { total, .. } => total,
        }
    }

    fn exact_float(self) -> Option<f64> {
        match self {
            Self::Integral(value) => {
                (exact_integer(value as f64) == Some(value)).then(|| value as f64)
            }
            Self::Compensated {
                total,
                uncertainty: 0.0,
            } => Some(total),
            _ => None,
        }
    }

    fn uncertainty(self) -> f64 {
        match self {
            Self::Integral(_) => self.total().abs() * f64::EPSILON,
            Self::Compensated { uncertainty, .. } => uncertainty,
        }
    }

    pub(crate) fn better_than(self, other: Self, maximize: bool) -> bool {
        if let (Self::Integral(left), Self::Integral(right)) = (self, other) {
            return if maximize { left > right } else { left < right };
        }
        let (candidate, prior) = if maximize {
            (other, self)
        } else {
            (self, other)
        };
        let candidate_high = candidate
            .exact_float()
            .unwrap_or_else(|| next_up(candidate.total() + candidate.uncertainty()));
        let prior_low = prior
            .exact_float()
            .unwrap_or_else(|| -next_up(-prior.total() + prior.uncertainty()));
        candidate_high < prior_low
    }

    pub(crate) fn violation(self, lower: f64, upper: f64) -> f64 {
        if let Self::Integral(value) = self {
            return integral_bound_violation(value, lower, true)
                .max(integral_bound_violation(value, upper, false));
        }
        let total = self.total();
        let displacement = upper_sum(lower, -total).max(upper_sum(total, -upper));
        upper_sum(displacement, self.uncertainty()).max(0.0)
    }

    pub(crate) fn raw_violation(self, lower: f64, upper: f64) -> f64 {
        if matches!(self, Self::Integral(_)) {
            return self.violation(lower, upper);
        }
        (lower - self.total()).max(self.total() - upper).max(0.0)
    }
}

fn integral_bound_violation(value: i128, bound: f64, lower: bool) -> f64 {
    if !bound.is_finite() {
        return 0.0;
    }
    if let Some(integer) = exact_integer(bound) {
        return if lower && value < integer {
            integer.abs_diff(value) as f64
        } else if !lower && value > integer {
            value.abs_diff(integer) as f64
        } else {
            0.0
        };
    }
    let rounded = value as f64;
    let displacement = if lower {
        bound - rounded
    } else {
        rounded - bound
    };
    if exact_integer(rounded) == Some(value) {
        return displacement.max(0.0);
    }
    // A non-integral finite bound is exactly comparable at small magnitudes.
    // Outside i128, a rounded tie can occur only at the upper endpoint +2^127.
    if displacement == 0.0 && lower {
        return bound - f64::from_bits(bound.to_bits() - 1);
    }
    displacement.max(0.0)
}

// Round a finite sum toward positive infinity using its exact residual.
pub(crate) fn upper_sum(left: f64, right: f64) -> f64 {
    match two_sum(left, right) {
        Some((sum, error)) if error > 0.0 => next_up(sum),
        Some((sum, _)) => sum,
        None => {
            let sum = left + right;
            if sum.is_finite() {
                next_up(sum)
            } else {
                sum
            }
        }
    }
}

fn next_up(value: f64) -> f64 {
    if value == f64::INFINITY {
        return value;
    }
    if value == 0.0 {
        return f64::from_bits(1);
    }
    let bits = value.to_bits();
    f64::from_bits(if value.is_sign_positive() {
        bits + 1
    } else {
        bits - 1
    })
}

pub(crate) struct Sum {
    main: f64,
    compensation: f64,
    uncertainty: f64,
    integral: Option<i128>,
}

impl Sum {
    pub(crate) fn new() -> Self {
        Self {
            main: 0.0,
            compensation: 0.0,
            uncertainty: 0.0,
            integral: Some(0),
        }
    }

    pub(crate) fn add_product(&mut self, coefficient: f64, value: f64) -> Option<()> {
        self.integral = self.integral.and_then(|total| {
            let term = exact_integer(coefficient)?.checked_mul(exact_integer(value)?)?;
            total.checked_add(term)
        });
        let product = coefficient * value;
        if !product.is_finite() {
            return None;
        }
        self.add(product)?;
        if exact_product(coefficient, value).is_none() {
            let product_error = coefficient.mul_add(value, -product);
            self.add(product_error)?;
            // FMA rounds once. The upward error margin also covers underflow
            // when the rounded residual is zero.
            self.add_uncertainty(next_up(product_error.abs() * f64::EPSILON))?;
        }
        Some(())
    }

    fn add(&mut self, value: f64) -> Option<()> {
        let (main, error) = two_sum(self.main, value)?;
        let (compensation, rounding) = two_sum(self.compensation, error)?;
        self.main = main;
        self.compensation = compensation;
        self.add_uncertainty(rounding.abs())
    }

    fn add_uncertainty(&mut self, amount: f64) -> Option<()> {
        if amount > 0.0 {
            self.uncertainty = next_up(self.uncertainty + amount);
        }
        self.uncertainty.is_finite().then_some(())
    }

    pub(crate) fn result(self) -> Option<Evaluation> {
        if let Some(integer) = self.integral {
            return Some(Evaluation::Integral(integer));
        }
        let (total, rounding) = two_sum(self.main, self.compensation)?;
        let uncertainty = if rounding == 0.0 {
            self.uncertainty
        } else {
            next_up(self.uncertainty + rounding.abs())
        };
        uncertainty
            .is_finite()
            .then_some(Evaluation::Compensated { total, uncertainty })
    }
}
