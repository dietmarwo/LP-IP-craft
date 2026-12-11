use lp_ip_craft::{
    Bounds, CancellationToken, CsrMatrix, Error, LpIpSolver, Model, ModelData, Options, Sense,
    StartStatus, Status, VariableKind, WarmStart, check,
};
use lp_ip_craft_highs::{HighsRustMipSolver, HighsRustSerialMipSolver, HighsRustSolver};
use lp_ip_craft_native::NativeSolver;

fn fixture(sense: Sense, costs: Vec<f64>, upper: Vec<f64>, row: Bounds) -> Model {
    let n = costs.len();
    let m = row.len();
    let values = if m == 0 { vec![] } else { vec![1., 2.] };
    Model::new(ModelData {
        sense,
        objective: costs,
        objective_offset: 7.,
        variables: Bounds::new(vec![0.; n], upper),
        kinds: vec![VariableKind::Continuous; n],
        matrix: CsrMatrix::from_dense(m, n, &values).unwrap(),
        rows: row,
    })
    .unwrap()
}

fn bounded(sense: Sense) -> Model {
    let costs = if sense == Sense::Minimize {
        vec![-3., -2.]
    } else {
        vec![3., 2.]
    };
    fixture(sense, costs, vec![5., 5.], Bounds::new(vec![0.], vec![3.]))
}

#[test]
fn original_sense_duals_and_bound_agree_with_native() {
    for sense in [Sense::Minimize, Sense::Maximize] {
        let options = Options::default();
        let token = CancellationToken::default();
        for model in [
            bounded(sense),
            fixture(sense, vec![1., -2.], vec![4., 5.], Bounds::fixed(vec![3.])),
            fixture(sense, vec![1., -2.], vec![4., 5.], Bounds::free(0)),
        ] {
            let actual = HighsRustSolver::default()
                .solve(&model, &options, None, &token)
                .unwrap();
            let native = NativeSolver::default()
                .solve(&model, &options, None, &token)
                .unwrap();
            assert_eq!(actual.status, Status::Optimal, "{}", actual.message);
            assert_eq!(actual.status, native.status);
            let point = actual.candidate.as_deref().unwrap();
            let audit = check::evaluate(&model, point, &options.tolerances).unwrap();
            assert!(audit.feasible_candidate);
            let duals = actual.duals.as_ref().unwrap();
            assert!(check::lp_residuals(&model, point, duals).unwrap().max() < 1e-10);
            assert!((audit.objective - native.evaluation.unwrap().objective).abs() < 1e-9);
            let bound = actual.best_bound.unwrap();
            assert!((audit.objective - bound).abs() < 1e-9);
            match sense {
                Sense::Minimize => assert!(bound <= audit.objective),
                Sense::Maximize => assert!(bound >= audit.objective),
            }
        }
        let result = HighsRustSolver::default()
            .solve(&bounded(sense), &options, None, &token)
            .unwrap();
        let row_dual = result.duals.unwrap().row_duals[0];
        assert_eq!(row_dual, if sense == Sense::Minimize { -3. } else { 3. });
    }
}

#[test]
fn terminal_statuses_and_limits() {
    let options = Options::default();
    let token = CancellationToken::default();
    let optimal = bounded(Sense::Maximize);
    let infeasible = fixture(
        Sense::Minimize,
        vec![1., 1.],
        vec![1., 1.],
        Bounds::fixed(vec![4.]),
    );
    let unbounded = fixture(
        Sense::Maximize,
        vec![1., 0.],
        vec![f64::INFINITY; 2],
        Bounds::free(0),
    );
    let solve = |solver: &mut HighsRustSolver, model: &Model| {
        let result = solver.solve(model, &options, None, &token).unwrap();
        if let Some(point) = &result.candidate {
            assert!(
                check::evaluate(model, point, &options.tolerances)
                    .unwrap()
                    .feasible_candidate
            );
        }
        result
    };
    assert_eq!(
        solve(&mut HighsRustSolver::default(), &infeasible).status,
        Status::Infeasible
    );
    assert_eq!(
        solve(&mut HighsRustSolver::default(), &unbounded).status,
        Status::Unbounded
    );
    assert_eq!(
        solve(
            &mut HighsRustSolver {
                iteration_limit: Some(0),
                ..Default::default()
            },
            &optimal
        )
        .status,
        Status::IterationLimit
    );
    assert_eq!(
        solve(
            &mut HighsRustSolver {
                time_limit_seconds: Some(0.),
                ..Default::default()
            },
            &optimal
        )
        .status,
        Status::TimeLimit
    );
    token.cancel();
    assert_eq!(
        solve(&mut HighsRustSolver::default(), &optimal).status,
        Status::Cancelled
    );
    let start = WarmStart::from_primal(vec![f64::NAN, 1.]);
    assert!(matches!(
        HighsRustSolver::default().solve(&optimal, &options, Some(&start), &token),
        Err(Error::InvalidInput(_))
    ));
}

#[test]
fn initial_presolve_observes_cancellation_and_zero_time_before_the_port() {
    let model = bounded(Sense::Minimize);
    let options = Options::default();
    let token = CancellationToken::default();
    let solver = HighsRustSolver {
        time_limit_seconds: Some(0.0),
        ..Default::default()
    };
    let stopped = solver
        .solve_with_initial_presolve(&model, &options, &token)
        .unwrap();
    assert_eq!(stopped.status, Status::TimeLimit);
    assert!(stopped.candidate.is_none());
    token.cancel();
    let stopped = solver
        .solve_with_initial_presolve(&model, &options, &token)
        .unwrap();
    assert_eq!(stopped.status, Status::Cancelled);
    assert!(stopped.candidate.is_none());
}

#[test]
fn configured_presolve_uses_the_cold_path_and_preserves_a_warm_start() {
    let model = bounded(Sense::Minimize);
    let options = Options::default();
    let token = CancellationToken::default();
    let adapter = HighsRustSolver::default();
    let direct = adapter.solve_with_presolve_limit(&model, &options, &token, -1);
    let mut configured = adapter.clone().with_presolve_limit(-1).unwrap();
    let cold = configured.solve(&model, &options, None, &token);
    match (direct, cold) {
        (Ok(direct), Ok(cold)) => {
            assert_eq!(cold.status, Status::Optimal);
            assert_eq!(cold.candidate, direct.candidate);
            assert_eq!(cold.iterations, direct.iterations);
            assert!(
                cold.backend
                    .effective_options
                    .contains(&("presolve".into(), "on".into()))
            );
        }
        (Err(Error::Unsupported(direct)), Err(Error::Unsupported(cold))) => {
            assert!(direct.contains("Phase 9"));
            assert_eq!(cold, direct);
        }
        (direct, cold) => {
            panic!("cold presolve differs between entry points: {direct:?}, {cold:?}")
        }
    }
    let start = WarmStart::from_primal(vec![3.0, 0.0]);
    let warm = configured
        .solve(&model, &options, Some(&start), &token)
        .unwrap();
    assert_eq!(warm.status, Status::Optimal);
    assert!(
        warm.backend
            .effective_options
            .contains(&("presolve".into(), "off".into()))
    );
    assert!(matches!(
        adapter.with_presolve_limit(-2),
        Err(Error::InvalidInput(_))
    ));
}

#[test]
fn rejects_mip_and_lossy_matrix_admission() {
    let model = bounded(Sense::Maximize);
    let mut solver = HighsRustSolver::default();
    let mut mip = model.clone().into_data();
    mip.kinds[0] = VariableKind::Integer;
    assert!(matches!(
        solver.solve(
            &Model::new(mip).unwrap(),
            &Options::default(),
            None,
            &CancellationToken::default()
        ),
        Err(Error::Unsupported(_))
    ));
    let mut tiny = model.into_data();
    tiny.matrix.values[0] = 1e-11;
    assert!(
        matches!(solver.solve(&Model::new(tiny).unwrap(), &Options::default(), None,
        &CancellationToken::default()), Err(Error::Unsupported(message)) if message.contains("removed nonzero"))
    );
}

#[test]
fn standalone_mip_checks_proof_in_original_model_units() {
    let options = Options::default();
    let token = CancellationToken::default();
    let mut solver = HighsRustMipSolver::default();
    for (sense, objective, expected) in [
        (Sense::Minimize, vec![-3.0, -5.0], 8.0),
        (Sense::Maximize, vec![3.0, 5.0], 18.0),
    ] {
        let model = Model::new(ModelData {
            sense,
            objective,
            objective_offset: 13.0,
            variables: Bounds::new(vec![0.0; 2], vec![1.0; 2]),
            kinds: vec![VariableKind::Binary; 2],
            matrix: CsrMatrix::from_dense(1, 2, &[1.0, 1.0]).unwrap(),
            rows: Bounds::new(vec![f64::NEG_INFINITY], vec![1.75]),
        })
        .unwrap();
        let actual = solver.solve(&model, &options, None, &token).unwrap();
        assert_eq!(actual.status, Status::Optimal, "{}", actual.message);
        assert_eq!(actual.candidate, Some(vec![0.0, 1.0]));
        assert_eq!(actual.best_bound, Some(expected));
        assert_eq!(actual.evaluation.unwrap().objective, expected);
        assert!(actual.duals.is_none());
    }
}

#[test]
fn serial_mip_checks_a_fractional_root_in_both_senses() {
    let options = Options::default();
    let token = CancellationToken::default();
    let mut solver = HighsRustSerialMipSolver::default();
    let n = 5;
    let mut entries = [0.0; 25];
    for row in 0..n {
        entries[row * n + row] = 1.0;
        entries[row * n + (row + 1) % n] = 1.0;
    }
    let weights = [5.0, 4.0, 4.0, 4.0, 4.0];
    for (sense, sign) in [(Sense::Minimize, -1.0), (Sense::Maximize, 1.0)] {
        let model = Model::new(ModelData {
            sense,
            objective: weights.iter().map(|weight| sign * weight).collect(),
            objective_offset: 13.0,
            variables: Bounds::new(vec![0.0; n], vec![1.0; n]),
            kinds: vec![VariableKind::Binary; n],
            matrix: CsrMatrix::from_dense(n, n, &entries).unwrap(),
            rows: Bounds::new(vec![f64::NEG_INFINITY; n], vec![1.0; n]),
        })
        .unwrap();
        let solved = solver.solve(&model, &options, None, &token).unwrap();
        assert_eq!(solved.status, Status::Optimal, "{}", solved.message);
        let audit = solved.evaluation.unwrap();
        assert!(audit.feasible_candidate);
        assert_eq!(audit.objective, 13.0 + sign * 9.0);
        assert_eq!(solved.best_bound, Some(audit.objective));
        for (start, expected) in [
            (vec![1.0, 0.0, 1.0, 0.0, 0.0], StartStatus::Submitted),
            (vec![1.0; n], StartStatus::Rejected),
        ] {
            let start = WarmStart::from_primal(start);
            let solved = solver
                .solve(&model, &options, Some(&start), &token)
                .unwrap();
            assert_eq!(solved.status, Status::Optimal, "{}", solved.message);
            assert_eq!(solved.backend.start_status, expected);
            assert_eq!(solved.best_bound, Some(13.0 + sign * 9.0));
        }
        let warm = WarmStart::from_primal(vec![1.0, 0.0, 1.0, 0.0, 0.0]);
        let stopped = HighsRustSerialMipSolver {
            time_limit_seconds: Some(0.0),
            ..Default::default()
        }
        .solve(&model, &options, Some(&warm), &token)
        .unwrap();
        assert_eq!(stopped.status, Status::TimeLimit);
        assert_eq!(stopped.candidate, Some(warm.primal));
        assert_eq!(stopped.best_bound, None);
    }
}
