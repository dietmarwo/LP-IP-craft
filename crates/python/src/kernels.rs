//! Bindings for the selection and assignment kernels.
use crate::{Cancellation, floats, indices, reject_text};
use lp_ip_craft_native::assignment::{
    AssignmentData, AssignmentLimits, AssignmentMode, AssignmentModel, AssignmentResult,
    solve_assignment_with_mode,
};
use lp_ip_craft_native::selection::{
    CliqueMode, SelectionData, SelectionLimits, SelectionModel, SelectionResult, solve_selection,
};
use pyo3::exceptions::PyValueError;
use pyo3::prelude::*;
use pyo3::types::PyDict;
use std::sync::Arc;

fn ids(obj: &Bound<'_, PyAny>, what: &str) -> PyResult<Vec<u64>> {
    reject_text(obj, what)?;
    obj.try_iter()?
        .enumerate()
        .map(|(i, item)| {
            item.and_then(|v| v.extract::<u64>())
                .map_err(|err| PyValueError::new_err(format!("{what}: entry {i}: {err}")))
        })
        .collect()
}

fn pairs(u: &Bound<'_, PyAny>, v: &Bound<'_, PyAny>, what: &str) -> PyResult<Vec<(usize, usize)>> {
    let u = indices(u, what)?;
    let v = indices(v, what)?;
    if u.len() != v.len() {
        return Err(PyValueError::new_err(format!(
            "{what}: endpoint arrays differ in length"
        )));
    }
    Ok(u.into_iter().zip(v).collect())
}

fn triples(
    u: &Bound<'_, PyAny>,
    v: &Bound<'_, PyAny>,
    w: &Bound<'_, PyAny>,
    what: &str,
) -> PyResult<Vec<(usize, usize, f64)>> {
    let pairs = pairs(u, v, what)?;
    let w = floats(w, what)?;
    if pairs.len() != w.len() {
        return Err(PyValueError::new_err(format!(
            "{what}: weights differ in length"
        )));
    }
    Ok(pairs
        .into_iter()
        .zip(w)
        .map(|((i, j), q)| (i, j, q))
        .collect())
}

#[pyclass(frozen, module = "lp_ip_craft", name = "_SelectionModel")]
struct PySelectionModel {
    inner: Arc<SelectionModel>,
}

#[pymethods]
impl PySelectionModel {
    #[getter]
    fn variables(&self) -> usize {
        self.inner.n()
    }

    #[getter]
    fn rows(&self) -> usize {
        self.inner.m()
    }

    #[getter]
    fn integral(&self) -> bool {
        self.inner.is_integral()
    }

    #[getter]
    fn clique(&self) -> bool {
        self.inner.is_clique()
    }

    /// Check selected IDs; returns the objective or raises ValueError.
    fn check(&self, selected: &Bound<'_, PyAny>) -> PyResult<f64> {
        let selected = ids(selected, "selected")?;
        let position: std::collections::HashMap<u64, usize> = self
            .inner
            .ids()
            .iter()
            .enumerate()
            .map(|(j, &id)| (id, j))
            .collect();
        let mut x = vec![false; self.inner.n()];
        for id in selected {
            let j = *position
                .get(&id)
                .ok_or_else(|| PyValueError::new_err(format!("unknown ID {id}")))?;
            if x[j] {
                return Err(PyValueError::new_err(format!("repeated ID {id}")));
            }
            x[j] = true;
        }
        self.inner.check(&x).map_err(PyValueError::new_err)
    }
}

#[pyfunction]
#[pyo3(signature = (model_id, maximize, ids_, costs, row_ptr, row_index, row_value, row_lower, row_upper, conflict_u, conflict_v, clique, quad_i, quad_j, quad_q, fixed, clique_mode="bitset"))]
#[allow(clippy::too_many_arguments)]
fn selection_model_native(
    py: Python<'_>,
    model_id: String,
    maximize: bool,
    ids_: &Bound<'_, PyAny>,
    costs: &Bound<'_, PyAny>,
    row_ptr: &Bound<'_, PyAny>,
    row_index: &Bound<'_, PyAny>,
    row_value: &Bound<'_, PyAny>,
    row_lower: &Bound<'_, PyAny>,
    row_upper: &Bound<'_, PyAny>,
    conflict_u: &Bound<'_, PyAny>,
    conflict_v: &Bound<'_, PyAny>,
    clique: bool,
    quad_i: &Bound<'_, PyAny>,
    quad_j: &Bound<'_, PyAny>,
    quad_q: &Bound<'_, PyAny>,
    fixed: &Bound<'_, PyAny>,
    clique_mode: &str,
) -> PyResult<PySelectionModel> {
    let fixed: Vec<i64> = fixed
        .try_iter()?
        .map(|item| item.and_then(|v| v.extract::<i64>()))
        .collect::<PyResult<_>>()?;
    let fixed = fixed
        .into_iter()
        .map(|v| match v {
            -1 => Ok(None),
            0 => Ok(Some(false)),
            1 => Ok(Some(true)),
            _ => Err(PyValueError::new_err("fixed entries must be None, 0 or 1")),
        })
        .collect::<PyResult<Vec<_>>>()?;
    let data = SelectionData {
        model_id,
        maximize,
        ids: ids(ids_, "ids")?,
        costs: floats(costs, "costs")?,
        row_ptr: indices(row_ptr, "row_ptr")?,
        row_index: indices(row_index, "row_index")?,
        row_value: floats(row_value, "row_value")?,
        row_lower: floats(row_lower, "row_lower")?,
        row_upper: floats(row_upper, "row_upper")?,
        conflicts: pairs(conflict_u, conflict_v, "conflicts")?,
        clique,
        quadratic: triples(quad_i, quad_j, quad_q, "quadratic")?,
        fixed,
    };
    let mode = match clique_mode {
        "bitset" => CliqueMode::Bitset,
        "sparse" => CliqueMode::Sparse,
        _ => return Err(PyValueError::new_err("unknown clique mode")),
    };
    let model = py
        .detach(|| SelectionModel::new_with_clique_mode(data, mode))
        .map_err(|err| PyValueError::new_err(err.to_string()))?;
    Ok(PySelectionModel {
        inner: Arc::new(model),
    })
}

#[pyfunction]
#[pyo3(signature = (model, start, seed, time_limit_seconds, max_work, trace_limit, exact_repair_size, clique_exact, cancel=None))]
#[allow(clippy::too_many_arguments)]
fn solve_selection_native<'py>(
    py: Python<'py>,
    model: &Bound<'py, PySelectionModel>,
    start: Option<&Bound<'py, PyAny>>,
    seed: u64,
    time_limit_seconds: Option<f64>,
    max_work: u64,
    trace_limit: usize,
    exact_repair_size: usize,
    clique_exact: bool,
    cancel: Option<&Bound<'py, Cancellation>>,
) -> PyResult<Bound<'py, PyDict>> {
    let model = Arc::clone(&model.get().inner);
    let start = start.map(|s| ids(s, "start")).transpose()?;
    let mut limits = SelectionLimits {
        time_limit_seconds,
        max_work,
        trace_limit,
        exact_repair_size,
        clique_exact,
        ..SelectionLimits::default()
    };
    if let Some(cancel) = cancel {
        limits.cancellation = cancel.get().inner.clone();
    }
    let result = py
        .detach(|| solve_selection(&model, start.as_deref(), &limits, seed))
        .map_err(|err| PyValueError::new_err(err.to_string()))?;
    selection_dict(py, result)
}

fn selection_dict(py: Python<'_>, r: SelectionResult) -> PyResult<Bound<'_, PyDict>> {
    let out = PyDict::new(py);
    out.set_item("model_id", r.model_id)?;
    out.set_item("selected_ids", r.selected_ids)?;
    out.set_item("objective", r.objective)?;
    out.set_item("bound", r.bound)?;
    out.set_item("first_solution_seconds", r.first_solution_seconds)?;
    out.set_item("elapsed_seconds", r.elapsed_seconds)?;
    out.set_item("stop_reason", r.stop_reason.as_str())?;
    let trace = r
        .trace
        .into_iter()
        .map(|e| (e.source, e.objective, e.work, e.elapsed_seconds))
        .collect::<Vec<_>>();
    out.set_item("trace", trace)?;
    let d = r.diagnostics;
    let diagnostics = PyDict::new(py);
    diagnostics.set_item("work", d.work)?;
    diagnostics.set_item("iterations", d.iterations)?;
    diagnostics.set_item("feasibility_steps", d.feasibility_steps)?;
    diagnostics.set_item("weight_increases", d.weight_increases)?;
    diagnostics.set_item("perturbations", d.perturbations)?;
    diagnostics.set_item("exact_repairs", d.exact_repairs)?;
    diagnostics.set_item("exact_repair_improvements", d.exact_repair_improvements)?;
    diagnostics.set_item("clique_nodes", d.clique_nodes)?;
    diagnostics.set_item("resyncs", d.resyncs)?;
    diagnostics.set_item("drift_corrections", d.drift_corrections)?;
    diagnostics.set_item("checked_candidates", d.checked_candidates)?;
    diagnostics.set_item("rejected_candidates", d.rejected_candidates)?;
    diagnostics.set_item("start_evaluated", d.start_evaluated)?;
    diagnostics.set_item("start_feasible", d.start_feasible)?;
    diagnostics.set_item("start_violation", d.start_violation)?;
    out.set_item("diagnostics", diagnostics)?;
    Ok(out)
}

#[pyclass(frozen, module = "lp_ip_craft", name = "_AssignmentModel")]
struct PyAssignmentModel {
    inner: Arc<AssignmentModel>,
}

#[pymethods]
impl PyAssignmentModel {
    #[getter]
    fn items(&self) -> usize {
        self.inner.items()
    }

    #[getter]
    fn bins(&self) -> usize {
        self.inner.bins()
    }

    #[getter]
    fn integral(&self) -> bool {
        self.inner.is_integral()
    }
}

#[derive(FromPyObject)]
struct AssignmentFields<'py> {
    model_id: String,
    maximize: bool,
    item_ids: Bound<'py, PyAny>,
    bin_ids: Bound<'py, PyAny>,
    item_ptr: Bound<'py, PyAny>,
    pair_bin: Bound<'py, PyAny>,
    pair_cost: Bound<'py, PyAny>,
    dense_cost: Bound<'py, PyAny>,
    dimensions: usize,
    weights: Bound<'py, PyAny>,
    capacity: Bound<'py, PyAny>,
    min_load: Bound<'py, PyAny>,
    optional: Vec<bool>,
    unassigned_cost: Bound<'py, PyAny>,
    open_cost: Bound<'py, PyAny>,
    min_open: usize,
    max_open: usize,
    conflict_u: Bound<'py, PyAny>,
    conflict_v: Bound<'py, PyAny>,
    classes: Vec<u32>,
    max_classes: Vec<u32>,
    pair_i: Bound<'py, PyAny>,
    pair_j: Bound<'py, PyAny>,
    pair_w: Bound<'py, PyAny>,
    dense_pair_weights: Bound<'py, PyAny>,
    product_a: Bound<'py, PyAny>,
    product_b: Bound<'py, PyAny>,
}

#[pyfunction]
fn assignment_model_native(
    py: Python<'_>,
    fields: AssignmentFields<'_>,
) -> PyResult<PyAssignmentModel> {
    let data = AssignmentData {
        model_id: fields.model_id,
        maximize: fields.maximize,
        item_ids: ids(&fields.item_ids, "item_ids")?,
        bin_ids: ids(&fields.bin_ids, "bin_ids")?,
        item_ptr: indices(&fields.item_ptr, "item_ptr")?,
        pair_bin: indices(&fields.pair_bin, "pair_bin")?,
        pair_cost: floats(&fields.pair_cost, "pair_cost")?,
        dense_cost: floats(&fields.dense_cost, "dense_cost")?,
        dimensions: fields.dimensions,
        weights: floats(&fields.weights, "weights")?,
        capacity: floats(&fields.capacity, "capacity")?,
        min_load: floats(&fields.min_load, "min_load")?,
        optional: fields.optional,
        unassigned_cost: floats(&fields.unassigned_cost, "unassigned_cost")?,
        open_cost: floats(&fields.open_cost, "open_cost")?,
        min_open: fields.min_open,
        max_open: fields.max_open,
        conflicts: pairs(&fields.conflict_u, &fields.conflict_v, "conflicts")?,
        classes: fields.classes,
        max_classes: fields.max_classes,
        pair_weights: triples(
            &fields.pair_i,
            &fields.pair_j,
            &fields.pair_w,
            "pair_weights",
        )?,
        dense_pair_weights: floats(&fields.dense_pair_weights, "dense_pair_weights")?,
        product_a: floats(&fields.product_a, "product_a")?,
        product_b: floats(&fields.product_b, "product_b")?,
    };
    let model = py
        .detach(|| AssignmentModel::new(data))
        .map_err(|err| PyValueError::new_err(err.to_string()))?;
    Ok(PyAssignmentModel {
        inner: Arc::new(model),
    })
}

#[pyfunction]
#[pyo3(signature = (model, start, seed, time_limit_seconds, max_work, trace_limit, cancel=None, mode="auto"))]
#[allow(clippy::too_many_arguments)]
fn solve_assignment_native<'py>(
    py: Python<'py>,
    model: &Bound<'py, PyAssignmentModel>,
    start: Option<Vec<Option<u64>>>,
    seed: u64,
    time_limit_seconds: Option<f64>,
    max_work: u64,
    trace_limit: usize,
    cancel: Option<&Bound<'py, Cancellation>>,
    mode: &str,
) -> PyResult<Bound<'py, PyDict>> {
    let mode = match mode {
        "auto" => AssignmentMode::Auto,
        "colouring_tabu" => AssignmentMode::ColouringTabu,
        "colouring" => AssignmentMode::Colouring,
        _ => return Err(PyValueError::new_err("unknown assignment mode")),
    };
    let model = Arc::clone(&model.get().inner);
    let mut limits = AssignmentLimits {
        time_limit_seconds,
        max_work,
        trace_limit,
        ..AssignmentLimits::default()
    };
    if let Some(cancel) = cancel {
        limits.cancellation = cancel.get().inner.clone();
    }
    let result = py
        .detach(|| solve_assignment_with_mode(&model, start.as_deref(), &limits, seed, mode))
        .map_err(|err| PyValueError::new_err(err.to_string()))?;
    assignment_dict(py, result)
}

#[pyfunction]
fn check_assignment_native(
    model: &Bound<'_, PyAssignmentModel>,
    assignment: Vec<Option<u64>>,
) -> PyResult<f64> {
    let model = &model.get().inner;
    if assignment.len() != model.items() {
        return Err(PyValueError::new_err("assignment needs one entry per item"));
    }
    let bins = model.bin_ids();
    let position: std::collections::HashMap<u64, u32> = bins
        .iter()
        .enumerate()
        .map(|(b, &id)| (id, b as u32))
        .collect();
    let assign = assignment
        .iter()
        .map(|entry| match entry {
            None => Ok(lp_ip_craft_native::assignment::UNASSIGNED),
            Some(id) => position
                .get(id)
                .copied()
                .ok_or_else(|| PyValueError::new_err(format!("unknown bin ID {id}"))),
        })
        .collect::<PyResult<Vec<_>>>()?;
    model.check(&assign).map_err(PyValueError::new_err)
}

fn assignment_dict(py: Python<'_>, r: AssignmentResult) -> PyResult<Bound<'_, PyDict>> {
    let out = PyDict::new(py);
    out.set_item("model_id", r.model_id)?;
    out.set_item("assignment", r.assignment)?;
    out.set_item("objective", r.objective)?;
    out.set_item("first_solution_seconds", r.first_solution_seconds)?;
    out.set_item("elapsed_seconds", r.elapsed_seconds)?;
    out.set_item("stop_reason", r.stop_reason.as_str())?;
    let trace = r
        .trace
        .into_iter()
        .map(|e| (e.source, e.objective, e.work, e.elapsed_seconds))
        .collect::<Vec<_>>();
    out.set_item("trace", trace)?;
    let d = r.diagnostics;
    let diagnostics = PyDict::new(py);
    diagnostics.set_item("work", d.work)?;
    diagnostics.set_item("iterations", d.iterations)?;
    diagnostics.set_item("feasibility_steps", d.feasibility_steps)?;
    diagnostics.set_item("weight_increases", d.weight_increases)?;
    diagnostics.set_item("perturbations", d.perturbations)?;
    diagnostics.set_item("closed_bins", d.closed_bins)?;
    diagnostics.set_item("open_set_swaps", d.open_set_swaps)?;
    diagnostics.set_item("checked_candidates", d.checked_candidates)?;
    diagnostics.set_item("rejected_candidates", d.rejected_candidates)?;
    diagnostics.set_item("resyncs", d.resyncs)?;
    diagnostics.set_item("drift_corrections", d.drift_corrections)?;
    diagnostics.set_item("mode", d.mode)?;
    diagnostics.set_item("lower_bound", d.lower_bound)?;
    diagnostics.set_item("start_evaluated", d.start_evaluated)?;
    diagnostics.set_item("start_feasible", d.start_feasible)?;
    diagnostics.set_item("start_violation", d.start_violation)?;
    out.set_item("diagnostics", diagnostics)?;
    Ok(out)
}

pub(super) fn register(module: &Bound<'_, PyModule>) -> PyResult<()> {
    module.add_class::<PySelectionModel>()?;
    module.add_class::<PyAssignmentModel>()?;
    module.add_function(wrap_pyfunction!(selection_model_native, module)?)?;
    module.add_function(wrap_pyfunction!(solve_selection_native, module)?)?;
    module.add_function(wrap_pyfunction!(assignment_model_native, module)?)?;
    module.add_function(wrap_pyfunction!(solve_assignment_native, module)?)?;
    module.add_function(wrap_pyfunction!(check_assignment_native, module)?)?;
    Ok(())
}
