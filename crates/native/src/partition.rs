//! Bounded primal heuristics for binary set-partitioning snapshots.
mod residual;
mod search;
mod view;

use std::fmt;
use std::time::Instant;

use lp_ip_craft::{CancellationToken, Model, Sense, VariableKind};

use crate::heuristic_program::{Capability, ExecutionEngine, Program, ProgramError};
pub use crate::heuristic_program::{DestroyOrder, RepairMethod};

/// A stable-ID snapshot of a unit-coefficient binary minimization with row
/// equalities at one. Column supports are nonempty and strictly row-sorted.
#[derive(Clone, Debug, PartialEq)]
pub struct PartitionSnapshot {
    pub model_id: String,
    pub revision: u64,
    pub row_ids: Vec<u64>,
    pub column_ids: Vec<u64>,
    pub indptr: Vec<usize>,
    pub indices: Vec<usize>,
    pub costs: Vec<f64>,
    pub incumbent_ids: Option<Vec<u64>>,
}

impl PartitionSnapshot {
    /// Recognize only exact partitioning models with binary domains [0, 1]
    /// and zero objective offset. Stable IDs follow the original model order.
    pub fn from_model(
        model: &Model,
        model_id: String,
        revision: u64,
        row_ids: Vec<u64>,
        column_ids: Vec<u64>,
    ) -> Result<Self, PartitionError> {
        if model.sense() != Sense::Minimize
            || model.objective_offset() != 0.0
            || model
                .rows()
                .lower
                .iter()
                .chain(&model.rows().upper)
                .any(|&v| v != 1.0)
            || model.variables().lower.iter().any(|&v| v != 0.0)
            || model.variables().upper.iter().any(|&v| v != 1.0)
            || model
                .kinds()
                .iter()
                .any(|&kind| kind != VariableKind::Binary)
            || model.matrix().values.iter().any(|&v| v != 1.0)
        {
            return Err(invalid(
                "model must be a unit binary minimization with equality rows at one",
            ));
        }
        if model.m() != row_ids.len() || model.n() != column_ids.len() {
            return Err(invalid("stable ID dimensions must match the model"));
        }
        view::check_dimensions(model.m(), model.n(), model.nnz())?;
        let mut indptr = vec![0; model.n() + 1];
        let matrix = model.matrix();
        for &column in &matrix.pattern.indices {
            indptr[column + 1] += 1;
        }
        for column in 0..model.n() {
            indptr[column + 1] += indptr[column];
        }
        let mut indices = vec![0; model.nnz()];
        let mut next = indptr.clone();
        for row in 0..model.m() {
            for &column in
                &matrix.pattern.indices[matrix.pattern.indptr[row]..matrix.pattern.indptr[row + 1]]
            {
                indices[next[column]] = row;
                next[column] += 1;
            }
        }
        let snapshot = Self {
            model_id,
            revision,
            row_ids,
            column_ids,
            indptr,
            indices,
            costs: model.objective().to_vec(),
            incumbent_ids: None,
        };
        view::validate(&snapshot)?;
        Ok(snapshot)
    }
}

/// Convention of a supplied LP relaxation. Upper bounds of one are implied
/// by the unit equalities and nonempty supports.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PartitionRelaxation {
    Nonnegative,
}

/// Optional read-only LP features in original snapshot order and units.
#[derive(Clone, Debug, PartialEq)]
pub struct PartitionFeatures {
    pub model_id: String,
    pub revision: u64,
    pub row_ids: Vec<u64>,
    pub column_ids: Vec<u64>,
    pub convention: PartitionRelaxation,
    pub row_duals: Option<Vec<f64>>,
    pub lp_primal: Option<Vec<f64>>,
}

/// Native ranking functions available without compiling a policy.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PartitionScoring {
    Automatic,
    Cheapest,
    Savings,
    DualGuided,
    Scarcity,
}

/// A typed direct operation in a bounded sequence. A destroy must be followed
/// by repair and accept. An exchange must be followed by accept.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PartitionOperation {
    Construct {
        scoring: PartitionScoring,
        restarts: usize,
        top_k: usize,
    },
    Destroy {
        order: DestroyOrder,
        columns: usize,
    },
    Repair {
        method: RepairMethod,
        max_columns: usize,
    },
    Accept,
    Exchange {
        max_columns: usize,
    },
}

/// Maximum number of operations in a typed direct sequence.
pub const MAX_DIRECT_OPERATIONS: usize = 4096;

fn validate_direct(
    operations: &[PartitionOperation],
    capabilities: &[Capability],
) -> Result<(), PartitionError> {
    if operations.len() > MAX_DIRECT_OPERATIONS {
        return Err(invalid("direct operation sequence exceeds the host cap"));
    }
    #[derive(Clone, Copy)]
    enum Phase {
        Closed,
        Destroyed,
        Candidate,
    }
    let mut phase = Phase::Closed;
    for (index, operation) in operations.iter().enumerate() {
        phase = match (*operation, phase) {
            (
                PartitionOperation::Construct {
                    scoring,
                    restarts: 1..=64,
                    top_k: 1..=64,
                },
                Phase::Closed,
            ) => {
                let needed = match scoring {
                    PartitionScoring::Savings => Some(Capability::SingletonSavings),
                    PartitionScoring::DualGuided => Some(Capability::RowDuals),
                    _ => None,
                };
                if let Some(needed) = needed {
                    if !capabilities.contains(&needed) {
                        return Err(invalid(format!(
                            "direct operation {index} requires {}",
                            needed.as_str()
                        )));
                    }
                }
                Phase::Closed
            }
            (
                PartitionOperation::Destroy {
                    order,
                    columns: 1..=64,
                },
                Phase::Closed,
            ) => {
                if order == DestroyOrder::LpDisagreement
                    && !capabilities.contains(&Capability::LpPrimal)
                {
                    return Err(invalid(format!(
                        "direct operation {index} requires lp_primal"
                    )));
                }
                Phase::Destroyed
            }
            (
                PartitionOperation::Repair {
                    max_columns: 1..=4096,
                    ..
                },
                Phase::Destroyed,
            )
            | (
                PartitionOperation::Exchange {
                    max_columns: 1..=4096,
                },
                Phase::Closed,
            ) => Phase::Candidate,
            (PartitionOperation::Accept, Phase::Candidate) => Phase::Closed,
            _ => {
                return Err(invalid(format!(
                    "invalid operands or trial transition at direct operation {index}"
                )));
            }
        };
    }
    if !matches!(phase, Phase::Closed) {
        return Err(invalid("direct operation sequence ends with an open trial"));
    }
    Ok(())
}

/// Host limits shared by direct and program execution.
#[derive(Clone, Debug)]
pub struct PartitionLimits {
    pub time_limit_seconds: Option<f64>,
    pub max_work: u64,
    pub max_residual_calls: u64,
    pub max_residual_columns: usize,
    pub max_residual_rows: usize,
    pub residual_node_limit: u64,
    pub residual_iteration_limit: u64,
    pub construction_restarts: usize,
    pub backtrack_limit: u64,
    pub improvement_iterations: usize,
    pub trace_limit: usize,
    /// When an exact-cover repair stops at its node limit (or has more than
    /// 64 free rows), re-solve the same neighbourhood with the bounded
    /// residual MIP and keep the better repair.
    pub residual_fallback: bool,
    /// Index of the first construction restart, so that a continuation call
    /// does not replay the deterministic early restarts.
    pub restart_offset: usize,
    pub cancellation: CancellationToken,
}

impl Default for PartitionLimits {
    fn default() -> Self {
        Self {
            time_limit_seconds: Some(1.0),
            max_work: 20_000_000,
            max_residual_calls: 24,
            max_residual_columns: 500,
            max_residual_rows: 256,
            residual_node_limit: 4096,
            residual_iteration_limit: 4096,
            construction_restarts: 8,
            backtrack_limit: 128,
            improvement_iterations: 20,
            trace_limit: 128,
            residual_fallback: false,
            restart_offset: 0,
            cancellation: CancellationToken::default(),
        }
    }
}

impl PartitionLimits {
    fn validate(&self) -> Result<(), PartitionError> {
        if self
            .time_limit_seconds
            .is_some_and(|v| !v.is_finite() || v < 0.0)
        {
            return Err(invalid("time_limit_seconds must be finite and nonnegative"));
        }
        if self.construction_restarts > 4096
            || self.improvement_iterations > 4096
            || self.trace_limit > 4096
            || self.max_residual_columns > 4096
            || self.max_residual_rows > 4096
            || self.max_residual_calls > 4096
            || self.residual_node_limit > 1_000_000
            || self.residual_iteration_limit > 1_000_000
            || self.restart_offset > 1_000_000
        {
            return Err(invalid(
                "a loop, trace, or residual limit exceeds the host cap",
            ));
        }
        Ok(())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PartitionStatus {
    Feasible,
    NoIncumbent,
}

impl PartitionStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Feasible => "feasible",
            Self::NoIncumbent => "no_incumbent",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PartitionStopReason {
    Completed,
    Cancelled,
    TimeLimit,
    WorkLimit,
    NumericalFailure,
}

impl PartitionStopReason {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Completed => "completed",
            Self::Cancelled => "cancelled",
            Self::TimeLimit => "time_limit",
            Self::WorkLimit => "work_limit",
            Self::NumericalFailure => "numerical_failure",
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct PartitionImprovement {
    pub operation: &'static str,
    pub objective: f64,
    pub work: u64,
    pub elapsed_seconds: f64,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PartitionDiagnostics {
    pub work: u64,
    pub operations: u64,
    pub construction_attempts: u64,
    pub backtracks: u64,
    pub repair_calls: u64,
    pub residual_nodes: u64,
    pub residual_iterations: u64,
    pub truncated_repairs: u64,
    /// Truncations by cause: call cap, row cap, column cap (including a
    /// capped candidate pool) and node or iteration limit.
    pub truncated_call_cap: u64,
    pub truncated_row_cap: u64,
    pub truncated_column_cap: u64,
    pub truncated_node_limit: u64,
    /// Residual MIP re-solves after a truncated exact-cover repair.
    pub residual_fallbacks: u64,
    /// Largest residual neighbourhood built, in free rows and columns.
    pub max_residual_rows: usize,
    pub max_residual_columns: usize,
    pub rollbacks: u64,
    pub checked_candidates: u64,
    pub accepted_improvements: u64,
    pub duplicate_columns: usize,
    pub forced_columns: usize,
    pub components: usize,
    pub uncovered_row: Option<u64>,
    pub start_evaluated: bool,
    pub start_accepted: bool,
    pub start_improved: bool,
    /// Deterministic digest of attempted operations and decisions. Wall time
    /// is excluded. Bounded MIP results can vary with elapsed time limits.
    pub trace_hash: u64,
}

#[derive(Clone, Debug, PartialEq)]
pub struct PartitionResult {
    pub model_id: String,
    pub revision: u64,
    pub status: PartitionStatus,
    pub selected_ids: Option<Vec<u64>>,
    pub objective: Option<f64>,
    pub first_solution_seconds: Option<f64>,
    pub elapsed_seconds: f64,
    pub stop_reason: PartitionStopReason,
    pub trace: Vec<PartitionImprovement>,
    pub diagnostics: PartitionDiagnostics,
}

/// Errors in the input contract or the binding of an already compiled program.
#[derive(Clone, Debug)]
pub enum PartitionError {
    InvalidInput(String),
    Program(ProgramError),
}

impl fmt::Display for PartitionError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidInput(reason) => write!(f, "{reason}"),
            Self::Program(error) => write!(f, "{error}"),
        }
    }
}

impl std::error::Error for PartitionError {}

impl From<ProgramError> for PartitionError {
    fn from(error: ProgramError) -> Self {
        Self::Program(error)
    }
}

fn invalid(reason: impl Into<String>) -> PartitionError {
    PartitionError::InvalidInput(reason.into())
}

type Stop = PartitionStopReason;
type Run<T> = Result<T, Stop>;

struct Budget<'a> {
    limits: &'a PartitionLimits,
    start: Instant,
    work: u64,
}

impl Budget<'_> {
    fn elapsed(&self) -> f64 {
        self.start.elapsed().as_secs_f64()
    }

    fn seconds_left(&self) -> Option<f64> {
        self.limits
            .time_limit_seconds
            .map(|limit| (limit - self.elapsed()).max(0.0))
    }

    fn poll(&self) -> Run<()> {
        if self.limits.cancellation.is_cancelled() {
            return Err(Stop::Cancelled);
        }
        if self.seconds_left() == Some(0.0) {
            return Err(Stop::TimeLimit);
        }
        Ok(())
    }

    fn tick(&mut self, work: u64) -> Run<()> {
        self.poll()?;
        if work > self.limits.max_work - self.work {
            return Err(Stop::WorkLimit);
        }
        self.work += work;
        Ok(())
    }
}

/// Run the direct heuristics or a verified program with its bytecode engine.
pub fn solve_partition(
    snapshot: &PartitionSnapshot,
    start: Option<&[u64]>,
    features: Option<&PartitionFeatures>,
    limits: &PartitionLimits,
    seed: u64,
    program: Option<&Program>,
) -> Result<PartitionResult, PartitionError> {
    solve_partition_with_engine(
        snapshot,
        start,
        features,
        limits,
        seed,
        program,
        ExecutionEngine::Bytecode,
    )
}

/// Select the program backend explicitly, for example for differential tests.
pub fn solve_partition_with_engine(
    snapshot: &PartitionSnapshot,
    start: Option<&[u64]>,
    features: Option<&PartitionFeatures>,
    limits: &PartitionLimits,
    seed: u64,
    program: Option<&Program>,
    engine: ExecutionEngine,
) -> Result<PartitionResult, PartitionError> {
    let budget = Budget {
        limits,
        start: Instant::now(),
        work: 0,
    };
    limits.validate()?;
    let ids = view::validate(snapshot)?;
    let capabilities = view::validate_features(snapshot, features)?;
    if let Some(program) = program {
        program.check_capabilities(&capabilities)?;
    }
    let execution = program.map_or(search::Execution::Default, |program| {
        search::Execution::Compiled(program, engine)
    });
    Ok(search::solve(
        snapshot, ids, start, features, budget, seed, execution,
    ))
}

/// Run a validated sequence of native operations without a policy compiler.
/// Model checks, work limits, rollback, and publication are shared with
/// solve_partition.
pub fn solve_partition_direct(
    snapshot: &PartitionSnapshot,
    start: Option<&[u64]>,
    features: Option<&PartitionFeatures>,
    limits: &PartitionLimits,
    seed: u64,
    operations: &[PartitionOperation],
) -> Result<PartitionResult, PartitionError> {
    let budget = Budget {
        limits,
        start: Instant::now(),
        work: 0,
    };
    limits.validate()?;
    let ids = view::validate(snapshot)?;
    let capabilities = view::validate_features(snapshot, features)?;
    validate_direct(operations, &capabilities)?;
    Ok(search::solve(
        snapshot,
        ids,
        start,
        features,
        budget,
        seed,
        search::Execution::Explicit(operations),
    ))
}
