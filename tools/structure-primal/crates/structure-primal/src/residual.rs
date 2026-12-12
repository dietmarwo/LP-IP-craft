use crate::arithmetic::Sum;
use crate::budget::CHECK_INTERVAL;
use crate::model::allocate;
use crate::normalize::merge_duplicates;
use crate::{Budget, InputError, Kind, Model, PrimitiveResult, Row, StopReason};

const MAX_COLUMNS: usize = 100_000;
const MAX_ROWS: usize = 100_000;
const MAX_TERMS: usize = 1_000_000;
const PROPAGATION_SWEEPS: usize = 4;
const INTEGER_MOVES: usize = 48;
const TRIALS_PER_MOVE: usize = 64;
const CONTINUOUS_SWEEPS: usize = 64;
const ROW_TARGET: f64 = 1e-8;

enum Failure {
    Interrupted(StopReason),
    Unsupported(&'static str),
    Miss(&'static str),
}

type Result<T> = std::result::Result<T, Failure>;

impl From<StopReason> for Failure {
    fn from(reason: StopReason) -> Self {
        Self::Interrupted(reason)
    }
}

impl From<InputError> for Failure {
    fn from(error: InputError) -> Self {
        match error {
            InputError::Interrupted(reason) => Self::Interrupted(reason),
            _ => Self::Unsupported("residual scratch allocation failed"),
        }
    }
}

pub(crate) fn complete(
    model: &Model,
    partial: Option<&[f64]>,
    budget: &mut Budget<'_>,
) -> std::result::Result<PrimitiveResult, StopReason> {
    let result = (|| {
        budget.check()?;
        let partial = partial.filter(|values| values.len() == model.kinds.len());
        let sparse = Sparse::new(model, budget)?;
        if partial.is_some() {
            match sparse.complete(model, partial, true, budget) {
                Err(Failure::Miss(_)) => {}
                outcome => return outcome,
            }
        }
        sparse.complete(model, partial, false, budget)
    })();
    match result {
        Ok(values) => Ok(PrimitiveResult::Candidate(values)),
        Err(Failure::Miss(reason)) => Ok(PrimitiveResult::Miss(reason)),
        Err(Failure::Unsupported(reason)) => Ok(PrimitiveResult::Unsupported(reason)),
        Err(Failure::Interrupted(reason)) => Err(reason),
    }
}

type Terms = Vec<(usize, f64)>;

struct Sparse {
    rows: Vec<Terms>,
    columns: Vec<Terms>,
}

impl Sparse {
    fn new(model: &Model, budget: &mut Budget<'_>) -> Result<Self> {
        if model.kinds.len() > MAX_COLUMNS || model.rows.len() > MAX_ROWS {
            return Err(Failure::Unsupported(
                "residual dimensions exceed scratch limit",
            ));
        }
        let mut rows = allocate(model.rows.len(), budget)?;
        let mut columns = allocate(model.kinds.len(), budget)?;
        for chunk in model.kinds.chunks(CHECK_INTERVAL) {
            budget.charge(chunk.len() as u64)?;
            columns.resize_with(columns.len() + chunk.len(), Terms::new);
        }
        let mut entries = 0;
        for (row_id, row) in model.rows.iter().enumerate() {
            budget.charge(1)?;
            entries += row.terms.len();
            if entries > MAX_TERMS {
                return Err(Failure::Unsupported(
                    "residual matrix exceeds scratch limit",
                ));
            }
            let terms = merge_duplicates(&row.terms, budget)?
                .ok_or(Failure::Unsupported("ambiguous residual coefficient sum"))?;
            for chunk in terms.chunks(CHECK_INTERVAL) {
                budget.charge(chunk.len() as u64)?;
                for &(column, coefficient) in chunk {
                    let incidence = &mut columns[column];
                    if incidence.len() == incidence.capacity() {
                        incidence
                            .try_reserve(1)
                            .map_err(|_| InputError::Allocation)?;
                    }
                    incidence.push((row_id, coefficient));
                }
            }
            rows.push(terms);
        }
        Ok(Self { rows, columns })
    }

    fn complete(
        &self,
        model: &Model,
        hints: Option<&[f64]>,
        pin: bool,
        budget: &mut Budget<'_>,
    ) -> Result<Vec<f64>> {
        let mut domains = allocate(model.kinds.len(), budget)?;
        let mut pinned = false;
        for (column, &kind) in model.kinds.iter().enumerate() {
            budget.charge(1)?;
            let mut domain = Domain::new(model.lower[column], model.upper[column], kind)?;
            if pin && kind != Kind::Continuous && domain.lo < domain.hi {
                if let Some(value) = domain.hint(hints, column, kind) {
                    domain = Domain {
                        lo: value,
                        hi: value,
                    };
                    pinned = true;
                }
            }
            domains.push(domain);
        }
        if pin && !pinned {
            return Err(Failure::Miss("no residual integer hints to preserve"));
        }
        self.propagate(model, &mut domains, budget)?;
        let mut point = Point::new(self, model, &domains, hints, budget)?;
        point.repair_integers(true, budget)?;
        if point.finish_continuous(budget)?
            || (point.repair_integers(false, budget)? && point.finish_continuous(budget)?)
        {
            budget.check()?;
            return Ok(point.values);
        }
        Err(Failure::Miss("bounded residual repair found no full point"))
    }

    fn propagate(
        &self,
        model: &Model,
        domains: &mut [Domain],
        budget: &mut Budget<'_>,
    ) -> Result<()> {
        for _ in 0..PROPAGATION_SWEEPS {
            let mut changed = false;
            for (row, terms) in model.rows.iter().zip(&self.rows) {
                budget.charge(1)?;
                let mut low = Endpoint::default();
                let mut high = Endpoint::default();
                for chunk in terms.chunks(CHECK_INTERVAL) {
                    budget.charge(chunk.len() as u64)?;
                    for &(column, coefficient) in chunk {
                        let (lo, hi) = domains[column].contribution(coefficient)?;
                        low.add(lo)?;
                        high.add(hi)?;
                    }
                }
                let low_margin = low.margin(terms.len());
                let high_margin = high.margin(terms.len());
                if low.value(f64::NEG_INFINITY) - low_margin > row.hi
                    || high.value(f64::INFINITY) + high_margin < row.lo
                {
                    return Err(Failure::Miss("residual propagation found a blocked row"));
                }
                for chunk in terms.chunks(CHECK_INTERVAL) {
                    budget.charge(chunk.len() as u64)?;
                    for &(column, coefficient) in chunk {
                        let domain = domains[column];
                        if domain.lo == domain.hi {
                            continue;
                        }
                        let (lo, hi) = domain.contribution(coefficient)?;
                        let min_rest = low.without(lo, f64::NEG_INFINITY);
                        let max_rest = high.without(hi, f64::INFINITY);
                        let from_lo = (row.lo - max_rest - high_margin) / coefficient;
                        let from_hi = (row.hi - min_rest + low_margin) / coefficient;
                        let (lo, hi) = if coefficient > 0.0 {
                            (from_lo, from_hi)
                        } else {
                            (from_hi, from_lo)
                        };
                        let tightened =
                            Domain::new(domain.lo.max(lo), domain.hi.min(hi), model.kinds[column])?;
                        changed |= domain != tightened;
                        domains[column] = tightened;
                    }
                }
            }
            if !changed {
                break;
            }
        }
        Ok(())
    }
}

#[derive(Clone, Copy, PartialEq)]
struct Domain {
    lo: f64,
    hi: f64,
}

impl Domain {
    fn new(lo: f64, hi: f64, kind: Kind) -> Result<Self> {
        let (lo, hi) = match kind {
            Kind::Continuous => (lo, hi),
            Kind::Integer => (lo.ceil(), hi.floor()),
            Kind::Binary => (lo.ceil().max(0.0), hi.floor().min(1.0)),
        };
        if lo > hi || lo == f64::INFINITY || hi == f64::NEG_INFINITY {
            return Err(Failure::Miss("residual column domain is empty"));
        }
        Ok(Self { lo, hi })
    }

    fn hint(self, hints: Option<&[f64]>, column: usize, kind: Kind) -> Option<f64> {
        let value = hints?[column];
        let value = match kind {
            Kind::Continuous => value,
            _ => value.round(),
        };
        (value.is_finite() && self.lo <= value && value <= self.hi).then_some(value)
    }

    fn contribution(self, coefficient: f64) -> Result<(f64, f64)> {
        let mul = |bound: f64| {
            if bound.is_infinite() {
                Ok(bound * coefficient)
            } else {
                finite(bound * coefficient)
            }
        };
        if coefficient > 0.0 {
            Ok((mul(self.lo)?, mul(self.hi)?))
        } else {
            Ok((mul(self.hi)?, mul(self.lo)?))
        }
    }
}

#[derive(Default)]
struct Endpoint {
    sum: f64,
    magnitude: f64,
    unbounded: usize,
}

impl Endpoint {
    fn add(&mut self, value: f64) -> Result<()> {
        if value.is_infinite() {
            self.unbounded += 1;
        } else {
            self.sum = finite(self.sum + value)?;
            self.magnitude = finite(self.magnitude + value.abs())?;
        }
        Ok(())
    }

    fn value(&self, infinity: f64) -> f64 {
        if self.unbounded > 0 {
            infinity
        } else {
            self.sum
        }
    }

    fn without(&self, term: f64, infinity: f64) -> f64 {
        if self.unbounded > usize::from(term.is_infinite()) {
            infinity
        } else if term.is_infinite() {
            self.sum
        } else {
            self.sum - term
        }
    }

    fn margin(&self, terms: usize) -> f64 {
        ROW_TARGET + self.magnitude * f64::EPSILON * (4.0 * terms as f64 + 8.0)
    }
}

fn finite(value: f64) -> Result<f64> {
    if value.is_finite() {
        Ok(value)
    } else {
        Err(Failure::Unsupported("nonfinite residual arithmetic"))
    }
}

#[derive(Clone, Copy, Default)]
struct Activity {
    discrete: f64,
    continuous: f64,
}

struct RowState {
    activity: Activity,
    continuous_min: f64,
    continuous_max: f64,
    scale: f64,
    movable_integer: bool,
}

struct Point<'a> {
    sparse: &'a Sparse,
    model: &'a Model,
    domains: &'a [Domain],
    values: Vec<f64>,
    rows: Vec<RowState>,
    trail: Vec<(usize, Activity)>,
}

impl<'a> Point<'a> {
    fn new(
        sparse: &'a Sparse,
        model: &'a Model,
        domains: &'a [Domain],
        hints: Option<&[f64]>,
        budget: &mut Budget<'_>,
    ) -> Result<Self> {
        let mut values = allocate(domains.len(), budget)?;
        let mut degree = 0;
        for (column, &domain) in domains.iter().enumerate() {
            budget.charge(1)?;
            let kind = model.kinds[column];
            values.push(
                domain
                    .hint(hints, column, kind)
                    .unwrap_or_else(|| 0.0f64.clamp(domain.lo, domain.hi)),
            );
            degree = degree.max(sparse.columns[column].len());
        }
        let mut rows = allocate(sparse.rows.len(), budget)?;
        for terms in &sparse.rows {
            budget.charge(1)?;
            let mut activity = Activity::default();
            let mut low = Endpoint::default();
            let mut high = Endpoint::default();
            let mut scale = 1.0f64;
            let mut movable_integer = false;
            for chunk in terms.chunks(CHECK_INTERVAL) {
                budget.charge(chunk.len() as u64)?;
                for &(column, coefficient) in chunk {
                    let domain = domains[column];
                    if model.kinds[column] == Kind::Continuous {
                        activity.continuous =
                            finite(coefficient.mul_add(values[column], activity.continuous))?;
                        let (lo, hi) = domain.contribution(coefficient)?;
                        low.add(lo)?;
                        high.add(hi)?;
                    } else {
                        activity.discrete =
                            finite(coefficient.mul_add(values[column], activity.discrete))?;
                        movable_integer |= domain.lo < domain.hi;
                    }
                    scale = scale.max(coefficient.abs());
                }
            }
            rows.push(RowState {
                activity,
                continuous_min: low.value(f64::NEG_INFINITY) - low.margin(terms.len()),
                continuous_max: high.value(f64::INFINITY) + high.margin(terms.len()),
                scale,
                movable_integer,
            });
        }
        Ok(Self {
            sparse,
            model,
            domains,
            values,
            rows,
            trail: allocate(degree, budget)?,
        })
    }

    fn gap(&self, row: usize, flexible: bool) -> f64 {
        let RowState {
            activity,
            continuous_min,
            continuous_max,
            ..
        } = self.rows[row];
        let (low, high) = if flexible {
            (
                activity.discrete + continuous_min,
                activity.discrete + continuous_max,
            )
        } else {
            let actual = activity.discrete + activity.continuous;
            (actual, actual)
        };
        let Row { lo, hi, .. } = self.model.rows[row];
        if hi - low < -ROW_TARGET {
            hi - low
        } else if lo - high > ROW_TARGET {
            lo - high
        } else {
            0.0
        }
    }

    // Trial moves save exact previous activities so rejected trials do not
    // accumulate numerical drift. Committed moves touch only incident rows.
    fn change(
        &mut self,
        column: usize,
        value: f64,
        trial: Option<bool>,
        budget: &mut Budget<'_>,
    ) -> Result<f64> {
        let delta = finite(value - self.values[column])?;
        let continuous = self.model.kinds[column] == Kind::Continuous;
        let mut gain = 0.0;
        for chunk in self.sparse.columns[column].chunks(CHECK_INTERVAL) {
            budget.charge(chunk.len() as u64)?;
            for &(row, coefficient) in chunk {
                let before = self.rows[row].activity;
                let mut after = before;
                let activity = if continuous {
                    &mut after.continuous
                } else {
                    &mut after.discrete
                };
                *activity = finite(coefficient.mul_add(delta, *activity))?;
                finite(after.continuous + after.discrete)?;
                if let Some(flexible) = trial {
                    self.trail.push((row, before));
                    let old_gap = self.gap(row, flexible).abs();
                    self.rows[row].activity = after;
                    gain = finite(
                        gain + (old_gap - self.gap(row, flexible).abs()) / self.rows[row].scale,
                    )?;
                } else {
                    self.rows[row].activity = after;
                }
            }
        }
        if trial.is_some() {
            while let Some((row, activity)) = self.trail.pop() {
                budget.charge(1)?;
                self.rows[row].activity = activity;
            }
        } else {
            self.values[column] = value;
        }
        Ok(gain)
    }

    fn repair_integers(&mut self, flexible: bool, budget: &mut Budget<'_>) -> Result<bool> {
        let mut moved = false;
        let mut plateau_moves = 0;
        let mut last_column = None;
        for _ in 0..INTEGER_MOVES {
            let mut target = None;
            let mut worst = 0.0;
            for (row, state) in self.rows.iter().enumerate() {
                budget.charge(1)?;
                if state.movable_integer {
                    let gap = finite(self.gap(row, flexible))?;
                    let severity = gap.abs() / state.scale;
                    if severity > worst {
                        worst = severity;
                        target = Some((row, gap));
                    }
                }
            }
            let Some((row, gap)) = target else {
                break;
            };
            let mut best = None;
            let mut best_gain = 0.0;
            let mut trials = 0;
            'terms: for chunk in self.sparse.rows[row].chunks(CHECK_INTERVAL) {
                budget.charge(chunk.len() as u64)?;
                for &(column, coefficient) in chunk {
                    if self.model.kinds[column] == Kind::Continuous {
                        continue;
                    }
                    let domain = self.domains[column];
                    let current = self.values[column];
                    let step = gap / coefficient;
                    let jump = step.signum() * step.abs().ceil();
                    let far = (current + jump).clamp(domain.lo, domain.hi);
                    let near = (current + step.signum()).clamp(domain.lo, domain.hi);
                    for (candidate, value) in [near, far].into_iter().enumerate() {
                        if value == current || !value.is_finite() || (candidate == 1 && far == near)
                        {
                            continue;
                        }
                        let gain = self.change(column, value, Some(flexible), budget)?;
                        trials += 1;
                        if gain > best_gain
                            || (best.is_none()
                                && gain == 0.0
                                && plateau_moves < 3
                                && last_column != Some(column))
                        {
                            best = Some((column, value));
                            best_gain = gain;
                        }
                        if trials == TRIALS_PER_MOVE {
                            break 'terms;
                        }
                    }
                }
            }
            let Some((column, value)) = best else {
                break;
            };
            budget.check()?;
            self.change(column, value, None, budget)?;
            plateau_moves += usize::from(best_gain == 0.0);
            last_column = Some(column);
            moved = true;
        }
        Ok(moved)
    }

    fn finish_continuous(&mut self, budget: &mut Budget<'_>) -> Result<bool> {
        for _ in 0..CONTINUOUS_SWEEPS {
            let mut moved = false;
            for row in 0..self.rows.len() {
                budget.charge(1)?;
                let gap = finite(self.gap(row, false))?;
                if gap == 0.0 {
                    continue;
                }
                let mut scale = 0.0f64;
                let mut norm = 0.0;
                for chunk in self.sparse.rows[row].chunks(CHECK_INTERVAL) {
                    budget.charge(chunk.len() as u64)?;
                    for &(column, coefficient) in chunk {
                        if self.continuous_room(column, gap, coefficient) {
                            let magnitude = coefficient.abs();
                            if magnitude > scale {
                                let weight = scale / magnitude;
                                norm = 1.0 + norm * weight * weight;
                                scale = magnitude;
                            } else {
                                let weight = magnitude / scale;
                                norm += weight * weight;
                            }
                        }
                    }
                }
                if norm == 0.0 {
                    continue;
                }
                let correction = finite(gap / scale / norm)?;
                for chunk in self.sparse.rows[row].chunks(CHECK_INTERVAL) {
                    budget.charge(chunk.len() as u64)?;
                    for &(column, coefficient) in chunk {
                        if self.continuous_room(column, gap, coefficient) {
                            let domain = self.domains[column];
                            let current = self.values[column];
                            let value = (current + correction * (coefficient / scale))
                                .clamp(domain.lo, domain.hi);
                            if value != current {
                                self.change(column, finite(value)?, None, budget)?;
                                moved = true;
                            }
                        }
                    }
                }
            }
            if !moved {
                break;
            }
        }
        // Refresh the check from the scratch rows before offering a point to
        // the independent original-model verifier.
        for (row, terms) in self.model.rows.iter().zip(&self.sparse.rows) {
            budget.charge(1)?;
            let mut sum = Sum::new();
            for chunk in terms.chunks(CHECK_INTERVAL) {
                budget.charge(chunk.len() as u64)?;
                for &(column, coefficient) in chunk {
                    sum.add_product(coefficient, self.values[column])
                        .ok_or(Failure::Unsupported("nonfinite residual row activity"))?;
                }
            }
            let activity = sum
                .result()
                .ok_or(Failure::Unsupported("ambiguous residual row activity"))?;
            if activity.violation(row.lo, row.hi) > ROW_TARGET {
                return Ok(false);
            }
        }
        Ok(true)
    }

    fn continuous_room(&self, column: usize, gap: f64, coefficient: f64) -> bool {
        self.model.kinds[column] == Kind::Continuous
            && if gap.is_sign_positive() == coefficient.is_sign_positive() {
                self.values[column] < self.domains[column].hi
            } else {
                self.values[column] > self.domains[column].lo
            }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::verify;
    use std::{
        cell::Cell,
        time::{Duration, Instant},
    };

    fn budget(work: u64) -> Budget<'static> {
        Budget::new(Instant::now() + Duration::from_secs(10), work)
    }

    fn model(kinds: Vec<Kind>, rows: Vec<Row>) -> Model {
        let count = kinds.len();
        Model {
            kinds,
            lower: vec![0.0; count],
            upper: vec![4.0; count],
            costs: vec![0.0; count],
            rows,
            maximize: false,
            offset: 0.0,
        }
    }

    fn equal(rhs: f64, terms: &[(usize, f64)]) -> Row {
        Row {
            lo: rhs,
            hi: rhs,
            terms: terms.to_vec(),
        }
    }

    fn solve(model: &Model, hints: Option<&[f64]>) -> Vec<f64> {
        let PrimitiveResult::Candidate(values) =
            complete(model, hints, &mut budget(100_000)).unwrap()
        else {
            panic!("expected a residual candidate");
        };
        verify(model, &values, &mut budget(100_000)).unwrap();
        values
    }

    #[test]
    fn preserves_partial_binary_choices_and_completes_uncovered_rows() {
        let model = model(
            vec![Kind::Binary, Kind::Binary, Kind::Binary, Kind::Continuous],
            vec![
                equal(1.0, &[(0, 1.0), (1, 1.0)]),
                equal(1.0, &[(0, -2.0), (2, 1.0), (3, 0.5), (3, 0.5)]),
                equal(1.0, &[(2, 1.0)]),
            ],
        );
        let values = solve(&model, Some(&[1.0, f64::NAN, f64::NAN, f64::NAN]));
        assert_eq!(&values[..3], &[1.0, 0.0, 1.0]);
        assert!((values[3] - 2.0).abs() <= ROW_TARGET);
    }

    #[test]
    fn relaxes_a_conflicting_hint_then_uses_local_integer_moves() {
        let model = model(
            vec![Kind::Binary; 4],
            vec![
                equal(1.0, &[(0, 1.0), (1, 1.0)]),
                equal(2.0, &[(0, 1.0), (1, 1.0), (2, 1.0)]),
                equal(1.0, &[(2, 1.0), (3, 1.0)]),
            ],
        );
        let start = [0.0, 0.0, f64::NAN, f64::NAN];
        let values = solve(&model, Some(&start));
        assert_eq!(values, solve(&model, Some(&start)));
        assert_eq!(&values[2..], &[1.0, 0.0]);
    }

    #[test]
    fn projects_coupled_continuous_rows_with_fixed_integers() {
        let model = model(
            vec![Kind::Binary, Kind::Continuous, Kind::Continuous],
            vec![
                equal(4.0, &[(0, 1.0), (1, 1.0), (2, 2.0)]),
                equal(3.0, &[(1, 2.0), (2, 1.0)]),
            ],
        );
        let values = solve(&model, Some(&[1.0, f64::NAN, f64::NAN]));
        assert_eq!(values[0], 1.0);
        assert!((values[1] - 1.0).abs() < 1e-7);
        assert!((values[2] - 1.0).abs() < 1e-7);
    }

    #[test]
    fn impossible_uncovered_row_never_yields_a_candidate() {
        let model = model(
            vec![Kind::Binary, Kind::Continuous],
            vec![equal(1.0, &[(0, 1.0)]), equal(5.0, &[(1, 1.0)])],
        );
        let result = complete(&model, Some(&[1.0, f64::NAN]), &mut budget(100_000));
        assert!(matches!(result, Ok(PrimitiveResult::Miss(_))));
    }

    #[test]
    fn interruption_discards_scratch_changes() {
        let model = model(
            vec![Kind::Binary; 2],
            vec![equal(1.0, &[(0, 1.0), (1, 1.0)])],
        );
        let start = [0.0, 0.0];
        assert!(matches!(
            complete(&model, Some(&start), &mut budget(2)),
            Err(StopReason::WorkLimit)
        ));
        let calls = Cell::new(0);
        let cancel = || {
            calls.set(calls.get() + 1);
            calls.get() > 25
        };
        let interrupted = complete(
            &model,
            Some(&start),
            &mut budget(100_000).with_cancellation(&cancel),
        );
        assert!(matches!(interrupted, Err(StopReason::Cancelled)));
        assert_eq!(model.rows[0].terms, vec![(0, 1.0), (1, 1.0)]);
        assert_eq!(model.lower, vec![0.0, 0.0]);
        assert_eq!(model.upper, vec![4.0, 4.0]);
        solve(&model, Some(&start));
    }
}
