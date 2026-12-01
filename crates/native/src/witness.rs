//! Exact rational reconstruction of a nearby feasible point with fixed integers.
//! A rational witness may exist when no exactly feasible binary64 display point does.
//!
//! Effort is bounded by limb operations of the exact arithmetic (see
//! [`crate::rational::work`]), not by wall time, so whether a certificate is
//! found does not depend on machine speed or load.
use crate::{
    Budget,
    rational::{self, Rat},
};
use lp_ip_craft::{Model, Sense};
use std::cmp::Ordering;
pub(crate) struct Witness {
    pub upper: f64,
    pub point: Vec<f64>,
}
/// Limb operations allowed for one witness attempt (the largest public-model
/// attempt measured needs about 7e4).
pub(crate) const ATTEMPT_WORK: u64 = 8_000_000;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum Outcome {
    #[default]
    NotAttempted,
    Dense,
    Sparse,
    Integer,
    ModelSize,
    WorkLimit,
    Interrupted,
    FreeColumns,
    InconsistentRows,
    Bound,
    Row,
    Arithmetic,
}

impl Outcome {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::NotAttempted => "not_attempted",
            Self::Dense => "dense",
            Self::Sparse => "sparse",
            Self::Integer => "integer",
            Self::ModelSize => "model_size",
            Self::WorkLimit => "work_limit",
            Self::Interrupted => "interrupted",
            Self::FreeColumns => "free_columns",
            Self::InconsistentRows => "inconsistent_rows",
            Self::Bound => "bound",
            Self::Row => "row",
            Self::Arithmetic => "arithmetic",
        }
    }
}

struct ExactWork<'a, 'b> {
    budget: &'a Budget<'b>,
    limit: u64,
    outcome: Outcome,
}

impl ExactWork<'_, '_> {
    fn stopped(&mut self) -> bool {
        self.outcome = if rational::work() >= self.limit {
            Outcome::WorkLimit
        } else if self.budget.stop().is_some() {
            Outcome::Interrupted
        } else {
            return false;
        };
        true
    }

    fn fail<T>(&mut self, outcome: Outcome) -> Option<T> {
        self.outcome = outcome;
        None
    }
}

/// Try an exactly feasible rational completion with the integer choices fixed.
pub(crate) fn upper(
    model: &Model,
    x: &[f64],
    budget: &Budget<'_>,
    limit: u64,
) -> (Option<Witness>, u64, Outcome) {
    rational::reset_work();
    let mut work = ExactWork {
        budget,
        limit,
        outcome: Outcome::Arithmetic,
    };
    let witness = reconstruct(model, x, &mut work);
    (witness, rational::work(), work.outcome)
}

fn reconstruct(model: &Model, x: &[f64], work: &mut ExactWork<'_, '_>) -> Option<Witness> {
    if model.n() > 8192 || model.m() > 4096 || model.nnz() > 100_000 {
        return work.fail(Outcome::ModelSize);
    }
    if work.stopped() {
        return None;
    }
    let mut point = Vec::with_capacity(model.n());
    let mut free = Vec::new();
    for (j, &value) in x.iter().enumerate() {
        let (l, u) = (model.variables().lower[j], model.variables().upper[j]);
        let v = if model.kinds()[j].is_integral() {
            value.round()
        } else if l.is_finite() && (value - l).abs() <= 1e-8 * (1. + l.abs()) {
            l
        } else if u.is_finite() && (value - u).abs() <= 1e-8 * (1. + u.abs()) {
            u
        } else {
            free.push(j);
            value
        };
        point.push(Rat::from(v)?);
    }
    if free.len() <= 64 && model.m() <= 1024 && model.nnz() <= 20000 {
        let rows = (0..model.m()).collect::<Vec<_>>();
        eliminate(model, x, &rows, &free, &mut point, work)?;
        return verify(model, &point, work, Outcome::Dense);
    }

    // The dense solver caps the dimension of its elimination. Time/flow
    // definitions often leave many continuous columns, but fixing the discrete
    // choices removes most of the dependencies before elimination.
    let (mut point, components) = singleton_intervals(model, x, work)?;
    for (columns, rows) in components {
        if columns.len() > 64 {
            return work.fail(Outcome::FreeColumns);
        }
        eliminate(model, x, &rows, &columns, &mut point, work)?;
    }
    verify(model, &point, work, Outcome::Sparse)
}

/// Check an integral completion directly when outward intervals around a
/// fractional-coefficient equality cannot establish feasibility.
pub(crate) fn verify_integer_point(
    model: &Model,
    point: &[f64],
    budget: &Budget<'_>,
    limit: u64,
) -> (Option<Witness>, u64) {
    if model.n() > 8192 || model.m() > 4096 || model.nnz() > 100_000 || limit == 0 {
        return (None, 0);
    }
    if point.len() != model.n()
        || point.iter().any(|&x| !x.is_finite() || x != x.round())
        || budget.stop().is_some()
    {
        return (None, 0);
    }
    rational::reset_work();
    let mut work = ExactWork {
        budget,
        limit,
        outcome: Outcome::Arithmetic,
    };
    let point: Option<Vec<_>> = point.iter().map(|&x| Rat::from(x)).collect();
    let witness = point.and_then(|x| verify(model, &x, &mut work, Outcome::Integer));
    (witness, rational::work())
}

type Interval = (Option<Rat>, Option<Rat>);
type Component = (Vec<usize>, Vec<usize>);

fn interval_side(v: f64) -> Option<Rat> {
    v.is_finite().then(|| Rat::from(v)).flatten()
}

/// Eliminate fixed columns and propagate exact singleton row intervals.
/// Return residual row components for independent dense elimination.
fn singleton_intervals(
    model: &Model,
    x: &[f64],
    work: &mut ExactWork<'_, '_>,
) -> Option<(Vec<Rat>, Vec<Component>)> {
    let a = model.matrix();
    let range = |i| a.pattern.indptr[i]..a.pattern.indptr[i + 1];
    let mut bounds = Vec::with_capacity(model.n());
    let mut point = Vec::with_capacity(model.n());
    let mut fixed = Vec::with_capacity(model.n());
    for (j, &guess) in x.iter().enumerate() {
        let lo = model.variables().lower[j];
        let hi = model.variables().upper[j];
        let integer = model.kinds()[j].is_integral();
        let value = if integer {
            guess.round()
        } else {
            guess.clamp(lo, hi)
        };
        point.push(Rat::from(value)?);
        bounds.push((interval_side(lo), interval_side(hi)));
        fixed.push(integer || lo == hi);
    }

    let mut incidence = vec![Vec::new(); model.n()];
    let mut counts = vec![0; model.m()];
    let mut queue = std::collections::VecDeque::new();
    for (row, count) in counts.iter_mut().enumerate() {
        for k in range(row) {
            let j = a.pattern.indices[k];
            if !fixed[j] && a.values[k] != 0. {
                *count += 1;
                incidence[j].push(row);
            }
        }
        if *count == 1 {
            queue.push_back(row);
        }
    }
    while let Some(row) = queue.pop_front() {
        if work.stopped() {
            return None;
        }
        if counts[row] != 1 {
            continue;
        }
        let mut column = None;
        let mut offset = Rat::zero();
        for k in range(row) {
            let j = a.pattern.indices[k];
            let coef = Rat::from(a.values[k])?;
            if coef.is_zero() {
                continue;
            }
            if fixed[j] {
                offset = offset.add(&coef.mul(&point[j])?)?;
            } else {
                column = Some((j, coef, a.values[k] < 0.));
            }
        }
        let (j, coef, negative) = column?;
        let mut sides = [model.rows().lower[row], model.rows().upper[row]];
        if negative {
            sides.swap(0, 1);
        }
        let (lo, hi): &mut Interval = &mut bounds[j];
        for (side, edge, improves) in [
            (sides[0], &mut *lo, Ordering::Greater),
            (sides[1], &mut *hi, Ordering::Less),
        ] {
            if side.is_finite() {
                let implied = Rat::from(side)?.sub(&offset)?.div(&coef)?;
                if match edge {
                    Some(current) => implied.cmp(current)? == improves,
                    None => true,
                } {
                    *edge = Some(implied);
                }
            }
        }
        if let (Some(l), Some(u)) = (&*lo, &*hi) {
            match l.cmp(u)? {
                Ordering::Greater => return work.fail(Outcome::InconsistentRows),
                Ordering::Equal => {
                    point[j] = l.clone();
                    fixed[j] = true;
                    for &next in &incidence[j] {
                        counts[next] -= 1;
                        if counts[next] == 1 {
                            queue.push_back(next);
                        }
                    }
                }
                Ordering::Less => {}
            }
        }
    }

    // Clip box freedoms (for example a terminal departure) to the proved
    // intervals. Any coupling left after this pass is handled componentwise.
    for (j, (lo, hi)) in bounds.into_iter().enumerate() {
        if fixed[j] {
            continue;
        }
        if let Some(lo) = lo {
            if point[j].cmp(&lo)? == Ordering::Less {
                point[j] = lo;
            }
        }
        if let Some(hi) = hi {
            if point[j].cmp(&hi)? == Ordering::Greater {
                point[j] = hi;
            }
        }
    }
    let mut assigned = fixed;
    let mut visited = vec![false; model.m()];
    let mut components = Vec::new();
    for j in 0..model.n() {
        if assigned[j] || incidence[j].iter().all(|&r| counts[r] < 2) {
            continue;
        }
        assigned[j] = true;
        let mut columns = vec![j];
        let mut rows = Vec::new();
        let mut next = 0;
        while let Some(&column) = columns.get(next) {
            next += 1;
            for &row in &incidence[column] {
                if visited[row] {
                    continue;
                }
                visited[row] = true;
                rows.push(row);
                for k in range(row) {
                    let other = a.pattern.indices[k];
                    if a.values[k] != 0. && !assigned[other] {
                        assigned[other] = true;
                        columns.push(other);
                    }
                }
            }
        }
        components.push((columns, rows));
    }
    Some((point, components))
}

fn eliminate(
    model: &Model,
    x: &[f64],
    rows: &[usize],
    free: &[usize],
    point: &mut [Rat],
    work: &mut ExactWork<'_, '_>,
) -> Option<()> {
    let n = free.len();
    let mut positions = vec![None; model.n()];
    for (k, &j) in free.iter().enumerate() {
        positions[j] = Some(k);
    }
    let a = model.matrix();
    let mut equations = Vec::new();
    for &i in rows {
        let activity: f64 = (a.pattern.indptr[i]..a.pattern.indptr[i + 1])
            .map(|k| a.values[k] * x[a.pattern.indices[k]])
            .sum();
        let (l, u) = (model.rows().lower[i], model.rows().upper[i]);
        let side =
            if l == u || (l.is_finite() && (activity - l).abs() <= 1e-6 * (1. + activity.abs())) {
                Some(l)
            } else if u.is_finite() && (activity - u).abs() <= 1e-6 * (1. + activity.abs()) {
                Some(u)
            } else {
                None
            };
        if let Some(rhs) = side {
            equations.push((l != u, i, rhs));
        }
    }
    equations.sort_by(|a, b| a.0.cmp(&b.0).then(a.1.cmp(&b.1)));
    let mut basis: Vec<Option<Vec<Rat>>> = vec![None; n];
    let mut rank = 0;
    for (_, i, rhs) in equations {
        if rank == n {
            break;
        }
        if work.stopped() {
            return None;
        }
        let mut row = vec![Rat::zero(); n + 1];
        row[n] = Rat::from(rhs)?;
        for k in a.pattern.indptr[i]..a.pattern.indptr[i + 1] {
            let j = a.pattern.indices[k];
            let coefficient = Rat::from(a.values[k])?;
            if let Some(p) = positions[j] {
                row[p] = coefficient;
            } else {
                row[n] = row[n].sub(&coefficient.mul(&point[j])?)?;
            }
        }
        for p in 0..n {
            if row[p].is_zero() {
                continue;
            }
            if let Some(old) = &basis[p] {
                let v = row[p].clone();
                for k in p..=n {
                    row[k] = row[k].sub(&v.mul(&old[k])?)?;
                }
            } else {
                let v = row[p].clone();
                for value in row.iter_mut().skip(p) {
                    *value = value.div(&v)?;
                }
                basis[p] = Some(row);
                rank += 1;
                break;
            }
        }
    }
    for p in (0..n).rev() {
        if let Some(row) = &basis[p] {
            let mut v = row[n].clone();
            for k in p + 1..n {
                v = v.sub(&row[k].mul(&point[free[k]])?)?;
            }
            point[free[p]] = v;
        }
    }
    Some(())
}

fn verify(
    model: &Model,
    point: &[Rat],
    work: &mut ExactWork<'_, '_>,
    method: Outcome,
) -> Option<Witness> {
    if work.stopped() {
        return None;
    }
    let a = model.matrix();
    for (j, v) in point.iter().enumerate() {
        for (b, lower) in [
            (model.variables().lower[j], true),
            (model.variables().upper[j], false),
        ] {
            if b.is_finite() {
                let c = v.cmp(&Rat::from(b)?)?;
                if (lower && c == Ordering::Less) || (!lower && c == Ordering::Greater) {
                    return work.fail(Outcome::Bound);
                }
            }
        }
    }
    for i in 0..model.m() {
        if i % 16 == 0 && work.stopped() {
            return None;
        }
        let mut sum = Rat::zero();
        for k in a.pattern.indptr[i]..a.pattern.indptr[i + 1] {
            sum = sum.add(&Rat::from(a.values[k])?.mul(&point[a.pattern.indices[k]])?)?;
        }
        for (b, lower) in [
            (model.rows().lower[i], true),
            (model.rows().upper[i], false),
        ] {
            if b.is_finite() {
                let c = sum.cmp(&Rat::from(b)?)?;
                if (lower && c == Ordering::Less) || (!lower && c == Ordering::Greater) {
                    return work.fail(Outcome::Row);
                }
            }
        }
    }
    let sign = if model.sense() == Sense::Minimize {
        1.
    } else {
        -1.
    };
    let mut value = Rat::from(sign * model.objective_offset())?;
    for (j, v) in point.iter().enumerate() {
        value = value.add(&Rat::from(sign * model.objective()[j])?.mul(v)?)?;
    }
    let witness = Witness {
        upper: value.upper()?,
        point: point.iter().map(Rat::upper).collect::<Option<_>>()?,
    };
    if work.stopped() {
        return None;
    }
    work.outcome = method;
    Some(witness)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::NativeOptions;
    use lp_ip_craft::*;
    #[test]
    fn checked_integral_point_on_a_scaled_equality() {
        let model = Model::new(ModelData {
            sense: Sense::Minimize,
            objective: vec![1.25, 2.],
            objective_offset: 0.5,
            variables: Bounds::new(vec![0., 0.], vec![f64::INFINITY, 1.]),
            kinds: vec![VariableKind::Continuous, VariableKind::Binary],
            matrix: CsrMatrix::from_dense(1, 2, &[0.25, 0.5]).unwrap(),
            rows: Bounds::new(vec![1.25], vec![1.25]),
        })
        .unwrap();
        let settings = NativeOptions::default();
        let cancel = CancellationToken::default();
        let budget = Budget {
            start: std::time::Instant::now(),
            settings: &settings,
            cancel: &cancel,
            pivots: 0,
        };
        assert!(crate::incumbent::upper(&model, &[3., 1.]).is_none());
        let (witness, _) = verify_integer_point(&model, &[3., 1.], &budget, ATTEMPT_WORK);
        assert_eq!(witness.unwrap().upper, 6.25);
        assert!(
            verify_integer_point(&model, &[4., 1.], &budget, ATTEMPT_WORK)
                .0
                .is_none()
        );
    }
    #[test]
    fn rational_boundary_witness_and_false_candidate() {
        let make = |upper| {
            Model::new(ModelData {
                sense: Sense::Minimize,
                objective: vec![0., 1.],
                objective_offset: 2.,
                variables: Bounds::new(vec![0., 0.], vec![1., upper]),
                kinds: vec![VariableKind::Binary, VariableKind::Continuous],
                matrix: CsrMatrix::from_dense(1, 2, &[0., 3.]).unwrap(),
                rows: Bounds::fixed(vec![1.]),
            })
            .unwrap()
        };
        let settings = NativeOptions::default();
        let cancel = CancellationToken::default();
        let budget = Budget {
            start: std::time::Instant::now(),
            settings: &settings,
            cancel: &cancel,
            pivots: 0,
        };
        let m = make(1.);
        let u = upper(&m, &[0., 1. / 3.], &budget, ATTEMPT_WORK)
            .0
            .unwrap()
            .upper;
        assert!((2. + 1. / 3. ..2. + 1. / 3. + 1e-14).contains(&u));
        assert!(crate::incumbent::upper(&m, &[0., 1. / 3.]).is_none());
        assert!(
            upper(&make(1. / 3.), &[0., 1. / 3.], &budget, ATTEMPT_WORK)
                .0
                .is_none()
        );
        assert!(
            upper(&m, &[0., 1. / 3.], &budget, 1).0.is_none(),
            "work cap"
        );
        cancel.cancel();
        assert!(upper(&m, &[0., 1. / 3.], &budget, ATTEMPT_WORK).0.is_none());
    }
}

#[cfg(test)]
mod incompatible_decimal_test {
    use super::*;
    use crate::NativeOptions;
    use lp_ip_craft::*;
    #[test]
    fn numerical_decimal_equality_is_not_an_exact_integer_certificate() {
        let model = Model::new(ModelData {
            sense: Sense::Minimize,
            objective: vec![0.; 3],
            objective_offset: 0.,
            variables: Bounds::new(vec![60., 0., 0.], vec![60., 100., 100.]),
            kinds: vec![
                VariableKind::Continuous,
                VariableKind::Integer,
                VariableKind::Integer,
            ],
            matrix: CsrMatrix::from_dense(1, 3, &[0.9, 1., -1.]).unwrap(),
            rows: Bounds::fixed(vec![0.]),
        })
        .unwrap();
        let x = [60., 0., 54.];
        assert!(
            check::evaluate(&model, &x, &Tolerances::default())
                .unwrap()
                .feasible_candidate
        );
        let s = NativeOptions::default();
        let c = CancellationToken::default();
        let b = Budget {
            start: std::time::Instant::now(),
            settings: &s,
            cancel: &c,
            pivots: 0,
        };
        assert!(upper(&model, &x, &b, ATTEMPT_WORK).0.is_none());
    }
}

#[cfg(test)]
mod sparse_tests {
    use super::*;
    use crate::NativeOptions;
    use lp_ip_craft::*;

    #[test]
    fn fixed_choices_leave_small_rational_components() {
        // One singleton definition and an independent 2x2 mixed block per
        // copy. None of the continuous coordinates sits on its box bounds.
        let copies = 30;
        let n = copies * 3 + 1;
        let mut coefficients = vec![0.; 3 * copies * n];
        let mut rhs = Vec::new();
        for i in 0..copies {
            let j = 1 + 3 * i;
            coefficients[3 * i * n] = -1.;
            coefficients[3 * i * n + j] = 3.;
            coefficients[(3 * i + 1) * n + j + 1] = 1.;
            coefficients[(3 * i + 1) * n + j + 2] = 1.;
            coefficients[(3 * i + 2) * n + j + 1] = 2.;
            coefficients[(3 * i + 2) * n + j + 2] = -1.;
            rhs.extend([0., 1., 0.]);
        }
        let model = |corrupt| {
            let mut vars = Bounds::new(vec![0.; n], vec![1.; n]);
            if corrupt {
                // Exact 1/3 exceeds this binary64 upper endpoint.
                vars.upper[1] = 1. / 3.;
            }
            let mut kinds = vec![VariableKind::Continuous; n];
            kinds[0] = VariableKind::Binary;
            let mut objective = vec![0.; n];
            objective[1] = 1.;
            Model::new(ModelData {
                sense: Sense::Minimize,
                objective,
                objective_offset: 2.,
                variables: vars,
                kinds,
                rows: Bounds::fixed(rhs.clone()),
                matrix: CsrMatrix::from_dense(rhs.len(), n, &coefficients).unwrap(),
            })
            .unwrap()
        };
        let mut x = vec![1.; n];
        for block in x[1..].chunks_mut(3) {
            block.copy_from_slice(&[1. / 3., 1. / 3., 2. / 3.]);
        }
        let settings = NativeOptions::default();
        let cancel = CancellationToken::default();
        let budget = Budget {
            start: std::time::Instant::now(),
            settings: &settings,
            cancel: &cancel,
            pivots: 0,
        };
        let (witness, _, outcome) = upper(&model(false), &x, &budget, ATTEMPT_WORK);
        assert_eq!(outcome, Outcome::Sparse);
        assert!((2. + 1. / 3. ..2. + 1. / 3. + 1e-14).contains(&witness.unwrap().upper));
        let (witness, _, outcome) = upper(&model(true), &x, &budget, ATTEMPT_WORK);
        assert!(witness.is_none());
        assert_eq!(outcome, Outcome::InconsistentRows);
        assert_eq!(upper(&model(false), &x, &budget, 1).2, Outcome::WorkLimit);
    }
}
