use lp_ip_craft::{
    Bounds, CancellationToken, CsrMatrix, LpIpSolver, Model, ModelData, Options, Sense,
    SolveResult, StartStatus, Status, VariableKind, WarmStart, evaluate,
};
use lp_ip_craft_native::{NativeOptions, NativeSolver};

fn assignment_model(weights: &[i32], capacities: &[i32], offset: f64) -> Model {
    let cols = weights.len() * capacities.len();
    let rows = weights.len() + capacities.len();
    let mut objective = vec![0.; cols];
    let mut matrix = vec![0.; rows * cols];
    for (item, &weight) in weights.iter().enumerate() {
        for bin in 0..capacities.len() {
            // Use item rows first and reverse the otherwise bin-major columns.
            let j = cols - 1 - (bin * weights.len() + item);
            objective[j] = f64::from(weight);
            matrix[item * cols + j] = 1.;
            matrix[(weights.len() + bin) * cols + j] = f64::from(weight);
        }
    }
    Model::new(ModelData {
        sense: Sense::Maximize,
        objective,
        objective_offset: offset,
        variables: Bounds::new(vec![0.; cols], vec![1.; cols]),
        kinds: vec![VariableKind::Binary; cols],
        matrix: CsrMatrix::from_dense(rows, cols, &matrix).unwrap(),
        rows: Bounds::new(
            vec![f64::NEG_INFINITY; rows],
            [
                vec![1.; weights.len()],
                capacities.iter().copied().map(f64::from).collect(),
            ]
            .concat(),
        ),
    })
    .unwrap()
}

fn solve(model: &Model) -> SolveResult {
    NativeSolver::default()
        .solve(
            model,
            &Options::default(),
            None,
            &CancellationToken::default(),
        )
        .unwrap()
}

fn structural(result: &SolveResult) -> bool {
    result
        .backend
        .effective_options
        .iter()
        .any(|(name, value)| name == "algorithm" && value == "native_multiple_subset_sum")
}

fn assert_optimum(model: &Model, result: &SolveResult, value: f64) {
    assert_eq!(result.status, Status::Optimal);
    assert_eq!(result.best_bound, Some(value));
    let audit = evaluate(
        model,
        result.candidate.as_deref().unwrap(),
        &Options::default().tolerances,
    )
    .unwrap();
    assert!(audit.feasible_candidate);
    assert_eq!(audit.objective, value);
}

#[test]
fn combines_independent_fills_and_keeps_original_coordinates() {
    let model = assignment_model(&[3, 4, 3, 5, 6, 7], &[7, 8, 9], -11.);
    let result = solve(&model);
    assert!(structural(&result));
    assert_optimum(&model, &result, 13.);
    assert_eq!(result.iterations, 0);
}

#[test]
fn rounds_each_bin_to_a_reachable_fill() {
    let model = assignment_model(&[3, 5], &[4, 4, 0], 0.);
    let result = solve(&model);
    // The standalone upper bound 6 uses the sole weight-3 item twice. The
    // fallback retains its original finite-domain optimum.
    assert!(!structural(&result));
    assert_optimum(&model, &result, 3.);

    let model = assignment_model(&[3, 3, 5], &[4, 4, 0], 0.);
    let result = solve(&model);
    assert!(structural(&result));
    assert_optimum(&model, &result, 6.);
}

#[test]
fn negative_capacity_proves_infeasibility() {
    let model = assignment_model(&[7, 6], &[7, -1], 0.);
    let result = solve(&model);
    assert_eq!(result.status, Status::Infeasible);
    assert!(
        result
            .backend
            .effective_options
            .iter()
            .any(|(key, value)| key == "algorithm" && value == "native_nonnegative_row_bound")
    );
    assert!(result.candidate.is_none() && result.best_bound.is_none());
}

#[test]
fn negative_upper_cannot_exclude_a_signed_row() {
    let source = assignment_model(&[4, 6], &[4, -1], 0.);
    let mut data = source.data().clone();
    let first = data.matrix.pattern.indptr[3];
    data.matrix.values[first] = -6.;
    let model = Model::new(data).unwrap();
    let result = solve(&model);
    assert_optimum(&model, &result, 10.);
}

#[test]
fn fallback_preserves_the_fill_bound_under_a_node_limit() {
    let model = assignment_model(&[3, 5], &[4, 4, 0], 0.);
    let mut solver = NativeSolver::new(NativeOptions {
        node_limit: Some(1),
        ..NativeOptions::default()
    });
    let result = solver
        .solve(
            &model,
            &Options::default(),
            None,
            &CancellationToken::default(),
        )
        .unwrap();
    assert!(!structural(&result));
    assert!(
        result
            .backend
            .effective_options
            .iter()
            .any(|(key, value)| key == "diagnostics.subset_sum_upper" && value == "6")
    );
    assert!(
        result
            .best_bound
            .is_some_and(|bound| (3. ..=6.).contains(&bound))
    );
    assert!(result.evaluation.is_some_and(|e| e.feasible_candidate));

    let model = assignment_model(&[3, 5], &[513], 0.);
    let result = solve(&model);
    assert!(!structural(&result));
    assert_optimum(&model, &result, 8.);
}

#[test]
fn incomplete_item_graph_uses_the_general_solver() {
    let model = assignment_model(&[3, 3, 5], &[4, 4], 0.);
    let mut data = model.data().clone();
    let first_item = data.matrix.pattern.indptr[0];
    data.matrix.values[first_item] = 0.;
    let model = Model::new(data).unwrap();
    let result = solve(&model);
    assert!(!structural(&result));
    assert_optimum(&model, &result, 6.);
}

#[test]
fn honours_presolve_flag_start_and_zero_budget() {
    let model = assignment_model(&[3, 3, 5], &[4, 4], 0.);
    let options = Options::default();
    let cancel = CancellationToken::default();
    let warm = WarmStart::from_primal(vec![0.; model.n()]);
    let result = NativeSolver::default()
        .solve(&model, &options, Some(&warm), &cancel)
        .unwrap();
    assert!(!structural(&result));
    assert_eq!(result.backend.start_status, StartStatus::Evaluated);
    assert_optimum(&model, &result, 6.);

    let mut disabled = NativeSolver::new(NativeOptions {
        presolve: false,
        ..NativeOptions::default()
    });
    let result = disabled.solve(&model, &options, None, &cancel).unwrap();
    assert!(!structural(&result));
    assert_optimum(&model, &result, 6.);

    let mut stopped = NativeSolver::new(NativeOptions {
        time_limit_seconds: Some(0.),
        ..NativeOptions::default()
    });
    let result = stopped.solve(&model, &options, None, &cancel).unwrap();
    assert_eq!(result.status, Status::TimeLimit);
    assert!(!structural(&result));
}

fn exhaustive(weights: &[i32], capacities: &mut [i32]) -> i32 {
    let Some((&weight, rest)) = weights.split_first() else {
        return 0;
    };
    let mut best = exhaustive(rest, capacities);
    for bin in 0..capacities.len() {
        if capacities[bin] >= weight {
            capacities[bin] -= weight;
            best = best.max(weight + exhaustive(rest, capacities));
            capacities[bin] += weight;
        }
    }
    best
}

#[test]
fn checks_fast_path_and_fallback_against_enumeration() {
    let mut n = 1u64;
    let mut fast = 0;
    for _ in 0..40 {
        let mut digit = |range: u64| {
            n = n.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1);
            ((n >> 32) % range) as i32
        };
        let weights: Vec<_> = (0..5).map(|_| 2 + digit(6)).collect();
        let mut capacities: Vec<_> = (0..3).map(|_| 2 + digit(9)).collect();
        let model = assignment_model(&weights, &capacities, 0.);
        let exact = exhaustive(&weights, &mut capacities);
        let result = solve(&model);
        assert_optimum(&model, &result, f64::from(exact));
        fast += usize::from(structural(&result));
    }
    assert!((1..40).contains(&fast));
}
