use super::{parse_edits, session_limits, session_result_dict, stats_dict};
use crate::{Cancellation, PyModel, native_settings, options, to_py_err};
use lp_ip_craft_native::session::LpSession;
use pyo3::exceptions::PyRuntimeError;
use pyo3::prelude::*;
use pyo3::types::PyDict;
use std::sync::{Mutex, MutexGuard, TryLockError};

#[pyclass(module = "lp_ip_craft._native", name = "LpSessionNative", frozen)]
pub(super) struct PyLpSession {
    session: Mutex<Option<LpSession>>,
}

impl PyLpSession {
    fn lock(&self) -> PyResult<MutexGuard<'_, Option<LpSession>>> {
        self.session.try_lock().map_err(|err| match err {
            TryLockError::WouldBlock => PyRuntimeError::new_err("LP session is busy"),
            TryLockError::Poisoned(_) => PyRuntimeError::new_err("LP session state is unavailable"),
        })
    }

    fn with_session<T>(&self, f: impl FnOnce(&mut LpSession) -> PyResult<T>) -> PyResult<T> {
        let mut lock = self.lock()?;
        let session = lock
            .as_mut()
            .ok_or_else(|| PyRuntimeError::new_err("LP session is closed"))?;
        f(session)
    }
}

#[pymethods]
impl PyLpSession {
    #[new]
    fn new(
        py: Python<'_>,
        model: &Bound<'_, PyModel>,
        feasibility_tolerance: f64,
        integrality_tolerance: f64,
        threads: i64,
        settings: Option<&Bound<'_, PyDict>>,
    ) -> PyResult<Self> {
        let options = options(feasibility_tolerance, integrality_tolerance, threads)?;
        let settings = native_settings(settings)?;
        let model = model.get().inner.clone();
        let session = py
            .detach(|| LpSession::new(model, options, settings))
            .map_err(to_py_err)?;
        Ok(Self {
            session: Mutex::new(Some(session)),
        })
    }

    #[getter]
    fn closed(&self) -> PyResult<bool> {
        Ok(self.lock()?.is_none())
    }

    #[getter]
    fn revision(&self) -> PyResult<u64> {
        self.with_session(|session| Ok(session.revision()))
    }

    #[getter]
    fn column_ids(&self) -> PyResult<Vec<u64>> {
        self.with_session(|session| Ok(session.column_ids().to_vec()))
    }

    #[getter]
    fn row_ids(&self) -> PyResult<Vec<u64>> {
        self.with_session(|session| Ok(session.row_ids().to_vec()))
    }

    #[getter]
    fn model(&self) -> PyResult<PyModel> {
        self.with_session(|session| {
            Ok(PyModel {
                inner: session.model().clone(),
            })
        })
    }

    fn close(&self, py: Python<'_>) -> PyResult<()> {
        py.detach(|| {
            let mut lock = self.lock()?;
            drop(lock.take());
            Ok(())
        })
    }

    fn apply(
        &self,
        py: Python<'_>,
        edits: &Bound<'_, PyAny>,
        expected_revision: u64,
    ) -> PyResult<u64> {
        let edits = parse_edits(edits)?;
        py.detach(|| {
            self.with_session(|session| session.apply(&edits, expected_revision).map_err(to_py_err))
        })
    }

    fn solve<'py>(
        &self,
        py: Python<'py>,
        limits: (Option<f64>, Option<u64>),
        cancellation: &Bound<'py, Cancellation>,
    ) -> PyResult<Bound<'py, PyDict>> {
        let limits = session_limits(limits);
        let cancel = &cancellation.get().inner;
        let (sense, result) = py.detach(|| {
            self.with_session(|session| {
                let sense = session.model().sense();
                let result = session.solve(&limits, cancel).map_err(to_py_err)?;
                Ok((sense, result))
            })
        })?;
        session_result_dict(py, sense, result)
    }

    fn stats<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyDict>> {
        let stats = self.with_session(|session| Ok(session.stats()))?;
        stats_dict(py, stats)
    }

    fn reset(&self, py: Python<'_>) -> PyResult<()> {
        py.detach(|| {
            self.with_session(|session| {
                session.reset();
                Ok(())
            })
        })
    }

    fn compact<'py>(
        &self,
        py: Python<'py>,
        expected_revision: u64,
    ) -> PyResult<Bound<'py, PyDict>> {
        let result = py.detach(|| {
            self.with_session(|session| session.compact(expected_revision).map_err(to_py_err))
        })?;
        let out = PyDict::new(py);
        out.set_item("revision", result.revision)?;
        out.set_item("old_to_new", result.old_to_new)?;
        out.set_item("row_old_to_new", result.row_old_to_new)?;
        Ok(out)
    }
}
