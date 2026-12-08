/*
    pdqsort.h - Pattern-defeating quicksort.

    Copyright (c) 2021 Orson Peters

    This software is provided 'as-is', without any express or implied warranty. In no event will the
    authors be held liable for any damages arising from the use of this software.

    Permission is granted to anyone to use this software for any purpose, including commercial
    applications, and to alter it and redistribute it freely, subject to the following restrictions:

    1. The origin of this software must not be misrepresented; you must not claim that you wrote the
       original software. If you use this software in a product, an acknowledgment in the product
       documentation would be appreciated but is not required.

    2. Altered source versions must be plainly marked as such, and must not be misrepresented as
       being the original software.

    3. This notice may not be removed or altered from any source distribution.
*/

// Rust adaptation of pdqsort_branchless used by the HiGHS tableau separator.
// In particular, score ties retain the ordering produced by its partitions.
const INSERTION_LIMIT: usize = 24;
const NINTHER_LIMIT: usize = 128;
const BLOCK: usize = 64;

pub(super) fn sort_indices(values: &mut [usize], before: impl Fn(usize, usize) -> bool) {
    if !values.is_empty() {
        let limit = values.len().ilog2();
        sort(values, 0, values.len(), limit, true, &before);
    }
}

fn insertion(values: &mut [usize], before: &impl Fn(usize, usize) -> bool, limit: usize) -> bool {
    let mut moved = 0;
    for index in 1..values.len() {
        let item = values[index];
        let mut place = index;
        while place > 0 && before(item, values[place - 1]) {
            values[place] = values[place - 1];
            place -= 1;
        }
        values[place] = item;
        moved += index - place;
        if moved > limit {
            return false;
        }
    }
    true
}

fn median(
    values: &mut [usize],
    a: usize,
    b: usize,
    c: usize,
    before: &impl Fn(usize, usize) -> bool,
) {
    for (i, j) in [(a, b), (b, c), (a, b)] {
        if before(values[j], values[i]) {
            values.swap(i, j);
        }
    }
}

fn partition_right(values: &mut [usize], before: &impl Fn(usize, usize) -> bool) -> (usize, bool) {
    let pivot = values[0];
    let mut first = 1;
    while before(values[first], pivot) {
        first += 1;
    }
    let mut last = values.len() - 1;
    while (first > 1 || first <= last) && !before(values[last], pivot) {
        last -= 1;
    }
    if first >= last {
        values.swap(0, first - 1);
        return (first - 1, true);
    }

    values.swap(first, last);
    first += 1;
    let mut left = [0; BLOCK];
    let mut right = [0; BLOCK];
    let (mut used_l, mut used_r) = (0, 0);
    let (mut end_l, mut end_r) = (0, 0);
    while first < last {
        let remaining = last - first;
        if used_l == end_l {
            used_l = 0;
            end_l = 0;
            let target = if used_r == end_r {
                remaining / 2
            } else {
                remaining
            };
            for (offset, &item) in values[first..first + target.min(BLOCK)].iter().enumerate() {
                if !before(item, pivot) {
                    left[end_l] = first + offset;
                    end_l += 1;
                }
            }
            first += target.min(BLOCK);
        }
        if used_r == end_r {
            used_r = 0;
            end_r = 0;
            // The upstream calculates both scan sizes from the same split.
            let target = (last - first).min(BLOCK);
            for index in (last - target..last).rev() {
                if before(values[index], pivot) {
                    right[end_r] = index;
                    end_r += 1;
                }
            }
            last -= target;
        }
        let left_count = end_l - used_l;
        let right_count = end_r - used_r;
        let pairs = left_count.min(right_count);
        if left_count == right_count {
            for offset in 0..pairs {
                values.swap(left[used_l + offset], right[used_r + offset]);
            }
        } else if pairs > 0 {
            let saved = values[left[used_l]];
            for offset in 0..pairs {
                values[left[used_l + offset]] = values[right[used_r + offset]];
                values[right[used_r + offset]] = if offset + 1 == pairs {
                    saved
                } else {
                    values[left[used_l + offset + 1]]
                };
            }
        }
        used_l += pairs;
        used_r += pairs;
    }
    for &index in left[used_l..end_l].iter().rev() {
        last -= 1;
        values.swap(index, last);
        first = last;
    }
    for &index in right[used_r..end_r].iter().rev() {
        values.swap(index, first);
        first += 1;
    }
    values.swap(0, first - 1);
    (first - 1, false)
}

fn partition_equal_left(values: &mut [usize], before: &impl Fn(usize, usize) -> bool) -> usize {
    let pivot = values[0];
    let mut first = 0;
    let mut last = values.len() - 1;
    while before(pivot, values[last]) {
        last -= 1;
    }
    let guarded = last + 1 == values.len();
    loop {
        first += 1;
        if (guarded && first > last) || before(pivot, values[first]) {
            break;
        }
    }
    while first < last {
        values.swap(first, last);
        last -= 1;
        while before(pivot, values[last]) {
            last -= 1;
        }
        first += 1;
        while !before(pivot, values[first]) {
            first += 1;
        }
    }
    values.swap(0, last);
    last
}

fn disrupt_patterns(values: &mut [usize], right_partition: bool) {
    let n = values.len();
    if n < INSERTION_LIMIT {
        return;
    }
    let quarter = n / 4;
    values.swap(0, quarter);
    values.swap(n - 1, n - quarter - usize::from(!right_partition));
    if n > NINTHER_LIMIT {
        for offset in 1..=2 {
            values.swap(offset, quarter + offset);
            values.swap(
                n - 1 - offset,
                n - quarter - usize::from(!right_partition) - offset,
            );
        }
    }
}

fn sort(
    values: &mut [usize],
    mut begin: usize,
    end: usize,
    mut bad: u32,
    mut leftmost: bool,
    before: &impl Fn(usize, usize) -> bool,
) {
    loop {
        let size = end - begin;
        if size < INSERTION_LIMIT {
            insertion(&mut values[begin..end], before, usize::MAX);
            return;
        }
        let middle = begin + size / 2;
        if size > NINTHER_LIMIT {
            median(values, begin, middle, end - 1, before);
            median(values, begin + 1, middle - 1, end - 2, before);
            median(values, begin + 2, middle + 1, end - 3, before);
            median(values, middle - 1, middle, middle + 1, before);
            values.swap(begin, middle);
        } else {
            median(values, middle, begin, end - 1, before);
        }
        if !leftmost && !before(values[begin - 1], values[begin]) {
            begin += 1 + partition_equal_left(&mut values[begin..end], before);
            continue;
        }
        let (offset, partitioned) = partition_right(&mut values[begin..end], before);
        let pivot = begin + offset;
        let right = end - pivot - 1;
        if offset < size / 8 || right < size / 8 {
            bad -= 1;
            if bad == 0 {
                // Guaranteed bounded fallback for adversarial inputs.
                values[begin..end].sort_unstable_by(|&a, &b| {
                    if before(a, b) {
                        std::cmp::Ordering::Less
                    } else if before(b, a) {
                        std::cmp::Ordering::Greater
                    } else {
                        std::cmp::Ordering::Equal
                    }
                });
                return;
            }
            disrupt_patterns(&mut values[begin..pivot], false);
            disrupt_patterns(&mut values[pivot + 1..end], true);
        } else if partitioned
            && insertion(&mut values[begin..pivot], before, 8)
            && insertion(&mut values[pivot + 1..end], before, 8)
        {
            return;
        }
        sort(values, begin, pivot, bad, leftmost, before);
        begin = pivot + 1;
        leftmost = false;
    }
}
