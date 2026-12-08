use lp_ip_craft::{
    Bounds, CancellationToken, CsrMatrix, Error, LpIpSolver, Model, ModelData, Options, Sense,
    SolveResult, Status, VariableKind, WarmStart, safe_farkas_margin,
};
use lp_ip_craft_native::{NativeOptions, NativeSolver};

fn solve(model: &Model, settings: NativeOptions) -> SolveResult {
    NativeSolver::new(settings)
        .solve(
            model,
            &Options::default(),
            None,
            &CancellationToken::default(),
        )
        .unwrap()
}

fn settings() -> NativeOptions {
    NativeOptions {
        one_sided_mip: true,
        presolve: false,
        ..NativeOptions::default()
    }
}

fn diagnostic<'a>(result: &'a SolveResult, key: &str) -> &'a str {
    &result
        .backend
        .effective_options
        .iter()
        .find(|(k, _)| k == &format!("diagnostics.one_sided_{key}"))
        .unwrap()
        .1
}

// The first variable is a binary setup. Its original domain must be
// covered by both children, regardless of the sign of the continuous column.
fn setup(sense: Sense, open_lower: bool) -> Model {
    let cost_sign = if sense == Sense::Minimize { 1. } else { -1. };
    let x_sign = if open_lower { -1. } else { 1. };
    Model::new(ModelData {
        sense,
        objective: vec![cost_sign, cost_sign * x_sign * 2.],
        objective_offset: cost_sign * 5.,
        variables: if open_lower {
            Bounds::new(vec![0., f64::NEG_INFINITY], vec![1., 0.])
        } else {
            Bounds::new(vec![0., 0.], vec![1., f64::INFINITY])
        },
        kinds: vec![VariableKind::Binary, VariableKind::Continuous],
        matrix: CsrMatrix::from_dense(1, 2, &[3., x_sign * 2.]).unwrap(),
        rows: Bounds::new(vec![2.], vec![f64::INFINITY]),
    })
    .unwrap()
}

#[test]
fn cold_limits_keep_original_bounds_in_both_senses_and_directions() {
    for sense in [Sense::Minimize, Sense::Maximize] {
        let sign = if sense == Sense::Minimize { 1. } else { -1. };
        for lower in [false, true] {
            let model = setup(sense, lower);
            let root = solve(
                &model,
                NativeOptions {
                    node_limit: Some(1),
                    ..settings()
                },
            );
            assert_eq!(root.status, Status::NodeLimit);
            assert_eq!(root.nodes, 1);
            assert_eq!(diagnostic(&root, "tree_open_sides"), "1");
            let b = sign * root.best_bound.unwrap();
            assert!(b <= 17. / 3. && (17. / 3. - b) < 1e-6, "{b}");
            for limit in [2, 3] {
                let r = solve(
                    &model,
                    NativeOptions {
                        node_limit: Some(limit),
                        ..settings()
                    },
                );
                let after = sign * r.best_bound.unwrap();
                assert!(after >= b && after <= 6., "{r:?}");
            }
            let r = solve(&model, settings());
            assert_eq!(r.status, Status::Optimal, "{}", r.message);
            let e = r.evaluation.unwrap();
            assert!(e.feasible_candidate && (sign * e.objective - 6.).abs() < 1e-9);
            assert!(sign * r.best_bound.unwrap() <= 6.);
        }
    }
}

#[test]
fn dyadic_or_shifted_prices_certify_the_original_lp() {
    for (coefficient, rhs, expected_source, objective) in
        [(2., 3., "dyadic", -4.5), (3., 4., "margin_lp", -4.)]
    {
        // c = -3 would give an exact price -1 for coefficient 3, so use
        // cost -1 and 3 x <= 12 to force a rounded adverse residual.
        let (cost, rhs) = if expected_source == "margin_lp" {
            (-1., 3. * rhs)
        } else {
            (-3., rhs)
        };
        let model = Model::new(ModelData {
            sense: Sense::Minimize,
            objective: vec![0., cost],
            objective_offset: 0.,
            variables: Bounds::new(vec![0., 0.], vec![1., f64::INFINITY]),
            kinds: vec![VariableKind::Binary, VariableKind::Continuous],
            matrix: CsrMatrix::from_dense(1, 2, &[0., coefficient]).unwrap(),
            rows: Bounds::new(vec![f64::NEG_INFINITY], vec![rhs]),
        })
        .unwrap();
        let r = solve(&model, settings());
        assert_eq!(
            diagnostic(&r, "root_bound_source"),
            expected_source,
            "{r:?}"
        );
        let b = r.best_bound.unwrap();
        assert!(b <= objective && objective - b < 1e-5, "{r:?}");
        if expected_source == "margin_lp" {
            let charged = diagnostic(&r, "margin_pivots").parse::<u64>().unwrap();
            assert!(charged > 0 && r.iterations >= charged);
            let capped = solve(
                &model,
                NativeOptions {
                    iteration_limit: Some(1),
                    ..settings()
                },
            );
            assert_eq!(capped.status, Status::IterationLimit, "{capped:?}");
            assert_eq!(capped.iterations, 1);
            assert!(capped.best_bound.is_none_or(|b| b <= objective));
        }
    }
}

#[test]
fn rejects_free_continuous_and_infinite_discrete_domains() {
    let base = setup(Sense::Minimize, false);
    let options = Options::default();
    let cancel = CancellationToken::default();
    let admitted = NativeSolver::default()
        .solve(&base, &options, None, &cancel)
        .unwrap();
    assert_eq!(admitted.status, Status::Optimal);
    assert_eq!(diagnostic(&admitted, "admission_fallback"), "true");
    let mut strict = NativeSolver::new(NativeOptions {
        one_sided_mip_fallback: false,
        ..NativeOptions::default()
    });
    let r = strict.solve(&base, &options, None, &cancel);
    assert!(matches!(r, Err(Error::Unsupported(_))));
    let mut data = base.data().clone();
    data.variables.lower[1] = f64::NEG_INFINITY;
    let free = Model::new(data.clone()).unwrap();
    data.variables.lower[1] = 0.;
    data.kinds[1] = VariableKind::Integer;
    let integer = Model::new(data).unwrap();
    for model in [free, integer] {
        assert!(matches!(
            NativeSolver::new(settings()).solve(&model, &options, None, &cancel),
            Err(Error::Unsupported(_))
        ));
    }
}

#[test]
fn infeasible_and_unbounded_need_distinct_evidence() {
    let build = |objective, matrix: &[f64], rows: Bounds| {
        Model::new(ModelData {
            sense: Sense::Minimize,
            objective,
            objective_offset: 0.,
            variables: Bounds::new(vec![0., 0.], vec![1., f64::INFINITY]),
            kinds: vec![VariableKind::Binary, VariableKind::Continuous],
            matrix: CsrMatrix::from_dense(matrix.len() / 2, 2, matrix).unwrap(),
            rows,
        })
        .unwrap()
    };
    let infeasible = build(
        vec![0., 1.],
        &[0., 1., 0., 2.],
        Bounds::new(vec![f64::NEG_INFINITY, 1.], vec![0., f64::INFINITY]),
    );
    let r = solve(&infeasible, settings());
    assert_eq!(r.status, Status::Infeasible, "{r:?}");
    assert_eq!(diagnostic(&r, "farkas_verified"), "1");

    let bad = build(
        vec![0., 0.],
        &[0., 1e-30],
        Bounds::new(vec![1.], vec![f64::INFINITY]),
    );
    assert!(
        safe_farkas_margin(&bad, bad.variables(), &[1.])
            .unwrap()
            .bound
            .is_none(),
        "a small adverse coefficient still ranges to minus infinity",
    );

    let ray = build(vec![0., -1.], &[], Bounds::new(vec![], vec![]));
    let r = solve(&ray, settings());
    assert_eq!(r.status, Status::Unbounded, "{r:?}");
    assert!(r.evaluation.unwrap().feasible_candidate && r.best_bound.is_none());

    let fractional_base = build(vec![0., -1.], &[1., 0.], Bounds::fixed(vec![0.5]));
    let r = solve(&fractional_base, settings());
    assert_eq!(r.status, Status::Unknown, "{r:?}");
    assert!(r.candidate.is_none() && r.best_bound.is_none());
}

#[test]
fn cancellation_retains_a_checked_start_and_zero_budgets_do_no_work() {
    let model = setup(Sense::Minimize, false);
    let token = CancellationToken::default();
    token.cancel();
    let r = NativeSolver::new(settings())
        .solve(
            &model,
            &Options::default(),
            Some(&WarmStart::from_primal(vec![1., 0.])),
            &token,
        )
        .unwrap();
    assert_eq!(r.status, Status::Cancelled);
    assert_eq!(r.nodes, 0);
    assert!(r.evaluation.unwrap().feasible_candidate);
    for (s, status) in [
        (
            NativeOptions {
                time_limit_seconds: Some(0.),
                ..settings()
            },
            Status::TimeLimit,
        ),
        (
            NativeOptions {
                node_limit: Some(0),
                ..settings()
            },
            Status::NodeLimit,
        ),
        (
            NativeOptions {
                iteration_limit: Some(0),
                ..settings()
            },
            Status::IterationLimit,
        ),
    ] {
        let r = solve(&model, s);
        assert_eq!((r.status, r.nodes, r.iterations), (status, 0, 0));
    }
}

#[test]
fn root_reports_the_serial_scope_it_uses() {
    let model = setup(Sense::Minimize, false);
    let result = solve(
        &model,
        NativeOptions {
            one_sided_mip: true,
            ..NativeOptions::default()
        },
    );
    assert_eq!(result.status, Status::Optimal);
    assert_eq!(diagnostic(&result, "tree_open_sides"), "1");
    assert!(
        result
            .backend
            .effective_options
            .iter()
            .any(|(k, v)| k == "decompose" && v == "false")
    );
}
