use std::cell::Cell;
use std::time::{Duration, Instant};

use structure_primal::{
    propose, propose_csc, propose_csr, verify, Budget, Kind, Mode, Model, Row, SparseInput,
    StopReason, VerifiedPoint,
};

fn budget(work_limit: u64) -> Budget<'static> {
    Budget::new(Instant::now() + Duration::from_secs(5), work_limit)
}

fn network(costs: Vec<f64>) -> Model {
    let columns = costs.len();
    Model {
        kinds: vec![Kind::Integer; columns],
        lower: vec![0.0; columns],
        upper: vec![2.0; columns],
        costs,
        rows: vec![
            Row {
                lo: -2.0,
                hi: -2.0,
                terms: (0..columns).map(|column| (column, -1.0)).collect(),
            },
            Row {
                lo: 2.0,
                hi: 2.0,
                terms: (0..columns).map(|column| (column, 1.0)).collect(),
            },
        ],
        maximize: false,
        offset: 3.0,
    }
}

fn validation_work(model: &Model) -> u64 {
    (model.kinds.len()
        + model.rows.len()
        + model.rows.iter().map(|row| row.terms.len()).sum::<usize>()) as u64
}

#[test]
fn primitive_modes_protect_prior_when_structure_is_unsupported() {
    let model = Model {
        kinds: vec![Kind::Continuous],
        lower: vec![0.2],
        upper: vec![0.3],
        costs: vec![4.0],
        rows: vec![],
        maximize: false,
        offset: 7.0,
    };
    for mode in [Mode::Assignment, Mode::Flow, Mode::Schedule] {
        let mut published = 0;
        let report = propose(
            &model,
            Some(&[0.25]),
            mode,
            &mut budget(1000),
            &mut |point| {
                assert_eq!(point.origin(), "prior");
                published += 1;
            },
        )
        .unwrap();
        assert_eq!(report.attempted, 1);
        assert!(!report.recognized);
        assert!(report.stop.is_none());
        assert_eq!(report.constructed, 0);
        assert_eq!(report.verified, 1);
        assert_eq!(published, 1);
        assert_eq!(report.published, published);
        assert_eq!(report.best.unwrap().values(), &[0.25]);
        assert_eq!(report.normalization_elapsed, Duration::ZERO);
    }
}

#[test]
fn cancellation_after_prior_prevents_all_primitive_work() {
    let model = network(vec![2.0]);
    for mode in [Mode::Assignment, Mode::Flow, Mode::Schedule] {
        let cancelled = Cell::new(false);
        let is_cancelled = || cancelled.get();
        let mut active_budget = budget(1000).with_cancellation(&is_cancelled);
        let report = propose(
            &model,
            Some(&[2.0]),
            mode,
            &mut active_budget,
            &mut |point| {
                assert_eq!(point.origin(), "prior");
                cancelled.set(true);
            },
        )
        .unwrap();
        assert_eq!(report.stop, Some(StopReason::Cancelled));
        assert_eq!(report.attempted, 0);
        assert_eq!(report.verified, 1);
        assert_eq!(report.published, 1);
        assert_eq!(report.best.unwrap().objective(), 7.0);
    }
}

#[test]
fn work_limit_interrupts_the_original_model_verifier() {
    let model = network(vec![2.0]);
    let reference = propose(&model, None, Mode::Flow, &mut budget(1000), &mut |_| {}).unwrap();
    assert_eq!(reference.best.unwrap().values(), &[2.0]);
    let mut verifier_budget = budget(1000);
    verify(&model, &[2.0], &mut verifier_budget).unwrap();
    let verification_work = verifier_budget.work() - validation_work(&model);
    let construction_limit = reference.work - verification_work;

    for _ in 0..2 {
        let report = propose(
            &model,
            None,
            Mode::Flow,
            &mut budget(construction_limit),
            &mut |_| {
                panic!("interrupted verification published a point");
            },
        )
        .unwrap();
        assert_eq!(report.stop, Some(StopReason::WorkLimit));
        assert_eq!(report.work, construction_limit);
        assert_eq!(report.attempted, 1);
        assert_eq!(report.constructed, 1);
        assert_eq!(report.verified, 0);
        assert_eq!(report.published, 0);
        assert!(report.best.is_none());
    }
}

#[test]
fn original_verifier_rejects_nonfinite_objective() {
    let model = network(vec![f64::MAX]);
    let report = propose(&model, None, Mode::Flow, &mut budget(1000), &mut |_| {
        panic!("published an uncertifiable point");
    })
    .unwrap();
    assert!(report.recognized);
    assert_eq!(report.attempted, 1);
    assert_eq!(report.constructed, 1);
    assert_eq!(report.verified, 0);
    assert_eq!(report.published, 0);
    assert!(report.best.is_none());
    assert_eq!(
        report.candidate_rejections,
        ["objective arithmetic is nonfinite"]
    );
}

#[test]
fn verified_constructor_candidate_keeps_the_better_prior() {
    let mut model = network(vec![0.0; 2]);
    let reference = propose(&model, None, Mode::Flow, &mut budget(1000), &mut |_| {}).unwrap();
    let reference = reference.best.unwrap();
    let prior = [2.0 - reference.values()[0], 2.0 - reference.values()[1]];
    model.costs = reference.values().to_vec();
    let mut origins = Vec::new();
    let report = propose(
        &model,
        Some(&prior),
        Mode::Flow,
        &mut budget(1000),
        &mut |point| {
            origins.push(point.origin());
        },
    )
    .unwrap();
    assert_eq!(origins, ["prior", "flow"]);
    assert_eq!(report.verified, 2);
    let best = report.best.unwrap();
    assert_eq!(best.origin(), "prior");
    assert_eq!(best.values(), &prior);
    assert_eq!(best.objective(), 3.0);
}

#[test]
fn assignment_uses_original_columns_through_csr_and_csc() {
    let csr = SparseInput {
        kinds: &[Kind::Binary; 3],
        lower: &[0.0, 0.0, 1.0],
        upper: &[1.0; 3],
        costs: &[5.0, 4.0, 7.0],
        row_lower: &[3.0],
        row_upper: &[3.0],
        offsets: &[0, 4],
        indices: &[1, 0, 2, 0],
        values: &[1.0, 2.0, 2.0, -1.0],
        maximize: true,
        offset: 11.0,
    };
    let csc = SparseInput {
        offsets: &[0, 2, 3, 4],
        indices: &[0, 0, 0, 0],
        values: &[2.0, -1.0, 1.0, 2.0],
        ..csr
    };
    let mut published = Vec::new();
    let mut observe = |point: &structure_primal::VerifiedPoint| {
        assert_eq!(point.origin(), "assignment");
        published.push(point.values().to_vec());
    };
    let reports = [
        propose_csr(
            csr,
            Some(&[0.0; 3]),
            Mode::Assignment,
            &mut budget(1000),
            &mut observe,
        )
        .unwrap(),
        propose_csc(csc, None, Mode::Assignment, &mut budget(1000), &mut observe).unwrap(),
    ];
    assert!(reports[0].prior_rejection.is_some());
    for report in reports {
        assert_eq!(report.reason, "verified");
        assert!(report.recognized);
        assert_eq!(report.verified, 1);
        assert_eq!(report.published, 1);
        assert_eq!(report.normalization_elapsed, Duration::ZERO);
        let point = report.best.unwrap();
        assert_eq!(point.values(), &[1.0, 0.0, 1.0]);
        assert_eq!(point.objective(), 23.0);
    }
    assert_eq!(published, [vec![1.0, 0.0, 1.0], vec![1.0, 0.0, 1.0]]);
}

fn equality(value: f64, terms: &[(usize, f64)]) -> Row {
    Row {
        lo: value,
        hi: value,
        terms: terms.to_vec(),
    }
}

fn primitive_models() -> [(Mode, Model); 3] {
    let assignment = Model {
        kinds: vec![Kind::Binary; 4],
        lower: vec![0.0; 4],
        upper: vec![1.0; 4],
        costs: vec![0.0, 2.0, 0.0, 4.0],
        rows: vec![
            equality(1.0, &[(0, 1.0), (1, 1.0)]),
            equality(1.0, &[(2, 1.0), (3, 1.0)]),
            Row {
                lo: f64::NEG_INFINITY,
                hi: 1.0,
                terms: vec![(0, 1.0), (2, 1.0)],
            },
        ],
        maximize: false,
        offset: 1.0,
    };
    // Two states and three path columns for the start, finish, and transition.
    let schedule = Model {
        kinds: vec![
            Kind::Continuous,
            Kind::Continuous,
            Kind::Binary,
            Kind::Binary,
            Kind::Binary,
        ],
        lower: vec![0.0, 2.0, 0.0, 0.0, 0.0],
        upper: vec![1.0, 4.0, 1.0, 1.0, 1.0],
        costs: vec![0.0, 0.0, 1.0, 2.0, 3.0],
        rows: vec![
            Row {
                lo: -6.0,
                hi: f64::INFINITY,
                terms: vec![(0, -1.0), (1, 1.0), (4, -8.0)],
            },
            equality(1.0, &[(2, 1.0)]),
            equality(1.0, &[(4, 1.0)]),
            equality(1.0, &[(4, 1.0)]),
            equality(1.0, &[(3, 1.0)]),
            equality(1.0, &[(2, 1.0)]),
            equality(1.0, &[(3, 1.0)]),
        ],
        maximize: false,
        offset: 0.0,
    };
    [
        (Mode::Assignment, assignment),
        (Mode::Flow, network(vec![1.0, 2.0])),
        (Mode::Schedule, schedule),
    ]
}

fn check_point(model: &Model, point: &VerifiedPoint) {
    let values = point.values();
    assert_eq!(values.len(), model.kinds.len());
    for (column, &value) in values.iter().enumerate() {
        assert!(value.is_finite());
        assert!((model.lower[column]..=model.upper[column]).contains(&value));
        match model.kinds[column] {
            Kind::Binary => assert!(value == 0.0 || value == 1.0),
            Kind::Integer => assert_eq!(value, value.round()),
            Kind::Continuous => {}
        }
    }
    for row in &model.rows {
        let activity: f64 = row
            .terms
            .iter()
            .map(|&(column, a)| a * values[column])
            .sum();
        assert!((row.lo..=row.hi).contains(&activity));
    }
    let cost: f64 = model.costs.iter().zip(values).map(|(c, x)| c * x).sum();
    assert_eq!(point.objective(), model.offset + cost);
}

#[test]
fn each_primitive_stops_inside_construction_on_work_limit_and_deadline() {
    for (mode, model) in primitive_models() {
        let before = format!("{model:?}");
        let validated = validation_work(&model);
        let reference = propose(&model, None, mode, &mut budget(10000), &mut |point| {
            check_point(&model, point);
        })
        .unwrap();
        assert_eq!(reference.published, 1, "{mode:?} fixture: {reference:?}");

        for expected in [StopReason::WorkLimit, StopReason::Deadline] {
            let found = (1..=64).any(|allowance| {
                let start = Instant::now();
                let tick = Cell::new(0);
                let clock = || {
                    let elapsed = Duration::from_millis(tick.get());
                    tick.set(tick.get() + 1);
                    start + elapsed
                };
                let mut limit = match expected {
                    StopReason::WorkLimit => budget(validated + allowance),
                    StopReason::Deadline => {
                        Budget::with_clock(start + Duration::from_millis(allowance), 10000, &clock)
                    }
                    StopReason::Cancelled => unreachable!(),
                };
                let report = propose(&model, None, mode, &mut limit, &mut |_| {
                    panic!("{mode:?} published on the short {expected} budget");
                })
                .unwrap();
                assert_eq!(report.published, 0);
                assert!(report.best.is_none());
                report.stop == Some(expected)
                    && report.attempted == 1
                    && report.work > validated
                    && report.constructed == 0
            });
            assert!(
                found,
                "{mode:?} never stopped inside construction on {expected}"
            );
        }
        assert_eq!(format!("{model:?}"), before);
    }
}

#[test]
fn sparse_edge_cases_leave_original_inputs_unchanged() {
    for (_, base) in primitive_models() {
        for variation in 0..5 {
            let mut model = base.clone();
            model.rows.reverse();
            for row in &mut model.rows {
                row.terms = row
                    .terms
                    .iter()
                    .rev()
                    .flat_map(|&(column, weight)| {
                        [
                            (column, weight * 0.5),
                            (column, 0.0),
                            (column, weight * 0.5),
                        ]
                    })
                    .collect();
            }
            match variation {
                0 => model.rows.push(equality(0.0, &[(0, 1.0), (0, -1.0)])),
                1 => model.rows.push(model.rows[0].clone()),
                2 => model.rows.push(equality(1.0, &[])),
                3 => model.rows[0].terms.push((model.kinds.len(), 1.0)),
                4 => model.rows[0].terms.push((0, f64::INFINITY)),
                _ => unreachable!(),
            }
            let before = format!("{model:?}");
            for mode in [Mode::Assignment, Mode::Flow, Mode::Schedule] {
                let mut observed = 0;
                let result = propose(&model, None, mode, &mut budget(10000), &mut |point| {
                    check_point(&model, point);
                    observed += 1;
                });
                if variation >= 3 {
                    assert!(result.is_err(), "{mode:?} accepted malformed sparse input");
                    assert_eq!(observed, 0);
                } else {
                    let report = result.unwrap();
                    assert!(report.stop.is_none(), "{mode:?}: {report:?}");
                    assert_eq!(report.published, observed);
                    assert_eq!(report.best.is_some(), observed == 1);
                    if variation == 2 {
                        assert_eq!(observed, 0);
                        assert_eq!(report.verified, 0);
                    }
                }
                assert_eq!(format!("{model:?}"), before);
            }
        }
    }

    let sparse = SparseInput {
        kinds: &[Kind::Binary; 2],
        lower: &[0.0; 2],
        upper: &[1.0; 2],
        costs: &[1.0, 2.0],
        row_lower: &[0.0; 2],
        row_upper: &[1.0; 2],
        offsets: &[0, 2, 1],
        indices: &[0],
        values: &[1.0],
        maximize: false,
        offset: 0.0,
    };
    let before = format!("{sparse:?}");
    for mode in [Mode::Assignment, Mode::Flow, Mode::Schedule] {
        let mut observe = |_: &VerifiedPoint| panic!("{mode:?} published on invalid pointers");
        assert!(propose_csr(sparse, None, mode, &mut budget(10000), &mut observe).is_err());
        assert!(propose_csc(sparse, None, mode, &mut budget(10000), &mut observe).is_err());
        assert_eq!(format!("{sparse:?}"), before);
    }
}
