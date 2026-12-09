//! Parallel-row merging, following HiGHS's HPresolveParallelRowsAndCols
//! (MIT, 68b9b17). Rounded normalized coefficients only choose candidates.
use crate::{Budget, dyadic::Dy};
use lp_ip_craft::{Model, Result};
use std::collections::HashMap;

fn equal_products(a: f64, b: f64, c: f64, d: f64) -> bool {
    fn product(a: f64, b: f64) -> Option<Dy> {
        Dy::from_f64(a)?.mul(&Dy::from_f64(b)?)
    }
    product(a, b)
        .zip(product(c, d))
        .is_some_and(|(left, right)| left.cmp(&right).is_some_and(|o| o.is_eq()))
}

fn translate(value: f64, from: f64, to: f64) -> Option<f64> {
    if !value.is_finite() {
        return Some(if from.is_sign_negative() == to.is_sign_negative() {
            value
        } else {
            -value
        });
    }
    let scaled = value * (to / from);
    if equal_products(scaled, from, value, to) {
        Some(scaled)
    } else {
        // Different evaluation order can avoid an intermediate underflow.
        let scaled = (value / from) * to;
        equal_products(scaled, from, value, to).then_some(scaled)
    }
}

struct Row {
    index: usize,
    pivot: f64,
    coefficients: Vec<f64>,
}
type Signature = Vec<(usize, u64)>;

pub(crate) fn merge(model: &mut Model, budget: &Budget<'_>) -> Result<u64> {
    let a = model.matrix();
    let mut bounds = model.rows().clone();
    let mut buckets = HashMap::<Signature, Vec<Row>>::new();
    let mut merged = 0;
    for i in 0..model.m() {
        if budget.stop().is_some() {
            break;
        }
        let (l, u) = (bounds.lower[i], bounds.upper[i]);
        if !l.is_finite() && !u.is_finite() {
            continue;
        }
        let terms = (a.pattern.indptr[i]..a.pattern.indptr[i + 1])
            .filter_map(|k| (a.values[k] != 0.).then_some((a.pattern.indices[k], a.values[k])));
        let Some((_, pivot)) = terms.clone().max_by(|a, b| a.1.abs().total_cmp(&b.1.abs())) else {
            continue;
        };
        let signature = terms
            .clone()
            .map(|(j, c)| (j, (c / pivot).to_bits()))
            .collect();
        let coefficients: Vec<_> = terms.map(|(_, c)| c).collect();
        let group = buckets.entry(signature).or_default();
        let mut found = false;
        for other in group.iter().take(8) {
            // Identical nonzero pivots make coefficient equality exact and
            // leave each side in the same units. Other pivots still need
            // the exact cross-product and side-translation checks.
            let same_pivot = pivot == other.pivot;
            let same_row = if same_pivot {
                coefficients == other.coefficients
            } else {
                coefficients
                    .iter()
                    .zip(&other.coefficients)
                    .all(|(&c, &v)| equal_products(c, other.pivot, v, pivot))
            };
            if !same_row {
                continue;
            }
            let (lower, upper) = if pivot.is_sign_negative() == other.pivot.is_sign_negative() {
                (l, u)
            } else {
                (u, l)
            };
            let (lower, upper) = if same_pivot {
                (lower, upper)
            } else {
                let Some(sides) =
                    translate(lower, pivot, other.pivot).zip(translate(upper, pivot, other.pivot))
                else {
                    continue;
                };
                sides
            };
            let lower = lower.max(bounds.lower[other.index]);
            let upper = upper.min(bounds.upper[other.index]);
            if lower > upper {
                // Leave contradictory rows available to the checked LP.
                continue;
            }
            bounds.lower[other.index] = lower;
            bounds.upper[other.index] = upper;
            bounds.lower[i] = f64::NEG_INFINITY;
            bounds.upper[i] = f64::INFINITY;
            found = true;
            merged += 1;
            break;
        }
        if !found {
            group.push(Row {
                index: i,
                pivot,
                coefficients,
            });
        }
    }
    if merged > 0 {
        let mut data = model.data().clone();
        data.rows = bounds;
        *model = Model::new(data)?;
    }
    Ok(merged)
}

/// Detect a violated, small difference of two nearly parallel equalities.
/// Individual row residuals can both pass while their exact difference fixes
/// a materially different point. Screen short parallel rows and small
/// connected equality blocks. The checked numerical incumbent policy also
/// requires exact original feasibility or a verified reconstruction.
pub(crate) fn weak_equality_residual(model: &Model, point: &[f64], tolerance: f64) -> bool {
    let matrix = model.matrix();
    let range = |i| matrix.pattern.indptr[i]..matrix.pattern.indptr[i + 1];
    let rows = model.rows();
    let mut matching = HashMap::<&[usize], Vec<usize>>::new();
    for (i, (&rhs, &upper)) in rows.lower.iter().zip(&rows.upper).enumerate() {
        let current = range(i);
        if !rhs.is_finite() || rhs != upper || !(1..=12).contains(&current.len()) {
            continue;
        }
        let columns = &matrix.pattern.indices[current.clone()];
        let coefficients = &matrix.values[current];
        let group = matching.entry(columns).or_default();
        for &j in group.iter() {
            if violates_difference(
                columns,
                coefficients,
                &matrix.values[range(j)],
                [rhs, rows.lower[j]],
                point,
                tolerance,
            )
            .unwrap_or(false)
            {
                return true;
            }
        }
        if group.len() < 8 {
            group.push(i);
        }
    }
    weak_connected_block(model, point, tolerance)
}

fn weak_connected_block(model: &Model, point: &[f64], tolerance: f64) -> bool {
    let matrix = model.matrix();
    let range = |i| matrix.pattern.indptr[i]..matrix.pattern.indptr[i + 1];
    let movable = |j: usize| {
        !model.kinds()[j].is_integral() && model.variables().lower[j] < model.variables().upper[j]
    };
    let rows = model.rows();
    let equalities = rows
        .lower
        .iter()
        .zip(&rows.upper)
        .enumerate()
        .filter_map(|(i, (&lo, &hi))| (lo.is_finite() && lo == hi).then_some(i));
    let columns = |i| {
        range(i)
            .map(|k| matrix.pattern.indices[k])
            .filter(|&j| movable(j))
    };
    let mut parent: Vec<_> = (0..model.n()).collect();
    for i in equalities.clone() {
        let mut group = columns(i);
        if let Some(first) = group.next() {
            for j in group {
                let a = crate::components::root(&mut parent, first);
                let b = crate::components::root(&mut parent, j);
                parent[b] = a;
            }
        }
    }
    let mut blocks = HashMap::<usize, Vec<usize>>::new();
    for i in equalities {
        if let Some(first) = columns(i).next() {
            let component = crate::components::root(&mut parent, first);
            let block = blocks.entry(component).or_default();
            if block.len() <= 12 {
                block.push(i);
            }
        }
    }
    blocks.values().any(|rows| {
        if !(3..=12).contains(&rows.len()) {
            return false;
        }
        let columns: std::collections::BTreeSet<_> =
            rows.iter().flat_map(|&i| columns(i)).take(1_024).collect();
        if !(2..=8).contains(&columns.len()) {
            return false;
        }
        let columns: Vec<_> = columns.into_iter().collect();
        weak_block(model, point, &columns, rows, tolerance).unwrap_or(false)
    })
}

struct ExactRow {
    coefficient: Vec<Dy>,
    remainder: Dy,
    scale: Dy,
}

fn magnitude(value: &Dy) -> Dy {
    if value.is_positive() {
        value.clone()
    } else {
        value.neg()
    }
}

fn weak_block(
    model: &Model,
    point: &[f64],
    columns: &[usize],
    rows: &[usize],
    tolerance: f64,
) -> Option<bool> {
    let matrix = model.matrix();
    let mut block = Vec::new();
    for &i in rows {
        let mut row = ExactRow {
            coefficient: vec![Dy::zero(); columns.len()],
            remainder: Dy::from_f64(-model.rows().lower[i])?,
            scale: Dy::zero(),
        };
        for k in matrix.pattern.indptr[i]..matrix.pattern.indptr[i + 1] {
            let j = matrix.pattern.indices[k];
            let c = Dy::from_f64(matrix.values[k])?;
            row.remainder = row.remainder.add(&c.mul(&Dy::from_f64(point[j])?)?)?;
            if let Ok(p) = columns.binary_search(&j) {
                row.scale = row.scale.add(&magnitude(&c))?;
                row.coefficient[p] = c;
            }
        }
        block.push(row);
    }
    let weak = Dy::from_f64(1e-7)?;
    let tolerance = Dy::from_f64(tolerance)?;
    let mut active = 0;
    for c in 0..columns.len() {
        let pivot = (active..block.len())
            .filter(|&i| magnitude(&block[i].coefficient[c]).is_positive())
            .max_by(|&a, &b| {
                let a = &block[a];
                let b = &block[b];
                magnitude(&a.coefficient[c])
                    .mul(&b.scale)
                    .zip(magnitude(&b.coefficient[c]).mul(&a.scale))
                    .and_then(|(a, b)| a.cmp(&b))
                    .unwrap_or(std::cmp::Ordering::Equal)
            });
        let Some(pivot) = pivot else { continue };
        block.swap(active, pivot);
        let (done, remaining) = block.split_at_mut(active + 1);
        let pivot = &done[active];
        let a = &pivot.coefficient[c];
        for row in remaining {
            let b = row.coefficient[c].clone();
            if !magnitude(&b).is_positive() {
                continue;
            }
            let eliminate = |left: &Dy, right: &Dy| left.mul(a)?.add(&right.mul(&b)?.neg());
            row.remainder = eliminate(&row.remainder, &pivot.remainder)?;
            row.scale = row
                .scale
                .mul(&magnitude(a))?
                .add(&pivot.scale.mul(&magnitude(&b))?)?;
            let mut norm = Dy::zero();
            for (entry, p) in row.coefficient[c..].iter_mut().zip(&pivot.coefficient[c..]) {
                *entry = eliminate(entry, p)?;
                norm = norm.add(&magnitude(entry))?;
            }
            if norm.cmp(&row.scale.mul(&weak)?)?.is_le()
                && magnitude(&row.remainder)
                    .cmp(&norm.mul(&tolerance)?)?
                    .is_gt()
            {
                return Some(true);
            }
        }
        active += 1;
    }
    Some(false)
}

fn violates_difference(
    columns: &[usize],
    left: &[f64],
    right: &[f64],
    sides: [f64; 2],
    point: &[f64],
    tolerance: f64,
) -> Option<bool> {
    let pivot = (0..left.len()).max_by(|&i, &j| left[i].abs().total_cmp(&left[j].abs()))?;
    let (a, b) = (left[pivot], right[pivot]);
    let common = (a * b).abs();
    if common == 0. || !common.is_finite() {
        return Some(false);
    }
    if left.iter().zip(right).any(|(&c, &d)| {
        let difference = c * b - d * a;
        !difference.is_finite() || difference.abs() > 1e-7 * common
    }) {
        return Some(false);
    }
    let (left_pivot, right_pivot) = (Dy::from_f64(a)?, Dy::from_f64(b)?);
    let difference = |c: f64, d: f64| {
        Dy::from_f64(c)?
            .mul(&right_pivot)?
            .add(&Dy::from_f64(d)?.mul(&left_pivot)?.neg())
    };
    let mut residual = difference(sides[0], sides[1])?.neg();
    let mut norm = Dy::zero();
    for ((&c, &d), &column) in left.iter().zip(right).zip(columns) {
        let coefficient = difference(c, d)?;
        residual = residual.add(&coefficient.mul(&Dy::from_f64(point[column])?)?)?;
        let magnitude = if coefficient.is_positive() {
            coefficient
        } else {
            coefficient.neg()
        };
        norm = norm.add(&magnitude)?;
    }
    // A zero coefficient norm still has a meaningful check: if the
    // right side survived exact elimination, these equalities disagree.
    let allowance = norm.mul(&Dy::from_f64(tolerance)?)?;
    Some(residual.cmp(&allowance)?.is_gt() || residual.neg().cmp(&allowance)?.is_gt())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{CancellationToken, Instant, NativeOptions, Sense};
    use lp_ip_craft::{Bounds, CsrMatrix, ModelData, VariableKind};

    #[test]
    fn rounded_signature_collision_never_merges_nonparallel_rows() {
        // Both normalized leading coefficients underflow to zero. The
        // products are still distinct in exact dyadic arithmetic.
        let mut model = Model::new(ModelData {
            sense: Sense::Minimize,
            objective: vec![1.; 2],
            objective_offset: 0.,
            variables: Bounds::new(vec![0.; 2], vec![1.; 2]),
            kinds: vec![VariableKind::Binary; 2],
            matrix: CsrMatrix::from_dense(
                2,
                2,
                &[f64::from_bits(1), 1e200, f64::from_bits(2), 1e200],
            )
            .unwrap(),
            rows: Bounds::new(vec![f64::NEG_INFINITY; 2], vec![1., 2.]),
        })
        .unwrap();
        let budget = Budget {
            start: Instant::now(),
            settings: &NativeOptions::default(),
            cancel: &CancellationToken::default(),
            pivots: 0,
        };
        assert_eq!(merge(&mut model, &budget).unwrap(), 0);
    }

    #[test]
    fn proportional_ranged_rows_merge_with_translated_sides() {
        let mut model = Model::new(ModelData {
            sense: Sense::Minimize,
            objective: vec![1., 1.],
            objective_offset: 0.,
            variables: Bounds::new(vec![0.; 2], vec![10.; 2]),
            kinds: vec![VariableKind::Integer; 2],
            matrix: CsrMatrix::from_dense(4, 2, &[2., 3., -6., -9., 6., 9.000000000000002, 2., 3.])
                .unwrap(),
            rows: Bounds::new(vec![0., -24., 0., 3.], vec![10., -6., 30., 7.]),
        })
        .unwrap();
        let budget = Budget {
            start: Instant::now(),
            settings: &NativeOptions::default(),
            cancel: &CancellationToken::default(),
            pivots: 0,
        };
        assert_eq!(merge(&mut model, &budget).unwrap(), 2);
        assert_eq!(
            model.rows().lower,
            vec![3., f64::NEG_INFINITY, 0., f64::NEG_INFINITY]
        );
        assert_eq!(
            model.rows().upper,
            vec![7., f64::INFINITY, 30., f64::INFINITY]
        );
    }
}
