//! Single-threaded LP simplex and opt-in MIP through highs-rust.
//! The adapter checks returned primal points and LP optimality in original
//! model units. Conservative LP bounds are computed from the row duals.
#![forbid(unsafe_code)]

mod convert;
mod guard;

/// Serial node-LP engine for the native comparison harness.
#[cfg(feature = "simplex-ab")]
pub mod simplex_ab;

use guard::guarded;

use std::rc::Rc;
use std::time::Instant;

use highs_rust::highs::Highs;
use highs_rust::lp_data::hconst::{
    HighsModelStatus, K_CALLBACK_MIP_INTERRUPT, K_CALLBACK_SIMPLEX_INTERRUPT,
};
use highs_rust::lp_data::highs_status::HighsStatus;
use highs_rust::lp_data::hstruct::HighsSolution;
use highs_rust::util::highs_int::HighsInt;
use lp_ip_craft::{
    BackendReport, CancellationToken, Duals, Error, LpIpSolver, Model, Options, Result,
    SolveResult, StartStatus, Status, WarmStart, check, safe_dual_bound,
};

/// Identify the solver and exact source revision used by the adapter.
pub const VERSION: &str = "1.16.1+784013dd9613f4c8ddf8c86e29e8ab2e579c1f01";

/// Opt-in serial, presolve-off solver for continuous linear models.
#[derive(Clone, Debug, Default)]
pub struct HighsRustSolver {
    /// Cooperative solve limit in seconds. Zero requests an immediate stop.
    pub time_limit_seconds: Option<f64>,
    /// Maximum number of simplex pivots, up to the pinned port's HighsInt limit.
    pub iteration_limit: Option<u64>,
}

/// A HiGHS Rust adapter that presolves cold LPs and preserves submitted warm starts.
#[derive(Clone, Debug)]
pub struct HighsRustPresolvingSolver {
    solver: HighsRustSolver,
    reduction_limit: HighsInt,
}

/// Cold, single-threaded MIP through the linked highs-rust build.
/// Models outside the build's implemented domain return [`Error::Unsupported`].
#[derive(Clone, Debug, Default)]
pub struct HighsRustMipSolver {
    /// HiGHS time limit in seconds, including presolve.
    pub time_limit_seconds: Option<f64>,
}

/// Opt-in serial branch-and-bound profile for MIPs with optional checked starts.
#[derive(Clone, Debug, Default)]
pub struct HighsRustSerialMipSolver {
    /// Time limit in seconds, including presolve.
    pub time_limit_seconds: Option<f64>,
    /// Use the linked solver's default serial MIP feature switches.
    pub use_default_mip_options: bool,
    /// Override the search tolerance while checking original incumbents
    /// with the requested `Options::tolerances`.
    pub search_feasibility_tolerance: Option<f64>,
}

#[derive(Clone, Copy, PartialEq)]
enum MipProfile {
    Disabled,
    Closures,
    Serial {
        default_features: bool,
        search_tolerance: Option<f64>,
    },
}

impl MipProfile {
    fn is_serial(self) -> bool {
        matches!(self, Self::Serial { .. })
    }
}

impl LpIpSolver for HighsRustSerialMipSolver {
    fn solve(
        &mut self,
        model: &Model,
        options: &Options,
        start: Option<&WarmStart>,
        cancel: &CancellationToken,
    ) -> Result<SolveResult> {
        let profile = MipProfile::Serial {
            default_features: self.use_default_mip_options,
            search_tolerance: self.search_feasibility_tolerance,
        };
        HighsRustSolver {
            time_limit_seconds: self.time_limit_seconds,
            iteration_limit: None,
        }
        .run(model, options, start, cancel, "on", None, profile)
    }
}

impl LpIpSolver for HighsRustMipSolver {
    fn solve(
        &mut self,
        model: &Model,
        options: &Options,
        start: Option<&WarmStart>,
        cancel: &CancellationToken,
    ) -> Result<SolveResult> {
        HighsRustSolver {
            time_limit_seconds: self.time_limit_seconds,
            iteration_limit: None,
        }
        .run(
            model,
            options,
            start,
            cancel,
            "on",
            None,
            MipProfile::Closures,
        )
    }
}

impl LpIpSolver for HighsRustSolver {
    fn solve(
        &mut self,
        model: &Model,
        options: &Options,
        start: Option<&WarmStart>,
        cancel: &CancellationToken,
    ) -> Result<SolveResult> {
        self.run(
            model,
            options,
            start,
            cancel,
            "off",
            None,
            MipProfile::Disabled,
        )
    }
}

impl LpIpSolver for HighsRustPresolvingSolver {
    fn solve(
        &mut self,
        model: &Model,
        options: &Options,
        start: Option<&WarmStart>,
        cancel: &CancellationToken,
    ) -> Result<SolveResult> {
        if start.is_some() {
            return self.solver.solve(model, options, start, cancel);
        }
        self.solver.run(
            model,
            options,
            None,
            cancel,
            "on",
            Some(self.reduction_limit),
            MipProfile::Disabled,
        )
    }
}

impl HighsRustSolver {
    /// Configure presolve for cold calls through [`LpIpSolver`]. A limit of
    /// zero selects the initial sweep and `-1` selects unlimited presolve.
    /// Warm starts use the existing presolve-off path.
    pub fn with_presolve_limit(self, reduction_limit: i64) -> Result<HighsRustPresolvingSolver> {
        Ok(HighsRustPresolvingSolver {
            solver: self,
            reduction_limit: presolve_limit(reduction_limit)?,
        })
    }

    /// Solve a cold LP with only the initial HiGHS presolve sweep.
    /// Requires a highs-rust build with the initial-sweep stage implemented.
    pub fn solve_with_initial_presolve(
        &self,
        model: &Model,
        options: &Options,
        cancel: &CancellationToken,
    ) -> Result<SolveResult> {
        self.solve_with_presolve_limit(model, options, cancel, 0)
    }

    /// Solve a cold LP with the port's presolve driver. A limit of zero
    /// stops after the initial sweep. A limit of -1 allows every supported
    /// presolve pass. A positive limit is checked at the reference's rule
    /// boundaries. The port reports unsupported paths through the guard.
    pub fn solve_with_presolve_limit(
        &self,
        model: &Model,
        options: &Options,
        cancel: &CancellationToken,
        reduction_limit: i64,
    ) -> Result<SolveResult> {
        let limit = presolve_limit(reduction_limit)?;
        self.run(
            model,
            options,
            None,
            cancel,
            "on",
            Some(limit),
            MipProfile::Disabled,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn run(
        &self,
        model: &Model,
        options: &Options,
        start: Option<&WarmStart>,
        cancel: &CancellationToken,
        presolve: &str,
        presolve_reduction_limit: Option<HighsInt>,
        mip_profile: MipProfile,
    ) -> Result<SolveResult> {
        options.validate()?;
        if let Some(start) = start {
            if start.primal.len() != model.n() || start.primal.iter().any(|x| !x.is_finite()) {
                return Err(Error::InvalidInput(
                    "highs-rust: start must contain one finite value per column".into(),
                ));
            }
        }
        if self
            .time_limit_seconds
            .is_some_and(|s| !s.is_finite() || s < 0.0)
        {
            return Err(Error::InvalidInput(
                "highs-rust: time limit must be finite and nonnegative".into(),
            ));
        }
        let iteration_limit = self
            .iteration_limit
            .map(HighsInt::try_from)
            .transpose()
            .map_err(|_| {
                Error::InvalidInput("highs-rust: iteration limit exceeds HighsInt".into())
            })?;
        let is_mip = model.is_mip();
        if (is_mip && mip_profile == MipProfile::Disabled) || options.threads != 1 {
            let what = if is_mip && mip_profile == MipProfile::Disabled {
                "MIP is Phase 11"
            } else {
                "only one thread is supported"
            };
            return Err(Error::Unsupported(format!("highs-rust: {what}")));
        }
        if is_mip && !mip_profile.is_serial() && start.is_some() {
            return Err(Error::Unsupported(
                "highs-rust: MIP starts require the general serial search".into(),
            ));
        }

        let began = Instant::now();
        let mut report = BackendReport::new("highs-rust");
        report.version = Some(VERSION.into());
        let stopped = |status, message, report| {
            let mut result = SolveResult::empty(status, message, report);
            if let Some(start) = start.filter(|_| is_mip && mip_profile.is_serial()) {
                if let Ok(evaluation) = check::evaluate(model, &start.primal, &options.tolerances) {
                    if evaluation.feasible_candidate {
                        result.candidate = Some(start.primal.clone());
                        result.evaluation = Some(evaluation);
                        result.backend.start_status = StartStatus::Evaluated;
                        return result;
                    }
                }
                result.backend.start_status = StartStatus::Rejected;
            }
            result
        };
        if cancel.is_cancelled() {
            return Ok(stopped(Status::Cancelled, "cancelled before setup", report));
        }
        if (is_mip || presolve_reduction_limit.is_some()) && self.time_limit_seconds == Some(0.0) {
            return Ok(stopped(
                Status::TimeLimit,
                "time limit reached before presolve",
                report,
            ));
        }
        let tolerance = options.tolerances.feasibility;
        // HiGHS enforces its own floor. Keep the requested tolerance for the
        // independent tests even if the engine cannot run that tightly.
        let engine_tolerance = tolerance.max(1e-10);
        let mut highs = guarded(|| {
            let lp = convert::to_highs_lp(model)?;
            let limits = lp
                .col_lower_
                .iter()
                .chain(&lp.col_upper_)
                .chain(&lp.row_lower_)
                .chain(&lp.row_upper_);
            if limits.into_iter().any(|v| v.is_finite() && v.abs() >= 1e20)
                || lp.col_cost_.iter().any(|v| v.abs() >= 1e20)
            {
                return Err(Error::Unsupported(
                    "highs-rust: finite bound or cost reaches HiGHS's infinity threshold".into(),
                ));
            }
            let mut highs = Highs::new();
            for (key, value) in [("presolve", presolve), ("solver", "simplex")] {
                record(
                    &mut report,
                    key,
                    value,
                    highs.set_option_value_string(key, value),
                )?;
            }
            if let Some(limit) = presolve_reduction_limit {
                record(
                    &mut report,
                    "presolve_reduction_limit",
                    limit,
                    highs.set_option_value_int("presolve_reduction_limit", limit),
                )?;
            }
            record(
                &mut report,
                "threads",
                1,
                highs.set_option_value_int("threads", 1),
            )?;
            record(
                &mut report,
                "simplex_strategy",
                1,
                highs.set_option_value_int("simplex_strategy", 1),
            )?;
            record(
                &mut report,
                "output_flag",
                false,
                highs.set_option_value_bool("output_flag", false),
            )?;
            if is_mip {
                let mut mip_tolerance = tolerance.min(options.tolerances.integrality).max(1e-10);
                if let MipProfile::Serial {
                    search_tolerance, ..
                } = mip_profile
                {
                    if let Some(search_tolerance) = search_tolerance {
                        mip_tolerance = search_tolerance;
                    }
                    require_ok(
                        highs.set_mip_incumbent_tolerances(
                            options.tolerances.feasibility,
                            options.tolerances.integrality,
                        ),
                        "set MIP incumbent tolerances",
                    )?;
                    // The port runs its serial search only when asked: it does
                    // not yet replay the reference's tree.
                    require_ok(
                        highs.set_option_value_bool("rust_serial_mip", true),
                        "enable the serial MIP backend",
                    )?;
                }
                record(
                    &mut report,
                    "mip_lp_solver",
                    "simplex",
                    highs.set_option_value_string("mip_lp_solver", "simplex"),
                )?;
                record(
                    &mut report,
                    "parallel",
                    "off",
                    highs.set_option_value_string("parallel", "off"),
                )?;
                record(
                    &mut report,
                    "mip_feasibility_tolerance",
                    mip_tolerance,
                    highs.set_option_value_double("mip_feasibility_tolerance", mip_tolerance),
                )?;
                for key in ["mip_rel_gap", "mip_abs_gap"] {
                    record(
                        &mut report,
                        key,
                        0.0,
                        highs.set_option_value_double(key, 0.0),
                    )?;
                }
                if matches!(
                    mip_profile,
                    MipProfile::Serial {
                        default_features: false,
                        ..
                    }
                ) {
                    for key in [
                        "mip_allow_restart",
                        "mip_detect_symmetry",
                        "mip_allow_cut_separation_at_nodes",
                        "mip_heuristic_run_feasibility_jump",
                        "mip_heuristic_run_rins",
                        "mip_heuristic_run_rens",
                        "mip_heuristic_run_root_reduced_cost",
                    ] {
                        record(
                            &mut report,
                            key,
                            false,
                            highs.set_option_value_bool(key, false),
                        )?;
                    }
                    record(
                        &mut report,
                        "mip_heuristic_effort",
                        0.0,
                        highs.set_option_value_double("mip_heuristic_effort", 0.0),
                    )?;
                }
            }
            for key in ["primal_feasibility_tolerance", "dual_feasibility_tolerance"] {
                record(
                    &mut report,
                    key,
                    engine_tolerance,
                    highs.set_option_value_double(key, engine_tolerance),
                )?;
            }
            if let Some(seconds) = self.time_limit_seconds {
                if !mip_profile.is_serial() {
                    record(
                        &mut report,
                        "time_limit",
                        seconds,
                        highs.set_option_value_double("time_limit", seconds),
                    )?;
                }
            }
            if let Some(limit) = iteration_limit {
                record(
                    &mut report,
                    "simplex_iteration_limit",
                    limit,
                    highs.set_option_value_int("simplex_iteration_limit", limit),
                )?;
            }
            let nonzeros = lp
                .a_matrix_
                .value_
                .iter()
                .filter(|&&value| value != 0.0)
                .count();
            require_ok(highs.pass_model_lp(lp), "pass model")?;
            if highs.get_num_nz() as usize != nonzeros {
                return Err(Error::Unsupported(
                    "highs-rust: HiGHS removed nonzero matrix coefficients during model admission"
                        .into(),
                ));
            }
            if let Some(start) = start {
                let valid = !is_mip
                    || check::evaluate(model, &start.primal, &options.tolerances)
                        .is_ok_and(|evaluation| evaluation.feasible_candidate);
                report.start_status = if valid
                    && highs.set_solution(&HighsSolution {
                        col_value: start.primal.clone(),
                        ..HighsSolution::default()
                    }) != HighsStatus::Error
                {
                    StartStatus::Submitted
                } else {
                    StartStatus::Rejected
                };
            }
            if is_mip && mip_profile.is_serial() {
                let cancel = cancel.clone();
                require_ok(
                    highs.set_callback(Some(Rc::new(move |_, _, _, input| {
                        input.user_interrupt = cancel.is_cancelled();
                    }))),
                    "set MIP callback",
                )?;
                require_ok(
                    highs.start_callback(K_CALLBACK_MIP_INTERRUPT),
                    "start MIP callback",
                )?;
            } else if !is_mip {
                interrupt(&mut highs, cancel)?;
            }
            Ok(highs)
        })?;
        report.conversion_seconds = began.elapsed().as_secs_f64();

        let run_started = Instant::now();
        if is_mip && cancel.is_cancelled() {
            return Ok(stopped(
                Status::Cancelled,
                "cancelled before MIP solve",
                report,
            ));
        }
        if mip_profile.is_serial() {
            if let Some(seconds) = self.time_limit_seconds {
                let remaining = (seconds - began.elapsed().as_secs_f64()).max(0.0);
                record(
                    &mut report,
                    "time_limit",
                    remaining,
                    highs.set_option_value_double("time_limit", remaining),
                )?;
            }
        }
        let (raw, run_status, iterations, nodes, mip_bound) = guarded(|| {
            let status = highs.run();
            let info = highs.get_info();
            Ok((
                *highs.get_model_status(),
                status,
                info.simplex_iteration_count,
                info.mip_node_count,
                info.mip_dual_bound,
            ))
        })?;
        report.solve_seconds = run_started.elapsed().as_secs_f64();
        report.raw_status = Some(format!("{raw:?}"));
        if presolve_reduction_limit.is_some() {
            let data = highs.get_run_data();
            report.effective_options.push((
                "diagnostics.highs.presolve_status".into(),
                format!("{:?}", highs.get_model_presolve_status()),
            ));
            for (key, value) in [
                ("rows", data.presolved_model_num_row),
                ("columns", data.presolved_model_num_col),
                ("nonzeros", data.presolved_model_num_nz),
            ] {
                if value >= 0 {
                    report.effective_options.push((
                        format!("diagnostics.highs.presolved_{key}"),
                        value.to_string(),
                    ));
                }
            }
        }
        let status = map_status(raw, run_status);

        let check_started = Instant::now();
        let mut result = SolveResult::empty(status, format!("highs-rust: {raw:?}"), report);
        result.iterations = u64::try_from(iterations).unwrap_or(0);
        if is_mip {
            result.nodes = u64::try_from(nodes).unwrap_or(0);
            check_mip_solution(model, options, highs.get_solution(), mip_bound, &mut result);
        } else {
            check_solution(model, options, highs.get_solution(), &mut result);
        }
        result.backend.check_seconds = check_started.elapsed().as_secs_f64();
        result.backend.total_seconds = began.elapsed().as_secs_f64();
        result.backend.time_budget_exceeded = self.time_limit_seconds.is_some_and(|limit| {
            if mip_profile.is_serial() {
                result.backend.total_seconds > limit
            } else {
                result.backend.solve_seconds > limit
            }
        });
        Ok(result)
    }
}

fn presolve_limit(value: i64) -> Result<HighsInt> {
    HighsInt::try_from(value)
        .ok()
        .filter(|&value| value >= -1)
        .ok_or_else(|| {
            Error::InvalidInput(
                "highs-rust: presolve reduction limit is outside the supported integer range"
                    .into(),
            )
        })
}

pub(crate) fn interrupt(highs: &mut Highs, cancel: &CancellationToken) -> Result<()> {
    let cancel = cancel.clone();
    require_ok(
        highs.set_callback(Some(Rc::new(move |_, _, _, input| {
            input.user_interrupt = cancel.is_cancelled();
        }))),
        "set simplex callback",
    )?;
    require_ok(
        highs.start_callback(K_CALLBACK_SIMPLEX_INTERRUPT),
        "start simplex callback",
    )
}

fn record(
    report: &mut BackendReport,
    key: &str,
    value: impl ToString,
    status: HighsStatus,
) -> Result<()> {
    require_ok(status, key)?;
    report
        .effective_options
        .push((key.into(), value.to_string()));
    Ok(())
}

pub(crate) fn require_ok(status: HighsStatus, operation: &str) -> Result<()> {
    if status == HighsStatus::Error {
        Err(Error::Backend(format!(
            "highs-rust: {operation} returned {status:?}"
        )))
    } else {
        Ok(())
    }
}

pub(crate) fn map_status(raw: HighsModelStatus, call: HighsStatus) -> Status {
    use HighsModelStatus as H;
    match raw {
        H::Interrupt | H::HighsInterrupt => Status::Cancelled,
        H::TimeLimit => Status::TimeLimit,
        H::IterationLimit => Status::IterationLimit,
        H::MemoryLimit => Status::MemoryLimit,
        _ if call == HighsStatus::Error => Status::NumericalFailure,
        H::Optimal | H::ModelEmpty => Status::Optimal,
        H::Infeasible => Status::Infeasible,
        H::Unbounded => Status::Unbounded,
        H::UnboundedOrInfeasible => Status::InfeasibleOrUnbounded,
        H::ObjectiveBound | H::ObjectiveTarget => Status::ObjectiveLimit,
        H::SolutionLimit => Status::SolutionLimit,
        H::LoadError | H::ModelError | H::PresolveError | H::SolveError | H::PostsolveError => {
            Status::NumericalFailure
        }
        H::Unknown | H::Notset => Status::Unknown,
    }
}

fn check_solution(
    model: &Model,
    options: &Options,
    solution: &HighsSolution,
    result: &mut SolveResult,
) {
    if matches!(
        result.status,
        Status::Infeasible | Status::InfeasibleOrUnbounded | Status::NumericalFailure
    ) {
        return;
    }
    if solution.dual_valid {
        let duals = Duals {
            row_duals: solution.row_dual.clone(),
            reduced_costs: solution.col_dual.clone(),
        };
        if let Ok(bound) = safe_dual_bound(model, &duals.row_duals) {
            result.best_bound = bound.bound;
            if duals.reduced_costs.len() == model.n()
                && duals.reduced_costs.iter().all(|v| v.is_finite())
            {
                result.duals = Some(duals);
            }
        }
    }
    if solution.value_valid {
        match check::evaluate(model, &solution.col_value, &options.tolerances) {
            Ok(eval) if eval.feasible_candidate => {
                result.candidate = Some(solution.col_value.clone());
                result.evaluation = Some(eval);
            }
            Ok(eval) => result.message.push_str(&format!(
                "; original-model primal violation {}",
                eval.primal_violation,
            )),
            Err(error) => result
                .message
                .push_str(&format!("; original-model check: {error}")),
        }
    }
    if result.status == Status::Optimal {
        let residuals = result
            .candidate
            .as_deref()
            .zip(result.duals.as_ref())
            .and_then(|(point, duals)| check::lp_residuals(model, point, duals).ok());
        let tolerance = options.tolerances.feasibility;
        let scale = model
            .objective()
            .iter()
            .fold(1_f64, |scale, c| scale.max(c.abs()));
        // Use the native solver's checks: original primal feasibility, scaled
        // stationarity and dual signs, and the relative primal-dual gap.
        if !residuals.is_some_and(|r| {
            r.primal <= tolerance
                && r.stationarity <= tolerance * scale
                && r.dual_sign <= tolerance * scale
                && r.duality_gap <= tolerance
        }) {
            result.status = Status::NumericalFailure;
            result.message.push_str(&format!(
                "; independent LP optimality check failed: {residuals:?}"
            ));
        }
    }
}

fn check_mip_solution(
    model: &Model,
    options: &Options,
    solution: &HighsSolution,
    bound: f64,
    result: &mut SolveResult,
) {
    if matches!(
        result.status,
        Status::Infeasible | Status::InfeasibleOrUnbounded | Status::NumericalFailure
    ) {
        return;
    }
    result.best_bound = bound.is_finite().then_some(bound);
    if solution.value_valid {
        match check::evaluate(model, &solution.col_value, &options.tolerances) {
            Ok(eval) if eval.feasible_candidate => {
                result.candidate = Some(solution.col_value.clone());
                result.evaluation = Some(eval);
            }
            Ok(eval) => result.message.push_str(&format!(
                ". Original-model primal violation {} and integrality violation {}",
                eval.primal_violation, eval.integrality_violation,
            )),
            Err(error) => result
                .message
                .push_str(&format!(". Original-model check failed with {error}")),
        }
    }
    if result.status == Status::Optimal
        && !result.evaluation.as_ref().is_some_and(|eval| {
            let scale = 1.0_f64.max(eval.objective.abs()).max(bound.abs());
            bound.is_finite()
                && (eval.objective - bound).abs() <= options.tolerances.feasibility * scale
        })
    {
        result.status = Status::NumericalFailure;
        result
            .message
            .push_str(". The original-model MIP optimum check failed");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use lp_ip_craft::{Bounds, CsrMatrix, ModelData, Sense, VariableKind};

    #[test]
    fn simplex_callback_observes_cancellation_after_setup() {
        let model = Model::new(ModelData {
            sense: Sense::Minimize,
            objective: vec![-3., -2.],
            objective_offset: 0.,
            variables: Bounds::non_negative(2),
            kinds: vec![VariableKind::Continuous; 2],
            matrix: CsrMatrix::from_dense(1, 2, &[1., 2.]).unwrap(),
            rows: Bounds::new(vec![0.], vec![3.]),
        })
        .unwrap();
        let token = CancellationToken::default();
        let mut highs = Highs::new();
        require_ok(highs.set_option_value_bool("output_flag", false), "output").unwrap();
        require_ok(highs.set_option_value_string("presolve", "off"), "presolve").unwrap();
        require_ok(highs.set_option_value_string("solver", "simplex"), "solver").unwrap();
        require_ok(highs.set_option_value_int("threads", 1), "threads").unwrap();
        require_ok(
            highs.pass_model_lp(convert::to_highs_lp(&model).unwrap()),
            "model",
        )
        .unwrap();
        interrupt(&mut highs, &token).unwrap();

        token.cancel();
        let status = guarded(|| {
            let call = highs.run();
            Ok(map_status(*highs.get_model_status(), call))
        })
        .unwrap();
        assert_eq!(status, Status::Cancelled);
    }

    #[test]
    fn adapter_matches_the_port_on_general_lp_presolve() {
        let model = Model::new(ModelData {
            sense: Sense::Minimize,
            objective: vec![1., 2., 3.],
            objective_offset: 0.,
            variables: Bounds::non_negative(3),
            kinds: vec![VariableKind::Continuous; 3],
            matrix: CsrMatrix::from_dense(1, 3, &[1., 1., 1.]).unwrap(),
            rows: Bounds::fixed(vec![1.]),
        })
        .unwrap();
        let mut highs = Highs::new();
        require_ok(highs.set_option_value_bool("output_flag", false), "output").unwrap();
        require_ok(highs.set_option_value_string("presolve", "on"), "presolve").unwrap();
        require_ok(highs.set_option_value_string("solver", "simplex"), "solver").unwrap();
        require_ok(highs.set_option_value_int("threads", 1), "threads").unwrap();
        require_ok(
            highs.pass_model_lp(convert::to_highs_lp(&model).unwrap()),
            "model",
        )
        .unwrap();
        let direct = guarded(|| {
            let call = highs.presolve();
            Ok(call)
        });
        let result = HighsRustSolver::default().solve_with_presolve_limit(
            &model,
            &Options::default(),
            &CancellationToken::default(),
            -1,
        );
        match direct {
            Ok(call) => {
                require_ok(call, "direct LP presolve").unwrap();
                let result = result.unwrap();
                assert_eq!(result.status, Status::Optimal);
                assert_eq!(
                    result.candidate.as_deref(),
                    Some([1.0, 0.0, 0.0].as_slice())
                );
            }
            Err(Error::Unsupported(message)) => {
                assert!(message.contains("Phase 9"));
                assert!(
                    matches!(result, Err(Error::Unsupported(message)) if message.contains("Phase 9"))
                );
            }
            Err(other) => panic!("unexpected direct presolve error: {other}"),
        }
    }
}
