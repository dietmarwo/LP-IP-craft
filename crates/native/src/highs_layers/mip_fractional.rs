//! Initial fractional integer ordering from HighsLpRelaxation and HighsHashTable.
//! HiGHS 1.16.0. See LICENSE-HiGHS.
use super::ModelDomain;
use super::highs_hash::tie_hash;

#[derive(Clone, Copy)]
struct Entry {
    column: usize,
    value: f64,
    hash: u64,
}

fn insert(table: &mut [Option<Entry>], mut item: Entry) -> Option<Entry> {
    let shift = 64 - table.len().trailing_zeros();
    let mask = table.len() - 1;
    let mut home = (item.hash >> shift) as usize;
    let mut slot = home;
    loop {
        let Some(existing) = &mut table[slot] else {
            table[slot] = Some(item);
            return None;
        };
        let distance = (slot.wrapping_sub(home)) & mask;
        if distance == 127 {
            return Some(item);
        }
        let other_home = (existing.hash >> shift) as usize;
        let other_distance = (slot.wrapping_sub(other_home)) & mask;
        if distance > other_distance {
            std::mem::swap(existing, &mut item);
            home = other_home;
        }
        slot = (slot + 1) & mask;
    }
}

fn grow(table: &mut Vec<Option<Entry>>) {
    let doubled = table.len() * 2;
    let old = std::mem::replace(table, vec![None; doubled]);
    for item in old.into_iter().flatten() {
        insert_or_grow(table, item);
    }
}

fn insert_or_grow(table: &mut Vec<Option<Entry>>, mut item: Entry) {
    while let Some(displaced) = insert(table, item) {
        grow(table);
        item = displaced;
    }
}

/// Fresh relaxation's fractional integer list in HiGHS hash-slot order.
pub fn initial_fractional_integers(
    domain: &ModelDomain,
    point: &[f64],
    tolerance: f64,
) -> Vec<(usize, f64)> {
    fractional_integers(domain, point, tolerance, 0)
}

/// Reuse the highest observed fractionality count to size the hash table.
pub fn fractional_integers(
    domain: &ModelDomain,
    point: &[f64],
    tolerance: f64,
    prior_count: usize,
) -> Vec<(usize, f64)> {
    let capacity = (prior_count.saturating_mul(8).div_ceil(7))
        .max(128)
        .next_power_of_two();
    let mut table = vec![None; capacity];
    let mut size = 0;
    for (column, (bounds, &value)) in domain.columns.iter().zip(point).enumerate() {
        let value = value.min(bounds.upper).max(bounds.lower);
        if bounds.integral && (value - value.round()).abs() > tolerance {
            if size == table.len() * 7 / 8 {
                grow(&mut table);
            }
            insert_or_grow(
                &mut table,
                Entry {
                    column,
                    value,
                    hash: tie_hash(0, column),
                },
            );
            size += 1;
        }
    }
    table
        .into_iter()
        .flatten()
        .map(|item| (item.column, item.value))
        .collect()
}
