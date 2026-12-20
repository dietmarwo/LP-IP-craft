//! PyO3 binding. The public Python API lives in `python/lp_ip_craft/__init__.py`;
//! this module only converts data and runs the Rust code.
//!
//! There are no Python callbacks: model data is copied into Rust once, when a
//! `Model` is constructed, and every solve or evaluation runs with the
//! interpreter detached. The numerical engine is implemented in native Rust.

use lp_ip_craft::{
    BackendReport, Bounds, CancellationToken, CsrMatrix, Duals, DummySolver, Error, Evaluation,
    LpIpSolver, Model, ModelData, Options, Sense, Tolerances, VariableKind, WarmStart, check,
    evaluate as evaluate_point,
};
use pyo3::create_exception;
use pyo3::exceptions::{PyNotImplementedError, PyRuntimeError, PyTypeError, PyValueError};
use pyo3::prelude::*;
use pyo3::types::{PyBytes, PyDict, PyString, PyTuple};
mod kernels;
mod partition;
mod perishable;
mod rcpsp;
mod session;

create_exception!(
    lp_ip_craft,
    EvaluationError,
    PyRuntimeError,
    "Floating-point evaluation failed, for example a row activity overflowed."
);
create_exception!(
    lp_ip_craft,
    BackendError,
    PyRuntimeError,
    "A native backend failed to set up or run the model."
);

fn to_py_err(e: Error) -> PyErr {
    let message = e.message().to_owned();
    match e {
        Error::InvalidInput(_) => PyValueError::new_err(message),
        Error::Evaluation(_) => EvaluationError::new_err(message),
        Error::Unsupported(_) => PyNotImplementedError::new_err(message),
        Error::Backend(_) => BackendError::new_err(message),
        _ => PyRuntimeError::new_err(e.to_string()),
    }
}

fn reject_text(obj: &Bound<'_, PyAny>, what: &str) -> PyResult<()> {
    if obj.is_instance_of::<PyString>() || obj.is_instance_of::<PyBytes>() {
        return Err(PyTypeError::new_err(format!(
            "{what}: expected a sequence, got {}",
            obj.get_type().name()?
        )));
    }
    Ok(())
}

/// Re-raises `err` with the field name and entry index prepended, keeping its type.
fn at_entry(py: Python<'_>, err: PyErr, what: &str, i: usize) -> PyErr {
    PyErr::from_type(
        err.get_type(py),
        format!("{what}: entry {i}: {}", err.value(py)),
    )
}

/// Copies an iterable of numbers (list, tuple, 1-D NumPy array, ...).
fn floats(obj: &Bound<'_, PyAny>, what: &str) -> PyResult<Vec<f64>> {
    reject_text(obj, what)?;
    let py = obj.py();
    obj.try_iter()?
        .enumerate()
        .map(|(i, item)| {
            item.and_then(|v| v.extract::<f64>())
                .map_err(|e| at_entry(py, e, what, i))
        })
        .collect()
}

/// Copies an iterable of non-negative integers.
fn indices(obj: &Bound<'_, PyAny>, what: &str) -> PyResult<Vec<usize>> {
    reject_text(obj, what)?;
    let py = obj.py();
    obj.try_iter()?
        .enumerate()
        .map(|(i, item)| {
            let value = item
                .and_then(|v| v.extract::<i64>())
                .map_err(|e| at_entry(py, e, what, i))?;
            usize::try_from(value).map_err(|_| {
                PyValueError::new_err(format!("{what}: entry {i} is {value}; must be >= 0"))
            })
        })
        .collect()
}

fn parse_kind(name: &str) -> Option<VariableKind> {
    match name {
        "continuous" => Some(VariableKind::Continuous),
        "integer" => Some(VariableKind::Integer),
        "binary" => Some(VariableKind::Binary),
        _ => None,
    }
}

fn kinds(obj: Option<&Bound<'_, PyAny>>, n: usize) -> PyResult<Vec<VariableKind>> {
    let Some(obj) = obj.filter(|o| !o.is_none()) else {
        return Ok(vec![VariableKind::Continuous; n]);
    };
    reject_text(obj, "kinds")?;
    let py = obj.py();
    obj.try_iter()?
        .enumerate()
        .map(|(i, item)| {
            let name: String = item
                .and_then(|v| v.extract())
                .map_err(|e| at_entry(py, e, "kinds", i))?;
            parse_kind(&name).ok_or_else(|| {
                PyValueError::new_err(format!(
                    "kinds: entry {i} is {name:?}; expected \"continuous\", \"integer\" or \"binary\""
                ))
            })
        })
        .collect()
}

fn parse_sense(name: &str) -> PyResult<Sense> {
    match name {
        "minimize" => Ok(Sense::Minimize),
        "maximize" => Ok(Sense::Maximize),
        _ => Err(PyValueError::new_err(format!(
            "sense is {name:?}; expected \"minimize\" or \"maximize\""
        ))),
    }
}

/// A validated LP or mixed-integer LP; immutable and picklable.
#[pyclass(frozen, module = "lp_ip_craft", name = "Model")]
struct PyModel {
    inner: Model,
}

#[pymethods]
impl PyModel {
    #[new]
    #[pyo3(signature = (
        *, objective, lower, upper, row_lower, row_upper, indptr, indices, values,
        kinds=None, sense="minimize", objective_offset=0.0
    ))]
    #[allow(clippy::too_many_arguments)]
    fn new(
        objective: &Bound<'_, PyAny>,
        lower: &Bound<'_, PyAny>,
        upper: &Bound<'_, PyAny>,
        row_lower: &Bound<'_, PyAny>,
        row_upper: &Bound<'_, PyAny>,
        indptr: &Bound<'_, PyAny>,
        indices: &Bound<'_, PyAny>,
        values: &Bound<'_, PyAny>,
        kinds: Option<&Bound<'_, PyAny>>,
        sense: &str,
        objective_offset: f64,
    ) -> PyResult<Self> {
        let objective = floats(objective, "objective")?;
        let n = objective.len();
        let rows = Bounds::new(
            floats(row_lower, "row_lower")?,
            floats(row_upper, "row_upper")?,
        );
        let data = ModelData {
            sense: parse_sense(sense)?,
            kinds: self::kinds(kinds, n)?,
            variables: Bounds::new(floats(lower, "lower")?, floats(upper, "upper")?),
            matrix: CsrMatrix::new(
                rows.len(),
                n,
                self::indices(indptr, "indptr")?,
                self::indices(indices, "indices")?,
                floats(values, "values")?,
            ),
            rows,
            objective,
            objective_offset,
        };
        let inner = Model::new(data).map_err(to_py_err)?;
        Ok(Self { inner })
    }

    /// Number of variables.
    #[getter]
    fn n(&self) -> usize {
        self.inner.n()
    }

    /// Number of rows.
    #[getter]
    fn m(&self) -> usize {
        self.inner.m()
    }

    /// Number of stored matrix entries.
    #[getter]
    fn nnz(&self) -> usize {
        self.inner.nnz()
    }

    /// Whether any variable is integer or binary.
    #[getter]
    fn is_mip(&self) -> bool {
        self.inner.is_mip()
    }

    #[getter]
    fn sense(&self) -> &'static str {
        self.inner.sense().as_str()
    }

    #[getter]
    fn objective(&self) -> Vec<f64> {
        self.inner.objective().to_vec()
    }

    #[getter]
    fn objective_offset(&self) -> f64 {
        self.inner.objective_offset()
    }

    #[getter]
    fn lower(&self) -> Vec<f64> {
        self.inner.variables().lower.clone()
    }

    #[getter]
    fn upper(&self) -> Vec<f64> {
        self.inner.variables().upper.clone()
    }

    #[getter]
    fn kinds(&self) -> Vec<&'static str> {
        self.inner.kinds().iter().map(|k| k.as_str()).collect()
    }

    #[getter]
    fn row_lower(&self) -> Vec<f64> {
        self.inner.rows().lower.clone()
    }

    #[getter]
    fn row_upper(&self) -> Vec<f64> {
        self.inner.rows().upper.clone()
    }

    #[getter]
    fn indptr(&self) -> Vec<usize> {
        self.inner.matrix().pattern.indptr.clone()
    }

    #[getter]
    fn indices(&self) -> Vec<usize> {
        self.inner.matrix().pattern.indices.clone()
    }

    #[getter]
    fn values(&self) -> Vec<f64> {
        self.inner.matrix().values.clone()
    }

    /// Supports pickling, so a model can be sent to worker processes.
    fn __getnewargs_ex__<'py>(
        &self,
        py: Python<'py>,
    ) -> PyResult<(Bound<'py, PyTuple>, Bound<'py, PyDict>)> {
        let kwargs = PyDict::new(py);
        kwargs.set_item("objective", self.objective())?;
        kwargs.set_item("lower", self.lower())?;
        kwargs.set_item("upper", self.upper())?;
        kwargs.set_item("row_lower", self.row_lower())?;
        kwargs.set_item("row_upper", self.row_upper())?;
        kwargs.set_item("indptr", self.indptr())?;
        kwargs.set_item("indices", self.indices())?;
        kwargs.set_item("values", self.values())?;
        kwargs.set_item("kinds", self.kinds())?;
        kwargs.set_item("sense", self.sense())?;
        kwargs.set_item("objective_offset", self.objective_offset())?;
        Ok((PyTuple::empty(py), kwargs))
    }

    fn __eq__(&self, other: &Bound<'_, PyAny>) -> bool {
        other
            .cast::<PyModel>()
            .is_ok_and(|o| o.get().inner == self.inner)
    }

    fn __repr__(&self) -> String {
        let integral = self
            .inner
            .kinds()
            .iter()
            .filter(|k| k.is_integral())
            .count();
        format!(
            "Model(sense={:?}, n={}, m={}, nnz={}, integral={integral})",
            self.inner.sense().as_str(),
            self.inner.n(),
            self.inner.m(),
            self.inner.nnz()
        )
    }
}

/// Cooperative cancellation flag; checked at the solver's checkpoints.
#[pyclass(frozen, module = "lp_ip_craft")]
#[derive(Default)]
struct Cancellation {
    inner: CancellationToken,
}

#[pymethods]
impl Cancellation {
    #[new]
    fn new() -> Self {
        Self::default()
    }

    /// Requests cancellation. Idempotent and one-way.
    fn cancel(&self) {
        self.inner.cancel();
    }

    /// Whether cancellation has been requested.
    #[getter]
    fn cancelled(&self) -> bool {
        self.inner.is_cancelled()
    }

    fn __repr__(&self) -> String {
        format!("Cancellation(cancelled={})", self.cancelled())
    }
}

fn options(feasibility: f64, integrality: f64, threads: i64) -> PyResult<Options> {
    let threads = usize::try_from(threads)
        .map_err(|_| PyValueError::new_err(format!("threads must be at least 1, got {threads}")))?;
    Ok(Options {
        tolerances: Tolerances {
            feasibility,
            integrality,
        },
        threads,
    })
}

fn evaluation_dict<'py>(py: Python<'py>, e: Evaluation) -> PyResult<Bound<'py, PyDict>> {
    let d = PyDict::new(py);
    d.set_item("objective", e.objective)?;
    d.set_item("row_activity", e.row_activity)?;
    d.set_item("primal_violation", e.primal_violation)?;
    d.set_item("integrality_violation", e.integrality_violation)?;
    d.set_item("feasible_candidate", e.feasible_candidate)?;
    Ok(d)
}

fn native_settings(
    options: Option<&Bound<'_, PyDict>>,
) -> PyResult<lp_ip_craft_native::NativeOptions> {
    fn field<'py, T: for<'a> FromPyObject<'a, 'py>>(
        value: &Bound<'py, PyAny>,
        key: &str,
    ) -> PyResult<T> {
        let py = value.py();
        value.extract::<T>().map_err(|e| {
            let e: PyErr = e.into();
            PyErr::from_type(
                e.get_type(py),
                format!("backend_options.{key}: {}", e.value(py)),
            )
        })
    }
    use lp_ip_craft_native::{IncumbentPolicy, NativeOptions};

    let Some(options) = options else {
        return Ok(NativeOptions::default());
    };
    let mut settings = match options.get_item("profile")? {
        Some(value) => {
            let profile: String = field(&value, "profile")?;
            match profile.as_str() {
                "foundation" => NativeOptions::foundation(),
                _ => {
                    return Err(PyValueError::new_err(format!(
                        "unknown native profile {profile:?}"
                    )));
                }
            }
        }
        None => NativeOptions::default(),
    };
    for (key, value) in options.iter() {
        let key: String = key.extract()?;
        match key.as_str() {
            "profile" => continue,
            "time_limit_seconds" => settings.time_limit_seconds = field(&value, &key)?,
            "node_limit" => settings.node_limit = field(&value, &key)?,
            "root_only" => settings.root_only = field(&value, &key)?,
            "mip_relative_gap" => settings.mip_relative_gap = field(&value, &key)?,
            "mip_absolute_gap" => settings.mip_absolute_gap = field(&value, &key)?,
            "incumbent_policy" => {
                settings.incumbent_policy = match field::<String>(&value, &key)?.as_str() {
                    "certified" => IncumbentPolicy::Certified,
                    "numerical" => IncumbentPolicy::Numerical,
                    _ => {
                        return Err(PyValueError::new_err(
                            "backend_options.incumbent_policy must be certified or numerical",
                        ));
                    }
                };
            }
            "mip_plateau_tolerance" => settings.mip_plateau_tolerance = field(&value, &key)?,
            "iteration_limit" => settings.iteration_limit = field(&value, &key)?,
            "dual_tolerance" => settings.dual_tolerance = field(&value, &key)?,
            "pivot_tolerance" => settings.pivot_tolerance = field(&value, &key)?,
            "incumbent_heuristic" => settings.incumbent_heuristic = field(&value, &key)?,
            "rational_certification" => settings.rational_certification = field(&value, &key)?,
            "certified_active_face_repair" => {
                settings.certified_active_face_repair = field(&value, &key)?
            }
            "large_rational_witness" => settings.large_rational_witness = field(&value, &key)?,
            "feasibility_jump" => settings.feasibility_jump = field(&value, &key)?,
            "feasibility_jump_sweep" => settings.feasibility_jump_sweep = field(&value, &key)?,
            "packing_root" => settings.packing_root = field(&value, &key)?,
            "packing_root_iterations" => settings.packing_root_iterations = field(&value, &key)?,
            "packing_root_work" => settings.packing_root_work = field(&value, &key)?,
            "packing_neighborhoods" => settings.packing_neighborhoods = field(&value, &key)?,
            "packing_neighborhood_size" => {
                settings.packing_neighborhood_size = field(&value, &key)?
            }
            "packing_workers" => settings.packing_workers = field(&value, &key)?,
            "packing_neighborhood_nodes" => {
                settings.packing_neighborhood_nodes = field(&value, &key)?
            }
            "packing_cuts" => settings.packing_cuts = field(&value, &key)?,
            "packing_cut_work" => settings.packing_cut_work = field(&value, &key)?,
            "packing_combine_repairs" => settings.packing_combine_repairs = field(&value, &key)?,
            "packing_rounds" => settings.packing_rounds = field(&value, &key)?,
            "packing_neighborhood_growth" => {
                settings.packing_neighborhood_growth = field(&value, &key)?
            }
            "packing_seed_strategy" => settings.packing_seed_strategy = field(&value, &key)?,
            "packing_residual_cliques" => settings.packing_residual_cliques = field(&value, &key)?,
            "packing_clique_work" => settings.packing_clique_work = field(&value, &key)?,
            "packing_price_diagnostics" => {
                settings.packing_price_diagnostics = field(&value, &key)?
            }
            "packing_repair_seconds" => settings.packing_repair_seconds = field(&value, &key)?,
            "packing_proof_seconds" => settings.packing_proof_seconds = field(&value, &key)?,
            "partial_dual_bounds" => settings.partial_dual_bounds = field(&value, &key)?,
            "scalable_branching" => settings.scalable_branching = field(&value, &key)?,
            "branch_probe_candidates" => settings.branch_probe_candidates = field(&value, &key)?,
            "branch_probe_pivots" => settings.branch_probe_pivots = field(&value, &key)?,
            "branch_probe_work" => settings.branch_probe_work = field(&value, &key)?,
            "tree_threads" => settings.tree_threads = field(&value, &key)?,
            "tree_split_depth" => settings.tree_split_depth = field(&value, &key)?,
            "feasibility_jump_steps" => settings.feasibility_jump_steps = field(&value, &key)?,
            "preroot_jump_effort" => settings.preroot_jump_effort = field(&value, &key)?,
            "preroot_trivial_points" => settings.preroot_trivial_points = field(&value, &key)?,
            "root_random_rounds" => settings.root_random_rounds = field(&value, &key)?,
            "sweep_neighborhood_repair" => {
                settings.sweep_neighborhood_repair = field(&value, &key)?
            }
            "root_incumbent_improvement" => {
                settings.root_incumbent_improvement = field(&value, &key)?
            }
            "fix_propagate_effort" => settings.fix_propagate_effort = field(&value, &key)?,
            "fix_propagate_backtracks" => settings.fix_propagate_backtracks = field(&value, &key)?,
            "local_mip_effort" => settings.local_mip_effort = field(&value, &key)?,
            "mixed_lattice_pruning" => settings.mixed_lattice_pruning = field(&value, &key)?,
            "objective_lattice" => settings.objective_lattice = field(&value, &key)?,
            "node_reoptimization" => settings.node_reoptimization = field(&value, &key)?,
            "strong_branching" => settings.strong_branching = field(&value, &key)?,
            "reliability_branching" => settings.reliability_branching = field(&value, &key)?,
            "stage5_branching" => settings.stage5_branching = field(&value, &key)?,
            "stage6_primal_portfolio" => settings.stage6_primal_portfolio = field(&value, &key)?,
            "early_mip_feasibility" => settings.early_mip_feasibility = field(&value, &key)?,
            "boolean_feasibility" => settings.boolean_feasibility = field(&value, &key)?,
            "stage6_endpoint_learning" => settings.stage6_endpoint_learning = field(&value, &key)?,
            "adaptive_branching" => settings.adaptive_branching = field(&value, &key)?,
            "root_solution_diving" => settings.root_solution_diving = field(&value, &key)?,
            "reliability_threshold" => settings.reliability_threshold = field(&value, &key)?,
            "reliability_max_probes" => settings.reliability_max_probes = field(&value, &key)?,
            "reduced_cost_fixing" => settings.reduced_cost_fixing = field(&value, &key)?,
            "mixed_fix_trials" => settings.mixed_fix_trials = field(&value, &key)?,
            "proof_conflict_limit" => settings.proof_conflict_limit = field(&value, &key)?,
            "propagation_conflict_limit" => {
                settings.propagation_conflict_limit = field(&value, &key)?
            }
            "choice_tree_cut_interval" => settings.choice_tree_cut_interval = field(&value, &key)?,
            "choice_tree_cut_limit" => settings.choice_tree_cut_limit = field(&value, &key)?,
            "branch_probe_score" => settings.branch_probe_score = field(&value, &key)?,
            "branch_probe_proofs" => settings.branch_probe_proofs = field(&value, &key)?,
            "root_probe_limit" => settings.root_probe_limit = field(&value, &key)?,
            "dive_node_limit" => settings.dive_node_limit = field(&value, &key)?,
            "estimated_diving" => settings.estimated_diving = field(&value, &key)?,
            "repair_integral_leaves" => settings.repair_integral_leaves = field(&value, &key)?,
            "dual_cutoff_interval" => settings.dual_cutoff_interval = field(&value, &key)?,
            "root_cut_delay" => settings.root_cut_delay = field(&value, &key)?,
            "root_cut_gap" => settings.root_cut_gap = field(&value, &key)?,
            "root_cut_progress" => settings.root_cut_progress = field(&value, &key)?,
            "root_cut_time_share" => settings.root_cut_time_share = field(&value, &key)?,
            "root_cut_smooth_progress" => settings.root_cut_smooth_progress = field(&value, &key)?,
            "cutoff_pseudocosts" => settings.cutoff_pseudocosts = field(&value, &key)?,
            "branch_probe_pivot_share" => settings.branch_probe_pivot_share = field(&value, &key)?,
            "branch_probe_actual_work" => settings.branch_probe_actual_work = field(&value, &key)?,
            "mixed_fix_depth" => settings.mixed_fix_depth = field(&value, &key)?,
            "mixed_root_rounds" => settings.mixed_root_rounds = field(&value, &key)?,
            "root_refit_sweeps" => settings.root_refit_sweeps = field(&value, &key)?,
            "retained_root_fixing" => settings.retained_root_fixing = field(&value, &key)?,
            "root_incumbent_rounds" => settings.root_incumbent_rounds = field(&value, &key)?,
            "root_incumbent_fixing" => settings.root_incumbent_fixing = field(&value, &key)?,
            "root_incumbent_restart" => settings.root_incumbent_restart = field(&value, &key)?,
            "checked_start_root_proof" => settings.checked_start_root_proof = field(&value, &key)?,
            "root_incumbent_presolve_rule" => {
                settings.root_incumbent_presolve_rule = field(&value, &key)?
            }
            "root_reduced_cost_conflicts" => {
                settings.root_reduced_cost_conflicts = field(&value, &key)?
            }
            "one_sided_root_fixing" => settings.one_sided_root_fixing = field(&value, &key)?,
            "tree_restart_fixing_rate" => settings.tree_restart_fixing_rate = field(&value, &key)?,
            "tree_restart_min_nodes" => settings.tree_restart_min_nodes = field(&value, &key)?,
            "tree_restart_progress" => settings.tree_restart_progress = field(&value, &key)?,
            "root_refit_fraction" => settings.root_refit_fraction = field(&value, &key)?,
            "choice_route_depth" => settings.choice_route_depth = field(&value, &key)?,
            "choice_pair_depth" => settings.choice_pair_depth = field(&value, &key)?,
            "choice_local_depth" => settings.choice_local_depth = field(&value, &key)?,
            "choice_local_rounds" => settings.choice_local_rounds = field(&value, &key)?,
            "safe_node_pruning" => settings.safe_node_pruning = field(&value, &key)?,
            "choice_order_presolve" => settings.choice_order_presolve = field(&value, &key)?,
            "factor_replay" => settings.factor_replay = field(&value, &key)?,
            "mip_diagnostics" => settings.mip_diagnostics = field(&value, &key)?,
            "mip_trace_limit" => settings.mip_trace_limit = field(&value, &key)?,
            "adaptive_pricing" => settings.adaptive_pricing = field(&value, &key)?,
            "cold_start_perturbation" => settings.cold_start_perturbation = field(&value, &key)?,
            "seeded_ftran_limit" => settings.seeded_ftran_limit = field(&value, &key)?,
            "seeded_update_solve_limit" => {
                settings.seeded_update_solve_limit = field(&value, &key)?
            }
            "devex" => settings.devex = field(&value, &key)?,
            "avoid_dominant_components" => {
                settings.avoid_dominant_components = field(&value, &key)?
            }
            "singleton_presolve" => settings.singleton_presolve = field(&value, &key)?,
            "lp_singleton_columns" => settings.lp_singleton_columns = field(&value, &key)?,
            "root_propagation" => settings.root_propagation = field(&value, &key)?,
            "mixed_propagation" => settings.mixed_propagation = field(&value, &key)?,
            "root_cuts" => settings.root_cuts = field(&value, &key)?,
            "root_separation" => settings.root_separation = field(&value, &key)?,
            "stage3_presolve" => {
                settings.stage3_presolve =
                    field::<String>(&value, &key)?.parse().map_err(to_py_err)?;
            }
            "mip_presolve" => settings.mip_presolve = field(&value, &key)?,
            "coefficient_tightening" => settings.coefficient_tightening = field(&value, &key)?,
            "dual_presolve" => settings.dual_presolve = field(&value, &key)?,
            "dominated_column_presolve" => {
                settings.dominated_column_presolve = field(&value, &key)?
            }
            "parallel_row_presolve" => settings.parallel_row_presolve = field(&value, &key)?,
            "doubleton_presolve" => settings.doubleton_presolve = field(&value, &key)?,
            "equality_aggregation" => settings.equality_aggregation = field(&value, &key)?,
            "postsolve_reduction_limit" => {
                settings.postsolve_reduction_limit = field(&value, &key)?
            }
            "parallel_column_presolve" => settings.parallel_column_presolve = field(&value, &key)?,
            "scaled_parallel_columns" => settings.scaled_parallel_columns = field(&value, &key)?,
            "implied_integer_presolve" => settings.implied_integer_presolve = field(&value, &key)?,
            "small_binary_enumeration" => settings.small_binary_enumeration = field(&value, &key)?,
            "propagated_row_enumeration" => {
                settings.propagated_row_enumeration = field(&value, &key)?
            }
            "fixed_column_row_folding" => settings.fixed_column_row_folding = field(&value, &key)?,
            "monotone_dual_fixing" => settings.monotone_dual_fixing = field(&value, &key)?,
            "mip_presolve_rounds" => settings.mip_presolve_rounds = field(&value, &key)?,
            "mip_probe_patience" => settings.mip_probe_patience = field(&value, &key)?,
            "mip_probe_terms" => settings.mip_probe_terms = field(&value, &key)?,
            "mip_probe_time_share" => settings.mip_probe_time_share = field(&value, &key)?,
            "mip_probe_cliques" => settings.mip_probe_cliques = field(&value, &key)?,
            "mip_compact_free_rows" => settings.mip_compact_free_rows = field(&value, &key)?,
            "mip_fold_fixed_singletons" => {
                settings.mip_fold_fixed_singletons = field(&value, &key)?
            }
            "gmi_cuts" => settings.gmi_cuts = field(&value, &key)?,
            "gmi_affine_bounds" => settings.gmi_affine_bounds = field(&value, &key)?,
            "probing_affine_bounds" => settings.probing_affine_bounds = field(&value, &key)?,
            "probing_affine_patience" => settings.probing_affine_patience = field(&value, &key)?,
            "adaptive_root" => settings.adaptive_root = field(&value, &key)?,
            "objective_cutoff_bounds" => settings.objective_cutoff_bounds = field(&value, &key)?,
            "one_sided_mip" => settings.one_sided_mip = field(&value, &key)?,
            "one_sided_mip_fallback" => settings.one_sided_mip_fallback = field(&value, &key)?,
            "one_sided_shrink_first" => settings.one_sided_shrink_first = field(&value, &key)?,
            "one_sided_farkas_repair" => settings.one_sided_farkas_repair = field(&value, &key)?,
            "balance_chain_heuristic" => settings.balance_chain_heuristic = field(&value, &key)?,
            "weighted_stock_search" => settings.weighted_stock_search = field(&value, &key)?,
            "balance_chain_cuts" => {
                use lp_ip_craft_native::BalanceChainCuts;
                settings.balance_chain_cuts = match field::<String>(&value, &key)?.as_str() {
                    "off" => BalanceChainCuts::Off,
                    "disjoint" => BalanceChainCuts::Disjoint,
                    "all" => BalanceChainCuts::All,
                    "objective" => BalanceChainCuts::Objective,
                    "bound" => BalanceChainCuts::Bound,
                    "presolved" => BalanceChainCuts::Presolved,
                    _ => return Err(PyValueError::new_err("invalid balance_chain_cuts mode")),
                };
            }
            "integer_equality_presolve" => {
                settings.integer_equality_presolve = field(&value, &key)?
            }
            "integral_slack_reduction" => settings.integral_slack_reduction = field(&value, &key)?,
            "mir_cuts" => settings.mir_cuts = field(&value, &key)?,
            "mir_integer_divisors" => settings.mir_integer_divisors = field(&value, &key)?,
            "flow_cover_cuts" => settings.flow_cover_cuts = field(&value, &key)?,
            "source_binary_cover_cuts" => settings.source_binary_cover_cuts = field(&value, &key)?,
            "aggregated_cover_cuts" => settings.aggregated_cover_cuts = field(&value, &key)?,
            "mixed_integer_cover_cuts" => settings.mixed_integer_cover_cuts = field(&value, &key)?,
            "single_row_cover_cuts" => settings.single_row_cover_cuts = field(&value, &key)?,
            "root_cut_family_quota" => settings.root_cut_family_quota = field(&value, &key)?,
            "root_cut_reoptimize" => settings.root_cut_reoptimize = field(&value, &key)?,
            "root_cut_propagation" => settings.root_cut_propagation = field(&value, &key)?,
            "block_symmetry_bits" => settings.block_symmetry_bits = field(&value, &key)?,
            "lot_sizing_cut_rounds" => settings.lot_sizing_cut_rounds = field(&value, &key)?,
            "lot_sizing_cut_limit" => settings.lot_sizing_cut_limit = field(&value, &key)?,
            "lot_sizing_zero_dual_limit" => {
                settings.lot_sizing_zero_dual_limit = field(&value, &key)?
            }
            "mip_cut_rounds" => settings.mip_cut_rounds = field(&value, &key)?,
            "mip_cut_limit" => settings.mip_cut_limit = field(&value, &key)?,
            "cut_exact_work" => settings.cut_exact_work = field(&value, &key)?,
            "path_cut_range_recovery" => settings.path_cut_range_recovery = field(&value, &key)?,
            "path_cover_cuts" => settings.path_cover_cuts = field(&value, &key)?,
            "gmi_support_recovery" => settings.gmi_support_recovery = field(&value, &key)?,
            "root_heuristics" => settings.root_heuristics = field(&value, &key)?,
            "root_binary_pump" => settings.root_binary_pump = field(&value, &key)?,
            "root_reduced_cost_submip" => settings.root_reduced_cost_submip = field(&value, &key)?,
            "root_reduced_cost_submip_nodes" => {
                settings.root_reduced_cost_submip_nodes = field(&value, &key)?
            }
            "grouped_heuristics" => settings.grouped_heuristics = field(&value, &key)?,
            "ordered_group_cuts" => settings.ordered_group_cuts = field(&value, &key)?,
            "group_conflict_cuts" => settings.group_conflict_cuts = field(&value, &key)?,
            "group_conflict_rounds" => settings.group_conflict_rounds = field(&value, &key)?,
            "group_conflict_limit" => settings.group_conflict_limit = field(&value, &key)?,
            "choice_mass_rounds" => settings.choice_mass_rounds = field(&value, &key)?,
            "choice_route_passes" => settings.choice_route_passes = field(&value, &key)?,
            "choice_route_restarts" => settings.choice_route_restarts = field(&value, &key)?,
            "heuristic_lp_calls" => settings.heuristic_lp_calls = field(&value, &key)?,
            "root_heuristic_pivot_limit" => {
                settings.root_heuristic_pivot_limit = field(&value, &key)?
            }
            "branching_score" => settings.branching_score = field(&value, &key)?,
            "clique_cuts" => settings.clique_cuts = field(&value, &key)?,
            "zero_half_cuts" => settings.zero_half_cuts = field(&value, &key)?,
            "node_separation" => settings.node_separation = field(&value, &key)?,
            "node_cut_source" => settings.node_cut_source = field(&value, &key)?,
            "node_cut_aging" => settings.node_cut_aging = field(&value, &key)?,
            "node_cut_propagation" => settings.node_cut_propagation = field(&value, &key)?,
            "mip_implications" => settings.mip_implications = field(&value, &key)?,
            "implied_bound_cuts" => settings.implied_bound_cuts = field(&value, &key)?,
            "node_cut_rounds" => settings.node_cut_rounds = field(&value, &key)?,
            "path_cuts" => settings.path_cuts = field(&value, &key)?,
            "path_cut_strategy" => settings.path_cut_strategy = field(&value, &key)?,
            "restart_fixing_rate" => settings.restart_fixing_rate = field(&value, &key)?,
            "rins_interval" => settings.rins_interval = field(&value, &key)?,
            "full_heuristic_submip" => settings.full_heuristic_submip = field(&value, &key)?,
            "heuristic_effort" => settings.heuristic_effort = field(&value, &key)?,
            "heuristic_shared_work" => settings.heuristic_shared_work = field(&value, &key)?,
            "submip_backoff" => settings.submip_backoff = field(&value, &key)?,
            "node_selection" => settings.node_selection = field(&value, &key)?,
            "plunge_limit" => settings.plunge_limit = field(&value, &key)?,
            "pseudocost_min_step" => settings.pseudocost_min_step = field(&value, &key)?,
            "branch_trace_limit" => settings.branch_trace_limit = field(&value, &key)?,
            "root_cut_rounds" => settings.root_cut_rounds = field(&value, &key)?,
            "cover_lifting" => settings.cover_lifting = field(&value, &key)?,
            "steepest_edge" => settings.steepest_edge = field(&value, &key)?,
            "redundant_row_min_ratio" => settings.redundant_row_min_ratio = field(&value, &key)?,
            "redundant_rows" => settings.redundant_rows = field(&value, &key)?,
            "component_progress" => {
                use lp_ip_craft_native::ComponentProgress;
                settings.component_progress = match field::<String>(&value, &key)?.as_str() {
                    "off" => ComponentProgress::Off,
                    "small_first" => ComponentProgress::SmallFirst,
                    "dominant" => ComponentProgress::Dominant,
                    _ => return Err(PyValueError::new_err("invalid component_progress mode")),
                };
            }
            "component_threads" => settings.component_threads = field(&value, &key)?,
            "component_parallel_min_entries" => {
                settings.component_parallel_min_entries = field(&value, &key)?
            }
            "decompose" => settings.decompose = field(&value, &key)?,
            "component_root_loop" => settings.component_root_loop = field(&value, &key)?,
            "decomposition_min_variables" => {
                settings.decomposition_min_variables = field(&value, &key)?
            }
            "presolve" => settings.presolve = field(&value, &key)?,
            "max_factor_entries" => settings.max_factor_entries = field(&value, &key)?,
            "adaptive_refactor" => settings.adaptive_refactor = field(&value, &key)?,
            "refactor_interval" => settings.refactor_interval = field(&value, &key)?,
            "basis_restore_update_limit" => {
                settings.basis_restore_update_limit = field(&value, &key)?
            }
            "factor_pivot_search" => settings.factor_pivot_search = field(&value, &key)?,
            "factor_ordering" => {
                settings.factor_ordering = match field::<String>(&value, &key)?.as_str() {
                    "auto" => lp_ip_craft_native::FactorOrdering::Auto,
                    "natural" => lp_ip_craft_native::FactorOrdering::Natural,
                    "min_degree" => lp_ip_craft_native::FactorOrdering::MinDegree,
                    _ => {
                        return Err(PyValueError::new_err(
                            "factor_ordering must be auto, natural, or min_degree",
                        ));
                    }
                }
            }
            "basis_update" => {
                settings.basis_update = match field::<String>(&value, &key)?.as_str() {
                    "auto" => lp_ip_craft_native::BasisUpdate::Auto,
                    "eta" => lp_ip_craft_native::BasisUpdate::Eta,
                    "forrest_tomlin" => lp_ip_craft_native::BasisUpdate::ForrestTomlin,
                    _ => {
                        return Err(PyValueError::new_err(
                            "basis_update must be auto, eta, or forrest_tomlin",
                        ));
                    }
                }
            }
            _ => {
                return Err(PyValueError::new_err(format!(
                    "backend_options: unknown native option {key:?}"
                )));
            }
        }
    }
    Ok(settings)
}

/// Backends compiled into this extension.
#[pyfunction]
fn backends() -> Vec<&'static str> {
    vec!["dummy", "native"]
}

fn report_dict<'py>(py: Python<'py>, r: &BackendReport) -> PyResult<Bound<'py, PyDict>> {
    let d = PyDict::new(py);
    d.set_item("name", &r.name)?;
    d.set_item("version", &r.version)?;
    d.set_item("raw_status", &r.raw_status)?;
    d.set_item("start_status", r.start_status.as_str())?;
    let effective = PyDict::new(py);
    for (key, value) in &r.effective_options {
        effective.set_item(key, value)?;
    }
    d.set_item("effective_options", effective)?;
    d.set_item("total_seconds", r.total_seconds)?;
    d.set_item("conversion_seconds", r.conversion_seconds)?;
    d.set_item("solve_seconds", r.solve_seconds)?;
    d.set_item("check_seconds", r.check_seconds)?;
    d.set_item("time_budget_exceeded", r.time_budget_exceeded)?;
    Ok(d)
}

/// Runs a backend. Use `lp_ip_craft.solve` instead of calling this directly.
#[pyfunction]
#[pyo3(signature = (model, start, feasibility_tolerance, integrality_tolerance, threads, cancellation, backend, backend_options))]
#[allow(clippy::too_many_arguments)]
fn solve_native<'py>(
    py: Python<'py>,
    model: &Bound<'py, PyModel>,
    start: Option<&Bound<'py, PyAny>>,
    feasibility_tolerance: f64,
    integrality_tolerance: f64,
    threads: i64,
    cancellation: &Bound<'py, Cancellation>,
    backend: &str,
    backend_options: Option<&Bound<'py, PyDict>>,
) -> PyResult<Bound<'py, PyDict>> {
    let start = match start.filter(|s| !s.is_none()) {
        Some(s) => Some(WarmStart::from_primal(floats(s, "start")?)),
        None => None,
    };
    let options = options(feasibility_tolerance, integrality_tolerance, threads)?;
    let token = cancellation.get().inner.clone();
    let inner: &Model = &model.get().inner;
    // Only immutable or owned Rust data enters the detached region; a native
    // backend handle is created, used and dropped inside it.
    let r = match backend {
        "dummy" => {
            if backend_options.is_some() {
                return Err(PyNotImplementedError::new_err(
                    "the dummy backend takes no backend_options",
                ));
            }
            py.detach(|| DummySolver.solve(inner, &options, start.as_ref(), &token))
                .map_err(to_py_err)?
        }
        "native" => {
            let mut solver =
                lp_ip_craft_native::NativeSolver::new(native_settings(backend_options)?);
            py.detach(|| {
                #[cfg(feature = "simplex-ab")]
                if let Ok(mode) = std::env::var("LPIP_SIMPLEX_AB") {
                    let factory = match mode.as_str() {
                        "native" => None,
                        "highs-rust" => Some(
                            lp_ip_craft_highs::simplex_ab::factory
                                as lp_ip_craft_native::simplex_ab::Factory,
                        ),
                        _ => return Err(Error::Backend("unknown LPIP_SIMPLEX_AB value".into())),
                    };
                    return lp_ip_craft_native::simplex_ab::solve(
                        &mut solver,
                        inner,
                        &options,
                        start.as_ref(),
                        &token,
                        factory,
                    );
                }
                solver.solve(inner, &options, start.as_ref(), &token)
            })
            .map_err(to_py_err)?
        }
        _ => {
            return Err(PyValueError::new_err(format!(
                "unknown backend {backend:?}; expected \"dummy\" or \"native\""
            )));
        }
    };

    result_dict(py, inner.sense(), r)
}

fn result_dict(
    py: Python<'_>,
    sense: Sense,
    r: lp_ip_craft::SolveResult,
) -> PyResult<Bound<'_, PyDict>> {
    let out = PyDict::new(py);
    out.set_item("status", r.status.as_str())?;
    out.set_item("message", &r.message)?;
    out.set_item("candidate", &r.candidate)?;
    out.set_item("best_bound", r.best_bound)?;
    out.set_item("nodes", r.nodes)?;
    out.set_item("iterations", r.iterations)?;
    out.set_item("backend", report_dict(py, &r.backend)?)?;
    match r.gap(sense).map_err(to_py_err)? {
        Some(gap) => {
            let d = PyDict::new(py);
            d.set_item("absolute", gap.absolute)?;
            d.set_item("relative", gap.relative)?;
            out.set_item("gap", d)?;
        }
        None => out.set_item("gap", py.None())?,
    }
    match r.duals {
        Some(duals) => {
            let d = PyDict::new(py);
            d.set_item("row_duals", duals.row_duals)?;
            d.set_item("reduced_costs", duals.reduced_costs)?;
            out.set_item("duals", d)?;
        }
        None => out.set_item("duals", py.None())?,
    }
    match r.evaluation {
        Some(e) => out.set_item("evaluation", evaluation_dict(py, e)?)?,
        None => out.set_item("evaluation", py.None())?,
    }
    Ok(out)
}

/// Ordered independent solves; no Python callbacks or model copies in workers.
#[pyfunction]
#[allow(clippy::too_many_arguments)]
fn solve_batch_native<'py>(
    py: Python<'py>,
    models: Vec<Py<PyModel>>,
    workers: usize,
    feasibility_tolerance: f64,
    integrality_tolerance: f64,
    threads: i64,
    cancellation: &Bound<'py, Cancellation>,
    backend_options: Option<&Bound<'py, PyDict>>,
) -> PyResult<Vec<Py<PyAny>>> {
    let options = options(feasibility_tolerance, integrality_tolerance, threads)?;
    let solver = lp_ip_craft_native::NativeSolver::new(native_settings(backend_options)?);
    let refs: Vec<&Model> = models.iter().map(|m| &m.bind(py).get().inner).collect();
    let token = cancellation.get().inner.clone();
    let results = py
        .detach(|| solver.solve_batch(&refs, &options, workers, &token))
        .map_err(to_py_err)?;
    // A per-job error is an exception value, so successful jobs remain usable.
    results
        .into_iter()
        .zip(&refs)
        .map(|(r, m)| match r {
            Ok(r) => Ok(result_dict(py, m.sense(), r)?.into_any().unbind()),
            Err(e) => Ok(to_py_err(e).into_value(py).into_any()),
        })
        .collect()
}

/// Independent evaluation of a point. Use `lp_ip_craft.evaluate` instead.
#[pyfunction]
#[pyo3(signature = (model, x, feasibility_tolerance, integrality_tolerance))]
fn evaluate<'py>(
    py: Python<'py>,
    model: &Bound<'py, PyModel>,
    x: &Bound<'py, PyAny>,
    feasibility_tolerance: f64,
    integrality_tolerance: f64,
) -> PyResult<Bound<'py, PyDict>> {
    let x = floats(x, "x")?;
    let tolerances = Tolerances {
        feasibility: feasibility_tolerance,
        integrality: integrality_tolerance,
    };
    let inner: &Model = &model.get().inner;
    let e = py
        .detach(|| evaluate_point(inner, &x, &tolerances))
        .map_err(to_py_err)?;
    evaluation_dict(py, e)
}

/// Independent LP residuals. Use `lp_ip_craft.lp_residuals` instead.
#[pyfunction]
fn lp_residuals<'py>(
    py: Python<'py>,
    model: &Bound<'py, PyModel>,
    x: &Bound<'py, PyAny>,
    row_duals: &Bound<'py, PyAny>,
    reduced_costs: &Bound<'py, PyAny>,
) -> PyResult<Bound<'py, PyDict>> {
    let x = floats(x, "x")?;
    let duals = Duals {
        row_duals: floats(row_duals, "row_duals")?,
        reduced_costs: floats(reduced_costs, "reduced_costs")?,
    };
    let inner: &Model = &model.get().inner;
    let r = py
        .detach(|| check::lp_residuals(inner, &x, &duals))
        .map_err(to_py_err)?;
    lp_residuals_dict(py, r)
}

fn lp_residuals_dict(py: Python<'_>, r: check::LpResiduals) -> PyResult<Bound<'_, PyDict>> {
    let out = PyDict::new(py);
    out.set_item("primal", r.primal)?;
    out.set_item("stationarity", r.stationarity)?;
    out.set_item("complementarity", r.complementarity)?;
    out.set_item("dual_sign", r.dual_sign)?;
    out.set_item("duality_gap", r.duality_gap)?;
    Ok(out)
}

/// Independent outward-rounded dual bound. Use `lp_ip_craft.safe_dual_bound`.
#[pyfunction]
fn safe_dual_bound<'py>(
    py: Python<'py>,
    model: &Bound<'py, PyModel>,
    row_duals: &Bound<'py, PyAny>,
) -> PyResult<Bound<'py, PyDict>> {
    let row_duals = floats(row_duals, "row_duals")?;
    let inner: &Model = &model.get().inner;
    let result = py
        .detach(|| lp_ip_craft::safe_dual_bound(inner, &row_duals))
        .map_err(to_py_err)?;
    let out = PyDict::new(py);
    out.set_item("bound", result.bound)?;
    out.set_item("status", result.status.as_str())?;
    out.set_item("index", result.index)?;
    Ok(out)
}

#[pymodule]
fn _native(m: &Bound<'_, PyModule>) -> PyResult<()> {
    let py = m.py();
    m.add_class::<PyModel>()?;
    m.add_class::<Cancellation>()?;
    m.add("EvaluationError", py.get_type::<EvaluationError>())?;
    m.add("BackendError", py.get_type::<BackendError>())?;
    m.add_function(wrap_pyfunction!(backends, m)?)?;
    m.add_function(wrap_pyfunction!(solve_native, m)?)?;
    m.add_function(wrap_pyfunction!(solve_batch_native, m)?)?;
    m.add_function(wrap_pyfunction!(evaluate, m)?)?;
    m.add_function(wrap_pyfunction!(lp_residuals, m)?)?;
    m.add_function(wrap_pyfunction!(safe_dual_bound, m)?)?;
    m.add_function(wrap_pyfunction!(rcpsp::solve_rcpsp, m)?)?;
    session::register(m)?;
    partition::register(m)?;
    kernels::register(m)?;
    perishable::register(m)?;
    Ok(())
}
