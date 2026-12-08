// Component and tie hashes from HiGHS 1.16.0. See LICENSE-HiGHS.
pub(super) fn normalized_hash(value: f64) -> (i16, i16) {
    // Retain the component hash from HighsHashHelpers::double_hash_code.
    // Grouping by the complete sparse signature avoids modulo collisions.
    let value = value * 0.618_033_988_749_894_8;
    if value == 0. {
        return (0, 0);
    }
    let shift = if value.is_subnormal() { 54 } else { 0 };
    let bits = (value * (1_u64 << shift) as f64).to_bits();
    let exponent = ((bits >> 52) & 0x7ff) as i16 - 1022 - shift;
    let shifted_fraction = (bits & ((1_u64 << 52) - 1) | (1_u64 << 52)) >> 38;
    let fraction = shifted_fraction as i16;
    (exponent, if value < 0. { -fraction } else { fraction })
}

pub(super) fn tie_hash(id: usize, count: usize) -> u64 {
    let value = ((id as u64) << 32).wrapping_add(count as u64);
    let low = value as u32 as u64;
    let high = value >> 32;
    let first = low
        .wrapping_add(0xc8497d2a400d9551)
        .wrapping_mul(high.wrapping_add(0x80c8963be3e4c2f3));
    let second = low
        .wrapping_add(0x042d8680e260ae5b)
        .wrapping_mul(high.wrapping_add(0x8a183895eeac1536));
    second ^ (first >> 32)
}
