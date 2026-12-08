#![cfg(feature = "work-budget")]

use lp_ip_craft::{
    Bounds, CancellationToken, CsrMatrix, LpIpSolver, Model, ModelData, Options, Sense,
    SolveResult, Status, VariableKind, WarmStart, check,
};
use lp_ip_craft_native::{NativeOptions, NativeSolver, Stage3Presolve, WorkKind, WorkLimits};

fn model(sense: Sense) -> Model {
    let sign = if sense == Sense::Minimize { 1. } else { -1. };
    // Every pair of the first three columns must cover an edge of a triangle.
    // Column three is fixed at 2 and contributes 4 to the oriented objective.
    Model::new(ModelData {
        sense,
        objective: vec![sign, sign, sign, 2. * sign],
        objective_offset: 7.25,
        variables: Bounds::new(vec![0., 0., 0., 2.], vec![1., 1., 1., 2.]),
        kinds: vec![
            VariableKind::Binary,
            VariableKind::Binary,
            VariableKind::Binary,
            VariableKind::Integer,
        ],
        rows: Bounds::new(vec![3., 5., 7.], vec![f64::INFINITY; 3]),
        matrix: CsrMatrix::from_dense(3, 4, &[1., 1., 0., 1., 1., 0., 1., 2., 0., 1., 1., 3.])
            .unwrap(),
    })
    .unwrap()
}

fn settings() -> NativeOptions {
    NativeOptions {
        stage3_presolve: Stage3Presolve::Full,
        decompose: false,
        mip_diagnostics: true,
        ..NativeOptions::default()
    }
}

fn check_original(model: &Model, result: &SolveResult) {
    let sign = if model.sense() == Sense::Minimize {
        1.
    } else {
        -1.
    };
    let optimum = 7.25 + sign * 6.;
    let audit = check::evaluate(
        model,
        result
            .candidate
            .as_ref()
            .expect("feasible warm start survives"),
        &Options::default().tolerances,
    )
    .unwrap();
    assert!(audit.feasible_candidate);
    assert!(!matches!(
        result.status,
        Status::Infeasible | Status::Unbounded
    ));
    if let Some(bound) = result.best_bound {
        assert!(sign * (bound - optimum) <= 1e-7);
    }
    if result.status == Status::Optimal {
        assert!((audit.objective - optimum).abs() <= 1e-7);
    }
}

#[test]
fn every_work_cut_and_precancel_preserves_original_point_and_bound() {
    let options = Options::default();
    let start = WarmStart::from_primal(vec![1., 1., 1., 2.]);
    for sense in [Sense::Minimize, Sense::Maximize] {
        let model = model(sense);
        let cancel = CancellationToken::default();
        let mut stopped = [0; 3];
        for allowed in 0..=40 {
            let caps = [
                WorkLimits {
                    pivots: allowed,
                    ..Default::default()
                },
                WorkLimits {
                    propagation: allowed,
                    ..Default::default()
                },
                WorkLimits {
                    probes: allowed,
                    ..Default::default()
                },
            ];
            for (i, cap) in caps.into_iter().enumerate() {
                let (result, work) = NativeSolver::new(settings())
                    .solve_with_work_limits(&model, &options, Some(&start), &cancel, cap)
                    .unwrap();
                check_original(&model, &result);
                assert!(work.consumed.pivots <= cap.pivots);
                assert!(work.consumed.propagation <= cap.propagation);
                assert!(work.consumed.probes <= cap.probes);
                if let Some(kind) = work.exhausted {
                    assert_eq!(
                        kind,
                        [WorkKind::Pivot, WorkKind::Propagation, WorkKind::Probe][i]
                    );
                    stopped[i] += 1;
                }
            }
        }
        assert!(stopped.iter().all(|&trips| trips > 0));
        for cap in 0..=8 {
            let native = NativeOptions {
                iteration_limit: Some(cap),
                ..settings()
            };
            let result = NativeSolver::new(native)
                .solve(&model, &options, Some(&start), &cancel)
                .unwrap();
            assert!(result.iterations <= cap);
            check_original(&model, &result);
        }
        cancel.cancel();
        let result = NativeSolver::new(settings())
            .solve(&model, &options, Some(&start), &cancel)
            .unwrap();
        assert_eq!(result.status, Status::Cancelled);
        check_original(&model, &result);
        println!("{sense:?} pivot/propagation/probe stop counts: {stopped:?}");
    }
}
