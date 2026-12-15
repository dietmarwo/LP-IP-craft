use crate::{Cancellation, PyModel, at_entry, floats, indices, reject_text};
use lp_ip_craft_native::heuristic_program::{
    ExecutionEngine, MAX_JSON_DEPTH, MAX_SOURCE_BYTES, Program, ProgramError, SCHEMA_JSON,
    compile_heuristic, compile_heuristic_uncached, operation_registry,
};
use lp_ip_craft_native::partition::{
    DestroyOrder, MAX_DIRECT_OPERATIONS, PartitionError, PartitionFeatures, PartitionLimits,
    PartitionOperation, PartitionRelaxation, PartitionResult, PartitionScoring, PartitionSnapshot,
    RepairMethod, solve_partition_direct, solve_partition_with_engine,
};
use pyo3::create_exception;
use pyo3::exceptions::PyValueError;
use pyo3::prelude::*;
use pyo3::types::{PyDict, PyTuple};
use std::sync::Arc;

create_exception!(
    lp_ip_craft,
    HeuristicProgramError,
    PyValueError,
    "Invalid heuristic source or incompatible binding, with path, expected and reason attributes."
);

fn program_error(py: Python<'_>, error: ProgramError) -> PyErr {
    let err = HeuristicProgramError::new_err(error.to_string());
    let value = err.value(py);
    let attrs = value
        .setattr("path", error.path)
        .and_then(|()| value.setattr("expected", error.expected))
        .and_then(|()| value.setattr("reason", error.reason));
    attrs.err().unwrap_or(err)
}

fn partition_error(py: Python<'_>, error: PartitionError) -> PyErr {
    match error {
        PartitionError::InvalidInput(message) => PyValueError::new_err(message),
        PartitionError::Program(err) => program_error(py, err),
    }
}

fn ids(obj: &Bound<'_, PyAny>, what: &str) -> PyResult<Vec<u64>> {
    reject_text(obj, what)?;
    obj.try_iter()?
        .enumerate()
        .map(|(i, item)| {
            item.and_then(|value| value.extract())
                .map_err(|err| at_entry(obj.py(), err, what, i))
        })
        .collect()
}

#[pyclass(frozen, module = "lp_ip_craft", name = "PartitionSnapshot")]
/// Immutable exact-cover snapshot with column pointers and row positions.
struct PyPartitionSnapshot {
    inner: PartitionSnapshot,
}

#[pymethods]
impl PyPartitionSnapshot {
    #[new]
    #[pyo3(signature = (model_id, revision, row_ids, column_ids, indptr, indices, costs, incumbent_ids=None))]
    #[allow(clippy::too_many_arguments)]
    fn new(
        model_id: String,
        revision: u64,
        row_ids: &Bound<'_, PyAny>,
        column_ids: &Bound<'_, PyAny>,
        indptr: &Bound<'_, PyAny>,
        indices: &Bound<'_, PyAny>,
        costs: &Bound<'_, PyAny>,
        incumbent_ids: Option<&Bound<'_, PyAny>>,
    ) -> PyResult<Self> {
        Ok(Self {
            inner: PartitionSnapshot {
                model_id,
                revision,
                row_ids: ids(row_ids, "row_ids")?,
                column_ids: ids(column_ids, "column_ids")?,
                indptr: self::indices(indptr, "indptr")?,
                indices: self::indices(indices, "indices")?,
                costs: floats(costs, "costs")?,
                incumbent_ids: incumbent_ids.map(|v| ids(v, "incumbent_ids")).transpose()?,
            },
        })
    }

    #[staticmethod]
    #[pyo3(signature = (model, *, model_id, revision=0, row_ids=None, column_ids=None, incumbent_ids=None))]
    fn from_model(
        py: Python<'_>,
        model: &Bound<'_, PyModel>,
        model_id: String,
        revision: u64,
        row_ids: Option<&Bound<'_, PyAny>>,
        column_ids: Option<&Bound<'_, PyAny>>,
        incumbent_ids: Option<&Bound<'_, PyAny>>,
    ) -> PyResult<Self> {
        let model = &model.get().inner;
        let row_ids = row_ids
            .map(|v| ids(v, "row_ids"))
            .transpose()?
            .unwrap_or_else(|| (0..model.m() as u64).collect());
        let column_ids = column_ids
            .map(|v| ids(v, "column_ids"))
            .transpose()?
            .unwrap_or_else(|| (0..model.n() as u64).collect());
        let incumbent_ids = incumbent_ids.map(|v| ids(v, "incumbent_ids")).transpose()?;
        let mut inner = py
            .detach(|| {
                PartitionSnapshot::from_model(model, model_id, revision, row_ids, column_ids)
            })
            .map_err(|err| partition_error(py, err))?;
        inner.incumbent_ids = incumbent_ids;
        Ok(Self { inner })
    }

    #[getter]
    fn model_id(&self) -> &str {
        &self.inner.model_id
    }

    #[getter]
    fn revision(&self) -> u64 {
        self.inner.revision
    }

    #[getter]
    fn row_ids<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyTuple>> {
        PyTuple::new(py, &self.inner.row_ids)
    }

    #[getter]
    fn column_ids<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyTuple>> {
        PyTuple::new(py, &self.inner.column_ids)
    }

    #[getter]
    fn indptr<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyTuple>> {
        PyTuple::new(py, &self.inner.indptr)
    }

    #[getter]
    fn indices<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyTuple>> {
        PyTuple::new(py, &self.inner.indices)
    }

    #[getter]
    fn costs<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyTuple>> {
        PyTuple::new(py, &self.inner.costs)
    }

    #[getter]
    fn incumbent_ids<'py>(&self, py: Python<'py>) -> PyResult<Option<Bound<'py, PyTuple>>> {
        self.inner
            .incumbent_ids
            .as_deref()
            .map(|values| PyTuple::new(py, values))
            .transpose()
    }
}

#[pyclass(frozen, module = "lp_ip_craft", name = "HeuristicProgram")]
struct PyProgram {
    inner: Arc<Program>,
}

#[pymethods]
impl PyProgram {
    #[getter]
    fn hash(&self) -> &str {
        self.inner.hash()
    }

    #[getter]
    fn required_capabilities<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyTuple>> {
        PyTuple::new(
            py,
            self.inner
                .required_capabilities()
                .iter()
                .map(|c| c.as_str()),
        )
    }

    #[getter]
    fn max_operation_visits(&self) -> usize {
        self.inner.max_operation_visits()
    }

    fn __repr__(&self) -> String {
        format!("HeuristicProgram(hash={:?})", self.inner.hash())
    }
}

#[pyfunction]
fn compile_heuristic_native(
    py: Python<'_>,
    source: &str,
    target: &str,
    cache: bool,
) -> PyResult<PyProgram> {
    let compile = if cache {
        compile_heuristic
    } else {
        compile_heuristic_uncached
    };
    let inner = py
        .detach(|| compile(source, target))
        .map_err(|err| program_error(py, err))?;
    Ok(PyProgram { inner })
}

#[pyfunction]
fn heuristic_registry_native(py: Python<'_>) -> PyResult<Vec<Bound<'_, PyDict>>> {
    operation_registry()
        .iter()
        .map(|op| {
            let out = PyDict::new(py);
            out.set_item("id", op.id)?;
            out.set_item(
                "operands",
                PyTuple::new(py, op.operands.iter().map(|v| (v.name, v.value_type)))?,
            )?;
            out.set_item(
                "required_capabilities",
                PyTuple::new(py, op.required_capabilities.iter().map(|c| c.as_str()))?,
            )?;
            out.set_item("from_state", op.from)?;
            out.set_item("to_state", op.to)?;
            out.set_item("work", op.work)?;
            out.set_item("cancellation_points", op.cancellation_points)?;
            Ok(out)
        })
        .collect()
}

#[derive(FromPyObject)]
struct LimitsFields {
    time_limit_seconds: Option<f64>,
    max_work: u64,
    max_residual_calls: u64,
    max_residual_columns: usize,
    max_residual_rows: usize,
    residual_node_limit: u64,
    residual_iteration_limit: u64,
    construction_restarts: usize,
    backtrack_limit: u64,
    improvement_iterations: usize,
    trace_limit: usize,
    residual_fallback: bool,
    restart_offset: usize,
}

fn parse_limits(
    limits: Option<LimitsFields>,
    cancel: Option<&Bound<'_, Cancellation>>,
) -> PartitionLimits {
    let mut limits = match limits {
        Some(limits) => PartitionLimits {
            time_limit_seconds: limits.time_limit_seconds,
            max_work: limits.max_work,
            max_residual_calls: limits.max_residual_calls,
            max_residual_columns: limits.max_residual_columns,
            max_residual_rows: limits.max_residual_rows,
            residual_node_limit: limits.residual_node_limit,
            residual_iteration_limit: limits.residual_iteration_limit,
            construction_restarts: limits.construction_restarts,
            backtrack_limit: limits.backtrack_limit,
            improvement_iterations: limits.improvement_iterations,
            trace_limit: limits.trace_limit,
            residual_fallback: limits.residual_fallback,
            restart_offset: limits.restart_offset,
            ..PartitionLimits::default()
        },
        None => PartitionLimits::default(),
    };
    if let Some(cancel) = cancel {
        limits.cancellation = cancel.get().inner.clone();
    }
    limits
}

#[derive(FromPyObject)]
struct FeatureFields<'py> {
    model_id: String,
    revision: u64,
    row_ids: Bound<'py, PyAny>,
    column_ids: Bound<'py, PyAny>,
    row_duals: Option<Bound<'py, PyAny>>,
    lp_primal: Option<Bound<'py, PyAny>>,
    convention: String,
}

fn parse_features(features: FeatureFields<'_>) -> PyResult<PartitionFeatures> {
    if features.convention != "nonnegative" {
        return Err(PyValueError::new_err(
            "LP features must use the nonnegative relaxation convention",
        ));
    }
    Ok(PartitionFeatures {
        model_id: features.model_id,
        revision: features.revision,
        row_ids: ids(&features.row_ids, "feature row_ids")?,
        column_ids: ids(&features.column_ids, "feature column_ids")?,
        convention: PartitionRelaxation::Nonnegative,
        row_duals: features
            .row_duals
            .as_ref()
            .map(|v| floats(v, "row_duals"))
            .transpose()?,
        lp_primal: features
            .lp_primal
            .as_ref()
            .map(|v| floats(v, "lp_primal"))
            .transpose()?,
    })
}

fn parse_operations(operations: &Bound<'_, PyAny>) -> PyResult<Vec<PartitionOperation>> {
    reject_text(operations, "operations")?;
    operations
        .try_iter()?
        .enumerate()
        .map(|(index, operation)| {
            if index >= MAX_DIRECT_OPERATIONS {
                return Err(PyValueError::new_err(
                    "direct operation sequence exceeds the host cap",
                ));
            }
            let operation = operation?.cast_into::<PyTuple>()?;
            let op = operation.get_item(0)?;
            Ok(match (op.extract::<&str>()?, operation.len()) {
                ("construct", 4) => {
                    let scoring = match operation.get_item(1)?.extract::<&str>()? {
                        "automatic" => PartitionScoring::Automatic,
                        "cheapest" => PartitionScoring::Cheapest,
                        "savings" => PartitionScoring::Savings,
                        "dual_guided" => PartitionScoring::DualGuided,
                        "scarcity" => PartitionScoring::Scarcity,
                        _ => return Err(PyValueError::new_err("unknown partition scoring rule")),
                    };
                    PartitionOperation::Construct {
                        scoring,
                        restarts: operation.get_item(2)?.extract()?,
                        top_k: operation.get_item(3)?.extract()?,
                    }
                }
                ("destroy", 3) => {
                    let order = match operation.get_item(1)?.extract::<&str>()? {
                        "highest_cost" => DestroyOrder::HighestCost,
                        "random" => DestroyOrder::Random,
                        "overlap" => DestroyOrder::Overlap,
                        "lp_disagreement" => DestroyOrder::LpDisagreement,
                        _ => return Err(PyValueError::new_err("unknown partition destroy order")),
                    };
                    PartitionOperation::Destroy {
                        order,
                        columns: operation.get_item(2)?.extract()?,
                    }
                }
                ("repair", 3) => {
                    let method = match operation.get_item(1)?.extract::<&str>()? {
                        "exact_cover" => RepairMethod::ExactCover,
                        "residual_mip" => RepairMethod::ResidualMip,
                        _ => return Err(PyValueError::new_err("unknown partition repair method")),
                    };
                    PartitionOperation::Repair {
                        method,
                        max_columns: operation.get_item(2)?.extract()?,
                    }
                }
                ("exchange", 2) => PartitionOperation::Exchange {
                    max_columns: operation.get_item(1)?.extract()?,
                },
                ("accept", 1) => PartitionOperation::Accept,
                _ => return Err(PyValueError::new_err("invalid partition operation")),
            })
        })
        .collect()
}

#[pyfunction]
#[allow(clippy::too_many_arguments)]
fn solve_partition_native<'py>(
    py: Python<'py>,
    snapshot: &Bound<'py, PyPartitionSnapshot>,
    start: Option<&Bound<'py, PyAny>>,
    features: Option<FeatureFields<'py>>,
    limits: Option<LimitsFields>,
    seed: u64,
    program: Option<&Bound<'py, PyProgram>>,
    operations: Option<&Bound<'py, PyAny>>,
    execution: &str,
    cancel: Option<&Bound<'py, Cancellation>>,
) -> PyResult<Bound<'py, PyDict>> {
    let engine = match execution {
        "reference" => ExecutionEngine::Reference,
        "bytecode" => ExecutionEngine::Bytecode,
        _ => {
            return Err(PyValueError::new_err(
                "execution must be 'reference' or 'bytecode'",
            ));
        }
    };
    let snapshot = &snapshot.get().inner;
    let start = start.map(|v| ids(v, "start")).transpose()?;
    let features = features.map(parse_features).transpose()?;
    let limits = parse_limits(limits, cancel);
    let program = program.map(|p| p.get().inner.as_ref());
    let operations = operations.map(parse_operations).transpose()?;
    let result = py
        .detach(|| match operations.as_deref() {
            Some(operations) => solve_partition_direct(
                snapshot,
                start.as_deref(),
                features.as_ref(),
                &limits,
                seed,
                operations,
            ),
            None => solve_partition_with_engine(
                snapshot,
                start.as_deref(),
                features.as_ref(),
                &limits,
                seed,
                program,
                engine,
            ),
        })
        .map_err(|err| partition_error(py, err))?;
    partition_result_dict(py, result)
}

fn partition_result_dict(py: Python<'_>, result: PartitionResult) -> PyResult<Bound<'_, PyDict>> {
    let out = PyDict::new(py);
    out.set_item("model_id", result.model_id)?;
    out.set_item("revision", result.revision)?;
    out.set_item("status", result.status.as_str())?;
    out.set_item("selected_ids", result.selected_ids)?;
    out.set_item("objective", result.objective)?;
    out.set_item("first_solution_seconds", result.first_solution_seconds)?;
    out.set_item("elapsed_seconds", result.elapsed_seconds)?;
    out.set_item("stop_reason", result.stop_reason.as_str())?;
    let trace = result
        .trace
        .into_iter()
        .map(|entry| {
            let values = PyDict::new(py);
            values.set_item("operation", entry.operation)?;
            values.set_item("objective", entry.objective)?;
            values.set_item("work", entry.work)?;
            values.set_item("elapsed_seconds", entry.elapsed_seconds)?;
            Ok(values)
        })
        .collect::<PyResult<Vec<_>>>()?;
    out.set_item("trace", trace)?;
    let d = result.diagnostics;
    let diagnostics = PyDict::new(py);
    diagnostics.set_item("work", d.work)?;
    diagnostics.set_item("operations", d.operations)?;
    diagnostics.set_item("construction_attempts", d.construction_attempts)?;
    diagnostics.set_item("backtracks", d.backtracks)?;
    diagnostics.set_item("repair_calls", d.repair_calls)?;
    diagnostics.set_item("residual_nodes", d.residual_nodes)?;
    diagnostics.set_item("residual_iterations", d.residual_iterations)?;
    diagnostics.set_item("truncated_repairs", d.truncated_repairs)?;
    diagnostics.set_item("truncated_call_cap", d.truncated_call_cap)?;
    diagnostics.set_item("truncated_row_cap", d.truncated_row_cap)?;
    diagnostics.set_item("truncated_column_cap", d.truncated_column_cap)?;
    diagnostics.set_item("truncated_node_limit", d.truncated_node_limit)?;
    diagnostics.set_item("residual_fallbacks", d.residual_fallbacks)?;
    diagnostics.set_item("max_residual_rows", d.max_residual_rows)?;
    diagnostics.set_item("max_residual_columns", d.max_residual_columns)?;
    diagnostics.set_item("rollbacks", d.rollbacks)?;
    diagnostics.set_item("checked_candidates", d.checked_candidates)?;
    diagnostics.set_item("accepted_improvements", d.accepted_improvements)?;
    diagnostics.set_item("duplicate_columns", d.duplicate_columns)?;
    diagnostics.set_item("forced_columns", d.forced_columns)?;
    diagnostics.set_item("components", d.components)?;
    diagnostics.set_item("uncovered_row", d.uncovered_row)?;
    diagnostics.set_item("start_evaluated", d.start_evaluated)?;
    diagnostics.set_item("start_accepted", d.start_accepted)?;
    diagnostics.set_item("start_improved", d.start_improved)?;
    diagnostics.set_item("trace_hash", d.trace_hash)?;
    out.set_item("diagnostics", diagnostics)?;
    Ok(out)
}

pub(super) fn register(module: &Bound<'_, PyModule>) -> PyResult<()> {
    module.add_class::<PyPartitionSnapshot>()?;
    module.add_class::<PyProgram>()?;
    module.add(
        "HeuristicProgramError",
        module.py().get_type::<HeuristicProgramError>(),
    )?;
    module.add("HEURISTIC_SCHEMA_JSON", SCHEMA_JSON)?;
    module.add("HEURISTIC_MAX_JSON_DEPTH", MAX_JSON_DEPTH)?;
    module.add("HEURISTIC_MAX_SOURCE_BYTES", MAX_SOURCE_BYTES)?;
    module.add("PARTITION_MAX_DIRECT_OPERATIONS", MAX_DIRECT_OPERATIONS)?;
    module.add_function(wrap_pyfunction!(compile_heuristic_native, module)?)?;
    module.add_function(wrap_pyfunction!(heuristic_registry_native, module)?)?;
    module.add_function(wrap_pyfunction!(solve_partition_native, module)?)?;
    Ok(())
}
