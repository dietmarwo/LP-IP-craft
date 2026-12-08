// HiGHS 1.16.0 32-bit-index random stream. See LICENSE-HiGHS.
const HASH: [u64; 64] = [
    0xc8497d2a400d9551,
    0x80c8963be3e4c2f3,
    0x042d8680e260ae5b,
    0x8a183895eeac1536,
    0xa94e9c75f80ad6de,
    0x7e92251dec62835e,
    0x07294165cb671455,
    0x89b0f6212b0a4292,
    0x31900011b96bf554,
    0xa44540f8eee2094f,
    0xce7ffd372e4c64fc,
    0x51c9d471bfe6a10f,
    0x758c2a674483826f,
    0xf91a20abe63f8b02,
    0xc2a069024a1fcc6f,
    0xd5bb18b70c5dbd59,
    0xd510adac6d1ae289,
    0x571d069b23050a79,
    0x60873b8872933e06,
    0x780481cc19670350,
    0x7a48551760216885,
    0xb5d68b918231e6ca,
    0xa7e5571699aa5274,
    0x7b6d309b2cfdcf01,
    0x04e77c3d474daeff,
    0x4dbf099fd7247031,
    0x5d70dca901130beb,
    0x9f8b5f0df4182499,
    0x293a74c9686092da,
    0xd09bdab6840f52b3,
    0xc05d47f3ab302263,
    0x6b79e62b884b65d6,
    0xa581106fc980c34d,
    0xf081b7145ea2293e,
    0xfb27243dd7c3f5ad,
    0x5211bf8860ea667f,
    0x9455e65cb2385e7f,
    0x0dfaf6731b449b33,
    0x4ec98b3c6f5e68c7,
    0x007bfd4a42ae936b,
    0x65c93061f8674518,
    0x640816f17127c5d1,
    0x6dd4bab17b7c3a74,
    0x34d9268c256fa1ba,
    0x0b4d0c6b5b50d7f4,
    0x30aa965bc9fadaff,
    0xc0ac1d0c2771404d,
    0xc5e64509abb76ef2,
    0xd606b11990624a36,
    0x0d3f05d242ce2fb7,
    0x469a803cb276fe32,
    0xa4a44d177a3e23f4,
    0xb9d9a120dcc1ca03,
    0x2e15af8165234a2e,
    0x10609ba2720573d4,
    0xaa4191b60368d1d5,
    0x333dd2300bc57762,
    0xdf6ec48f79fb402f,
    0x5ed20fcef1b734fa,
    0x4c94924ec8be21ee,
    0x5abe6ad9d131e631,
    0xbe10136a522e602d,
    0x53671115c340e779,
    0x9f392fe43e2144da,
];

fn pair_hash(output: usize, a: u32, b: u32) -> u64 {
    (u64::from(a) + HASH[output * 2]).wrapping_mul(u64::from(b) + HASH[output * 2 + 1])
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct HighsRandom(u64);

impl HighsRandom {
    pub fn seed(seed: u32) -> Self {
        let mut state = u64::from(seed);
        loop {
            state = pair_hash(0, state as u32, (state >> 32) as u32);
            state ^= pair_hash(1, (state >> 32) as u32, seed) >> 32;
            if state != 0 {
                return Self(state);
            }
        }
    }

    pub fn from_state(state: u64) -> Self {
        assert_ne!(state, 0, "a HiGHS random state is nonzero");
        Self(state)
    }

    pub fn state(&self) -> u64 {
        self.0
    }

    fn advance(&mut self) {
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
    }

    fn output(&self, output: usize) -> u64 {
        pair_hash(output, self.0 as u32, (self.0 >> 32) as u32)
    }

    pub fn index(&mut self, exclusive: u32) -> u32 {
        if exclusive <= 1 {
            return 0;
        }
        let shift = 32 + (exclusive - 1).leading_zeros();
        loop {
            self.advance();
            // The upstream schedule uses all outputs except number eight.
            for output in (0..8).chain(9..32) {
                let v = (self.output(output) >> shift) as u32;
                if v < exclusive {
                    return v;
                }
            }
        }
    }

    pub fn integer(&mut self) -> u32 {
        self.advance();
        (self.output(0) >> 33) as u32
    }

    pub fn fraction(&mut self) -> f64 {
        self.advance();
        let bits = (self.output(0) >> 12) ^ (self.output(1) >> 38);
        (bits + 1) as f64 * 2.2204460492503125e-16
    }

    pub(super) fn real(&mut self, lower: f64, upper: f64) -> f64 {
        self.advance();
        let bits = (self.output(0) >> 11) ^ (self.output(1) >> 32);
        lower + (upper - lower) * (bits as f64 * 1.1102230246251566e-16)
    }

    pub fn shuffle<T>(&mut self, values: &mut [T]) {
        for count in (2..=values.len()).rev() {
            let selected = self.index(u32::try_from(count).expect("32-bit HiGHS index")) as usize;
            values.swap(selected, count - 1);
        }
    }

    pub fn simplex_vectors(&mut self, columns: usize, rows: usize) -> (Vec<usize>, Vec<f64>) {
        let mut column_order: Vec<_> = (0..columns).collect();
        self.shuffle(&mut column_order);
        let mut permutation: Vec<_> = (0..columns + rows).collect();
        self.shuffle(&mut permutation);
        let fractions = (0..columns + rows).map(|_| self.fraction()).collect();
        (permutation, fractions)
    }
}
