//! Fresh IPX factors for singleton elimination and disjoint two-by-two blocks.
//! BasicLU, copyright (c) 2016-2019 ERGO-Code. See LICENSE-HiGHS.
use std::collections::VecDeque;

use super::basis::BasisFactor;
use crate::highs_layers::SparseMatrix;

type Entries = Vec<(usize, f64)>;

pub(super) struct OrderedLu {
    pub(super) rows: Vec<usize>,
    pub(super) slots: Vec<usize>,
    pub(super) lower: Vec<Entries>,
    pub(super) upper: Vec<Entries>,
    pub(super) diagonal: Vec<f64>,
}

struct Pivot {
    row: usize,
    slot: usize,
    diagonal: f64,
    // Retain original indices until the whole pivot order is available.
    lower: Entries,
    upper_row: Entries,
}

fn inverse(order: &[usize]) -> Vec<usize> {
    let mut inverse = vec![0; order.len()];
    for (i, &value) in order.iter().enumerate() {
        inverse[value] = i;
    }
    inverse
}

fn append_rows(columns: &[Entries], count: usize) -> Vec<Entries> {
    let mut rows = vec![Vec::new(); count];
    for (j, entries) in columns.iter().enumerate() {
        for &(i, value) in entries {
            rows[i].push((j, value));
        }
    }
    rows
}

impl OrderedLu {
    pub(super) fn try_ipx(matrix: &SparseMatrix, basis: &[usize]) -> Option<Self> {
        let count = basis.len();
        let columns = basis
            .iter()
            .map(|&j| {
                (matrix.start[j]..matrix.start[j + 1])
                    .map(|i| (matrix.index[i], matrix.value[i]))
                    .collect::<Entries>()
            })
            .collect::<Vec<_>>();
        let rows = append_rows(&columns, count);
        let mut row_live = vec![true; count];
        let mut col_live = vec![true; count];
        let mut pivots = Vec::with_capacity(count);
        peel_singletons(
            &columns,
            &rows,
            &mut col_live,
            &mut row_live,
            |j, i, d, u| {
                pivots.push(Pivot {
                    row: i,
                    slot: j,
                    diagonal: d,
                    lower: vec![],
                    upper_row: u,
                });
            },
        );
        peel_singletons(
            &rows,
            &columns,
            &mut row_live,
            &mut col_live,
            |i, j, d, l| {
                pivots.push(Pivot {
                    row: i,
                    slot: j,
                    diagonal: d,
                    upper_row: vec![],
                    lower: l.into_iter().map(|(i, value)| (i, value / d)).collect(),
                });
            },
        );

        // A remaining square component with two rows that share exactly two
        // columns uses BasicLU's doubleton update followed by a singleton.
        for j in 0..count {
            if !col_live[j] {
                continue;
            }
            let active = |entries: &[(usize, f64)], live: &[bool]| {
                entries
                    .iter()
                    .copied()
                    .filter(|&(i, _)| live[i])
                    .collect::<Entries>()
            };
            let mut col = active(&columns[j], &row_live);
            if col.len() != 2 {
                return None;
            }
            let tolerance = 1e-14_f64.max(0.0625 * col[0].1.abs().max(col[1].1.abs()));
            if col[0].1.abs() < tolerance {
                col.swap(0, 1);
            }
            let [(i, p), (q, off)] = [col[0], col[1]];
            if p.abs() < tolerance {
                return None;
            }
            let first = active(&rows[i], &col_live);
            let second = active(&rows[q], &col_live);
            if first.len() != 2
                || second.len() != 2
                || first[0].0 != j
                || second[0].0 != j
                || first[1].0 != second[1].0
            {
                return None;
            }
            let (other, u) = first[1];
            let multiplier = off / p;
            let p2 = second[1].1 - u * multiplier;
            if p2.abs() < 1e-14 {
                return None;
            }
            pivots.push(Pivot {
                row: i,
                slot: j,
                diagonal: p,
                lower: vec![(q, multiplier)],
                upper_row: vec![(other, u)],
            });
            pivots.push(Pivot {
                row: q,
                slot: other,
                diagonal: p2,
                lower: vec![],
                upper_row: vec![],
            });
            col_live[j] = false;
            col_live[other] = false;
            row_live[i] = false;
            row_live[q] = false;
        }
        if pivots.len() != count {
            return None;
        }
        let rows = pivots.iter().map(|pivot| pivot.row).collect::<Vec<_>>();
        let slots = pivots.iter().map(|pivot| pivot.slot).collect::<Vec<_>>();
        let row_order = inverse(&rows);
        let column_order = inverse(&slots);
        let mut lower = Vec::with_capacity(count);
        let mut upper = vec![Vec::new(); count];
        let mut diagonal = Vec::with_capacity(count);
        for (k, pivot) in pivots.into_iter().enumerate() {
            diagonal.push(pivot.diagonal);
            let mut column = pivot
                .lower
                .into_iter()
                .map(|(row, value)| (row_order[row], value))
                .collect::<Entries>();
            column.sort_unstable_by_key(|&(i, _)| i);
            lower.push(column);
            for (column, value) in pivot.upper_row {
                upper[column_order[column]].push((k, value));
            }
        }
        Some(Self {
            rows,
            slots,
            lower,
            upper,
            diagonal,
        })
    }

    pub(super) fn from_simplex(basis: &BasisFactor) -> Self {
        let factor = &basis.factor;
        let rows = factor
            .l_pivot_index
            .iter()
            .map(|&i| i as usize)
            .collect::<Vec<_>>();
        let columns = |starts: &[usize], ends: &[usize], index: &[usize], value: &[f64]| {
            starts
                .iter()
                .zip(ends)
                .map(|(&start, &end)| {
                    (start..end)
                        .map(|i| (factor.l_pivot_lookup[index[i]], value[i]))
                        .collect()
                })
                .collect()
        };
        Self {
            rows,
            slots: basis.pivot_columns(),
            lower: columns(
                &factor.l_start,
                &factor.l_start[1..],
                &factor.l_index,
                &factor.l_value,
            ),
            upper: columns(
                &factor.u_start,
                &factor.u_end,
                &factor.u_index,
                &factor.u_value,
            ),
            diagonal: factor.u_pivot_value.clone(),
        }
    }
}

fn peel_singletons(
    primary: &[Entries],
    cross: &[Entries],
    live: &mut [bool],
    cross_live: &mut [bool],
    mut eliminate: impl FnMut(usize, usize, f64, Entries),
) {
    let mut degree = vec![0; primary.len()];
    let mut sole = vec![0; primary.len()];
    let mut queue = VecDeque::new();
    for (j, column) in primary.iter().enumerate().filter(|&(j, _)| live[j]) {
        for &(i, _) in column.iter().filter(|&&(i, _)| cross_live[i]) {
            degree[j] += 1;
            sole[j] ^= i;
        }
        if degree[j] == 1 {
            queue.push_back(j);
        }
    }
    while let Some(j) = queue.pop_front() {
        if degree[j] != 1 {
            continue;
        }
        let i = sole[j];
        let &(_, pivot) = cross[i].iter().find(|&&(column, _)| column == j).unwrap();
        if pivot.abs() < 1e-14 {
            continue;
        }
        live[j] = false;
        cross_live[i] = false;
        let mut entries = Vec::new();
        for &(column, value) in cross[i].iter().filter(|&&(column, _)| live[column]) {
            entries.push((column, value));
            degree[column] -= 1;
            sole[column] ^= i;
            if degree[column] == 1 {
                queue.push_back(column);
            }
        }
        eliminate(j, i, pivot, entries);
    }
}
