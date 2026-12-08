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
use std::{cmp::Ordering, collections::BTreeMap};
pub(crate) struct Witness {
    pub upper: f64,
    pub point: Vec<f64>,
}
/// Limb operations allowed for one witness attempt (the largest public-model
/// attempt measured needs about 7e4).
pub(crate) const ATTEMPT_WORK: u64 = 8_000_000;
// Bound both initial scans and the fill stored by the sparse active basis.
const MAX_INPUT_AXES: usize = 32_768;
const MAX_INPUT_NONZEROS: usize = 100_000;
const LARGE_INPUT_AXES: usize = 131_072;
const LARGE_INPUT_NONZEROS: usize = 262_144;
const MAX_BASIS_ENTRIES: usize = 32_768;
const DENSE_COMPONENT: usize = 64;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum Outcome {
    #[default]
    NotAttempted,
    Dense,
    Sparse,
    SparseActive,
    ActiveFaceCorrection,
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
            Self::SparseActive => "sparse_active",
            Self::ActiveFaceCorrection => "active_face_correction",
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

    fn poll(&mut self, index: usize) -> bool {
        self.budget.settings.large_rational_witness && index % 64 == 0 && self.stopped()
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

/// Reconstruct a nearby original-model point with the integer assignment fixed.
/// An active row only guides elimination. The full original box and every
/// original row are checked exactly before publishing a witness.
pub(crate) const BOUND_MOVE_AXES: usize = DENSE_COMPONENT;

pub(crate) fn correct_active_face(
    model: &Model,
    x: &[f64],
    budget: &Budget<'_>,
    limit: u64,
    allow_bound_move: bool,
) -> (Option<Witness>, u64, Outcome) {
    rational::reset_work();
    let mut work = ExactWork {
        budget,
        limit,
        outcome: Outcome::Arithmetic,
    };
    let witness = correct_face(model, x, &mut work, allow_bound_move);
    (witness, rational::work(), work.outcome)
}

fn correct_face(
    model: &Model,
    x: &[f64],
    work: &mut ExactWork<'_, '_>,
    allow_bound_move: bool,
) -> Option<Witness> {
    if model.n().saturating_add(model.m()) > MAX_INPUT_AXES || model.nnz() > MAX_INPUT_NONZEROS {
        return work.fail(Outcome::ModelSize);
    }
    if x.len() != model.n() || work.stopped() {
        return None;
    }
    let mut point = Vec::with_capacity(x.len());
    let mut room = Vec::with_capacity(x.len());
    let bounds = model.variables();
    for (j, &value) in x.iter().enumerate() {
        if j % 64 == 0 && work.stopped() {
            return None;
        }
        let (lower, upper) = (bounds.lower[j], bounds.upper[j]);
        let integral = model.kinds()[j].is_integral();
        let value = if integral {
            let rounded = value.round();
            if rounded < lower || rounded > upper {
                return work.fail(Outcome::Bound);
            }
            rounded
        } else {
            value.clamp(lower, upper)
        };
        point.push(Rat::from(value)?);
        room.push(if integral {
            0.
        } else if allow_bound_move {
            // The selected exact side may pull a continuous variable
            // inward from its current bound. Verification checks all sides.
            (value - lower).max(upper - value)
        } else {
            (value - lower).min(upper - value)
        });
    }

    // Use the original dyadic activity to choose an exact target row side.
    // Proximity is solely a sparse-basis heuristic; verify() decides whether
    // the reconstruction actually satisfies the original problem.
    let matrix = model.matrix();
    let rows = model.rows();
    let proximity = Rat::from(1e-10)?;
    let mut incidence = vec![0; model.n()];
    let mut active = Vec::new();
    for i in 0..model.m() {
        if i % 16 == 0 && work.stopped() {
            return None;
        }
        let mut activity = Rat::zero();
        let entries = matrix.pattern.indptr[i]..matrix.pattern.indptr[i + 1];
        for entry in entries.clone() {
            if entry % 64 == 0 && work.stopped() {
                return None;
            }
            let j = matrix.pattern.indices[entry];
            activity = activity.add(&Rat::from(matrix.values[entry])?.mul(&point[j])?)?;
        }
        let (lo, hi) = (rows.lower[i], rows.upper[i]);
        let lower_gap = if lo.is_finite() {
            Some(activity.sub(&Rat::from(lo)?)?)
        } else {
            None
        };
        let upper_gap = if hi.is_finite() {
            Some(Rat::from(hi)?.sub(&activity)?)
        } else {
            None
        };
        let target = match (lower_gap, upper_gap) {
            (Some(a), Some(b)) if a.cmp(&b)? != Ordering::Greater => Some((a, lo)),
            (_, Some(b)) => Some((b, hi)),
            (Some(a), None) => Some((a, lo)),
            (None, None) => None,
        };
        if let Some((gap, side)) = target {
            if gap.cmp(&proximity)? == Ordering::Greater {
                continue;
            }
            let mut degree = 0;
            for k in entries {
                let j = matrix.pattern.indices[k];
                if room[j] > 0. && matrix.values[k] != 0. {
                    incidence[j] += 1;
                    degree += 1;
                }
            }
            if degree > 0 {
                active.push((lo != hi, degree, i, side));
            }
        }
    }
    active.sort_unstable_by_key(|&(inequality, degree, row, _)| (inequality, degree, row));
    let mut free: Vec<_> = (0..model.n()).filter(|&j| incidence[j] > 0).collect();
    free.sort_unstable_by(|&a, &b| {
        (incidence[a], model.objective()[a] != 0.)
            .cmp(&(incidence[b], model.objective()[b] != 0.))
            .then_with(|| room[b].total_cmp(&room[a]))
            .then(a.cmp(&b))
    });
    solve_sparse_face(
        model,
        &free,
        point,
        active.into_iter().map(|(_, _, row, side)| (row, side)),
        work,
        Outcome::ActiveFaceCorrection,
    )
}

fn reconstruct(model: &Model, x: &[f64], work: &mut ExactWork<'_, '_>) -> Option<Witness> {
    let axes = model.n().saturating_add(model.m());
    let larger = axes > MAX_INPUT_AXES || model.nnz() > MAX_INPUT_NONZEROS;
    if larger
        && (!work.budget.settings.large_rational_witness
            || axes > LARGE_INPUT_AXES
            || model.nnz() > LARGE_INPUT_NONZEROS)
    {
        return work.fail(Outcome::ModelSize);
    }
    if x.len() != model.n() || work.stopped() {
        return None;
    }
    let mut point = Vec::with_capacity(model.n());
    let mut free = Vec::new();
    for (j, &value) in x.iter().enumerate() {
        if work.poll(j) {
            return None;
        }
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
    if !larger && free.len() <= DENSE_COMPONENT && model.m() <= 1024 && model.nnz() <= 20000 {
        let rows = (0..model.m()).collect::<Vec<_>>();
        eliminate(model, x, &rows, &free, &mut point, work)?;
        return verify(model, &point, work, Outcome::Dense);
    }

    // On large inputs begin with the near-active basis guided by the LP point.
    // A whole-matrix component pass can connect through many slack inequalities.
    if larger || model.m() > 4096 || model.n() > 8192 {
        return sparse_active(model, x, &free, point, work);
    }

    // The dense solver caps the dimension of its elimination. Time/flow
    // definitions often leave many continuous columns, but fixing the discrete
    // choices removes most of the dependencies before elimination.
    let (mut point, mut components) = singleton_intervals(model, x, false, work)?;
    if components
        .iter()
        .any(|(columns, _)| columns.len() > DENSE_COMPONENT)
    {
        // A nonbasic continuous variable at a bound can be fixed while looking
        // for one feasible witness. Verification below still checks every row.
        (point, components) = singleton_intervals(model, x, true, work)?;
    }
    for (columns, rows) in components {
        if columns.len() > DENSE_COMPONENT {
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
    fix_active_bounds: bool,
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
        let at_lower =
            fix_active_bounds && lo.is_finite() && (guess - lo).abs() <= 1e-8 * (1. + lo.abs());
        let at_upper =
            fix_active_bounds && hi.is_finite() && (guess - hi).abs() <= 1e-8 * (1. + hi.abs());
        let value = if integer {
            guess.round()
        } else if at_lower {
            lo
        } else if at_upper {
            hi
        } else {
            guess.clamp(lo, hi)
        };
        point.push(Rat::from(value)?);
        bounds.push((interval_side(lo), interval_side(hi)));
        fixed.push(integer || lo == hi || at_lower || at_upper);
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

/// Select equations from the active face of a tolerance-checked LP point.
fn active_equations(
    model: &Model,
    x: &[f64],
    rows: impl IntoIterator<Item = usize>,
    tolerance: f64,
    work: &mut ExactWork<'_, '_>,
) -> Option<Vec<(bool, usize, f64)>> {
    let matrix = model.matrix();
    let mut equations = Vec::new();
    for i in rows {
        if work.poll(i) {
            return None;
        }
        let (lo, hi) = (model.rows().lower[i], model.rows().upper[i]);
        let mut activity = 0.;
        for k in matrix.pattern.indptr[i]..matrix.pattern.indptr[i + 1] {
            if work.poll(k) {
                return None;
            }
            activity += matrix.values[k] * x[matrix.pattern.indices[k]];
        }
        let near = |side: f64| {
            side.is_finite() && (activity - side).abs() <= tolerance * (1. + activity.abs())
        };
        if lo == hi || near(lo) {
            equations.push((lo != hi, i, lo));
        } else if near(hi) {
            equations.push((true, i, hi));
        }
    }
    equations.sort_by_key(|&(inequality, i, _)| (inequality, i));
    Some(equations)
}

struct BasisRow {
    trailing: BTreeMap<usize, Rat>,
    rhs: Rat,
}

/// Reconstruct a candidate on a sparse active face, using exact row arithmetic.
/// Only accepted pivots occupy space. Unchosen active sides still get checked
/// by verify, since tightness inferred from floating-point slack is just advice.
fn sparse_active(
    model: &Model,
    x: &[f64],
    free: &[usize],
    point: Vec<Rat>,
    work: &mut ExactWork<'_, '_>,
) -> Option<Witness> {
    let equations = active_equations(model, x, 0..model.m(), 1e-7, work)?;
    solve_sparse_face(
        model,
        free,
        point,
        equations.into_iter().map(|(_, row, side)| (row, side)),
        work,
        Outcome::SparseActive,
    )
}

fn solve_sparse_face(
    model: &Model,
    free: &[usize],
    mut point: Vec<Rat>,
    equations: impl IntoIterator<Item = (usize, f64)>,
    work: &mut ExactWork<'_, '_>,
    outcome: Outcome,
) -> Option<Witness> {
    let mut positions = vec![None; model.n()];
    for (position, &column) in free.iter().enumerate() {
        if work.poll(position) {
            return None;
        }
        positions[column] = Some(position);
    }
    let matrix = model.matrix();
    let mut basis: Vec<Option<BasisRow>> = (0..free.len()).map(|_| None).collect();
    let mut entries = 0;
    let mut rank = 0;
    for (i, target) in equations {
        if rank == free.len() {
            break;
        }
        if work.stopped() {
            return None;
        }
        let mut rhs = Rat::from(target)?;
        let mut row = BTreeMap::new();
        for k in matrix.pattern.indptr[i]..matrix.pattern.indptr[i + 1] {
            if work.poll(k) {
                return None;
            }
            let column = matrix.pattern.indices[k];
            let coefficient = Rat::from(matrix.values[k])?;
            if coefficient.is_zero() {
                continue;
            }
            if let Some(p) = positions[column] {
                row.insert(p, coefficient);
            } else {
                rhs = rhs.sub(&coefficient.mul(&point[column])?)?;
            }
        }
        while let Some((p, coefficient)) = row.pop_first() {
            if work.stopped() {
                return None;
            }
            if let Some(old) = &basis[p] {
                rhs = rhs.sub(&coefficient.mul(&old.rhs)?)?;
                rational::charge(old.trailing.len());
                for (k, (&j, value)) in old.trailing.iter().enumerate() {
                    if k % 64 == 0 && work.stopped() {
                        return None;
                    }
                    let subtract = coefficient.mul(value)?;
                    let next = match row.remove(&j) {
                        Some(previous) => previous.sub(&subtract)?,
                        None => subtract.neg(),
                    };
                    if !next.is_zero() {
                        row.insert(j, next);
                    }
                }
            } else {
                entries += row.len() + 1;
                if entries > MAX_BASIS_ENTRIES {
                    return work.fail(Outcome::WorkLimit);
                }
                for (k, value) in row.values_mut().enumerate() {
                    if k % 64 == 0 && work.stopped() {
                        return None;
                    }
                    *value = value.div(&coefficient)?;
                }
                basis[p] = Some(BasisRow {
                    trailing: row,
                    rhs: rhs.div(&coefficient)?,
                });
                rank += 1;
                break;
            }
        }
    }
    for (p, row) in basis.into_iter().enumerate().rev() {
        if let Some(row) = row {
            if work.stopped() {
                return None;
            }
            let mut value = row.rhs;
            for (k, (j, coefficient)) in row.trailing.into_iter().enumerate() {
                if work.poll(k) {
                    return None;
                }
                value = value.sub(&coefficient.mul(&point[free[j]])?)?;
            }
            point[free[p]] = value;
        }
    }
    verify(model, &point, work, outcome)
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
    let equations = active_equations(model, x, rows.iter().copied(), 1e-6, work)?;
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
        if work.poll(j) {
            return None;
        }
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
            if work.poll(k) {
                return None;
            }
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
        if work.poll(j) {
            return None;
        }
        value = value.add(&Rat::from(sign * model.objective()[j])?.mul(v)?)?;
    }
    let upper = value.upper()?;
    let mut display = Vec::with_capacity(point.len());
    for (j, value) in point.iter().enumerate() {
        if work.poll(j) {
            return None;
        }
        display.push(value.upper()?);
    }
    if work.stopped() {
        return None;
    }
    work.outcome = method;
    #[cfg(feature = "decision-capture")]
    crate::decision_capture::rational_witness(model, point, upper, method.as_str());
    Some(Witness {
        upper,
        point: display,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::NativeOptions;
    use lp_ip_craft::*;
    #[test]
    fn verified_correction_can_move_continuous_column_inward_from_bound() {
        let model = Model::new(ModelData {
            sense: Sense::Maximize,
            objective: vec![1.0, 0.0],
            objective_offset: 0.0,
            variables: Bounds::new(vec![0.0, 0.0], vec![1.0, 1.0]),
            kinds: vec![VariableKind::Continuous, VariableKind::Binary],
            matrix: CsrMatrix::from_dense(1, 2, &[1.0, 1.0]).unwrap(),
            rows: Bounds::new(vec![f64::NEG_INFINITY], vec![2.0 - 2.0_f64.powi(-32)]),
        })
        .unwrap();
        let original = [1.0, 1.0];
        let settings = NativeOptions::default();
        let cancel = CancellationToken::default();
        let budget = Budget {
            start: std::time::Instant::now(),
            settings: &settings,
            cancel: &cancel,
            pivots: 0,
        };
        assert!(
            correct_active_face(&model, &original, &budget, ATTEMPT_WORK, false)
                .0
                .is_none()
        );
        let verified = correct_active_face(&model, &original, &budget, ATTEMPT_WORK, true)
            .0
            .unwrap();
        assert_eq!(verified.point, vec![1.0 - 2.0_f64.powi(-32), 1.0]);
        assert_eq!(verified.upper, -(1.0 - 2.0_f64.powi(-32)));
    }

    #[test]
    fn active_face_correction_certifies_fractional_completion_with_original_offset() {
        let model = Model::new(ModelData {
            sense: Sense::Maximize,
            objective: vec![1., 1., 0.],
            objective_offset: 16.,
            variables: Bounds::new(vec![0.; 3], vec![1.; 3]),
            kinds: vec![
                VariableKind::Binary,
                VariableKind::Continuous,
                VariableKind::Continuous,
            ],
            matrix: CsrMatrix::from_dense(2, 3, &[0., 3., 0., 0., 3., 1.]).unwrap(),
            rows: Bounds::new(vec![1., 1.], vec![1., 1.]),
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
        let point = [1., 1. / 3. + 1e-12, -1e-12];
        let (witness, work, outcome) =
            correct_active_face(&model, &point, &budget, ATTEMPT_WORK, false);
        assert_eq!(outcome, Outcome::ActiveFaceCorrection);
        assert!(work < ATTEMPT_WORK);
        let witness = witness.unwrap();
        assert_eq!(witness.point[0], point[0]);
        assert!((witness.point[1] - 1. / 3.).abs() <= f64::EPSILON);
        assert_eq!(witness.point[2], 0.);
        let exact = Rat::from(-52.)
            .unwrap()
            .div(&Rat::from(3.).unwrap())
            .unwrap();
        let certified = Rat::from(witness.upper).unwrap();
        assert_ne!(certified.cmp(&exact).unwrap(), Ordering::Less);
        assert!((witness.upper + 52. / 3.).abs() < 1e-13);
    }

    #[test]
    fn active_face_correction_checks_near_dependent_rows_and_respects_limits() {
        let epsilon = 2.0_f64.powi(-47);
        let model = Model::new(ModelData {
            sense: Sense::Maximize,
            objective: vec![0., 1., 0.],
            objective_offset: 0.,
            variables: Bounds::new(vec![0.; 3], vec![1.; 3]),
            kinds: vec![
                VariableKind::Continuous,
                VariableKind::Continuous,
                VariableKind::Binary,
            ],
            matrix: CsrMatrix::from_dense(2, 3, &[1., 1., 0., 1., 1. + epsilon, 0.]).unwrap(),
            rows: Bounds::new(vec![1., 1.], vec![1., 1.]),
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
        let false_candidate = [0., 1., 0.];
        assert!(
            check::evaluate(&model, &false_candidate, &Tolerances::default())
                .unwrap()
                .feasible_candidate
        );
        let (witness, _, outcome) =
            correct_active_face(&model, &false_candidate, &budget, ATTEMPT_WORK, false);
        assert!(witness.is_none());
        assert_eq!(outcome, Outcome::Row);

        let point = [1., 0., 0.];
        let (witness, _, outcome) = correct_active_face(&model, &point, &budget, 1, false);
        assert!(witness.is_none());
        assert_eq!(outcome, Outcome::WorkLimit);
        cancel.cancel();
        let (witness, _, outcome) =
            correct_active_face(&model, &point, &budget, ATTEMPT_WORK, false);
        assert!(witness.is_none());
        assert_eq!(outcome, Outcome::Interrupted);
    }

    fn large_fixture(second_upper: f64) -> (Model, Vec<f64>) {
        let n = MAX_INPUT_AXES;
        let mut upper = vec![0.; n];
        upper[0] = 1.;
        let mut objective = vec![0.; n];
        objective[0] = 1.;
        let model = Model::new(ModelData {
            sense: Sense::Minimize,
            objective,
            objective_offset: 0.,
            variables: Bounds::new(vec![0.; n], upper),
            kinds: vec![VariableKind::Continuous; n],
            matrix: CsrMatrix::new(2, n, vec![0, 1, 2], vec![0, 0], vec![3., 3.]),
            rows: Bounds::new(vec![1., f64::NEG_INFINITY], vec![1., second_upper]),
        })
        .unwrap();
        let mut candidate = vec![0.; n];
        candidate[0] = 1. / 3.;
        (model, candidate)
    }

    #[test]
    fn larger_witness_uses_exact_rows_and_limits() {
        let (model, point) = large_fixture(1.);
        let (invalid, _) = large_fixture(f64::from_bits(1.0_f64.to_bits() - 1));
        assert!(
            check::evaluate(&invalid, &point, &Tolerances::default())
                .unwrap()
                .feasible_candidate
        );
        let settings = NativeOptions::default();
        let cancel = CancellationToken::default();
        let mut budget = Budget {
            start: std::time::Instant::now(),
            settings: &settings,
            cancel: &cancel,
            pivots: 0,
        };
        let (witness, work, outcome) = upper(&model, &point, &budget, ATTEMPT_WORK);
        assert!(witness.is_none());
        assert_eq!((work, outcome), (0, Outcome::ModelSize));

        let settings = NativeOptions {
            large_rational_witness: true,
            ..settings.clone()
        };
        budget.settings = &settings;
        let (witness, work, outcome) = upper(&model, &point, &budget, ATTEMPT_WORK);
        assert_eq!(outcome, Outcome::SparseActive);
        assert!(work < ATTEMPT_WORK);
        let exact = Rat::from(1.).unwrap().div(&Rat::from(3.).unwrap()).unwrap();
        let cutoff = Rat::from(witness.unwrap().upper).unwrap();
        assert_ne!(cutoff.cmp(&exact).unwrap(), Ordering::Less);

        let (witness, _, outcome) = upper(&invalid, &point, &budget, ATTEMPT_WORK);
        assert!(witness.is_none());
        assert_eq!(outcome, Outcome::Row);

        let (witness, _, outcome) = upper(&model, &point, &budget, 1);
        assert!(witness.is_none());
        assert_eq!(outcome, Outcome::WorkLimit);

        cancel.cancel();
        let (witness, work, outcome) = upper(&model, &point, &budget, ATTEMPT_WORK);
        assert!(witness.is_none());
        assert_eq!((work, outcome), (0, Outcome::Interrupted));
    }

    #[test]
    fn bound_face_reduces_a_large_residual_component() {
        // 65 free columns share a row, while 64 also lie at an active bound.
        // Extra rows route the witness through the sparse reconstruction path.
        let n = 65;
        let m = 1025;
        let mut matrix = vec![0.; m * n];
        matrix[..n].fill(3.);
        let mut rows = vec![0.; m];
        rows[0] = 1.;
        let model = Model::new(ModelData {
            sense: Sense::Minimize,
            objective: vec![1.; n],
            objective_offset: 0.,
            variables: Bounds::new(vec![0.; n], vec![1.; n]),
            kinds: vec![VariableKind::Continuous; n],
            matrix: CsrMatrix::from_dense(m, n, &matrix).unwrap(),
            rows: Bounds::new(rows.clone(), rows),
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
        let mut candidate = vec![0.; n];
        candidate[0] = 1. / 3.;
        let (found, _, method) = upper(&model, &candidate, &budget, ATTEMPT_WORK);
        assert_eq!(method, Outcome::Sparse);
        let upper = found.unwrap().upper;
        assert!((1. / 3. ..=1. / 3. + 1e-15).contains(&upper));
    }

    #[test]
    fn sparse_active_face_certifies_large_mixed_model_and_checks_all_rows() {
        let n = 80;
        let make = |last_upper| {
            // x[0] is binary. The first row fixes x[1] to 1/3 at x[0] = 1.
            // The other continuous columns are coupled to x[1].
            let mut indices = vec![0, 1];
            let mut values = vec![1., 3.];
            let mut indptr = vec![0, 2];
            let mut rhs = vec![2.];
            for j in 2..n {
                indices.extend([j - 1, j]);
                values.extend([-1., 1.]);
                indptr.push(indices.len());
                rhs.push(0.);
            }
            rhs.resize(4096, 0.);
            indptr.resize(rhs.len() + 1, indices.len());
            indices.push(1);
            values.push(1.);
            indptr.push(indices.len());
            let mut lower = rhs.clone();
            lower.push(f64::NEG_INFINITY);
            rhs.push(last_upper);
            let mut kinds = vec![VariableKind::Continuous; n];
            kinds[0] = VariableKind::Binary;
            Model::new(ModelData {
                sense: Sense::Minimize,
                objective: vec![1.; n],
                objective_offset: 0.,
                variables: Bounds::new(vec![0.; n], vec![1.; n]),
                kinds,
                matrix: CsrMatrix::new(rhs.len(), n, indptr, indices, values),
                rows: Bounds::new(lower, rhs),
            })
            .unwrap()
        };
        let point = {
            let mut x = vec![1. / 3.; n];
            x[0] = 1.;
            x
        };
        let settings = NativeOptions::default();
        let cancel = CancellationToken::default();
        let budget = Budget {
            start: std::time::Instant::now(),
            settings: &settings,
            cancel: &cancel,
            pivots: 0,
        };
        let good = make(1.);
        let (found, work, method) = upper(&good, &point, &budget, ATTEMPT_WORK);
        assert_eq!(method, Outcome::SparseActive);
        assert!(work < ATTEMPT_WORK);
        let expected = Rat::from((n + 2) as f64)
            .unwrap()
            .div(&Rat::from(3.).unwrap())
            .unwrap();
        assert_eq!(found.unwrap().upper, expected.upper().unwrap());
        let bad = make(1. / 3.);
        let (found, _, method) = upper(&bad, &point, &budget, ATTEMPT_WORK);
        assert!(found.is_none());
        assert_eq!(method, Outcome::Row);
        assert_eq!(upper(&good, &point, &budget, 1).2, Outcome::WorkLimit);
        cancel.cancel();
        assert_eq!(
            upper(&good, &point, &budget, ATTEMPT_WORK).2,
            Outcome::Interrupted
        );
    }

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
