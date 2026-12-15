use crate::{
    Cancellation, PyModel, floats, indices, lp_residuals_dict, native_settings, options,
    reject_text, result_dict, to_py_err,
};
use lp_ip_craft::Sense;
use lp_ip_craft_native::session::{
    SessionColumn, SessionEdit, SessionLimits, SessionResult, SessionRow, SessionStats,
    solve_streams,
};
use pyo3::exceptions::PyValueError;
use pyo3::prelude::*;
use pyo3::types::{PyDict, PyTuple};

lp_ip_craft_native::select_lp_session_binding! {
    sendable {
        mod retained;
        use retained::PyLpSession;
    }
    thread_affine {
        #[pyclass(module = "lp_ip_craft._native", name = "LpSessionNative", frozen)]
        struct PyLpSession;

        #[pymethods]
        impl PyLpSession {
            #[new]
            fn new(
                _model: &Bound<'_, PyModel>,
                _feasibility_tolerance: f64,
                _integrality_tolerance: f64,
                _threads: i64,
                _settings: Option<&Bound<'_, PyDict>>,
            ) -> PyResult<Self> {
                Err(pyo3::exceptions::PyNotImplementedError::new_err(
                    "persistent LP handles are unavailable in the development simplex A/B build",
                ))
            }
        }
    }
}

fn parse_column(column: &Bound<'_, PyTuple>) -> PyResult<SessionColumn> {
    if column.len() != 5 {
        return Err(PyValueError::new_err("invalid session column"));
    }
    Ok(SessionColumn {
        id: column.get_item(0)?.extract()?,
        rows: indices(&column.get_item(1)?, "column rows")?,
        values: floats(&column.get_item(2)?, "column values")?,
        cost: column.get_item(3)?.extract()?,
        upper: column.get_item(4)?.extract()?,
    })
}

fn parse_edits(edits: &Bound<'_, PyAny>) -> PyResult<Vec<SessionEdit>> {
    reject_text(edits, "edits")?;
    edits
        .try_iter()?
        .map(|edit| {
            let edit = edit?.cast_into::<PyTuple>()?;
            let op = edit.get_item(0)?;
            Ok(match (op.extract::<&str>()?, edit.len()) {
                ("row_bounds", 4) => SessionEdit::RowBounds {
                    row: edit.get_item(1)?.extract()?,
                    lower: edit.get_item(2)?.extract()?,
                    upper: edit.get_item(3)?.extract()?,
                },
                ("variable_bounds", 4) => SessionEdit::VariableBounds {
                    id: edit.get_item(1)?.extract()?,
                    lower: edit.get_item(2)?.extract()?,
                    upper: edit.get_item(3)?.extract()?,
                },
                ("objective", 3) => SessionEdit::Objective {
                    id: edit.get_item(1)?.extract()?,
                    cost: edit.get_item(2)?.extract()?,
                },
                ("objective_offset", 2) => {
                    SessionEdit::ObjectiveOffset(edit.get_item(1)?.extract()?)
                }
                ("append", 2) => SessionEdit::Append(
                    edit.get_item(1)?
                        .try_iter()?
                        .map(|column| parse_column(&column?.cast_into::<PyTuple>()?))
                        .collect::<PyResult<_>>()?,
                ),
                ("disable", 2) => SessionEdit::Disable(edit.get_item(1)?.extract()?),
                ("append_rows", 2) => SessionEdit::AppendRows(
                    edit.get_item(1)?
                        .try_iter()?
                        .map(|row| {
                            let row = row?.cast_into::<PyTuple>()?;
                            Ok(SessionRow {
                                id: row.get_item(0)?.extract()?,
                                columns: row.get_item(1)?.extract()?,
                                values: floats(&row.get_item(2)?, "row values")?,
                                lower: row.get_item(3)?.extract()?,
                                upper: row.get_item(4)?.extract()?,
                            })
                        })
                        .collect::<PyResult<_>>()?,
                ),
                ("disable_row", 2) => SessionEdit::DisableRow(edit.get_item(1)?.extract()?),
                _ => return Err(PyValueError::new_err("invalid session edit")),
            })
        })
        .collect()
}

fn session_limits(
    (time_limit_seconds, iteration_limit): (Option<f64>, Option<u64>),
) -> SessionLimits {
    SessionLimits {
        time_limit_seconds,
        iteration_limit,
    }
}

fn stats_dict(py: Python<'_>, stats: SessionStats) -> PyResult<Bound<'_, PyDict>> {
    let out = PyDict::new(py);
    out.set_item("solves", stats.solves)?;
    out.set_item("rebuilds", stats.rebuilds)?;
    out.set_item("refactors", stats.refactors)?;
    out.set_item("pivots", stats.pivots)?;
    out.set_item("warm_pivots", stats.warm_pivots)?;
    out.set_item("recoveries", stats.recoveries)?;
    out.set_item("factor_reuses", stats.factor_reuses)?;
    Ok(out)
}

fn session_result_dict(
    py: Python<'_>,
    sense: Sense,
    result: SessionResult,
) -> PyResult<Bound<'_, PyDict>> {
    let out = PyDict::new(py);
    out.set_item("revision", result.revision)?;
    out.set_item("result", result_dict(py, sense, result.result)?)?;
    out.set_item("reuse", result.reuse.as_str())?;
    out.set_item("stats", stats_dict(py, result.stats)?)?;
    match result.residuals {
        Some(residuals) => out.set_item("residuals", lp_residuals_dict(py, residuals)?)?,
        None => out.set_item("residuals", py.None())?,
    }
    out.set_item("dual_ray", result.dual_ray)?;
    out.set_item("farkas_margin", result.farkas_margin)?;
    out.set_item("primal_ray", result.primal_ray)?;
    Ok(out)
}

#[pyfunction]
#[allow(clippy::too_many_arguments)]
fn solve_session_streams_native<'py>(
    py: Python<'py>,
    model: &Bound<'py, PyModel>,
    streams: &Bound<'py, PyAny>,
    workers: usize,
    limits: (Option<f64>, Option<u64>),
    feasibility_tolerance: f64,
    integrality_tolerance: f64,
    threads: i64,
    cancellation: &Bound<'py, Cancellation>,
    settings: Option<&Bound<'py, PyDict>>,
) -> PyResult<Vec<Vec<Py<PyAny>>>> {
    let streams: Vec<Vec<Vec<SessionEdit>>> = streams
        .try_iter()?
        .map(|stream| {
            stream?
                .try_iter()?
                .map(|edits| parse_edits(&edits?))
                .collect::<PyResult<_>>()
        })
        .collect::<PyResult<_>>()?;
    let options = options(feasibility_tolerance, integrality_tolerance, threads)?;
    let settings = native_settings(settings)?;
    let limits = session_limits(limits);
    let cancel = &cancellation.get().inner;
    let model = &model.get().inner;
    let results = py
        .detach(|| {
            solve_streams(
                model, &options, &settings, &streams, workers, &limits, cancel,
            )
        })
        .map_err(to_py_err)?;
    let sense = model.sense();
    results
        .into_iter()
        .map(|stream| {
            stream
                .into_iter()
                .map(|result| match result {
                    Ok(result) => Ok(session_result_dict(py, sense, result)?.into_any().unbind()),
                    Err(err) => Ok(to_py_err(err).into_value(py).into_any()),
                })
                .collect()
        })
        .collect()
}

pub(super) fn register(module: &Bound<'_, PyModule>) -> PyResult<()> {
    module.add_class::<PyLpSession>()?;
    module.add_function(wrap_pyfunction!(solve_session_streams_native, module)?)?;
    Ok(())
}
