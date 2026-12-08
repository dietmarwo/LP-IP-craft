#![cfg(feature = "highs-layers")]

use lp_ip_craft::{
    Bounds, CancellationToken, CsrMatrix, LpIpSolver, Model, ModelData, Options, Sense, Status,
    VariableKind, evaluate,
};
use lp_ip_craft_native::{NativeOptions, NativeSolver};

fn triangle(infeasible: bool) -> Model {
    let rows = if infeasible {
        Bounds::new(vec![1.; 3], vec![1.; 3])
    } else {
        Bounds::new(vec![1.; 3], vec![2.; 3])
    };
    Model::new(ModelData {
        sense: Sense::Maximize,
        objective: vec![0.; 3],
        objective_offset: -2.5,
        variables: Bounds::new(vec![0.; 3], vec![1.; 3]),
        kinds: vec![VariableKind::Binary; 3],
        matrix: CsrMatrix::new(3, 3, vec![0, 2, 4, 6], vec![0, 1, 0, 2, 1, 2], vec![1.; 6]),
        rows,
    })
    .unwrap()
}

fn solver(threads: usize) -> NativeSolver {
    NativeSolver::new(NativeOptions {
        early_mip_feasibility: true,
        node_limit: Some(12),
        iteration_limit: Some(100),
        tree_threads: threads,
        ..NativeOptions::default()
    })
}

#[test]
fn original_feasibility_and_constant_bound_across_thread_counts() {
    let model = triangle(false);
    for threads in [1, 2, 4, 8] {
        let options = Options {
            threads,
            ..Options::default()
        };
        let result = solver(threads)
            .solve(&model, &options, None, &CancellationToken::default())
            .unwrap();
        assert_eq!(result.status, Status::Optimal);
        assert_eq!(result.best_bound, Some(-2.5));
        let point = result.candidate.unwrap();
        assert!(
            evaluate(&model, &point, &options.tolerances)
                .unwrap()
                .feasible_candidate
        );
        assert!(result.nodes <= 12 && result.iterations <= 100);
        if threads > 1 {
            assert!(
                !result
                    .backend
                    .effective_options
                    .iter()
                    .any(|(name, _)| name == "diagnostics.early_mip_feasibility")
            );
        }
    }
}

#[test]
fn infeasibility_and_cancellation_remain_distinct() {
    let model = triangle(true);
    let options = Options::default();
    let cancel = CancellationToken::default();
    let result = solver(1).solve(&model, &options, None, &cancel).unwrap();
    assert_eq!(result.status, Status::Infeasible);
    assert!(result.candidate.is_none());
    assert!(result.nodes <= 12 && result.iterations <= 100);

    cancel.cancel();
    let result = solver(1).solve(&model, &options, None, &cancel).unwrap();
    assert_eq!(result.status, Status::Cancelled);
    assert_eq!((result.nodes, result.iterations), (0, 0));
    assert!(result.candidate.is_none());
}
