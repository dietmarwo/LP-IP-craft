//! Solver-independent sparse MIP start construction and original-model verification.

mod arithmetic;
mod assignment;
mod assignment_fast;
mod budget;
mod chain;
mod flow;
mod model;
mod normalize;
mod portfolio;
mod residual;
mod schedule;
mod verify;

pub use budget::{Budget, StopReason};
pub use model::{InputError, Kind, Model, Row, SparseInput};
pub use normalize::{normalize_row, NormalizedRow, RowNormalization};
pub use portfolio::PortfolioConfig;
pub use verify::{
    verify, verify_with_tolerances, Tolerances, VerifiedPoint, VerifyError, Violations,
};

use normalize::normalized_model;
use std::time::Duration;
use verify::verify_validated;

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum Mode {
    #[default]
    Off,
    Scan,
    Basic,
    Ordered,
    Assignment,
    Flow,
    Schedule,
    Portfolio,
    PortfolioScan,
    PortfolioConfigured(PortfolioConfig),
}

pub(crate) enum PrimitiveResult {
    Unsupported(&'static str),
    Miss(&'static str),
    Candidate(Vec<f64>),
}

#[derive(Debug, Default)]
pub struct Report {
    pub best: Option<VerifiedPoint>,
    pub reason: String,
    pub groups: usize,
    pub links: usize,
    pub paths: usize,
    pub capacity: f64,
    pub work: u64,
    pub attempted: usize,
    pub recognized: bool,
    pub constructed: usize,
    pub verified: usize,
    pub published: usize,
    pub prior_rejection: Option<String>,
    pub candidate_rejections: Vec<String>,
    pub stop: Option<StopReason>,
    pub validation_elapsed: Duration,
    pub normalization_elapsed: Duration,
    pub scan_elapsed: Duration,
    pub construction_elapsed: Duration,
    pub verification_elapsed: Duration,
    pub publication_elapsed: Duration,
    pub repair_elapsed: Duration,
    pub portfolio_selected: Vec<&'static str>,
    pub portfolio_attempts: Vec<(&'static str, &'static str)>,
    pub repair_attempted: bool,
    pub phase_stops: Vec<(&'static str, StopReason)>,
}

impl Report {
    fn finish(mut self, reason: &str, budget: &Budget<'_>) -> Self {
        self.reason = reason.into();
        self.work = budget.work();
        self
    }

    fn interrupt(mut self, reason: StopReason, budget: &Budget<'_>) -> Self {
        self.stop = Some(reason);
        self.finish(&format!("interrupted: {reason}"), budget)
    }

    fn verification_stopped(&mut self, verified: usize, published: usize, reason: StopReason) {
        let phase = if self.verified > verified {
            if reason == StopReason::Deadline {
                self.published = published;
            }
            "publication"
        } else {
            "verification"
        };
        self.phase_stops.push((phase, reason));
    }
}

pub fn propose(
    model: &Model,
    prior: Option<&[f64]>,
    mode: Mode,
    budget: &mut Budget<'_>,
    observer: &mut dyn FnMut(&VerifiedPoint),
) -> Result<Report, String> {
    propose_with_tolerances(model, prior, mode, Tolerances::default(), budget, observer)
}

pub fn propose_with_tolerances(
    model: &Model,
    prior: Option<&[f64]>,
    mode: Mode,
    tolerances: Tolerances,
    budget: &mut Budget<'_>,
    observer: &mut dyn FnMut(&VerifiedPoint),
) -> Result<Report, String> {
    let mut report = Report::default();
    if mode == Mode::Off {
        return Ok(report.finish("off", budget));
    }
    tolerances.validate().map_err(|error| error.to_string())?;
    portfolio::with_budget(mode, budget, |portfolio, budget| {
        let started = budget.now();
        let result = portfolio::index(portfolio, budget, |budget| model.validate(budget));
        report.validation_elapsed = budget.now().saturating_duration_since(started);
        match result {
            Ok(()) => propose_validated(
                model, prior, mode, tolerances, report, budget, observer, portfolio,
            ),
            Err(InputError::Interrupted(reason)) => {
                if portfolio.is_some() {
                    report.phase_stops.push(("validation", reason));
                }
                Ok(report.interrupt(reason, budget))
            }
            Err(error) => Err(error.to_string()),
        }
    })
}

/// Propose from borrowed row-compressed arrays. Input conversion runs only for
/// enabled modes and is charged to the same budget.
pub fn propose_csr<I: Copy + TryInto<usize>>(
    input: SparseInput<'_, I>,
    prior: Option<&[f64]>,
    mode: Mode,
    budget: &mut Budget<'_>,
    observer: &mut dyn FnMut(&VerifiedPoint),
) -> Result<Report, String> {
    propose_sparse(input, Model::from_csr, prior, mode, budget, observer)
}

/// Propose from borrowed column-compressed arrays, constructing the row index
/// while validating the input.
pub fn propose_csc<I: Copy + TryInto<usize>>(
    input: SparseInput<'_, I>,
    prior: Option<&[f64]>,
    mode: Mode,
    budget: &mut Budget<'_>,
    observer: &mut dyn FnMut(&VerifiedPoint),
) -> Result<Report, String> {
    propose_sparse(input, Model::from_csc, prior, mode, budget, observer)
}

fn propose_sparse<I: Copy + TryInto<usize>>(
    input: SparseInput<'_, I>,
    convert: impl FnOnce(SparseInput<'_, I>, &mut Budget<'_>) -> Result<Model, InputError>,
    prior: Option<&[f64]>,
    mode: Mode,
    budget: &mut Budget<'_>,
    observer: &mut dyn FnMut(&VerifiedPoint),
) -> Result<Report, String> {
    let mut report = Report::default();
    if mode == Mode::Off {
        return Ok(report.finish("off", budget));
    }
    portfolio::with_budget(mode, budget, |portfolio, budget| {
        let started = budget.now();
        let result = portfolio::index(portfolio, budget, |budget| convert(input, budget));
        report.validation_elapsed = budget.now().saturating_duration_since(started);
        match result {
            Ok(model) => propose_validated(
                &model,
                prior,
                mode,
                Tolerances::default(),
                report,
                budget,
                observer,
                portfolio,
            ),
            Err(InputError::Interrupted(reason)) => {
                if portfolio.is_some() {
                    report.phase_stops.push(("validation", reason));
                }
                Ok(report.interrupt(reason, budget))
            }
            Err(error) => Err(error.to_string()),
        }
    })
}

fn propose_validated(
    model: &Model,
    prior: Option<&[f64]>,
    mode: Mode,
    tolerances: Tolerances,
    mut report: Report,
    budget: &mut Budget<'_>,
    observer: &mut dyn FnMut(&VerifiedPoint),
    portfolio: Option<portfolio::Run>,
) -> Result<Report, String> {
    if let Some(prior) = prior {
        match evaluate_candidate(
            model,
            prior,
            "prior",
            tolerances,
            &mut report,
            budget,
            observer,
        ) {
            Ok(()) => {}
            Err(VerifyError::Interrupted(reason)) => {
                if portfolio.is_some() {
                    report.verification_stopped(0, 0, reason);
                }
                return Ok(report.interrupt(reason, budget));
            }
            Err(error) => report.prior_rejection = Some(error.to_string()),
        }
    }

    if let Some(portfolio) = portfolio {
        return Ok(portfolio.run(model, prior, tolerances, report, budget, observer));
    }

    type Constructor = fn(&Model, &mut Budget<'_>) -> Result<PrimitiveResult, StopReason>;
    let (origin, construct): (&'static str, Constructor) = match mode {
        Mode::Assignment => ("assignment", assignment::construct),
        Mode::Flow => ("flow", flow::construct),
        Mode::Schedule => ("schedule", schedule::construct),
        _ => return propose_chain(model, mode, tolerances, report, budget, observer),
    };
    let started = budget.now();
    report.attempted += 1;
    let result = construct(model, budget);
    report.construction_elapsed = budget.now().saturating_duration_since(started);
    let values = match result {
        Ok(PrimitiveResult::Unsupported(reason)) => return Ok(report.finish(reason, budget)),
        Ok(PrimitiveResult::Miss(reason)) => {
            report.recognized = true;
            return Ok(report.finish(reason, budget));
        }
        Ok(PrimitiveResult::Candidate(values)) => values,
        Err(reason) => return Ok(report.interrupt(reason, budget)),
    };
    report.recognized = true;
    report.constructed += 1;
    match evaluate_candidate(
        model,
        &values,
        origin,
        tolerances,
        &mut report,
        budget,
        observer,
    ) {
        Ok(()) => Ok(report.finish("verified", budget)),
        Err(VerifyError::Interrupted(reason)) => Ok(report.interrupt(reason, budget)),
        Err(error) => {
            report.candidate_rejections.push(error.to_string());
            Ok(report.finish("verification rejected candidates", budget))
        }
    }
}

fn propose_chain(
    model: &Model,
    mode: Mode,
    tolerances: Tolerances,
    mut report: Report,
    budget: &mut Budget<'_>,
    observer: &mut dyn FnMut(&VerifiedPoint),
) -> Result<Report, String> {
    let started = budget.now();
    let fixed_state_capacity = match chain::fixed_state_capacity(model, budget) {
        Ok(capacity) => capacity,
        Err(reason) => return Ok(report.interrupt(reason, budget)),
    };
    let normalized = normalized_model(model, fixed_state_capacity, budget);
    report.normalization_elapsed = budget.now().saturating_duration_since(started);
    let normalized = match normalized {
        Ok(Some(model)) => model,
        Ok(None) => return Ok(report.finish("unsupported row normalization", budget)),
        Err(InputError::Interrupted(reason)) => return Ok(report.interrupt(reason, budget)),
        Err(InputError::Allocation) => {
            return Ok(report.finish("normalization allocation failed", budget))
        }
        Err(error) => return Err(error.to_string()),
    };

    let started = budget.now();
    let detected = chain::detect(&normalized, fixed_state_capacity, budget);
    report.scan_elapsed = budget.now().saturating_duration_since(started);
    let chain = match detected {
        Ok(Some(chain)) => chain,
        Ok(None) => return Ok(report.finish("unsupported structure", budget)),
        Err(reason) => return Ok(report.interrupt(reason, budget)),
    };
    report.recognized = true;
    report.groups = chain.groups();
    report.links = chain.links();
    report.paths = chain.paths();
    report.capacity = chain.capacity();
    if mode == Mode::Scan {
        return Ok(report.finish("recognized", budget));
    }

    for (variant, origin) in [
        (Mode::Basic, "matrix_only"),
        (Mode::Ordered, "objective_guided"),
    ] {
        if variant == Mode::Ordered && mode != Mode::Ordered {
            break;
        }
        let started = budget.now();
        report.attempted += 1;
        let result = chain.construct(variant, budget);
        report.construction_elapsed += budget.now().saturating_duration_since(started);
        let values = match result {
            Ok(Some(values)) => values,
            Ok(None) => return Ok(report.finish("construction miss", budget)),
            Err(reason) => return Ok(report.interrupt(reason, budget)),
        };
        report.constructed += 1;
        match evaluate_candidate(
            model,
            &values,
            origin,
            tolerances,
            &mut report,
            budget,
            observer,
        ) {
            Ok(()) => {}
            Err(VerifyError::Interrupted(reason)) => return Ok(report.interrupt(reason, budget)),
            Err(error) => report.candidate_rejections.push(error.to_string()),
        }
    }
    let reason = if report.candidate_rejections.len() == report.constructed {
        "verification rejected candidates"
    } else {
        "verified"
    };
    Ok(report.finish(reason, budget))
}

fn evaluate_candidate(
    model: &Model,
    values: &[f64],
    origin: &'static str,
    tolerances: Tolerances,
    report: &mut Report,
    budget: &mut Budget<'_>,
    observer: &mut dyn FnMut(&VerifiedPoint),
) -> Result<(), VerifyError> {
    let started = budget.now();
    let point = verify_validated(
        model,
        values,
        tolerances,
        origin,
        report.verified as u64 + 1,
        budget,
    );
    report.verification_elapsed += budget.now().saturating_duration_since(started);
    let point = point?;
    report.verified += 1;

    let started = budget.now();
    let timely = budget.check();
    if timely.is_ok() {
        observer(&point);
        report.published += 1;
    }
    if (timely.is_ok() || origin == "prior")
        && report
            .best
            .as_ref()
            .is_none_or(|best| point.better_than(best, model.maximize))
    {
        report.best = Some(point);
    }
    report.publication_elapsed += budget.now().saturating_duration_since(started);
    timely?;
    budget.check()?;
    Ok(())
}
