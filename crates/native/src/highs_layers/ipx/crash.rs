//! Weighted crash candidates from HiGHS IPX GuessBasis. See LICENSE-HiGHS.
use super::{IpxError, IpxIterate, IpxModel};
use crate::highs_layers::{Orientation, SparseMatrix};

#[derive(Clone, Copy, PartialEq, Eq)]
enum RowMatch {
    Excluded,
    Unmatched,
    Column(usize),
}

struct PathStep {
    column: usize,
    next: usize,
    row: usize,
}

impl IpxModel {
    /// Produce the ordered basis candidates before rank checking and replacing
    /// fixed logical variables. Free structural variables need a separate crash.
    pub fn crash_candidates(&self, point: &IpxIterate) -> Result<Vec<usize>, IpxError> {
        let weights = self.crash_weights(point);
        if weights.iter().any(|w| !w.is_finite()) {
            return Err(IpxError::NeedsFreeColumnCrash);
        }
        let a = &self.matrix;
        let mut rowwise = a.clone();
        rowwise.set_orientation(Orientation::Rowwise);
        let mut basis = Vec::with_capacity(a.rows);
        let mut active = vec![true; a.columns];
        let mut matches = vec![RowMatch::Unmatched; a.rows];
        for (i, matched) in matches.iter_mut().enumerate() {
            let mut row_max = 0_f64;
            let mut best = None;
            let mut best_weight = 0.;
            for p in rowwise.start[i]..rowwise.start[i + 1] {
                let j = rowwise.index[p];
                if !active[j] {
                    continue;
                }
                let weight = rowwise.value[p].abs() * weights[j];
                row_max = row_max.max(weight);
                if weight > best_weight && a.start[j + 1] - a.start[j] == 1 {
                    best_weight = weight;
                    best = Some(j);
                }
            }
            if let Some(j) = best
                && best_weight >= 0.5 * row_max
            {
                *matched = RowMatch::Excluded;
                basis.push(j);
                active[j] = false;
            }
        }
        let mut by_weight = (0..a.columns).collect::<Vec<_>>();
        by_weight.sort_unstable_by(|&i, &j| weights[j].total_cmp(&weights[i]).then(j.cmp(&i)));
        let mut marked = vec![None; a.columns];
        let mut cheap = a.start[..a.columns].to_vec();
        let mut stack = Vec::new();
        let mut failures = 0;
        for j in by_weight {
            if !active[j] {
                continue;
            }
            if weights[j] == 0. {
                break;
            }
            if augment(a, j, &mut matches, &mut cheap, &mut marked, &mut stack) {
                basis.push(j);
            } else {
                failures += 1;
            }
            if failures >= 10 * (a.rows - basis.len()) {
                break;
            }
        }
        basis.extend(matches.iter().enumerate().filter_map(|(i, m)| {
            (*m == RowMatch::Unmatched).then_some(self.structural_columns + i)
        }));
        Ok(basis)
    }

    pub(super) fn crash_weights(&self, point: &IpxIterate) -> Vec<f64> {
        (0..self.matrix.columns)
            .map(|j| {
                if self.lower[j] == self.upper[j] || point.fixed(j) {
                    0.
                } else {
                    1. / (point.zl[j] / point.xl[j] + point.zu[j] / point.xu[j]).sqrt()
                }
            })
            .collect()
    }
}

fn augment(
    matrix: &SparseMatrix,
    first: usize,
    matches: &mut [RowMatch],
    cheap: &mut [usize],
    marked: &mut [Option<usize>],
    stack: &mut Vec<PathStep>,
) -> bool {
    stack.clear();
    stack.push(PathStep {
        column: first,
        next: matrix.start[first],
        row: 0,
    });
    while let Some(step) = stack.last_mut() {
        let j = step.column;
        let end = matrix.start[j + 1];
        if marked[j] != Some(first) {
            marked[j] = Some(first);
            while cheap[j] < end {
                let i = matrix.index[cheap[j]];
                cheap[j] += 1;
                if matches[i] == RowMatch::Unmatched {
                    step.row = i;
                    for step in stack.iter().rev() {
                        matches[step.row] = RowMatch::Column(step.column);
                    }
                    return true;
                }
            }
        }
        let next = (step.next..end).find_map(|p| {
            let i = matrix.index[p];
            match matches[i] {
                RowMatch::Column(next) if marked[next] != Some(first) => Some((p, i, next)),
                _ => None,
            }
        });
        if let Some((p, i, column)) = next {
            step.next = p + 1;
            step.row = i;
            stack.push(PathStep {
                column,
                next: matrix.start[column],
                row: 0,
            });
        } else {
            stack.pop();
        }
    }
    false
}
