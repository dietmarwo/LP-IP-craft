//! Sparse zero-half cuts from tight binary row sides.
//!
//! Add two or three valid row sides in the coordinates y = x or y = 1 - x.
//! Every y is a nonnegative integer. Dividing by two and flooring each
//! coefficient gives an integer left side bounded above by the original sum
//! divided by two, so the right side can also be floored exactly.
use crate::{Budget, certified_cuts, transform::integer_row_limits};
use lp_ip_craft::Model;
use std::collections::{BTreeMap, HashSet};

const MAX_TERMS: usize = 64;
const MAX_SIDES: usize = 512;
const NEIGHBOURS: usize = 4;

struct Side {
    row: usize,
    rhs: i64,
    terms: Vec<(usize, i64)>,
    slack: f64,
}

#[derive(Default)]
pub(crate) struct Stats {
    pub work: u64,
    pub attempts: u64,
    pub generated: u64,
}

fn cut(sides: &[&Side], complemented: &[bool]) -> Option<certified_cuts::Cut> {
    let total: i64 = sides.iter().map(|side| side.rhs).sum();
    if total.rem_euclid(2) == 0 {
        return None;
    }
    let mut rhs = total.div_euclid(2);
    let mut merged = BTreeMap::<usize, i64>::new();
    for side in sides {
        for &(j, coefficient) in &side.terms {
            *merged.entry(j).or_default() += coefficient;
        }
    }
    let terms: Vec<_> = merged
        .into_iter()
        .filter_map(|(j, value)| {
            let half = value.div_euclid(2);
            if complemented[j] {
                rhs -= half;
            }
            (half != 0).then_some((j, if complemented[j] { -half } else { half } as f64))
        })
        .collect();
    (!terms.is_empty()).then_some(certified_cuts::Cut {
        terms,
        rhs: rhs as f64,
        family: "zero_half",
    })
}

pub(crate) fn separate(
    model: &Model,
    point: &[f64],
    budget: &Budget<'_>,
    work_limit: u64,
    cut_limit: usize,
    feasibility: f64,
) -> (Vec<certified_cuts::Cut>, Stats) {
    let mut stats = Stats::default();
    if work_limit == 0 || cut_limit == 0 {
        return (Vec::new(), stats);
    }
    let bounds = model.variables();
    let matrix = model.matrix();
    let complemented: Vec<_> = point.iter().map(|&v| v > 0.5).collect();
    let binary =
        |j: usize| model.kinds()[j].is_integral() && bounds.lower[j] >= 0. && bounds.upper[j] <= 1.;
    let fractional = |j: usize| (point[j] - point[j].round()).abs() > 1e-6;
    let mut sides = Vec::new();
    for row in 0..model.m() {
        if stats.work >= work_limit / 2 || sides.len() >= MAX_SIDES || budget.stop().is_some() {
            break;
        }
        let range = matrix.pattern.indptr[row]..matrix.pattern.indptr[row + 1];
        stats.work += range.len() as u64 + 1;
        if range.len() < 2 || range.len() > MAX_TERMS {
            continue;
        }
        let mut terms = Vec::new();
        let mut activity = 0.;
        for k in range {
            let j = matrix.pattern.indices[k];
            let value = matrix.values[k];
            if value == 0. {
                continue;
            }
            if !binary(j) || value.fract() != 0. || value.abs() > 2_147_483_648. {
                terms.clear();
                break;
            }
            activity += value * point[j];
            terms.push((j, value as i64));
        }
        if !terms
            .iter()
            .any(|&(j, a)| a.rem_euclid(2) == 1 && fractional(j))
        {
            continue;
        }
        let (lo, hi) = integer_row_limits(
            model.rows().lower[row],
            model.rows().upper[row],
            feasibility,
        );
        if lo > hi {
            continue;
        }
        for (bound, sign) in [(hi, 1_i64), (-lo, -1)] {
            if !bound.is_finite() || bound.abs() > 1_125_899_906_842_624. {
                continue;
            }
            let slack = (bound - sign as f64 * activity).max(0.);
            if slack > 0.25 {
                continue;
            }
            let mut rhs = bound as i64;
            let terms = terms
                .iter()
                .map(|&(j, a)| {
                    let a = sign * a;
                    if complemented[j] {
                        rhs -= a;
                        (j, -a)
                    } else {
                        (j, a)
                    }
                })
                .collect();
            sides.push(Side {
                row,
                rhs,
                terms,
                slack,
            });
        }
    }
    sides.sort_by(|a, b| a.slack.total_cmp(&b.slack).then(a.row.cmp(&b.row)));
    let mut incident = vec![Vec::new(); model.n()];
    for (i, side) in sides.iter().enumerate() {
        for &(j, value) in &side.terms {
            if fractional(j) && value.rem_euclid(2) == 1 && incident[j].len() < NEIGHBOURS {
                incident[j].push(i);
            }
        }
    }
    let mut candidates = Vec::new();
    let mut used = HashSet::new();
    let mut evaluate = |indices: &[usize]| {
        let mut ordered = [usize::MAX; 3];
        ordered[..indices.len()].copy_from_slice(indices);
        ordered.sort_unstable();
        if !used.insert(ordered) {
            return;
        }
        let rows: Vec<_> = indices.iter().map(|&i| &sides[i]).collect();
        stats.attempts += 1;
        if let Some(cut) = cut(&rows, &complemented) {
            stats.generated += 1;
            if certified_cuts::efficacy(&cut, point) > 1e-6 {
                candidates.push(cut);
            }
        }
    };
    let mut work = stats.work;
    'rows: for (a, first) in sides.iter().enumerate() {
        for &(pivot, value) in &first.terms {
            if value.rem_euclid(2) == 0 {
                continue;
            }
            for &b in &incident[pivot] {
                if sides[b].row == first.row {
                    continue;
                }
                if work >= work_limit || budget.stop().is_some() {
                    break 'rows;
                }
                work += (first.terms.len() + sides[b].terms.len()) as u64;
                evaluate(&[a, b]);
                for &(other, coefficient) in &first.terms {
                    if other == pivot || coefficient.rem_euclid(2) == 0 {
                        continue;
                    }
                    for &c in &incident[other] {
                        if sides[c].row == first.row || sides[c].row == sides[b].row {
                            continue;
                        }
                        if work >= work_limit || budget.stop().is_some() {
                            break 'rows;
                        }
                        work += (first.terms.len() + sides[b].terms.len() + sides[c].terms.len())
                            as u64;
                        evaluate(&[a, b, c]);
                    }
                }
            }
        }
    }
    stats.work = work;
    (
        certified_cuts::select(model, candidates, point, cut_limit, MAX_TERMS),
        stats,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::NativeOptions;
    use lp_ip_craft::{Bounds, CancellationToken, CsrMatrix, ModelData, Sense, VariableKind};
    use std::time::Instant;

    #[test]
    fn zero_half_cuts_the_fractional_triangle_and_keeps_every_binary_point() {
        for complement in [false, true] {
            let sign = if complement { -1. } else { 1. };
            let m = Model::new(ModelData {
                sense: Sense::Maximize,
                objective: vec![1.; 3],
                objective_offset: 0.,
                variables: Bounds::new(vec![0.; 3], vec![1.; 3]),
                kinds: vec![VariableKind::Binary; 3],
                matrix: CsrMatrix::from_dense(
                    3,
                    3,
                    &[sign, sign, 0., 0., sign, sign, sign, 0., sign],
                )
                .unwrap(),
                rows: Bounds::new(vec![f64::NEG_INFINITY; 3], vec![sign; 3]),
            })
            .unwrap();
            let controls = NativeOptions::default();
            let cancel = CancellationToken::default();
            let budget = Budget {
                start: Instant::now(),
                settings: &controls,
                cancel: &cancel,
                pivots: 0,
            };
            let point = [if complement { 0.50000001 } else { 0.5 }; 3];
            let (cuts, stats) = separate(&m, &point, &budget, 10_000, 16, 1e-7);
            assert_eq!(cuts.len(), 1);
            assert!(stats.attempts > 0);
            assert!(certified_cuts::efficacy(&cuts[0], &point) > 1e-6);
            for mask in 0..8 {
                let x: Vec<_> = (0..3).map(|j| f64::from(mask >> j & 1)).collect();
                let valid = [(0, 1), (1, 2), (0, 2)]
                    .iter()
                    .all(|&(i, j)| sign * (x[i] + x[j]) <= sign);
                if valid {
                    assert!(certified_cuts::efficacy(&cuts[0], &x) <= 0.);
                }
            }
        }
    }
}
