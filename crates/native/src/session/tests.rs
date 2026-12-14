use super::*;
use crate::NativeSolver;
use lp_ip_craft::{LpIpSolver, Sense};

fn model(sense: Sense, costs: Vec<f64>, matrix: CsrMatrix, bounds: Bounds, rows: Bounds) -> Model {
    Model::new(ModelData {
        sense,
        kinds: vec![VariableKind::Continuous; costs.len()],
        objective: costs,
        objective_offset: 0.0,
        variables: bounds,
        matrix,
        rows,
    })
    .unwrap()
}

fn session(model: Model) -> LpSession {
    LpSession::new(model, Options::default(), NativeOptions::default()).unwrap()
}

fn solve(session: &mut LpSession) -> SessionResult {
    session
        .solve(&SessionLimits::default(), &CancellationToken::default())
        .unwrap()
}

fn apply(session: &mut LpSession, edits: &[SessionEdit]) {
    let revision = session.revision();
    assert_eq!(session.apply(edits, revision).unwrap(), revision + 1);
}

fn cover() -> Model {
    model(
        Sense::Minimize,
        vec![4.0, 5.0, 8.0],
        CsrMatrix::from_dense(3, 3, &[1., 0., 1., 0., 1., 1., 1., 0., 0.]).unwrap(),
        Bounds::non_negative(3),
        Bounds::new(vec![1., 1., f64::NEG_INFINITY], vec![1., 1., 10.]),
    )
}

fn joint(id: u64, cost: f64) -> SessionColumn {
    SessionColumn {
        id,
        rows: vec![0, 1],
        values: vec![1., 1.],
        cost,
        upper: f64::INFINITY,
    }
}

fn optimal(r: &SessionResult, expected: f64) {
    assert_eq!(r.result.status, Status::Optimal, "{r:?}");
    assert!((r.result.evaluation.as_ref().unwrap().objective - expected).abs() < 1e-7);
    assert!(r.residuals.unwrap().primal < 1e-7);
    assert!(r.result.duals.is_some());
}

fn compare(cold: &mut NativeSolver, session: &mut LpSession) -> SessionResult {
    let result = solve(session);
    let reference = cold
        .solve(
            session.model(),
            &Options::default(),
            None,
            &CancellationToken::default(),
        )
        .unwrap();
    assert_eq!(
        result.result.status,
        reference.status,
        "revision {}: {:?}, reference {reference:?}",
        session.revision(),
        result,
    );
    if let Some(evaluation) = reference.evaluation {
        let objective = result.result.evaluation.as_ref().unwrap().objective;
        assert!(
            (evaluation.objective - objective).abs() <= 1e-7 * (1. + objective.abs()),
            "revision {}: session {objective}, cold {}",
            session.revision(),
            evaluation.objective,
        );
        if let Some(bound) = result.result.best_bound {
            let gap = oriented_gap(session.model().sense(), objective, bound);
            assert!(gap >= -1e-7 * (1. + objective.abs()), "{result:?}");
        }
    }
    result
}

fn oriented_gap(sense: Sense, objective: f64, bound: f64) -> f64 {
    match sense {
        Sense::Minimize => objective - bound,
        Sense::Maximize => bound - objective,
    }
}

fn cold() -> NativeSolver {
    NativeSolver::new(NativeOptions {
        presolve: false,
        decompose: false,
        ..Default::default()
    })
}

#[test]
fn no_op_rhs_append_and_retirement_preserve_the_expected_basis() {
    let mut s = session(cover());
    let first = solve(&mut s);
    optimal(&first, 8.);
    assert_eq!(first.reuse, BasisReuse::Rebuilt);
    apply(&mut s, &[]);
    let no_op = solve(&mut s);
    optimal(&no_op, 8.);
    assert_eq!(no_op.reuse, BasisReuse::Factors);
    assert_eq!(no_op.stats.refactors, first.stats.refactors);
    assert_eq!(no_op.result.iterations, 0);
    assert_eq!(no_op.result.candidate, first.result.candidate);

    apply(&mut s, &[SessionEdit::Append(vec![joint(12, 10.)])]);
    let nonimproving = solve(&mut s);
    optimal(&nonimproving, 8.);
    assert_eq!(nonimproving.reuse, BasisReuse::Factors);
    assert_eq!(nonimproving.stats.refactors, first.stats.refactors);
    assert_eq!(nonimproving.result.iterations, 0);

    apply(&mut s, &[SessionEdit::Append(vec![joint(21, 7.)])]);
    let improving = solve(&mut s);
    optimal(&improving, 7.);
    assert_eq!(improving.result.candidate.as_ref().unwrap()[4], 1.);
    assert_eq!(improving.result.duals.as_ref().unwrap().row_duals.len(), 3);
    assert_eq!(improving.stats.rebuilds, 1);
    assert!(improving.stats.warm_pivots > 0);

    apply(&mut s, &[SessionEdit::Disable(21)]);
    optimal(&solve(&mut s), 8.);
    let compact = s.compact(s.revision()).unwrap();
    assert_eq!(
        compact.old_to_new,
        [Some(0), Some(1), Some(2), Some(3), None]
    );
    assert_eq!(s.column_ids(), [0, 1, 2, 12]);
    assert!(
        s.apply(&[SessionEdit::Append(vec![joint(21, 1.)])], s.revision())
            .is_err()
    );
    let result = solve(&mut s);
    assert_eq!(result.reuse, BasisReuse::Rebuilt);
    optimal(&result, 8.);
    assert_eq!(result.revision, compact.revision);

    apply(
        &mut s,
        &[SessionEdit::RowBounds {
            row: 0,
            lower: 2.,
            upper: 2.,
        }],
    );
    let rhs = solve(&mut s);
    optimal(&rhs, 12.);
    assert_eq!(rhs.stats.rebuilds, 2);
    apply(&mut s, &[SessionEdit::Objective { id: 0, cost: 7. }]);
    optimal(&solve(&mut s), 15.);
}

#[test]
fn validation_is_atomic_and_invalid_basis_mapping_has_one_clean_retry() {
    let mut s = session(cover());
    let initial = s.model().clone();
    let first = solve(&mut s);
    for edits in [
        vec![SessionEdit::ObjectiveOffset(3.), SessionEdit::Disable(99)],
        vec![
            SessionEdit::Append(vec![joint(13, 5.)]),
            SessionEdit::VariableBounds {
                id: 13,
                lower: 2.,
                upper: 1.,
            },
        ],
        vec![SessionEdit::Append(vec![joint(13, 5.), joint(13, 6.)])],
        vec![SessionEdit::Objective {
            id: 2,
            cost: f64::NAN,
        }],
        vec![SessionEdit::RowBounds {
            row: 2,
            lower: f64::INFINITY,
            upper: f64::INFINITY,
        }],
    ] {
        assert!(s.apply(&edits, 0).is_err());
        assert_eq!(s.revision(), 0);
        assert_eq!(s.model(), &initial);
    }
    assert!(s.apply(&[], 1).is_err());
    assert_eq!(s.stats(), first.stats);
    s.lp.as_mut().unwrap().corrupt_session_basis();
    let recovered = solve(&mut s);
    optimal(&recovered, 8.);
    assert_eq!(recovered.reuse, BasisReuse::Rebuilt);
    assert_eq!(recovered.stats.recoveries, 1);
    assert_eq!(recovered.stats.rebuilds, 2);
    assert_eq!(solve(&mut s).reuse, BasisReuse::Factors);
}

#[test]
fn rejection_of_an_optimum_retries_the_canonical_lp_once() {
    let mut s = session(model(
        Sense::Minimize,
        vec![1.],
        CsrMatrix::from_dense(0, 1, &[]).unwrap(),
        Bounds::new(vec![0.], vec![10.]),
        Bounds::free(0),
    ));
    let first = solve(&mut s);
    optimal(&first, 0.);
    s.lp.as_mut().unwrap().corrupt_session_cost();
    let recovered = solve(&mut s);
    optimal(&recovered, 0.);
    assert_eq!(recovered.reuse, BasisReuse::Rebuilt);
    assert_eq!(recovered.stats.recoveries, 1);
}

#[test]
fn limits_drop_partial_state_and_never_return_the_previous_revision() {
    let n = 8;
    let mut diagonal = vec![0.; n * n];
    for i in 0..n {
        diagonal[i * n + i] = 1.;
    }
    let mut s = session(model(
        Sense::Minimize,
        vec![1.; n],
        CsrMatrix::from_dense(n, n, &diagonal).unwrap(),
        Bounds::new(vec![0.; n], vec![1.; n]),
        Bounds::free(n),
    ));
    let mut cancelled_session = session(s.model().clone());
    optimal(&solve(&mut s), 0.);
    let edits: Vec<_> = (0..n)
        .map(|row| SessionEdit::RowBounds {
            row,
            lower: 0.5,
            upper: 0.5,
        })
        .collect();
    apply(&mut s, &edits);
    let cancel = CancellationToken::default();
    cancel.cancel();
    let cancelled = s.solve(&SessionLimits::default(), &cancel).unwrap();
    assert_eq!(cancelled.result.status, Status::Cancelled);
    assert_eq!(cancelled.revision, 1);
    assert!(cancelled.result.candidate.is_none() && cancelled.result.duals.is_none());
    assert_eq!(cancelled.reuse, BasisReuse::None);
    let timed = s
        .solve(
            &SessionLimits {
                time_limit_seconds: Some(0.),
                ..Default::default()
            },
            &CancellationToken::default(),
        )
        .unwrap();
    assert_eq!(timed.result.status, Status::TimeLimit);
    assert!(timed.result.best_bound.is_none());
    let limited = s
        .solve(
            &SessionLimits {
                iteration_limit: Some(1),
                ..Default::default()
            },
            &CancellationToken::default(),
        )
        .unwrap();
    assert_eq!(limited.result.status, Status::IterationLimit);
    assert_eq!(limited.result.iterations, 1);
    assert!(limited.result.candidate.is_none() && limited.result.duals.is_none());
    assert!(limited.result.best_bound.is_none() && limited.residuals.is_none());
    assert_eq!(limited.stats.recoveries, 0);
    let rebuilt = solve(&mut s);
    assert_eq!(rebuilt.reuse, BasisReuse::Rebuilt);
    optimal(&rebuilt, n as f64 * 0.5);

    optimal(&solve(&mut cancelled_session), 0.);
    apply(&mut cancelled_session, &edits);
    cancelled_session
        .lp
        .as_mut()
        .unwrap()
        .cancel_after_session_pivot();
    let cancel = CancellationToken::default();
    let cancelled = cancelled_session
        .solve(&SessionLimits::default(), &cancel)
        .unwrap();
    assert_eq!(cancelled.result.status, Status::Cancelled, "{cancelled:?}");
    assert_eq!(cancelled.result.iterations, 1);
    assert!(cancelled.result.candidate.is_none() && cancelled.result.duals.is_none());
    assert!(cancelled.result.best_bound.is_none() && cancelled.residuals.is_none());
    assert_eq!(cancelled.stats.recoveries, 0);
    let rebuilt = solve(&mut cancelled_session);
    assert_eq!(rebuilt.reuse, BasisReuse::Rebuilt);
    optimal(&rebuilt, n as f64 * 0.5);
}

#[test]
fn infeasible_and_unbounded_revisions_clear_optimal_outputs() {
    let mut s = session(cover());
    optimal(&solve(&mut s), 8.);
    apply(&mut s, &[SessionEdit::Disable(0), SessionEdit::Disable(2)]);
    let infeasible = solve(&mut s);
    assert_eq!(
        infeasible.result.status,
        Status::Infeasible,
        "{infeasible:?}"
    );
    assert!(infeasible.result.candidate.is_none() && infeasible.result.duals.is_none());
    assert!(infeasible.result.best_bound.is_none());
    apply(&mut s, &[SessionEdit::Append(vec![joint(10, 7.)])]);
    optimal(&solve(&mut s), 7.);

    let mut s = session(model(
        Sense::Minimize,
        vec![1.],
        CsrMatrix::from_dense(0, 1, &[]).unwrap(),
        Bounds::non_negative(1),
        Bounds::free(0),
    ));
    optimal(&solve(&mut s), 0.);
    apply(&mut s, &[SessionEdit::Objective { id: 0, cost: -1. }]);
    let unbounded = solve(&mut s);
    assert_eq!(unbounded.result.status, Status::Unbounded, "{unbounded:?}");
    assert!(unbounded.result.best_bound.is_none() && unbounded.result.duals.is_none());
    apply(
        &mut s,
        &[SessionEdit::VariableBounds {
            id: 0,
            lower: 0.,
            upper: 3.,
        }],
    );
    optimal(&solve(&mut s), -3.);
}

fn next(seed: &mut u64, modulus: u64) -> u64 {
    *seed = seed.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1);
    (*seed >> 32) % modulus
}

#[test]
fn one_thousand_seeded_fixed_matrix_revisions_match_cold() {
    let mut seed = 6_128;
    let mut cold = cold();
    for family in 0..4 {
        let (a, b) = if family == 2 {
            (2f64.powi(14), 2f64.powi(-15))
        } else {
            (1., 1.)
        };
        let sense = if family % 2 == 0 {
            Sense::Minimize
        } else {
            Sense::Maximize
        };
        let mut s = session(model(
            sense,
            vec![1., 2., 1.],
            CsrMatrix::from_dense(3, 3, &[a, a, 0., 0., b, b, 1., 1., 0.]).unwrap(),
            Bounds::new(vec![0.; 3], vec![3.; 3]),
            Bounds::new(vec![a, b, f64::NEG_INFINITY], vec![a, 4. * b, 8.]),
        ));
        compare(&mut cold, &mut s);
        for _ in 0..250 {
            let rhs = next(&mut seed, 15) as f64 / 2.;
            let upper = next(&mut seed, 7) as f64 / 2.;
            let cost = next(&mut seed, 21) as f64 / 4. - 2.5;
            let mut edits = vec![
                SessionEdit::RowBounds {
                    row: 0,
                    lower: rhs * a,
                    upper: rhs * a,
                },
                SessionEdit::VariableBounds {
                    id: 1,
                    lower: 0.,
                    upper,
                },
            ];
            if family != 1 {
                edits.push(SessionEdit::Objective { id: 1, cost });
            }
            apply(&mut s, &edits);
            compare(&mut cold, &mut s);
        }
        assert!(s.stats.factor_reuses > 0, "{:?}", s.stats());
        assert!(s.stats.rebuilds < 10, "{:?}", s.stats());
    }
}

#[test]
fn fifty_growing_matrices_across_twenty_revisions_match_cold() {
    let mut seed = 6_208;
    let mut cold = cold();
    for _ in 0..50 {
        let mut s = session(cover());
        let mut previous = compare(&mut cold, &mut s)
            .result
            .evaluation
            .unwrap()
            .objective;
        for step in 1..=20_u64 {
            let id = 100 + step;
            let pattern = next(&mut seed, 3);
            let rows = match pattern {
                0 => vec![0],
                1 => vec![1],
                _ => vec![0, 1],
            };
            let values = vec![1.; rows.len()];
            let cost = (next(&mut seed, 3401) as f64 - 1200.) / 100.;
            let edit = SessionEdit::Append(vec![SessionColumn {
                id,
                rows,
                values,
                cost,
                upper: 1.,
            }]);
            apply(&mut s, &[edit]);
            let next_value = compare(&mut cold, &mut s)
                .result
                .evaluation
                .unwrap()
                .objective;
            assert!(next_value <= previous + 1e-7);
            previous = next_value;
            if [5, 12, 20].contains(&step) {
                let snapshot = s.column_ids().to_vec();
                let retirements: Vec<_> = snapshot
                    .into_iter()
                    .filter(|&id| id > 100)
                    .take(if step == 12 { 2 } else { 4 })
                    .map(SessionEdit::Disable)
                    .collect();
                apply(&mut s, &retirements);
                compare(&mut cold, &mut s);
                s.compact(s.revision()).unwrap();
                previous = compare(&mut cold, &mut s)
                    .result
                    .evaluation
                    .unwrap()
                    .objective;
            }
        }
    }
}

#[test]
fn independent_streams_preserve_order_and_failed_edits_keep_the_revision() {
    let streams = vec![
        vec![
            vec![SessionEdit::ObjectiveOffset(3.)],
            vec![SessionEdit::Disable(100)],
            vec![SessionEdit::Append(vec![joint(99, 1.)])],
        ],
        vec![
            vec![SessionEdit::Append(vec![joint(99, 5.)])],
            vec![SessionEdit::Disable(99)],
        ],
    ];
    let out = solve_streams(
        &cover(),
        &Options::default(),
        &NativeOptions::default(),
        &streams,
        2,
        &SessionLimits::default(),
        &CancellationToken::default(),
    )
    .unwrap();
    optimal(out[0][0].as_ref().unwrap(), 11.);
    assert!(out[0][1].is_err());
    assert_eq!(out[0][2].as_ref().unwrap().revision, 2);
    optimal(out[0][2].as_ref().unwrap(), 4.);
    optimal(out[1][0].as_ref().unwrap(), 5.);
    optimal(out[1][1].as_ref().unwrap(), 8.);
}

#[test]
fn fill_limit_is_respected_without_a_retry() {
    let mut s = LpSession::new(
        cover(),
        Options::default(),
        NativeOptions {
            max_factor_entries: 1,
            ..Default::default()
        },
    )
    .unwrap();
    let err = s
        .solve(&SessionLimits::default(), &CancellationToken::default())
        .unwrap_err();
    assert!(matches!(err, Error::Unsupported(message) if message.contains("max_factor_entries")));
    assert_eq!(s.stats.rebuilds, 1);
    assert_eq!(s.stats.recoveries, 0);
    assert!(s.lp.is_none());
}
