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
            if !coefficients
                .iter()
                .zip(&other.coefficients)
                .all(|(&c, &v)| equal_products(c, other.pivot, v, pivot))
            {
                continue;
            }
            let (lower, upper) = if pivot.is_sign_negative() == other.pivot.is_sign_negative() {
                (l, u)
            } else {
                (u, l)
            };
            let Some((lower, upper)) =
                translate(lower, pivot, other.pivot).zip(translate(upper, pivot, other.pivot))
            else {
                continue;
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
            matrix: CsrMatrix::from_dense(3, 2, &[2., 3., -6., -9., 6., 9.000000000000002])
                .unwrap(),
            rows: Bounds::new(vec![0., -24., 0.], vec![10., -6., 30.]),
        })
        .unwrap();
        let budget = Budget {
            start: Instant::now(),
            settings: &NativeOptions::default(),
            cancel: &CancellationToken::default(),
            pivots: 0,
        };
        assert_eq!(merge(&mut model, &budget).unwrap(), 1);
        assert_eq!(model.rows().lower, vec![2., f64::NEG_INFINITY, 0.]);
        assert_eq!(model.rows().upper, vec![8., f64::INFINITY, 30.]);
    }
}
