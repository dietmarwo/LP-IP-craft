use crate::{monotonic_ns, Hooks, SolveResult};
use lp_ip_craft::{
    evaluate, Bounds, CancellationToken, CsrMatrix, LpIpSolver, Model as NativeModel, ModelData,
    Options, Sense, Status, VariableKind, WarmStart,
};
use lp_ip_craft_native::cvrp_trace::{observe, Event};
use lp_ip_craft_native::{NativeOptions, NativeSolver};
use serde_json::json;
use std::cell::RefCell;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread::{self, JoinHandle};
use std::time::Duration;
use structure_primal::{Kind, Model};

const REVISION: &str = "44202415e1b526873069bb57cc5bb3fd3fccc347";
const CHECK_INTERVAL: usize = 256;

struct DispatchBudget<'a> {
    deadline_ns: u64,
    stop: &'a AtomicBool,
}

impl DispatchBudget<'_> {
    fn remaining_ns(&self) -> u64 {
        self.deadline_ns.saturating_sub(monotonic_ns())
    }

    fn check(&self) -> Result<(), Status> {
        if self.stop.load(Ordering::Relaxed) {
            Err(Status::Cancelled)
        } else if self.remaining_ns() == 0 {
            Err(Status::TimeLimit)
        } else {
            Ok(())
        }
    }
}

enum ImportError {
    Stopped(Status),
    Invalid(String),
}

impl From<Status> for ImportError {
    fn from(status: Status) -> Self {
        Self::Stopped(status)
    }
}

fn original_model(model: &Model, budget: &DispatchBudget<'_>) -> Result<NativeModel, ImportError> {
    budget.check()?;
    let rows = model.rows.len();
    let mut pointers = Vec::with_capacity(rows + 1);
    let mut indices = Vec::new();
    let mut values = Vec::new();
    let mut lower = Vec::with_capacity(rows);
    let mut upper = Vec::with_capacity(rows);
    let mut sorted = Vec::new();
    pointers.push(0);

    for (row_index, row) in model.rows.iter().enumerate() {
        budget.check()?;
        let mut ordered = true;
        let mut last = None;
        for chunk in row.terms.chunks(CHECK_INTERVAL) {
            budget.check()?;
            for &(column, _) in chunk {
                ordered &= last.is_none_or(|previous| previous <= column);
                last = Some(column);
            }
        }
        let terms = if ordered {
            row.terms.as_slice()
        } else {
            sorted.clear();
            for chunk in row.terms.chunks(CHECK_INTERVAL) {
                budget.check()?;
                sorted.extend_from_slice(chunk);
            }
            sorted.sort_by_key(|&(column, _)| column);
            sorted.as_slice()
        };

        // Native CSR requires sorted, distinct column indices. Only collapse
        // repeated coefficients when their sum preserves the represented model.
        let row_start = values.len();
        for chunk in terms.chunks(CHECK_INTERVAL) {
            budget.check()?;
            for &(column, coefficient) in chunk {
                if values.len() > row_start && indices.last() == Some(&column) {
                    let previous = values.last_mut().expect("a coefficient is present");
                    *previous = exact_sum(*previous, coefficient).ok_or_else(|| {
                        ImportError::Invalid(format!(
                            "LP-IP-craft cannot represent the repeated coefficients of row {row_index}, column {column} exactly"
                        ))
                    })?;
                } else {
                    indices.push(column);
                    values.push(coefficient);
                }
            }
        }
        pointers.push(values.len());
        lower.push(row.lo);
        upper.push(row.hi);
    }

    let mut kinds = Vec::with_capacity(model.kinds.len());
    for chunk in model.kinds.chunks(CHECK_INTERVAL) {
        budget.check()?;
        kinds.extend(chunk.iter().map(|kind| match kind {
            Kind::Binary => VariableKind::Binary,
            Kind::Integer => VariableKind::Integer,
            Kind::Continuous => VariableKind::Continuous,
        }));
    }
    let columns = kinds.len();
    budget.check()?;
    let native = NativeModel::new(ModelData {
        sense: if model.maximize {
            Sense::Maximize
        } else {
            Sense::Minimize
        },
        objective: model.costs.clone(),
        objective_offset: model.offset,
        variables: Bounds::new(model.lower.clone(), model.upper.clone()),
        kinds,
        matrix: CsrMatrix::new(rows, columns, pointers, indices, values),
        rows: Bounds::new(lower, upper),
    });
    budget.check()?;
    native.map_err(|error| ImportError::Invalid(error.to_string()))
}

// FastTwoSum gives the exact residual when the larger operand comes first.
fn exact_sum(a: f64, b: f64) -> Option<f64> {
    let (larger, smaller) = if a.abs() >= b.abs() { (a, b) } else { (b, a) };
    let sum = larger + smaller;
    (sum.is_finite() && smaller == sum - larger).then_some(sum)
}

struct Observation {
    model: Rc<NativeModel>,
    start: Option<Rc<WarmStart>>,
    hooks: Rc<dyn Hooks>,
    start_observed: bool,
}

thread_local! {
    static SESSION: RefCell<Option<Observation>> = const { RefCell::new(None) };
}

struct ObserverGuard;

impl ObserverGuard {
    fn install(model: Rc<NativeModel>, start: Option<Rc<WarmStart>>, hooks: Rc<dyn Hooks>) -> Self {
        SESSION.with(|session| {
            assert!(
                session.borrow().is_none(),
                "LP-IP-craft observer is already active"
            );
            session.replace(Some(Observation {
                model,
                start,
                hooks,
                start_observed: false,
            }));
        });
        observe(Some(native_event));
        Self
    }
}

impl Drop for ObserverGuard {
    fn drop(&mut self) {
        observe(None);
        SESSION.with(|session| session.replace(None));
    }
}

fn native_event(event: Event<'_>) {
    SESSION.with(|session| {
        let mut session = session.borrow_mut();
        let Some(observer) = session.as_mut() else { return };
        let hooks = &observer.hooks;
        let matches_start = |point: &[f64]| {
            observer.start.as_ref().is_some_and(|start| start.primal == point)
        };
        match event {
            Event::PresolveStart { columns, rows, nonzeros } => hooks.phase(
                "native_presolve_start",
                json!({"columns": columns, "rows": rows, "nonzeros": nonzeros}),
            ),
            Event::PresolveEnd { columns, rows, nonzeros } => hooks.phase(
                "native_presolve_end",
                json!({"columns": columns, "rows": rows, "nonzeros": nonzeros}),
            ),
            Event::RootLpStart { columns, rows } => {
                hooks.phase("native_root_lp_start", json!({"columns": columns, "rows": rows}));
            }
            Event::RootLpEnd { status, pivots } => hooks.phase(
                "native_root_lp_end",
                json!({"status": status.as_str(), "pivots": pivots}),
            ),
            Event::StartRejected { model, point }
                if std::ptr::eq(model, observer.model.as_ref()) && matches_start(point) =>
            {
                if !observer.start_observed {
                    hooks.observed_start(false);
                    observer.start_observed = true;
                }
            }
            Event::Incumbent { model, source, objective, nodes, pivots, point }
                if std::ptr::eq(model, observer.model.as_ref()) =>
            {
                let supplied = source == "start" && matches_start(point);
                if supplied && !observer.start_observed {
                    hooks.observed_start(true);
                    observer.start_observed = true;
                }
                let origin = if source == "start" && !supplied { "native_generated_start" } else { source };
                hooks.phase(
                    "native_incumbent",
                    json!({"source": origin, "objective": objective, "nodes": nodes, "pivots": pivots}),
                );
                hooks.point(origin, point);
            }
            _ => {}
        }
    });
}

fn stopped(status: Status) -> SolveResult {
    SolveResult {
        status: status.as_str().into(),
        point: None,
        bound: None,
        nodes: Some(0),
    }
}

pub(crate) fn solve(
    model: &Model,
    start: Option<&[f64]>,
    seed: u64,
    deadline_ns: u64,
    pending_stop: &'static AtomicBool,
    hooks: Rc<dyn Hooks>,
) -> Result<SolveResult, String> {
    let budget = DispatchBudget {
        deadline_ns,
        stop: pending_stop,
    };
    let model = match original_model(model, &budget) {
        Ok(model) => Rc::new(model),
        Err(ImportError::Stopped(status)) => return Ok(stopped(status)),
        Err(ImportError::Invalid(error)) => return Err(error),
    };
    let options = Options::default();
    let start = if let Some(point) = start {
        if let Err(status) = budget.check() {
            return Ok(stopped(status));
        }
        let evaluation = evaluate(&model, point, &options.tolerances);
        if let Err(status) = budget.check() {
            return Ok(stopped(status));
        }
        match evaluation {
            Ok(evaluation) if evaluation.feasible_candidate && model.is_mip() => {
                hooks.phase(
                    "start_evaluated",
                    json!({
                        "feasible": true,
                        "objective": evaluation.objective,
                        "primal_violation": evaluation.primal_violation,
                        "integrality_violation": evaluation.integrality_violation,
                    }),
                );
                Some(Rc::new(WarmStart::from_primal(point.to_vec())))
            }
            Ok(evaluation) => {
                hooks.phase("native_start_declined", json!({
                    "reason": if model.is_mip() { "infeasible_vector" } else { "lp_start_unsupported" },
                    "objective": evaluation.objective,
                    "primal_violation": evaluation.primal_violation,
                    "integrality_violation": evaluation.integrality_violation,
                }));
                None
            }
            Err(error) => {
                hooks.phase(
                    "native_start_declined",
                    json!({"reason": error.to_string()}),
                );
                None
            }
        }
    } else {
        None
    };

    hooks.phase(
        "native_options",
        json!({
            "revision": REVISION,
            "seed": seed,
            "seed_applied": false,
            "component_threads": 1,
            "tree_threads": 1,
            "numeric_threads": options.threads,
        }),
    );
    if let Err(status) = budget.check() {
        return Ok(stopped(status));
    }
    let cancel = CancellationToken::default();
    let watcher = CancelWatcher::spawn(pending_stop, cancel.clone())?;
    let observer = ObserverGuard::install(Rc::clone(&model), start.clone(), Rc::clone(&hooks));
    let mut settings = NativeOptions {
        component_threads: 1,
        tree_threads: 1,
        ..NativeOptions::default()
    };
    if let Err(status) = budget.check() {
        return Ok(stopped(status));
    }
    if start.is_some() {
        hooks.phase("start_submitted", json!({"backend": "lpip"}));
    }
    hooks.phase("native_solve_enter", json!({"backend": "lpip"}));
    if let Err(status) = budget.check() {
        return Ok(stopped(status));
    }
    let remaining_ns = budget.remaining_ns();
    if remaining_ns == 0 {
        return Ok(stopped(Status::TimeLimit));
    }
    settings.time_limit_seconds = Some(remaining_ns as f64 / 1e9);
    let result = NativeSolver::new(settings).solve(&model, &options, start.as_deref(), &cancel);
    hooks.phase("native_solve_exit", json!({"backend": "lpip"}));
    drop(observer);
    drop(watcher);
    let result = result.map_err(|error| error.to_string())?;
    hooks.phase(
        "native_result",
        json!({
            "remaining_ns_at_solve": remaining_ns,
            "start_status": result.backend.start_status.as_str(),
            "total_seconds": result.backend.total_seconds,
            "conversion_seconds": result.backend.conversion_seconds,
            "solve_seconds": result.backend.solve_seconds,
            "check_seconds": result.backend.check_seconds,
            "pivots": result.iterations,
        }),
    );
    let point = result.candidate.filter(|point| {
        evaluate(&model, point, &options.tolerances)
            .is_ok_and(|evaluation| evaluation.feasible_candidate)
    });
    Ok(SolveResult {
        status: result.status.as_str().into(),
        point,
        bound: result.best_bound,
        nodes: Some(result.nodes),
    })
}

// The pinned cancellation token owns its flag and cannot borrow the signal
// handler's flag. This worker sleeps while the serial engine runs.
struct CancelWatcher {
    done: Arc<AtomicBool>,
    worker: Option<JoinHandle<()>>,
}

impl CancelWatcher {
    fn spawn(pending_stop: &'static AtomicBool, cancel: CancellationToken) -> Result<Self, String> {
        if pending_stop.load(Ordering::Relaxed) {
            cancel.cancel();
        }
        let done = Arc::new(AtomicBool::new(false));
        let done_on_worker = Arc::clone(&done);
        let worker = thread::Builder::new()
            .name("lpip-cancellation".into())
            .spawn(move || {
                while !done_on_worker.load(Ordering::Acquire) {
                    if pending_stop.load(Ordering::Relaxed) {
                        cancel.cancel();
                        return;
                    }
                    thread::park_timeout(Duration::from_millis(1));
                }
            })
            .map_err(|error| error.to_string())?;
        Ok(Self {
            done,
            worker: Some(worker),
        })
    }
}

impl Drop for CancelWatcher {
    fn drop(&mut self) {
        self.done.store(true, Ordering::Release);
        if let Some(worker) = self.worker.take() {
            worker.thread().unpark();
            let _ = worker.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::Value;
    use std::time::Instant;
    use structure_primal::Row;

    #[derive(Default)]
    struct Capture {
        phases: RefCell<Vec<(String, Value)>>,
        start: RefCell<Vec<bool>>,
        points: RefCell<Vec<(String, Vec<f64>)>>,
        stop_after_check: Option<&'static AtomicBool>,
    }

    impl Hooks for Capture {
        fn phase(&self, name: &str, fields: Value) {
            self.phases.borrow_mut().push((name.into(), fields));
            if let Some(stop) = self.stop_after_check.filter(|_| name == "start_evaluated") {
                stop.store(true, Ordering::Relaxed);
            }
        }

        fn observed_start(&self, accepted: bool) {
            self.start.borrow_mut().push(accepted);
        }

        fn point(&self, origin: &str, point: &[f64]) {
            self.points
                .borrow_mut()
                .push((origin.into(), point.to_vec()));
        }
    }

    impl Capture {
        fn has_phase(&self, phase: &str) -> bool {
            self.phases.borrow().iter().any(|(name, _)| phase == name)
        }
    }

    fn two_choices() -> Model {
        Model {
            kinds: vec![Kind::Binary; 2],
            lower: vec![0.0; 2],
            upper: vec![1.0; 2],
            costs: vec![1.0, 4.0],
            rows: vec![
                Row {
                    lo: 1.0,
                    hi: 1.0,
                    terms: vec![(1, 0.5), (0, 1.0), (1, 0.5)],
                },
                Row {
                    lo: 1.0,
                    hi: f64::INFINITY,
                    terms: vec![(0, 1.0), (1, 2.0)],
                },
            ],
            maximize: true,
            offset: 7.0,
        }
    }

    fn deadline() -> u64 {
        monotonic_ns() + 2_000_000_000
    }

    fn open_stop() -> &'static AtomicBool {
        Box::leak(Box::new(AtomicBool::new(false)))
    }

    #[test]
    fn csr_preserves_column_coordinates_and_sorts_exact_duplicates() {
        let mut model = two_choices();
        model.kinds.extend([Kind::Integer, Kind::Continuous]);
        model.lower.extend([-1.0, f64::NEG_INFINITY]);
        model.upper.extend([1.0, f64::INFINITY]);
        model.costs.extend([0.0; 2]);
        let budget = DispatchBudget {
            deadline_ns: deadline(),
            stop: open_stop(),
        };
        let Ok(native) = original_model(&model, &budget) else {
            panic!("native mapping failed")
        };
        assert_eq!(native.matrix().pattern.indptr, [0, 2, 4]);
        assert_eq!(native.matrix().pattern.indices, [0, 1, 0, 1]);
        assert_eq!(native.matrix().values, [1.0, 1.0, 1.0, 2.0]);
        assert_eq!(native.sense(), Sense::Maximize);
        assert_eq!(native.objective_offset(), 7.0);
        assert_eq!(
            native.kinds(),
            [
                VariableKind::Binary,
                VariableKind::Binary,
                VariableKind::Integer,
                VariableKind::Continuous,
            ]
        );
        assert_eq!(native.variables().lower[3], f64::NEG_INFINITY);
        assert_eq!(native.variables().upper[3], f64::INFINITY);
        assert_eq!(native.rows().upper[1], f64::INFINITY);
        model.rows[0].terms = vec![(1, 1.0), (1, f64::EPSILON / 2.0)];
        assert!(matches!(
            original_model(&model, &budget),
            Err(ImportError::Invalid(_))
        ));
    }

    #[test]
    fn valid_native_start_is_observed_and_maximum_uses_original_sense() {
        let capture = Rc::new(Capture::default());
        let result = solve(
            &two_choices(),
            Some(&[1.0, 0.0]),
            17,
            deadline(),
            open_stop(),
            Rc::clone(&capture) as Rc<dyn Hooks>,
        )
        .unwrap();
        assert_eq!(result.status, "optimal");
        assert_eq!(result.point.as_deref(), Some(&[0.0, 1.0][..]));
        assert!(result
            .bound
            .is_some_and(|bound| (bound - 11.0).abs() < 1e-12));
        assert_eq!(&*capture.start.borrow(), &[true]);
        assert!(capture.has_phase("start_evaluated"));
        assert!(capture
            .points
            .borrow()
            .iter()
            .any(|(source, point)| { source == "start" && point == &[1.0, 0.0] }));
    }

    #[test]
    fn bad_or_misordered_starts_are_declined_before_cold_search() {
        let mut model = two_choices();
        model.rows[1].lo = 2.0;
        for start in [&[1.0, 0.0][..], &[0.5, 0.5], &[1.0], &[f64::NAN, 1.0]] {
            let capture = Rc::new(Capture::default());
            let result = solve(
                &model,
                Some(start),
                0,
                deadline(),
                open_stop(),
                Rc::clone(&capture) as Rc<dyn Hooks>,
            )
            .unwrap();
            assert!(capture.has_phase("native_start_declined"), "{start:?}");
            assert!(capture.start.borrow().is_empty(), "{start:?}");
            assert_eq!(result.status, "optimal");
            assert_eq!(result.point.as_deref(), Some(&[0.0, 1.0][..]));
        }
    }

    #[test]
    fn local_native_subproblem_event_cannot_report_start_acceptance() {
        let capture = Rc::new(Capture::default());
        let budget = DispatchBudget {
            deadline_ns: deadline(),
            stop: open_stop(),
        };
        let Ok(model) = original_model(&two_choices(), &budget) else {
            panic!("invalid test model")
        };
        let local = model.clone();
        let global = Rc::new(model);
        let point = [1.0, 0.0];
        let observer = ObserverGuard::install(
            Rc::clone(&global),
            Some(Rc::new(WarmStart::from_primal(point.to_vec()))),
            Rc::clone(&capture) as Rc<dyn Hooks>,
        );
        let incumbent = |model| Event::Incumbent {
            model,
            source: "start",
            objective: 8.0,
            nodes: 0,
            pivots: 0,
            point: &point,
        };
        native_event(incumbent(&local));
        assert!(capture.start.borrow().is_empty());
        assert!(capture.points.borrow().is_empty());
        native_event(incumbent(&global));
        native_event(incumbent(&global));
        assert_eq!(&*capture.start.borrow(), &[true]);
        drop(observer);
        native_event(incumbent(&global));
        assert_eq!(capture.points.borrow().len(), 2);
    }

    #[test]
    fn cancellation_and_absolute_deadline_prevent_native_submission() {
        let stop = open_stop();
        for (requested, limit, expected) in
            [(true, deadline(), "cancelled"), (false, 0, "time_limit")]
        {
            stop.store(requested, Ordering::Relaxed);
            let capture = Rc::new(Capture::default());
            let result = solve(
                &two_choices(),
                Some(&[1.0, 0.0]),
                0,
                limit,
                stop,
                Rc::clone(&capture) as Rc<dyn Hooks>,
            )
            .unwrap();
            assert_eq!(result.status, expected);
            assert!(capture.phases.borrow().is_empty());
        }
        let capture = Rc::new(Capture {
            stop_after_check: Some(stop),
            ..Capture::default()
        });
        let result = solve(
            &two_choices(),
            Some(&[1.0, 0.0]),
            0,
            deadline(),
            stop,
            Rc::clone(&capture) as Rc<dyn Hooks>,
        )
        .unwrap();
        assert_eq!(result.status, "cancelled");
        assert!(capture.has_phase("start_evaluated"));
        assert!(capture.start.borrow().is_empty());
        assert!(!capture.has_phase("native_result"));
    }

    #[test]
    fn watcher_forwards_later_cancellation_to_native_token() {
        let stop = open_stop();
        let cancel = CancellationToken::default();
        let watcher = CancelWatcher::spawn(stop, cancel.clone()).unwrap();
        stop.store(true, Ordering::Relaxed);
        let began = Instant::now();
        while !cancel.is_cancelled() && began.elapsed() < Duration::from_secs(2) {
            thread::sleep(Duration::from_millis(1));
        }
        assert!(cancel.is_cancelled());
        drop(watcher);
    }
}
