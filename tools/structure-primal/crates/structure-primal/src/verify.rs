use crate::arithmetic::{upper_sum, Evaluation, Sum};
use crate::budget::CHECK_INTERVAL;
use crate::model::copy_with_budget;
use crate::{Budget, InputError, Kind, Model, StopReason};
use std::fmt;

#[derive(Clone, Copy, Debug)]
pub struct Tolerances {
    pub bounds: f64,
    pub integrality: f64,
    pub rows: f64,
}

impl Default for Tolerances {
    fn default() -> Self {
        Self {
            bounds: 1e-6,
            integrality: 1e-6,
            rows: 1e-6,
        }
    }
}

impl Tolerances {
    pub(crate) fn validate(self) -> Result<(), InputError> {
        if [self.bounds, self.integrality, self.rows]
            .into_iter()
            .all(|value| value.is_finite() && value >= 0.0)
        {
            Ok(())
        } else {
            Err(InputError::Invalid(
                "invalid verification tolerances".into(),
            ))
        }
    }
}

/// Maximum raw residuals over the original variables and rows.
#[derive(Clone, Copy, Debug, Default)]
pub struct Violations {
    pub bounds: f64,
    pub integrality: f64,
    pub rows: f64,
}

#[derive(Clone, Debug)]
pub struct VerifiedPoint {
    values: Vec<f64>,
    evaluation: Evaluation,
    violations: Violations,
    origin: &'static str,
    id: u64,
}

impl VerifiedPoint {
    pub fn values(&self) -> &[f64] {
        &self.values
    }

    pub fn objective(&self) -> f64 {
        self.evaluation.total()
    }

    pub fn violations(&self) -> Violations {
        self.violations
    }

    pub fn origin(&self) -> &'static str {
        self.origin
    }

    pub fn id(&self) -> u64 {
        self.id
    }

    /// Strict objective improvement between points checked against the same
    /// original model.
    pub fn better_than(&self, other: &Self, maximize: bool) -> bool {
        self.evaluation.better_than(other.evaluation, maximize)
    }
}

#[derive(Debug)]
pub enum VerifyError {
    Input(InputError),
    Interrupted(StopReason),
    InvalidPoint(String),
}

impl fmt::Display for VerifyError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Input(error) => error.fmt(formatter),
            Self::Interrupted(reason) => reason.fmt(formatter),
            Self::InvalidPoint(message) => formatter.write_str(message),
        }
    }
}

impl std::error::Error for VerifyError {}

impl From<StopReason> for VerifyError {
    fn from(reason: StopReason) -> Self {
        Self::Interrupted(reason)
    }
}

impl From<InputError> for VerifyError {
    fn from(error: InputError) -> Self {
        match error {
            InputError::Interrupted(reason) => Self::Interrupted(reason),
            other => Self::Input(other),
        }
    }
}

pub fn verify(
    model: &Model,
    values: &[f64],
    budget: &mut Budget<'_>,
) -> Result<VerifiedPoint, VerifyError> {
    verify_with_tolerances(model, values, Tolerances::default(), budget)
}

pub fn verify_with_tolerances(
    model: &Model,
    values: &[f64],
    tolerances: Tolerances,
    budget: &mut Budget<'_>,
) -> Result<VerifiedPoint, VerifyError> {
    tolerances.validate()?;
    model.validate(budget)?;
    verify_validated(model, values, tolerances, "independent", 0, budget)
}

/// Check every original term, including duplicates, with no detector indexes
/// or normalized rows involved.
pub(crate) fn verify_validated(
    model: &Model,
    values: &[f64],
    tolerances: Tolerances,
    origin: &'static str,
    id: u64,
    budget: &mut Budget<'_>,
) -> Result<VerifiedPoint, VerifyError> {
    budget.check()?;
    if values.len() != model.kinds.len() {
        return invalid("point has the wrong number of columns");
    }
    let mut violations = Violations::default();
    let mut objective = Sum::new();
    objective
        .add_product(model.offset, 1.0)
        .ok_or_else(nonfinite_objective)?;
    for (chunk_id, chunk) in values.chunks(CHECK_INTERVAL).enumerate() {
        budget.charge(chunk.len() as u64)?;
        for (local, &value) in chunk.iter().enumerate() {
            let column = chunk_id * CHECK_INTERVAL + local;
            if !value.is_finite() {
                return invalid(format!("column {column} has a nonfinite value"));
            }
            let bound_violation = (model.lower[column] - value)
                .max(value - model.upper[column])
                .max(0.0);
            let integrality_violation = match model.kinds[column] {
                Kind::Binary => value.abs().min((value - 1.0).abs()),
                Kind::Integer => (value - value.round()).abs(),
                Kind::Continuous => 0.0,
            };
            let worst_bound =
                upper_sum(model.lower[column], -value).max(upper_sum(value, -model.upper[column]));
            if worst_bound > tolerances.bounds {
                return invalid(format!(
                    "column {column} violates bounds by {bound_violation}"
                ));
            }
            if integrality_violation > tolerances.integrality {
                return invalid(format!(
                    "column {column} violates integrality by {integrality_violation}"
                ));
            }
            violations.bounds = violations.bounds.max(bound_violation);
            violations.integrality = violations.integrality.max(integrality_violation);
            objective
                .add_product(model.costs[column], value)
                .ok_or_else(nonfinite_objective)?;
        }
    }

    for (row_id, row) in model.rows.iter().enumerate() {
        budget.charge(1)?;
        let row_error = || VerifyError::InvalidPoint(format!("row {row_id} activity is nonfinite"));
        let mut activity = Sum::new();
        for chunk in row.terms.chunks(CHECK_INTERVAL) {
            budget.charge(chunk.len() as u64)?;
            for &(column, coefficient) in chunk {
                activity
                    .add_product(coefficient, values[column])
                    .ok_or_else(row_error)?;
            }
        }
        let activity = activity.result().ok_or_else(row_error)?;
        let worst_violation = activity.violation(row.lo, row.hi);
        if worst_violation > tolerances.rows {
            return invalid(format!("row {row_id} cannot be certified within tolerance (violation bound {worst_violation})"));
        }
        violations.rows = violations.rows.max(activity.raw_violation(row.lo, row.hi));
    }

    let evaluation = objective.result().ok_or_else(nonfinite_objective)?;
    let values = copy_with_budget(values, budget)?;
    budget.check()?;
    Ok(VerifiedPoint {
        values,
        evaluation,
        violations,
        origin,
        id,
    })
}

fn invalid<T>(message: impl Into<String>) -> Result<T, VerifyError> {
    Err(VerifyError::InvalidPoint(message.into()))
}

fn nonfinite_objective() -> VerifyError {
    VerifyError::InvalidPoint("objective arithmetic is nonfinite".into())
}
