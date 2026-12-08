// HighsCDouble arithmetic from HiGHS 1.16.0. See LICENSE-HiGHS.
#[derive(Clone, Copy, Debug)]
pub(super) struct Compensated {
    pub(super) hi: f64,
    pub(super) lo: f64,
}

impl Compensated {
    pub(super) fn new(value: f64) -> Self {
        Self { hi: value, lo: 0. }
    }
    pub(super) fn value(self) -> f64 {
        self.hi + self.lo
    }
    pub(super) fn add(&mut self, value: f64) {
        let sum = value + self.hi;
        let z = sum - value;
        self.lo += (value - (sum - z)) + (self.hi - z);
        self.hi = sum;
    }
    pub(super) fn product(a: f64, b: f64) -> Self {
        let split = |v| {
            let c = 134_217_729. * v;
            let hi = c - (c - v);
            (hi, v - hi)
        };
        let (a1, a2) = split(a);
        let (b1, b2) = split(b);
        let hi = a * b;
        let lo = a2 * b2 - (((hi - a1 * b1) - a2 * b1) - a1 * b2);
        let mut result = Self { hi, lo };
        result.add(0.);
        result
    }
    pub(super) fn add_product(&mut self, a: f64, b: f64) {
        let product = Self::product(a, b);
        self.add(product.hi);
        self.lo += product.lo;
    }

    pub(super) fn divide(self, divisor: f64) -> Self {
        let mut quotient = Self {
            hi: self.hi / divisor,
            lo: self.lo / divisor,
        };
        let mut error = Self::product(quotient.hi, divisor);
        error.add(quotient.lo * divisor);
        error.add(-self.hi);
        error.lo -= self.lo;
        quotient.add(-error.hi / divisor);
        quotient.lo -= error.lo / divisor;
        quotient
    }

    pub(super) fn multiply(self, multiplier: f64) -> Self {
        let mut product = Self::product(self.hi, multiplier);
        product.add(self.lo * multiplier);
        product
    }
}
