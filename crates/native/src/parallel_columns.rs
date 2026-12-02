//! Merge proportional columns with an exact projection and checked postsolve.
//! Inspired by `HPresolve::parallelRowsAndCols` in HiGHS (MIT, 68b9b17).
use crate::{Budget, dyadic::Dy, one_sided::MAX_FINITE_BOUND};
use lp_ip_craft::{CsrMatrix, Model, ModelData, VariableKind};
use std::{
    collections::{HashMap, hash_map::DefaultHasher},
    hash::{Hash, Hasher},
};

pub(crate) struct Merge {
    kept: usize,
    removed: usize,
    scale: f64,
    intervals: [(f64, f64); 2],
    integral: bool,
}

fn exact_float(value: &Dy) -> Option<f64> {
    let (lo, hi) = value.bracket()?;
    (lo == hi).then_some(lo)
}

fn exact_sum(value: f64, scale: f64, term: f64) -> Option<f64> {
    exact_float(&Dy::from_f64(value)?.add(&Dy::from_f64(scale)?.mul(&Dy::from_f64(term)?)?)?)
}

impl Merge {
    pub fn scaled(&self) -> bool {
        self.scale.abs() != 1.
    }

    pub fn project(&self, point: &mut Vec<f64>) -> Option<f64> {
        let removed = point[self.removed];
        point[self.kept] = exact_sum(point[self.kept], self.scale, removed)?;
        point.remove(self.removed);
        Some(removed)
    }

    pub fn restore(&self, point: &mut Vec<f64>, hint: Option<f64>) -> Option<()> {
        let slot = self.kept - usize::from(self.kept > self.removed);
        let sum = point[slot];
        let [(a_lo, a_hi), (b_lo, b_hi)] = self.intervals;
        let split_on_second = |b: f64| {
            let a = exact_sum(sum, -self.scale, b)?;
            (a_lo <= a && a <= a_hi && b_lo <= b && b <= b_hi).then_some((a, b))
        };
        let split_on_first = |a: f64| {
            let b = exact_float(
                &Dy::from_f64(sum)?
                    .sub(&Dy::from_f64(a)?)?
                    .div_exact(&Dy::from_f64(self.scale)?)?,
            )?;
            (a_lo <= a && a <= a_hi && b_lo <= b && b <= b_hi).then_some((a, b))
        };
        let (first, last) = self.ordered_second();
        let (a, b) = hint.and_then(split_on_second).or_else(|| {
            if self.integral && self.scaled() {
                // In the oriented domain, the smallest b' compatible with
                // a <= upper(a) is ceil((sum - upper(a)) / |scale|).
                if !sum.is_finite() || sum.abs() > MAX_FINITE_BOUND || sum.fract() != 0. {
                    return None;
                }
                let step = self.scale.abs() as i64;
                let floor = (a_hi as i64 - sum as i64).div_euclid(step);
                let direction = self.scale.signum();
                let b = direction * (-floor).max((direction * first) as i64) as f64;
                return split_on_second(b);
            }
            [first, last, 0.]
                .into_iter()
                .find_map(split_on_second)
                .or_else(|| [a_lo, a_hi, 0.].into_iter().find_map(split_on_first))
        })?;
        point[slot] = a;
        point.insert(self.removed, b);
        Some(())
    }

    fn ordered_second(&self) -> (f64, f64) {
        let (lo, hi) = self.intervals[1];
        if self.scale > 0. { (lo, hi) } else { (hi, lo) }
    }

    fn from_pair(model: &Model, kept: usize, removed: usize, scale: f64) -> Option<Self> {
        let bounds = model.variables();
        let a = (bounds.lower[kept], bounds.upper[kept]);
        let b = (bounds.lower[removed], bounds.upper[removed]);
        let integral = model.kinds()[kept].is_integral();
        if integral {
            if [a.0, a.1, b.0, b.1]
                .iter()
                .any(|v| v.abs() > MAX_FINITE_BOUND || v.fract() != 0.)
            {
                return None;
            }
            let step = scale.abs();
            // Adjacent translated integer intervals must overlap or touch.
            if step.fract() != 0.
                || step > MAX_FINITE_BOUND
                || (step as i64 - 1) > a.1 as i64 - a.0 as i64
            {
                return None;
            }
        }
        Some(Self {
            kept,
            removed,
            scale,
            intervals: [a, b],
            integral,
        })
    }

    fn transform(&self, model: &Model, budget: &Budget<'_>) -> Option<Model> {
        let (a_lo, a_hi) = self.intervals[0];
        let (b_lo, b_hi) = self.ordered_second();
        let lower = exact_sum(a_lo, self.scale, b_lo)?;
        let upper = exact_sum(a_hi, self.scale, b_hi)?;
        if lower.abs().max(upper.abs()) > MAX_FINITE_BOUND {
            return None;
        }
        let mut variables = model.variables().clone();
        let mut kinds = model.kinds().to_vec();
        let mut objective = model.objective().to_vec();
        variables.lower[self.kept] = lower;
        variables.upper[self.kept] = upper;
        if kinds[self.kept].is_integral() {
            kinds[self.kept] = VariableKind::Integer;
        }
        variables.lower.remove(self.removed);
        variables.upper.remove(self.removed);
        kinds.remove(self.removed);
        objective.remove(self.removed);

        let a = model.matrix();
        let mut starts = vec![0];
        let mut columns = Vec::with_capacity(a.pattern.indices.len());
        let mut values = Vec::with_capacity(a.values.len());
        for row in 0..model.m() {
            if budget.stop().is_some() {
                return None;
            }
            for t in a.pattern.indptr[row]..a.pattern.indptr[row + 1] {
                let j = a.pattern.indices[t];
                if j != self.removed {
                    columns.push(j - usize::from(j > self.removed));
                    values.push(a.values[t]);
                }
            }
            starts.push(values.len());
        }
        Model::new(ModelData {
            sense: model.sense(),
            objective,
            objective_offset: model.objective_offset(),
            variables,
            kinds,
            matrix: CsrMatrix::new(model.m(), model.n() - 1, starts, columns, values),
            rows: model.rows().clone(),
        })
        .ok()
    }
}

fn fingerprint(column: &[(usize, f64)], cost: f64, integer: bool, scaled: bool) -> (u64, f64) {
    let pivot = if scaled {
        column
            .iter()
            .map(|&(_, c)| c)
            .max_by(|a, b| a.abs().total_cmp(&b.abs()))
            .unwrap()
    } else {
        column[0].1.signum()
    };
    let normalize = |c: f64| {
        let v = c / pivot;
        if v == 0. { 0 } else { v.to_bits() }
    };
    let mut state = DefaultHasher::new();
    integer.hash(&mut state);
    normalize(cost).hash(&mut state);
    for &(row, coefficient) in column {
        (row, normalize(coefficient)).hash(&mut state);
    }
    (state.finish(), pivot)
}

fn matches_scale(kept: &[(usize, f64)], removed: &[(usize, f64)], scale: f64) -> bool {
    kept.iter()
        .zip(removed)
        .all(|(&(i, a), &(j, b))| i == j && scale_matches(a, b, scale))
}

fn scale_matches(a: f64, b: f64, scale: f64) -> bool {
    a * scale == b && (scale.abs() == 1. || exact_sum(0., scale, a) == Some(b))
}

/// A hash collision can only propose a pair. Every stored coefficient and
/// objective is compared in exact binary64 data before changing the model.
pub(crate) fn reduce_one(model: &Model, budget: &Budget<'_>) -> Option<(Model, Merge)> {
    let scaled = budget.settings.scaled_parallel_columns;
    let n = model.n();
    let a = model.matrix();
    let mut columns = vec![Vec::new(); n];
    for row in 0..model.m() {
        if budget.stop().is_some() {
            return None;
        }
        for t in a.pattern.indptr[row]..a.pattern.indptr[row + 1] {
            if a.values[t] != 0. {
                columns[a.pattern.indices[t]].push((row, a.values[t]));
            }
        }
    }
    let mut seen = HashMap::<u64, Vec<(usize, f64)>>::new();
    for j in 0..n {
        if budget.stop().is_some() {
            break;
        }
        let column = &columns[j];
        if column.is_empty() {
            continue;
        }
        let cost = model.objective()[j];
        let integer = model.kinds()[j].is_integral();
        let (signature, pivot) = fingerprint(column, cost, integer, scaled);
        let peers = seen.entry(signature).or_default();
        for &(k, previous_pivot) in peers.iter().take(if scaled { 8 } else { usize::MAX }) {
            if model.kinds()[k].is_integral() != integer || column.len() != columns[k].len() {
                continue;
            }
            let candidates = [
                (k, j, pivot / previous_pivot),
                (j, k, previous_pivot / pivot),
            ];
            for (kept, removed, scale) in candidates.into_iter().take(if scaled { 2 } else { 1 }) {
                if !scale.is_finite()
                    || scale == 0.
                    || !scale_matches(model.objective()[kept], model.objective()[removed], scale)
                    || !matches_scale(&columns[kept], &columns[removed], scale)
                {
                    continue;
                }
                if let Some(merge) = Merge::from_pair(model, kept, removed, scale) {
                    if let Some(reduced) = merge.transform(model, budget) {
                        return Some((reduced, merge));
                    }
                }
            }
        }
        peers.push((j, pivot));
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{CancellationToken, NativeOptions};
    use lp_ip_craft::{Bounds, Sense};
    use std::time::Instant;

    fn paired(direction: f64, second_cost: f64) -> Model {
        Model::new(ModelData {
            sense: Sense::Maximize,
            objective: vec![3., second_cost],
            objective_offset: 0.,
            variables: Bounds::new(vec![0.; 2], vec![1.; 2]),
            kinds: vec![VariableKind::Binary; 2],
            matrix: CsrMatrix::from_dense(1, 2, &[2., 2. * direction]).unwrap(),
            rows: Bounds::new(vec![f64::NEG_INFINITY], vec![3.]),
        })
        .unwrap()
    }

    #[test]
    fn column_merge_round_trips_equal_and_opposite_integer_columns() {
        let cancel = CancellationToken::default();
        let settings = NativeOptions::default();
        let budget = Budget {
            start: Instant::now(),
            settings: &settings,
            cancel: &cancel,
            pivots: 0,
        };
        for sign in [1., -1.] {
            let model = paired(sign, 3. * sign);
            let (reduced, merge) = reduce_one(&model, &budget).unwrap();
            assert_eq!(reduced.n(), 1);
            assert_eq!(reduced.kinds(), &[VariableKind::Integer]);
            for a in [0., 1.] {
                for b in [0., 1.] {
                    let mut point = vec![a, b];
                    let hint = merge.project(&mut point).unwrap();
                    assert_eq!(point, [a + sign * b]);
                    let mut canonical = point.clone();
                    merge.restore(&mut point, Some(hint)).unwrap();
                    assert_eq!(point, [a, b]);
                    merge.restore(&mut canonical, None).unwrap();
                    assert!(canonical.iter().all(|x| *x == 0. || *x == 1.));
                    assert_eq!(canonical[0] + sign * canonical[1], a + sign * b);
                }
            }
            let near_miss = paired(sign, 3. * sign + 2.0f64.powi(-40));
            assert!(reduce_one(&near_miss, &budget).is_none());
        }
    }

    #[test]
    fn scaled_integer_column_keeps_the_other_index_and_covers_every_lattice_value() {
        let cancel = CancellationToken::default();
        let settings = NativeOptions {
            scaled_parallel_columns: true,
            ..Default::default()
        };
        let budget = Budget {
            start: Instant::now(),
            settings: &settings,
            cancel: &cancel,
            pivots: 0,
        };
        let mut data = paired(-1., -3.).data().clone();
        data.objective = vec![-9., 3.];
        data.matrix = CsrMatrix::from_dense(2, 2, &[-6., 2., 12., -4.]).unwrap();
        data.rows = Bounds::new(vec![-100.; 2], vec![100.; 2]);
        data.kinds = vec![VariableKind::Integer; 2];
        data.variables = Bounds::new(vec![-1., -2.], vec![2., 2.]);
        let model = Model::new(data.clone()).unwrap();
        let (reduced, rule) = reduce_one(&model, &budget).unwrap();
        assert_eq!((rule.kept, rule.removed, rule.scale), (1, 0, -3.));
        assert_eq!(reduced.objective(), &[3.]);
        assert_eq!(reduced.variables().lower, [-8.]);
        assert_eq!(reduced.variables().upper, [5.]);
        for sum in -8..=5 {
            let mut point = vec![f64::from(sum)];
            rule.restore(&mut point, None).unwrap();
            assert!(point[0].fract() == 0. && point[1].fract() == 0.);
            assert_eq!(point[1] - 3. * point[0], f64::from(sum));
        }
        let mut point = vec![2., 2.];
        let hint = rule.project(&mut point).unwrap();
        assert_eq!(point, [-4.]);
        rule.restore(&mut point, Some(hint)).unwrap();
        assert_eq!(point, [2., 2.]);

        // The reverse ratio is nondyadic. With a one-wide retained
        // interval, the integer images under step three have a hole.
        data.variables.upper[1] = -1.;
        assert!(reduce_one(&Model::new(data).unwrap(), &budget).is_none());
    }

    #[test]
    fn scaled_continuous_columns_require_an_exact_scale_and_full_match() {
        let settings = NativeOptions {
            scaled_parallel_columns: true,
            ..Default::default()
        };
        let budget = Budget {
            start: Instant::now(),
            settings: &settings,
            cancel: &CancellationToken::default(),
            pivots: 0,
        };
        let mut data = paired(1., 3.).data().clone();
        data.kinds = vec![VariableKind::Continuous; 2];
        data.objective = vec![8., 6.];
        data.matrix = CsrMatrix::from_dense(2, 2, &[2., 1.5, -4., -3.]).unwrap();
        data.rows = Bounds::new(vec![-10.; 2], vec![10.; 2]);
        let (reduced, rule) = reduce_one(&Model::new(data.clone()).unwrap(), &budget).unwrap();
        assert_eq!(reduced.variables().upper, [1.75]);
        let mut point = vec![0.5, 0.25];
        let hint = rule.project(&mut point).unwrap();
        assert_eq!(point, [0.6875]);
        rule.restore(&mut point, Some(hint)).unwrap();
        assert_eq!(point, [0.5, 0.25]);
        // Neither exact scalar between the two columns is a dyadic.
        data.matrix = CsrMatrix::from_dense(2, 2, &[3., 5., -6., -10.]).unwrap();
        data.objective = vec![6., 10.];
        assert!(reduce_one(&Model::new(data.clone()).unwrap(), &budget).is_none());
        // Rounded normalized coefficients collide at the underflowed zero.
        data.matrix =
            CsrMatrix::from_dense(2, 2, &[1e200, 2e200, f64::from_bits(1), f64::from_bits(3)])
                .unwrap();
        data.objective = vec![1., 2.];
        assert!(reduce_one(&Model::new(data).unwrap(), &budget).is_none());
    }
}
