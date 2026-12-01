use lp_ip_craft::*;
use lp_ip_craft_native::*;
#[test]
fn component_reports_have_unique_keys_and_actual_worker_counts() {
    let m = Model::new(ModelData {
        sense: Sense::Maximize,
        objective: vec![3., 2., 5., 1.],
        objective_offset: 0.,
        variables: Bounds::new(vec![0.; 4], vec![1.; 4]),
        kinds: vec![VariableKind::Continuous; 4],
        matrix: CsrMatrix::from_dense(2, 4, &[1., 1., 0., 0., 0., 0., 1., 1.]).unwrap(),
        rows: Bounds::new(vec![f64::NEG_INFINITY; 2], vec![1.5; 2]),
    })
    .unwrap();
    for workers in [1, 2] {
        let r = NativeSolver::new(NativeOptions {
            component_threads: workers,
            decomposition_min_variables: 1,
            component_parallel_min_entries: 0,
            ..Default::default()
        })
        .solve(&m, &Options::default(), None, &CancellationToken::default())
        .unwrap();
        assert_eq!(r.status, Status::Optimal);
        let mut names = std::collections::HashSet::new();
        for (k, _) in &r.backend.effective_options {
            assert!(names.insert(k), "duplicate report key {k}");
        }
        assert_eq!(
            r.backend
                .effective_options
                .iter()
                .find(|(k, _)| k == "diagnostics.component_workers")
                .unwrap()
                .1,
            workers.to_string()
        );
    }
}

/// When not every component finishes, the whole bound is the outward sum of
/// the components' own bounds (a component that did not run contributes its
/// box bound), not the box bound of the whole model.
#[test]
fn stopped_decomposition_keeps_the_component_bounds() {
    // Component A: x0 + x1 >= 1, min 3 x0 + 4 x1 (bound 3). Component B: a
    // knapsack cover whose optimum is 37; the whole optimum is 40.
    let a = [5., 7., 9., 11., 13., 15.];
    let mut dense = vec![0.; 16];
    dense[0] = 1.;
    dense[1] = 1.;
    dense[10..16].copy_from_slice(&a);
    let m = Model::new(ModelData {
        sense: Sense::Minimize,
        objective: vec![3., 4., 6., 8., 11., 13., 16., 18.],
        objective_offset: 0.,
        variables: Bounds::new(vec![0.; 8], vec![1.; 8]),
        kinds: vec![VariableKind::Binary; 8],
        matrix: CsrMatrix::from_dense(2, 8, &dense).unwrap(),
        rows: Bounds::new(vec![1., 31.], vec![f64::INFINITY; 2]),
    })
    .unwrap();
    let solve = |node_limit| {
        NativeSolver::new(NativeOptions {
            node_limit,
            decomposition_min_variables: 1,
            component_threads: 1,
            ..Default::default()
        })
        .solve(&m, &Options::default(), None, &CancellationToken::default())
        .unwrap()
    };
    let full = solve(None);
    assert_eq!(full.status, Status::Optimal);
    assert_eq!(full.evaluation.unwrap().objective, 40.);
    let stopped = solve(Some(1));
    assert_eq!(stopped.status, Status::NodeLimit);
    let bound = stopped.best_bound.unwrap();
    assert!((3. ..=40.).contains(&bound), "{bound}");
}

#[test]
fn stopped_decomposition_completes_points_from_the_start_and_row_less_parts() {
    for sense in [Sense::Minimize, Sense::Maximize] {
        let sign = if sense == Sense::Minimize { 1. } else { -1. };
        let model = Model::new(ModelData {
            sense,
            objective: vec![sign, sign, sign, sign, -3. * sign],
            objective_offset: 10.,
            variables: Bounds::new(vec![0.; 5], vec![1.; 5]),
            kinds: vec![VariableKind::Binary; 5],
            matrix: CsrMatrix::from_dense(2, 5, &[1., 1., 0., 0., 0., 0., 0., 1., 1., 0.]).unwrap(),
            rows: Bounds::new(vec![1.; 2], vec![f64::INFINITY; 2]),
        })
        .unwrap();
        let start = WarmStart::from_primal(vec![1., 0., 1., 0., 1.]);
        let solve = |decompose| {
            NativeSolver::new(NativeOptions {
                decompose,
                decomposition_min_variables: 2,
                component_threads: 1,
                node_limit: Some(1),
                ..Default::default()
            })
            .solve(
                &model,
                &Options::default(),
                Some(&start),
                &CancellationToken::default(),
            )
            .unwrap()
        };
        // With one node, the first component finishes (bound 1), the second
        // stops with only its split start (box bound 0), and the row-less x4
        // is never visited (box bound and best corner -3). The bound is
        // 10 - 2 against the optimum 10 - 1, which the combined point attains.
        let recovered = solve(true);
        let whole = solve(false);
        assert_eq!(recovered.status, Status::NodeLimit);
        assert_eq!(whole.status, Status::Optimal);
        let delta = sign * (recovered.best_bound.unwrap() - (10. - 2. * sign));
        assert!((-1e-12..=0.).contains(&delta), "{delta}");
        let e = recovered.evaluation.unwrap();
        assert!(e.feasible_candidate);
        assert_eq!(e.objective, 10. - sign);
        assert!((whole.evaluation.unwrap().objective - e.objective).abs() < 1e-9);
    }
}
