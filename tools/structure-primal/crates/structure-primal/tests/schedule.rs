use std::time::{Duration, Instant};
use structure_primal::{propose, verify, Budget, Kind, Mode, Model, Report, Row, StopReason};

struct Arc {
    from: usize,
    to: usize,
    time: f64,
    big_m: f64,
    usable: bool,
    cost: f64,
}

fn transition(from: usize, to: usize, time: f64, big_m: f64) -> Arc {
    Arc {
        from,
        to,
        time,
        big_m,
        usable: true,
        cost: 0.0,
    }
}

fn equality(terms: Vec<(usize, f64)>, rhs: f64) -> Row {
    Row {
        lo: rhs,
        hi: rhs,
        terms,
    }
}

fn lower(terms: Vec<(usize, f64)>, rhs: f64) -> Row {
    Row {
        lo: rhs,
        hi: f64::INFINITY,
        terms,
    }
}

// State columns come first, followed by source arcs, sink arcs, then task arcs.
fn schedule(
    windows: &[(f64, f64)],
    starts: &[usize],
    ends: &[usize],
    arcs: &[Arc],
    machines: usize,
) -> Model {
    let tasks = windows.len();
    let first_sink = tasks + starts.len();
    let first_transition = first_sink + ends.len();
    let columns = first_transition + arcs.len();
    let mut model = Model {
        kinds: vec![Kind::Binary; columns],
        lower: vec![0.0; columns],
        upper: vec![1.0; columns],
        costs: vec![0.0; columns],
        rows: Vec::new(),
        maximize: false,
        offset: 0.0,
    };
    let mut incoming = vec![Vec::new(); tasks];
    let mut outgoing = vec![Vec::new(); tasks];
    for (task, &(release, latest)) in windows.iter().enumerate() {
        model.kinds[task] = Kind::Continuous;
        model.lower[task] = release;
        model.upper[task] = latest;
    }
    for (index, &task) in starts.iter().enumerate() {
        incoming[task].push((tasks + index, 1.0));
    }
    for (index, &task) in ends.iter().enumerate() {
        outgoing[task].push((first_sink + index, 1.0));
    }
    for (index, arc) in arcs.iter().enumerate() {
        let column = first_transition + index;
        model.upper[column] = if arc.usable { 1.0 } else { 0.0 };
        model.costs[column] = arc.cost;
        outgoing[arc.from].push((column, 1.0));
        incoming[arc.to].push((column, 1.0));
        model.rows.push(lower(
            vec![(arc.from, -1.0), (arc.to, 1.0), (column, -arc.big_m)],
            arc.time - arc.big_m,
        ));
    }
    model.rows.extend(
        incoming
            .into_iter()
            .chain(outgoing)
            .map(|row| equality(row, 1.0)),
    );
    model.rows.push(equality(
        (tasks..first_sink).map(|column| (column, 1.0)).collect(),
        machines as f64,
    ));
    model.rows.push(equality(
        (first_sink..first_transition)
            .map(|column| (column, 1.0))
            .collect(),
        machines as f64,
    ));
    model
}

fn budget(work: u64) -> Budget<'static> {
    Budget::new(Instant::now() + Duration::from_secs(5), work)
}

fn propose_schedule(model: &Model) -> Report {
    let mut observed = 0;
    let report = propose(
        model,
        None,
        Mode::Schedule,
        &mut budget(1_000_000),
        &mut |point| {
            observed += 1;
            assert!(verify(model, point.values(), &mut budget(1_000_000)).is_ok());
        },
    )
    .unwrap();
    assert_eq!(report.published, observed);
    report
}

#[test]
fn sparse_chain_with_no_complete_singleton_and_fixed_starts() {
    let original = schedule(
        &[(-2.0, -2.0), (1.0, 1.0), (4.0, 10.0)],
        &[0],
        &[2],
        &[transition(0, 1, 3.0, 30.0), transition(1, 2, 5.0, 60.0)],
        1,
    );
    let mut model = original.clone();
    model.rows.reverse();
    for (index, row) in model.rows.iter_mut().enumerate() {
        let scale = if index % 2 == 0 { -2.0 } else { 4.0 };
        let (lo, hi) = if scale > 0.0 {
            (row.lo, row.hi)
        } else {
            (row.hi, row.lo)
        };
        row.lo = lo * scale;
        row.hi = hi * scale;
        row.terms = row
            .terms
            .iter()
            .rev()
            .flat_map(|&(column, value)| {
                [
                    (column, value * scale * 0.5),
                    (column, 0.0),
                    (column, value * scale * 0.5),
                ]
            })
            .collect();
    }
    let report = propose_schedule(&model);
    assert_eq!(report.published, 1, "{report:?}");
    assert_eq!(
        report.best.unwrap().values(),
        [-2.0, 1.0, 6.0, 1.0, 1.0, 1.0, 1.0]
    );
}

#[test]
fn schedules_two_machines_with_precedence_and_a_forbidden_transition() {
    let mut forbidden = transition(0, 3, 0.0, 20.0);
    forbidden.usable = false;
    forbidden.cost = -10.0;
    let mut model = schedule(
        &[(0.0, 0.0), (0.0, 4.0), (1.0, 1.0), (0.0, 8.0)],
        &[0, 2],
        &[1, 3],
        &[
            transition(0, 1, 2.0, 30.0),
            transition(2, 3, 3.0, 20.0),
            forbidden,
        ],
        2,
    );
    model.rows.push(lower(vec![(1, -1.0), (3, 1.0)], 3.0));
    let report = propose_schedule(&model);
    assert_eq!(report.published, 1, "{report:?}");
    let point = report.best.unwrap();
    let values = point.values();
    assert_eq!(
        values,
        [0.0, 2.0, 1.0, 5.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 0.0]
    );
}

#[test]
fn preserves_an_inactive_guard_that_binds() {
    let model = schedule(
        &[(5.0, 5.0), (0.0, 8.0)],
        &[0, 1],
        &[0, 1],
        &[transition(0, 1, 2.0, 4.0)],
        2,
    );
    let report = propose_schedule(&model);
    assert_eq!(report.published, 1, "{report:?}");
    assert_eq!(
        report.best.unwrap().values(),
        [5.0, 3.0, 1.0, 1.0, 1.0, 1.0, 0.0]
    );
}

#[test]
fn relocates_a_task_to_make_room_on_another_path() {
    let mut first = transition(0, 1, 0.0, 10.0);
    first.cost = -1.0;
    let mut second = transition(1, 2, 0.0, 10.0);
    second.cost = 3.0;
    let mut third = transition(3, 1, 0.0, 10.0);
    third.cost = -1.0;
    let model = schedule(
        &[(0.0, 0.0); 4],
        &[0, 1, 2, 3],
        &[0, 1, 2, 3],
        &[first, second, third],
        2,
    );
    // Greedy fills [0, 1] and [2], leaving task 3 without a position.
    // Moving task 1 to the start of [2] permits [0] and [3, 1, 2].
    let report = propose_schedule(&model);
    assert_eq!(report.published, 1, "{report:?}");
    assert_eq!(
        report.best.unwrap().values(),
        [0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 1.0, 1.0, 0.0, 1.0, 0.0, 0.0, 1.0, 1.0]
    );
}

#[test]
fn retries_a_sparse_path_after_a_greedy_order_cannot_extend() {
    let model = schedule(
        &[(0.0, 0.0); 4],
        &[0, 1],
        &[3],
        &[
            transition(1, 0, 0.0, 10.0),
            transition(0, 2, 0.0, 10.0),
            transition(2, 1, 0.0, 10.0),
            transition(1, 3, 0.0, 10.0),
        ],
        1,
    );
    // Greedy can start [1, 0] but task 2 would leave an open end
    // whose only continuation is the already selected task 1.
    let report = propose_schedule(&model);
    assert_eq!(report.published, 1, "{report:?}");
    assert_eq!(
        report.best.unwrap().values(),
        [0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 1.0, 0.0, 1.0, 1.0, 1.0]
    );
}

#[test]
fn misses_when_propagation_violates_a_tight_window() {
    let model = schedule(
        &[(0.0, 0.0), (0.0, 2.0)],
        &[0],
        &[1],
        &[transition(0, 1, 3.0, 20.0)],
        1,
    );
    let report = propose_schedule(&model);
    assert!(report.recognized, "{report:?}");
    assert_eq!(report.constructed, 0);
}

#[test]
fn excludes_disconnected_zero_lag_cycles() {
    let model = schedule(
        &[(0.0, 0.0); 3],
        &[0],
        &[0],
        &[transition(1, 2, 0.0, 10.0), transition(2, 1, 0.0, 10.0)],
        1,
    );
    // The literal MIP permits a disconnected arc cycle. The constructor
    // requires every task on a path connected to both machine quotas.
    assert!(verify(
        &model,
        &[0.0, 0.0, 0.0, 1.0, 1.0, 1.0, 1.0],
        &mut budget(1_000)
    )
    .is_ok());
    let report = propose_schedule(&model);
    assert!(report.recognized, "{report:?}");
    assert_eq!(report.constructed, 0);
}

#[test]
fn abstains_on_separate_machine_assignments() {
    let mut model = schedule(
        &[(0.0, 2.0); 2],
        &[0, 1],
        &[0, 1],
        &[transition(0, 1, 1.0, 10.0)],
        2,
    );
    let first_assignment = model.kinds.len();
    model.kinds.extend([Kind::Binary; 4]);
    model.lower.extend([0.0; 4]);
    model.upper.extend([1.0; 4]);
    model.costs.extend([0.0; 4]);
    for task in 0..2 {
        let column = first_assignment + 2 * task;
        model
            .rows
            .push(equality(vec![(column, 1.0), (column + 1, 1.0)], 1.0));
    }
    model.rows.push(equality(
        vec![(first_assignment, 1.0), (first_assignment + 2, 1.0)],
        1.0,
    ));
    let original = format!("{model:?}");
    let report = propose_schedule(&model);
    assert!(!report.recognized, "{report:?}");
    assert_eq!(report.constructed, 0);
    assert_eq!(format!("{model:?}"), original);
}

#[test]
fn charges_search_and_stops_before_publication() {
    let model = schedule(
        &[(0.0, 3.0); 4],
        &[0, 1, 2, 3],
        &[0, 1, 2, 3],
        &[
            transition(0, 1, 1.0, 10.0),
            transition(1, 2, 1.0, 10.0),
            transition(2, 3, 1.0, 10.0),
        ],
        1,
    );
    let completed = propose_schedule(&model);
    assert_eq!(completed.published, 1, "{completed:?}");
    let mut limited = budget(completed.work / 2);
    let report = propose(&model, None, Mode::Schedule, &mut limited, &mut |_| {
        panic!("interrupted search published a point");
    })
    .unwrap();
    assert_eq!(report.stop, Some(StopReason::WorkLimit));
    assert_eq!(report.constructed, 0);
}
