use std::cell::Cell;
use std::time::{Duration, Instant};
use structure_primal::{
    propose, verify, Budget, Kind, Mode, Model, PortfolioConfig, Row, StopReason,
};

fn equality(rhs: f64, terms: &[(usize, f64)]) -> Row {
    Row {
        lo: rhs,
        hi: rhs,
        terms: terms.to_vec(),
    }
}

fn model(kinds: Vec<Kind>, rows: Vec<Row>) -> Model {
    let n = kinds.len();
    Model {
        kinds,
        lower: vec![0.0; n],
        upper: vec![2.0; n],
        costs: (0..n).map(|column| column as f64).collect(),
        rows,
        maximize: false,
        offset: 2.0,
    }
}

fn budget(limit: u64) -> Budget<'static> {
    Budget::new(Instant::now() + Duration::from_secs(10), limit)
}

fn config() -> PortfolioConfig {
    PortfolioConfig {
        time_limit: Duration::from_secs(10),
        ..PortfolioConfig::default()
    }
}

#[test]
fn portfolio_recognizes_assignment_after_fixed_substitution_and_entry_merging() {
    let mut model = model(
        vec![Kind::Binary; 3],
        vec![equality(3.0, &[(1, 1.0), (0, 2.0), (2, 2.0), (0, -1.0)])],
    );
    model.lower[2] = 1.0;
    model.upper.fill(1.0);
    model.costs = vec![5.0, 4.0, 7.0];
    model.maximize = true;
    let scan = propose(
        &model,
        None,
        Mode::PortfolioScan,
        &mut budget(1000),
        &mut |_| panic!("scan-only published"),
    )
    .unwrap();
    assert_eq!(scan.portfolio_selected, ["assignment"]);
    assert_eq!(scan.attempted, 0);
    assert!(!scan.repair_attempted);

    let result = propose(
        &model,
        Some(&[0.0; 3]),
        Mode::PortfolioConfigured(config()),
        &mut budget(1000),
        &mut |point| {
            assert_eq!(point.origin(), "assignment");
            assert_eq!(point.values(), &[1.0, 0.0, 1.0]);
            assert_eq!(point.objective(), 14.0);
        },
    )
    .unwrap();
    assert_eq!(result.portfolio_attempts, [("assignment", "verified")]);
    assert!(result.prior_rejection.is_some());
    assert_eq!(result.published, 1);
}

#[test]
fn partial_choice_can_be_completed_with_an_original_mixed_row() {
    let model = model(
        vec![Kind::Binary, Kind::Binary, Kind::Continuous],
        vec![
            equality(1.0, &[(0, 1.0), (1, 1.0)]),
            equality(0.5, &[(2, 1.0), (0, -1.0)]),
        ],
    );
    let run = |repair| {
        propose(
            &model,
            None,
            Mode::PortfolioConfigured(PortfolioConfig { repair, ..config() }),
            &mut budget(10000),
            &mut |point| {
                verify(&model, point.values(), &mut budget(10000)).unwrap();
            },
        )
        .unwrap()
    };
    let repaired = run(true);
    assert_eq!(repaired.attempted, 0);
    assert!(repaired.repair_attempted);
    assert_eq!(repaired.portfolio_attempts, [("residual", "verified")]);
    assert_eq!(repaired.best.unwrap().values(), &[1.0, 0.0, 1.5]);

    let disabled = run(false);
    assert!(disabled.best.is_none());
    assert!(!disabled.repair_attempted);
}

#[test]
fn full_network_ranks_first_and_preserves_a_better_prior() {
    let mut model = model(
        vec![Kind::Integer; 2],
        vec![
            equality(-2.0, &[(0, -1.0), (1, -1.0)]),
            equality(2.0, &[(0, 1.0), (1, 1.0)]),
        ],
    );
    model.costs.fill(0.0);
    model.maximize = true;
    let mode = Mode::PortfolioConfigured(config());
    let run = |model: &Model, prior: Option<&[f64]>| {
        propose(model, prior, mode, &mut budget(10000), &mut |_| {}).unwrap()
    };
    let reference = run(&model, None);
    assert_eq!(reference.portfolio_selected, ["flow"]);
    let reference = reference.best.unwrap();
    let prior = [2.0 - reference.values()[0], 2.0 - reference.values()[1]];
    model.costs = prior.to_vec();
    let result = run(&model, Some(&prior));
    assert_eq!(result.verified, 2);
    assert_eq!(result.best.unwrap().values(), prior);
}

fn strict_chain() -> Model {
    let mut model = model(vec![Kind::Binary; 12], Vec::new());
    model.upper.fill(1.0);
    model.kinds.extend([Kind::Continuous; 3]);
    model.lower.extend([1.0; 3]);
    model.upper.extend([4.0; 3]);
    model.costs.extend([0.0; 3]);
    let arcs = [(0, 1), (0, 2), (1, 0), (1, 2), (2, 0), (2, 1)];
    for state in 0..3 {
        for (endpoint, boundary) in [(0, 9), (1, 6)] {
            let terms: Vec<_> = arcs
                .iter()
                .enumerate()
                .filter(|&(_, &(tail, head))| [tail, head][endpoint] == state)
                .map(|(i, _)| (i, 1.0))
                .chain([(boundary + state, 1.0)])
                .collect();
            model.rows.push(equality(1.0, &terms));
        }
    }
    model
        .rows
        .push(equality(2.0, &[(6, 1.0), (7, 1.0), (8, 1.0)]));
    model
        .rows
        .push(equality(2.0, &[(9, 1.0), (10, 1.0), (11, 1.0)]));
    for (i, (tail, head)) in arcs.into_iter().enumerate() {
        model.rows.push(Row {
            lo: -3.0,
            hi: f64::INFINITY,
            terms: vec![(12 + head, 1.0), (12 + tail, -1.0), (i, -4.0)],
        });
    }
    model
}

#[test]
fn strict_chain_verifies_basic_before_ordered_and_supports_first_only() {
    let model = strict_chain();
    for first_only in [true, false] {
        let mut origins = Vec::new();
        let report = propose(
            &model,
            None,
            Mode::PortfolioConfigured(PortfolioConfig {
                first_only,
                ..config()
            }),
            &mut budget(10000),
            &mut |point| {
                origins.push(point.origin());
                verify(&model, point.values(), &mut budget(10000)).unwrap();
            },
        )
        .unwrap();
        assert_eq!(report.portfolio_selected.first(), Some(&"chain"));
        assert_eq!(report.paths, 2);
        let expected = if first_only {
            vec!["matrix_only"]
        } else {
            vec!["matrix_only", "objective_guided"]
        };
        assert_eq!(origins, expected);
    }
}

#[test]
fn scoped_work_limit_can_skip_polishing_without_losing_verified_basic() {
    let model = strict_chain();
    let mode = Mode::PortfolioConfigured(config());
    let basic = propose(
        &model,
        None,
        Mode::PortfolioConfigured(PortfolioConfig {
            first_only: true,
            ..config()
        }),
        &mut budget(10000),
        &mut |_| {},
    )
    .unwrap();
    let reference = basic.best.unwrap();
    let limited = propose(&model, None, mode, &mut budget(basic.work), &mut |_| {}).unwrap();
    assert_eq!(limited.work, basic.work);
    assert_eq!(
        limited.phase_stops,
        [("construction", StopReason::WorkLimit)]
    );
    assert_eq!(limited.best.unwrap().values(), reference.values());
}

#[test]
fn cancellation_during_original_verification_cannot_publish() {
    let model = strict_chain();
    let mode = Mode::PortfolioConfigured(config());
    let mut phases = Vec::new();
    for cutoff in 1..512 {
        let calls = Cell::new(0);
        let cancelled = || {
            let next = calls.get() + 1;
            calls.set(next);
            next >= cutoff
        };
        let report = propose(
            &model,
            None,
            mode,
            &mut budget(10000).with_cancellation(&cancelled),
            &mut |_| {},
        )
        .unwrap();
        if report.constructed == 1 && report.verified == 0 {
            phases = report.phase_stops;
            assert_eq!(report.stop, Some(StopReason::Cancelled));
            assert_eq!(report.published, 0);
            assert!(report.best.is_none());
            break;
        }
    }
    assert_eq!(phases, [("verification", StopReason::Cancelled)]);
}

#[test]
fn callback_overrun_preserves_the_verified_point_and_reports_late_publication() {
    let model = strict_chain();
    let start = Instant::now();
    let time = Cell::new(start);
    let clock = || time.get();
    let mut budget = Budget::with_clock(start + Duration::from_secs(10), 10000, &clock);
    let report = propose(&model, None, Mode::Portfolio, &mut budget, &mut |_| {
        time.set(start + Duration::from_millis(20))
    })
    .unwrap();
    assert_eq!(report.stop, Some(StopReason::Deadline));
    assert_eq!(report.phase_stops, [("publication", StopReason::Deadline)]);
    assert_eq!(report.verified, 1);
    assert_eq!(report.published, 0);
    assert_eq!(report.best.unwrap().origin(), "matrix_only");
}

#[test]
fn disjoint_choices_fit_shared_capacities_with_bounded_work() {
    let groups = 180;
    let resources = 8;
    let mut model = model(vec![Kind::Binary; groups * resources], Vec::new());
    model.upper.fill(1.0);
    for group in 0..groups {
        let options: Vec<_> = (0..resources)
            .map(|resource| (group * resources + resource, 1.0))
            .collect();
        model.rows.push(equality(1.0, &options));
    }
    for resource in 0..resources {
        let entries = (0..groups)
            .map(|group| (group * resources + resource, 1.0))
            .collect();
        model.rows.push(Row {
            lo: f64::NEG_INFINITY,
            hi: 23.0,
            terms: entries,
        });
    }
    let report = propose(
        &model,
        None,
        Mode::PortfolioConfigured(PortfolioConfig {
            repair: false,
            ..config()
        }),
        &mut budget(100_000),
        &mut |point| {
            verify(&model, point.values(), &mut budget(20_000)).unwrap();
        },
    )
    .unwrap();
    assert_eq!(report.published, 1, "{report:?}");
    assert!(report.phase_stops.is_empty());
}
