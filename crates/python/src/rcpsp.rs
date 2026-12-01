use crate::{PyDict, to_py_err};
use lp_ip_craft::CancellationToken;
use lp_ip_craft_native::rcpsp::{Branching, Options, Project, Propagation, ScheduleHeuristic};
use pyo3::exceptions::PyValueError;
use pyo3::prelude::*;

#[pyfunction]
#[pyo3(signature = (durations, demands, capacities, arcs, *, start=None, time_limit_seconds=None,
                    node_limit=100_000, trials=256, heuristic="justify", propagation="energetic",
                    branching="conflict", descending=false, seed=0, disjunctive_pairs=true, unary_edges=false))]
#[allow(clippy::too_many_arguments)]
pub(crate) fn solve_rcpsp<'py>(
    py: Python<'py>,
    durations: Vec<usize>,
    demands: Vec<Vec<u32>>,
    capacities: Vec<u32>,
    arcs: Vec<(usize, usize)>,
    start: Option<Vec<usize>>,
    time_limit_seconds: Option<f64>,
    node_limit: u64,
    trials: usize,
    heuristic: &str,
    propagation: &str,
    branching: &str,
    descending: bool,
    seed: u64,
    disjunctive_pairs: bool,
    unary_edges: bool,
) -> PyResult<Bound<'py, PyDict>> {
    let heuristic = match heuristic {
        "index" => ScheduleHeuristic::Index,
        "portfolio" => ScheduleHeuristic::Portfolio,
        "justify" => ScheduleHeuristic::Justify,
        "local" => ScheduleHeuristic::Local,
        _ => return Err(PyValueError::new_err("unknown RCPSP heuristic")),
    };
    let propagation = match propagation {
        "precedence" => Propagation::Precedence,
        "timetable" => Propagation::Timetable,
        "energetic" => Propagation::Energetic,
        "energy_filter" => Propagation::EnergyFilter,
        _ => return Err(PyValueError::new_err("unknown RCPSP propagation")),
    };
    let branching = match branching {
        "bisect" => Branching::Bisect,
        "earliest" => Branching::Earliest,
        "conflict" => Branching::Conflict,
        _ => return Err(PyValueError::new_err("unknown RCPSP branching")),
    };
    let options = Options {
        heuristic,
        propagation,
        branching,
        descending,
        time_limit_seconds,
        node_limit,
        trials,
        seed,
        disjunctive_pairs,
        unary_edges,
    };
    let answer = py
        .detach(move || {
            let project = Project::new(durations, demands, capacities, &arcs)?;
            project.solve(&options, start.as_deref(), &CancellationToken::default())
        })
        .map_err(to_py_err)?;
    let result = PyDict::new(py);
    result.set_item("status", answer.status.as_str())?;
    result.set_item("starts", answer.starts)?;
    result.set_item("makespan", answer.makespan)?;
    result.set_item("lower_bound", answer.lower_bound)?;
    result.set_item("critical_path", answer.critical_path)?;
    result.set_item("critical_path_length", answer.critical_path_length)?;
    result.set_item("workload_bound", answer.workload_bound)?;
    result.set_item("trials", answer.trials)?;
    result.set_item("nodes", answer.nodes)?;
    result.set_item("infeasible_deadlines", answer.infeasible_deadlines)?;
    result.set_item("timetable_failures", answer.timetable_failures)?;
    result.set_item("energetic_failures", answer.energetic_failures)?;
    Ok(result)
}
