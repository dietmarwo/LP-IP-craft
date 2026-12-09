//! Serial benchmark seam. The normal build has no external LP engine.
use crate::{NativeSolver, WorkLimits};
use lp_ip_craft::{
    CancellationToken, Error, Model, Options, Result, SolveResult, Status, WarmStart,
};
use std::cell::RefCell;
use std::time::Instant;

pub struct Matrix {
    pub cols: usize,
    pub rows: usize,
    pub starts: Vec<usize>,
    pub indices: Vec<usize>,
    pub values: Vec<f64>,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Side {
    Lower,
    Basic,
    Upper,
    Zero,
}

pub struct Request {
    pub lower: Vec<f64>,
    pub upper: Vec<f64>,
    pub costs: Vec<f64>,
    pub basis: Vec<Side>,
    pub seconds: Option<f64>,
    pub iterations: u64,
    pub primal_tolerance: f64,
    pub dual_tolerance: f64,
    pub unweighted: bool,
}

pub struct Answer {
    pub status: Status,
    pub iterations: u64,
    pub basic: Vec<usize>,
    pub basis: Vec<Side>,
    pub values: Vec<f64>,
    pub reduced_costs: Vec<f64>,
    pub row_duals: Vec<f64>,
    pub dual_ray: Option<Vec<f64>>,
    pub primal_ray: Option<Vec<f64>>,
    pub reused: bool,
}

/// Created and used on the serial comparison thread.
pub trait Engine {
    fn solve(&mut self, request: Request, cancel: &CancellationToken) -> Result<Answer>;
    fn tableau_row(&mut self, row: usize, weights: &mut [f64]) -> bool;
}

pub type Factory = fn(Matrix) -> Result<Box<dyn Engine>>;

#[derive(Clone, Copy, Default)]
struct Work {
    calls: u64,
    pivots: u64,
    seconds: f64,
}

#[derive(Default)]
struct Run {
    factory: Option<Factory>,
    all: Work,
    warm_nodes: Work,
    reference_calls: u64,
    reference_reuses: u64,
    matrix_loads: u64,
}

thread_local! {
    static RUN: RefCell<Option<Run>> = const { RefCell::new(None) };
}

struct Clear;
impl Drop for Clear {
    fn drop(&mut self) {
        RUN.with(|slot| slot.borrow_mut().take());
    }
}

/// Run the ordinary Rust driver. The caller supplies a serial comparison LP
/// backend, or selects the native control with `None`.
pub fn solve(
    solver: &mut NativeSolver,
    model: &Model,
    options: &Options,
    start: Option<&WarmStart>,
    cancel: &CancellationToken,
    factory: Option<Factory>,
) -> Result<SolveResult> {
    if options.threads != 1
        || solver.settings.tree_threads != 1
        || solver.settings.component_threads != 1
        || solver.settings.decompose
        || solver.settings.dual_cutoff_interval != 0
    {
        return Err(Error::Unsupported(
            "Simplex A/B requires serial search, no decomposition, and full LP solves".into(),
        ));
    }
    RUN.with(|slot| {
        let mut slot = slot.borrow_mut();
        if slot.is_some() {
            return Err(Error::Backend("nested simplex A/B session".into()));
        }
        *slot = Some(Run {
            factory,
            ..Run::default()
        });
        Ok(())
    })?;
    let _clear = Clear;
    let limits = WorkLimits {
        pivots: solver.settings.iteration_limit.unwrap_or(u64::MAX),
        ..WorkLimits::default()
    };
    let (mut result, work) =
        solver.solve_with_work_limits(model, options, start, cancel, limits)?;
    RUN.with(|slot| {
        let slot = slot.borrow();
        let run = slot.as_ref().unwrap();
        let options = &mut result.backend.effective_options;
        options.push((
            "diagnostics.simplex_ab.engine".into(),
            if factory.is_some() {
                "highs-rust"
            } else {
                "native"
            }
            .into(),
        ));
        for (prefix, work) in [("all", run.all), ("warm_nodes", run.warm_nodes)] {
            for (suffix, value) in [
                ("calls", work.calls.to_string()),
                ("pivots", work.pivots.to_string()),
                ("seconds", work.seconds.to_string()),
            ] {
                options.push((format!("diagnostics.simplex_ab.{prefix}.{suffix}"), value));
            }
        }
        for (key, value) in [
            ("reference_calls", run.reference_calls),
            ("reference_reuses", run.reference_reuses),
            ("matrix_loads", run.matrix_loads),
            ("shared_pivots", work.consumed.pivots),
        ] {
            options.push((format!("diagnostics.simplex_ab.{key}"), value.to_string()));
        }
    });
    Ok(result)
}

pub(crate) fn factory() -> Option<Factory> {
    RUN.with(|slot| slot.borrow().as_ref()?.factory)
}

pub(crate) fn active() -> bool {
    RUN.with(|slot| slot.borrow().is_some())
}

pub(crate) fn record(start: Instant, pivots: u64, warm_node: bool) {
    RUN.with(|slot| {
        if let Some(run) = slot.borrow_mut().as_mut() {
            let work = if warm_node {
                &mut run.warm_nodes
            } else {
                &mut run.all
            };
            work.calls += 1;
            work.pivots += pivots;
            work.seconds += start.elapsed().as_secs_f64();
        }
    });
}

pub(crate) fn loaded() {
    RUN.with(|slot| {
        if let Some(run) = slot.borrow_mut().as_mut() {
            run.matrix_loads += 1;
        }
    });
}

pub(crate) fn reference(reused: bool) {
    RUN.with(|slot| {
        if let Some(run) = slot.borrow_mut().as_mut() {
            run.reference_calls += 1;
            run.reference_reuses += u64::from(reused);
        }
    });
}
