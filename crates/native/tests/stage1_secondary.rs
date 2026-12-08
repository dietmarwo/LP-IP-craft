//! Whole-search checks for root-to-tree cutoff and interrupted frontier handling.
use lp_ip_craft::{
    Bounds, CancellationToken, CsrMatrix, LpIpSolver, Model, ModelData, Options, Sense, Status,
    VariableKind, WarmStart, check,
};
use lp_ip_craft_native::{IncumbentPolicy, NativeOptions, NativeSolver};

#[test]
fn root_cutoff_handoff_keeps_the_bound_and_start_in_original_units() {
    let model = Model::new(ModelData {
        sense: Sense::Minimize,
        objective: vec![0.5, 1.5],
        objective_offset: -5.,
        variables: Bounds::new(vec![0.; 2], vec![1.; 2]),
        kinds: vec![VariableKind::Binary; 2],
        matrix: CsrMatrix::from_dense(1, 2, &[1., 1.]).unwrap(),
        rows: Bounds::new(vec![1.], vec![f64::INFINITY]),
    })
    .unwrap();
    let start = WarmStart::from_primal(vec![1., 0.]);
    let options = Options::default();
    let solve = |policy| {
        NativeSolver::new(NativeOptions {
            incumbent_policy: policy,
            gmi_cuts: true,
            decompose: false,
            ..Default::default()
        })
        .solve(
            &model,
            &options,
            Some(&start),
            &CancellationToken::default(),
        )
        .unwrap()
    };
    let numerical = solve(IncumbentPolicy::Numerical);
    let certified = solve(IncumbentPolicy::Certified);
    assert_eq!(numerical.status, Status::Optimal);
    assert_eq!(certified.status, Status::Optimal);
    let point = numerical.candidate.as_ref().unwrap();
    let evaluated = check::evaluate(&model, point, &options.tolerances).unwrap();
    assert!(evaluated.feasible_candidate);
    assert_eq!(evaluated.objective, -4.5);
    assert!(numerical.best_bound.is_some_and(|bound| bound <= -4.5));
    assert!(
        numerical
            .backend
            .effective_options
            .iter()
            .any(|(key, value)| {
                key == "diagnostics.numerical_cutoff_at_root" && value == "true"
            })
    );
    assert!(
        !certified
            .backend
            .effective_options
            .iter()
            .any(|(key, _)| { key == "diagnostics.numerical_cutoff_at_root" })
    );
}

#[test]
fn hybrid_limits_preserve_unvisited_regions_and_a_checked_incumbent() {
    let model = Model::new(ModelData {
        sense: Sense::Maximize,
        objective: vec![10., 4., 2., 10., 4., 2., 10., 4., 2., 1.],
        objective_offset: 3.5,
        variables: Bounds::new(vec![0.; 10], vec![1.; 10]),
        kinds: vec![VariableKind::Binary; 10],
        matrix: CsrMatrix::from_dense(
            3,
            10,
            &[
                6., 4., 3., 0., 0., 0., 0., 0., 0., 1., 0., 0., 0., 6., 4., 3., 0., 0., 0., 1., 0.,
                0., 0., 0., 0., 0., 6., 4., 3., 1.,
            ],
        )
        .unwrap(),
        rows: Bounds::new(vec![f64::NEG_INFINITY; 3], vec![9.; 3]),
    })
    .unwrap();
    let options = Options::default();
    let start = WarmStart::from_primal(vec![0.; 10]);
    let optimum = (0..1_u16 << 10)
        .map(|mask| {
            (0..10)
                .map(|bit| f64::from((mask >> bit) & 1))
                .collect::<Vec<_>>()
        })
        .map(|point| check::evaluate(&model, &point, &options.tolerances).unwrap())
        .filter(|evaluation| evaluation.feasible_candidate)
        .map(|evaluation| evaluation.objective)
        .fold(f64::NEG_INFINITY, f64::max);
    assert_eq!(optimum, 39.5);
    for policy in [IncumbentPolicy::Certified, IncumbentPolicy::Numerical] {
        for (nodes, pivots, expected) in [
            (Some(0), None, Status::NodeLimit),
            (Some(2), None, Status::NodeLimit),
            (None, Some(5), Status::IterationLimit),
        ] {
            let result = NativeSolver::new(NativeOptions {
                incumbent_policy: policy,
                node_selection: "hybrid".into(),
                plunge_limit: 1,
                presolve: false,
                incumbent_heuristic: false,
                reduced_cost_fixing: false,
                node_limit: nodes,
                iteration_limit: pivots,
                decompose: false,
                ..Default::default()
            })
            .solve(
                &model,
                &options,
                Some(&start),
                &CancellationToken::default(),
            )
            .unwrap();
            assert_eq!(result.status, expected, "{result:?}");
            assert!(
                result.best_bound.is_none_or(|bound| bound >= optimum),
                "{result:?}"
            );
            if nodes == Some(0) {
                assert_eq!(result.best_bound, None);
            }
            assert!(result.evaluation.as_ref().unwrap().feasible_candidate);
        }
    }
}

#[test]
fn numerical_request_keeps_the_configured_component_workers_on_certified_fallback() {
    let model = Model::new(ModelData {
        sense: Sense::Maximize,
        objective: vec![3., 1., 5., 4.],
        objective_offset: -2.,
        variables: Bounds::new(vec![0.; 4], vec![1.; 4]),
        kinds: vec![VariableKind::Binary; 4],
        matrix: CsrMatrix::from_dense(2, 4, &[1., 1., 0., 0., 0., 0., 1., 1.]).unwrap(),
        rows: Bounds::new(vec![f64::NEG_INFINITY; 2], vec![1.; 2]),
    })
    .unwrap();
    for early in [false, true] {
        let result = NativeSolver::new(NativeOptions {
            incumbent_policy: IncumbentPolicy::Numerical,
            decompose: true,
            component_root_loop: early,
            decomposition_min_variables: 1,
            component_parallel_min_entries: 1,
            component_threads: 2,
            ..Default::default()
        })
        .solve(
            &model,
            &Options::default(),
            None,
            &CancellationToken::default(),
        )
        .unwrap();
        assert_eq!(result.status, Status::Optimal);
        assert_eq!(result.evaluation.unwrap().objective, 6.);
        for (key, value) in [
            ("incumbent_policy", "certified"),
            (
                "diagnostics.incumbent.policy_fallback",
                "component_decomposition",
            ),
            ("diagnostics.component_count", "2"),
            ("diagnostics.component_workers", "2"),
        ] {
            assert!(
                result
                    .backend
                    .effective_options
                    .iter()
                    .any(|(k, v)| k == key && v == value),
                "missing {key}={value} for component_root_loop={early}"
            );
        }
    }
}

#[test]
fn reduced_cost_fixings_remain_local_to_the_branch_ancestry() {
    let model = Model::new(ModelData {
        sense: Sense::Maximize,
        objective: vec![10., 8., 3., 17., 19., 12., 6., 1., 13., 16.],
        objective_offset: 0.,
        variables: Bounds::new(vec![0.; 10], vec![1.; 10]),
        kinds: vec![VariableKind::Binary; 10],
        matrix: CsrMatrix::from_dense(
            2,
            10,
            &[
                19., 2., 12., 14., 11., 11., 9., 8., 12., 15., 13., 20., 3., 8., 3., 1., 17., 15.,
                6., 3.,
            ],
        )
        .unwrap(),
        rows: Bounds::new(vec![f64::NEG_INFINITY; 2], vec![57., 34.]),
    })
    .unwrap();
    let options = Options::default();
    let start = WarmStart::from_primal((0..10).map(|j| f64::from((792 >> j) & 1)).collect());
    let best = (0..1_u16 << 10)
        .map(|mask| {
            (0..10)
                .map(|j| f64::from((mask >> j) & 1))
                .collect::<Vec<_>>()
        })
        .map(|point| check::evaluate(&model, &point, &options.tolerances).unwrap())
        .filter(|evaluation| evaluation.feasible_candidate)
        .map(|evaluation| evaluation.objective)
        .fold(f64::NEG_INFINITY, f64::max);
    assert_eq!(best, 68.);
    let result = NativeSolver::new(NativeOptions {
        incumbent_policy: IncumbentPolicy::Certified,
        presolve: false,
        decompose: false,
        incumbent_heuristic: false,
        reduced_cost_fixing: true,
        ..Default::default()
    })
    .solve(
        &model,
        &options,
        Some(&start),
        &CancellationToken::default(),
    )
    .unwrap();
    assert_eq!(result.status, Status::Optimal);
    assert_eq!(result.evaluation.unwrap().objective, best);
    assert!(result.best_bound.is_some_and(|bound| bound >= best));
    assert!(result.backend.effective_options.iter().any(|(key, value)| {
        key == "diagnostics.reduced_cost_fixings" && value.parse::<u64>().unwrap() > 0
    }));
}

#[test]
fn original_root_recovery_respects_a_spent_node_budget() {
    let model = Model::new(ModelData {
        sense: Sense::Maximize,
        objective: vec![0., 0., 0., 2_f64.powi(40)],
        objective_offset: -15.,
        variables: Bounds::new(vec![1., 1., 0., 0.], vec![1.; 4]),
        kinds: vec![VariableKind::Binary; 4],
        matrix: CsrMatrix::new(
            2,
            4,
            vec![0, 3, 5],
            vec![0, 1, 2, 2, 3],
            vec![1e8, -1e8, 2_f64.powi(-24), -1., 1.],
        ),
        rows: Bounds::new(vec![f64::NEG_INFINITY; 2], vec![2_f64.powi(-25), 0.]),
    })
    .unwrap();
    let options = Options::default();
    let start = WarmStart::from_primal(vec![1.; 4]);
    let result = NativeSolver::new(NativeOptions {
        incumbent_policy: IncumbentPolicy::Certified,
        node_limit: Some(1),
        ..Default::default()
    })
    .solve(
        &model,
        &options,
        Some(&start),
        &CancellationToken::default(),
    )
    .unwrap();
    assert_eq!(result.status, Status::NodeLimit, "{}", result.message);
    assert_eq!(result.nodes, 1);
    assert!(
        result
            .evaluation
            .is_some_and(|evaluation| evaluation.feasible_candidate)
    );
    assert!(result.best_bound.is_none_or(|bound| bound >= -15.));
    assert!(result.backend.effective_options.iter().any(|(key, value)| {
        key == "diagnostics.failure_site" && value == "original_root_objective_check"
    }));
}
