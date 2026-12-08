//! Exhaustive binary assignment oracle and adversarial original-space starts.
use lp_ip_craft::*;
use lp_ip_craft_native::*;

fn solve(model: &Model, settings: NativeOptions, start: Option<Vec<f64>>) -> SolveResult {
    NativeSolver::new(settings)
        .solve(
            model,
            &Options::default(),
            start.map(WarmStart::from_primal).as_ref(),
            &CancellationToken::default(),
        )
        .unwrap()
}

fn no_false_optimum(result: &SolveResult, sense: Sense, exact: f64) {
    let direction = if sense == Sense::Minimize { 1.0 } else { -1.0 };
    assert_ne!(result.status, Status::Infeasible, "{result:?}");
    if let Some(bound) = result.best_bound {
        assert!(
            direction * (bound - exact) <= 1e-7,
            "bound {bound} excludes exact optimum {exact}: {}",
            result.message,
        );
    }
    if result.status == Status::Optimal {
        let observed = result.evaluation.as_ref().unwrap().objective;
        assert!(
            (observed - exact).abs() <= 1e-7,
            "observed optimal objective {observed}, exact {exact}, bound {:?}: {}",
            result.best_bound,
            result.message,
        );
    }
}

const ROWS: [[i32; 4]; 2] = [[1, 2, 3, 2], [2, -1, 1, 3]];
const COSTS: [[i32; 4]; 3] = [[2, -4, 6, -8], [3, -1, 5, 2], [0, 4, 0, 4]];

#[test]
fn exhaustive_assignments_agree_with_native_optimality() {
    let mut solves = 0;
    for sense in [Sense::Minimize, Sense::Maximize] {
        for offset in [0.0, -19.0, 2_f64.powi(40)] {
            for weights in COSTS {
                for capacity in 2..=7 {
                    for lower in 0..=4 {
                        let mut feasible = (0..16)
                            .map(|mask| std::array::from_fn(|j| (mask >> j) & 1))
                            .filter(|x: &[i32; 4]| {
                                dot(ROWS[0], *x) <= capacity && dot(ROWS[1], *x) >= lower
                            })
                            .map(|x| (dot(weights, x), x))
                            .collect::<Vec<_>>();
                        if feasible.is_empty() {
                            continue;
                        }
                        feasible.sort_by_key(|&(value, _)| {
                            if sense == Sense::Minimize {
                                value
                            } else {
                                -value
                            }
                        });
                        let exact = offset + f64::from(feasible[0].0) * 0.25;
                        let warm = feasible.last().unwrap().1.map(f64::from).to_vec();
                        let model = Model::new(ModelData {
                            sense,
                            objective: weights.map(|cost| f64::from(cost) * 0.25).to_vec(),
                            objective_offset: offset,
                            variables: Bounds::new(vec![0.0; 4], vec![1.0; 4]),
                            kinds: vec![VariableKind::Binary; 4],
                            matrix: CsrMatrix::new(
                                2,
                                4,
                                vec![0, 4, 8],
                                vec![0, 1, 2, 3, 0, 1, 2, 3],
                                ROWS.into_iter().flatten().map(f64::from).collect(),
                            ),
                            rows: Bounds::new(
                                vec![f64::NEG_INFINITY, f64::from(lower)],
                                vec![f64::from(capacity), f64::INFINITY],
                            ),
                        })
                        .unwrap();
                        for start in [None, Some(warm)] {
                            for policy in [IncumbentPolicy::Certified, IncumbentPolicy::Numerical] {
                                let result = solve(
                                    &model,
                                    NativeOptions {
                                        incumbent_policy: policy,
                                        ..Default::default()
                                    },
                                    start.clone(),
                                );
                                assert_eq!(
                                    result.status,
                                    Status::Optimal,
                                    "{policy:?} {sense:?}, objective offset {offset}, costs {weights:?}, capacity {capacity}, lower {lower}, start {start:?}: {}",
                                    result.message,
                                );
                                no_false_optimum(&result, sense, exact);
                                solves += 1;
                            }
                        }
                    }
                }
            }
        }
    }
    assert_eq!(solves, 2088);
    eprintln!("{solves} exact-assignment comparisons passed");
}

fn dot(a: [i32; 4], b: [i32; 4]) -> i32 {
    a.into_iter().zip(b).map(|(a, b)| a * b).sum()
}

#[test]
fn scaled_coupled_row_cannot_publish_a_false_optimum() {
    // x must be 0 mathematically. The small residual at x=1 passes the
    // ordinary checker, while x has zero objective cost. Through y <= x, this
    // admits a wrong assignment whose objective differs by an entire 2^40.
    for (sense, cost) in [
        (Sense::Minimize, -2_f64.powi(40)),
        (Sense::Maximize, 2_f64.powi(40)),
    ] {
        let model = Model::new(ModelData {
            sense,
            objective: vec![0.0, cost],
            objective_offset: 3.5,
            variables: Bounds::new(vec![0.0; 2], vec![1.0; 2]),
            kinds: vec![VariableKind::Binary; 2],
            matrix: CsrMatrix::new(
                2,
                2,
                vec![0, 1, 3],
                vec![0, 0, 1],
                vec![2_f64.powi(-24), -1.0, 1.0],
            ),
            rows: Bounds::new(vec![f64::NEG_INFINITY; 2], vec![2_f64.powi(-25), 0.0]),
        })
        .unwrap();
        let warm = vec![1.0, 1.0];
        assert!(
            evaluate(&model, &warm, &Options::default().tolerances)
                .unwrap()
                .feasible_candidate
        );
        for presolve in [false, true] {
            for limit in [None, Some(0)] {
                let result = solve(
                    &model,
                    NativeOptions {
                        incumbent_policy: IncumbentPolicy::Numerical,
                        presolve,
                        mip_presolve: presolve,
                        node_limit: limit,
                        ..Default::default()
                    },
                    Some(warm.clone()),
                );
                no_false_optimum(&result, sense, 3.5);
            }
        }
    }
}

#[test]
fn continuous_row_residual_cannot_buy_large_objective_improvement() {
    // x<=1/2 and x>=z/4; z=0 and x=1/2 are optimal. The start violates
    // only the first row by 2^-25, exaggerating the improvement by 2^15.
    let sense = Sense::Maximize;
    let model = Model::new(ModelData {
        sense,
        objective: vec![2_f64.powi(40), -1.0],
        objective_offset: -17.0,
        variables: Bounds::new(vec![0.0; 2], vec![1.0; 2]),
        kinds: vec![VariableKind::Continuous, VariableKind::Binary],
        matrix: CsrMatrix::new(2, 2, vec![0, 1, 3], vec![0, 0, 1], vec![1.0, 1.0, -0.25]),
        rows: Bounds::new(vec![f64::NEG_INFINITY, 0.0], vec![0.5, f64::INFINITY]),
    })
    .unwrap();
    let warm = vec![0.5 + 2_f64.powi(-25), 0.0];
    assert!(
        evaluate(&model, &warm, &Options::default().tolerances)
            .unwrap()
            .feasible_candidate
    );
    for presolve in [false, true] {
        let result = solve(
            &model,
            NativeOptions {
                incumbent_policy: IncumbentPolicy::Numerical,
                presolve,
                mip_presolve: presolve,
                ..Default::default()
            },
            Some(warm.clone()),
        );
        no_false_optimum(&result, sense, 2_f64.powi(39) - 17.0);
    }
}

#[test]
fn cancellation_in_a_row_cannot_hide_indirect_binary_objective_error() {
    // The exactly cancelling terms inflate the roundoff scale of the first
    // row. Every variable in that row has zero objective cost. The wrong
    // binary x=1 can still buy a large improvement through the second row.
    let sense = Sense::Maximize;
    let model = Model::new(ModelData {
        sense,
        objective: vec![0.0, 0.0, 0.0, 2_f64.powi(40)],
        objective_offset: -15.0,
        variables: Bounds::new(vec![1.0, 1.0, 0.0, 0.0], vec![1.0; 4]),
        kinds: vec![VariableKind::Binary; 4],
        matrix: CsrMatrix::new(
            2,
            4,
            vec![0, 3, 5],
            vec![0, 1, 2, 2, 3],
            vec![1e8, -1e8, 2_f64.powi(-24), -1.0, 1.0],
        ),
        rows: Bounds::new(vec![f64::NEG_INFINITY; 2], vec![2_f64.powi(-25), 0.0]),
    })
    .unwrap();
    let warm = vec![1.0; 4];
    let evaluation = evaluate(&model, &warm, &Options::default().tolerances).unwrap();
    assert!(evaluation.feasible_candidate);
    assert_eq!(evaluation.row_activity[0], 2_f64.powi(-24));
    for policy in [IncumbentPolicy::Certified, IncumbentPolicy::Numerical] {
        for presolve in [false, true] {
            let result = solve(
                &model,
                NativeOptions {
                    incumbent_policy: policy,
                    presolve,
                    mip_presolve: presolve,
                    ..Default::default()
                },
                Some(warm.clone()),
            );
            eprintln!(
                "cancellation model presolve={presolve} policy={policy:?} status={:?} objective={:?} bound={:?}",
                result.status,
                result.evaluation.as_ref().map(|e| e.objective),
                result.best_bound,
            );
            no_false_optimum(&result, sense, -15.0);
        }
    }
}

#[test]
fn original_recheck_follows_integer_snapping() {
    let sense = Sense::Maximize;
    let model = Model::new(ModelData {
        sense,
        objective: vec![-1.0, 0.0],
        objective_offset: 3.25,
        variables: Bounds::new(vec![0.0; 2], vec![1.0; 2]),
        kinds: vec![VariableKind::Continuous, VariableKind::Binary],
        matrix: CsrMatrix::new(2, 2, vec![0, 2, 3], vec![0, 1, 1], vec![-1.0, 1.0, 1.0]),
        rows: Bounds::new(vec![f64::NEG_INFINITY, 0.5], vec![0.0, f64::INFINITY]),
    })
    .unwrap();
    let mut warm = vec![1.0 - 2_f64.powi(-23), 1.0 - 2_f64.powi(-25)];
    assert!(
        evaluate(&model, &warm, &Options::default().tolerances)
            .unwrap()
            .feasible_candidate
    );
    warm[1] = 1.0;
    assert!(
        !evaluate(&model, &warm, &Options::default().tolerances)
            .unwrap()
            .feasible_candidate
    );
    warm[1] = 1.0 - 2_f64.powi(-25);
    let result = solve(
        &model,
        NativeOptions {
            incumbent_policy: IncumbentPolicy::Numerical,
            ..Default::default()
        },
        Some(warm),
    );
    no_false_optimum(&result, sense, 2.25);
}

#[test]
fn loose_gap_and_unknown_frontier_have_distinct_statuses() {
    // The LP can split all three pair inequalities at [1/2; 3], but the
    // exact binary optimum is one. Use the inferior all-zero warm start.
    let sense = Sense::Maximize;
    let model = Model::new(ModelData {
        sense,
        objective: vec![1.0; 3],
        objective_offset: 16.0,
        variables: Bounds::new(vec![0.0; 3], vec![1.0; 3]),
        kinds: vec![VariableKind::Binary; 3],
        matrix: CsrMatrix::new(3, 3, vec![0, 2, 4, 6], vec![0, 1, 0, 2, 1, 2], vec![1.0; 6]),
        rows: Bounds::new(vec![f64::NEG_INFINITY; 3], vec![1.0; 3]),
    })
    .unwrap();
    let settings = NativeOptions {
        incumbent_policy: IncumbentPolicy::Numerical,
        mip_presolve: false,
        presolve: false,
        mip_relative_gap: Some(0.125),
        ..Default::default()
    };
    let stopped = solve(
        &model,
        NativeOptions {
            node_limit: Some(0),
            ..settings.clone()
        },
        Some(vec![0.0; 3]),
    );
    assert_eq!(stopped.status, Status::NodeLimit, "{}", stopped.message);
    assert_eq!(stopped.best_bound, None);
    assert_eq!(stopped.evaluation.as_ref().unwrap().objective, 16.0);
    let gap = solve(&model, settings, Some(vec![0.0; 3]));
    assert_eq!(gap.status, Status::GapLimit, "{}", gap.message);
    assert!(gap.gap(sense).unwrap().unwrap().relative <= 0.125);
    no_false_optimum(&gap, sense, 17.0);
}

#[test]
fn nearly_dependent_rows_cannot_certify_the_wrong_continuous_face() {
    // Subtracting the two equalities gives 2^-47*y = 0 as an exact
    // binary64-rational identity. This leaves x=1, y=0 as the only face.
    let delta = 2_f64.powi(-47);
    let sense = Sense::Maximize;
    let model = Model::new(ModelData {
        sense,
        objective: vec![0.0, 1.0, 0.0],
        objective_offset: 0.0,
        variables: Bounds::new(vec![0.0; 3], vec![1.0; 3]),
        kinds: vec![
            VariableKind::Continuous,
            VariableKind::Continuous,
            VariableKind::Binary,
        ],
        matrix: CsrMatrix::new(
            2,
            3,
            vec![0, 2, 4],
            vec![0, 1, 0, 1],
            vec![1.0, 1.0, 1.0, 1.0 + delta],
        ),
        rows: Bounds::new(vec![1.0; 2], vec![1.0; 2]),
    })
    .unwrap();
    let mut wrong = [0; 2];
    for warm in [None, Some(vec![0.0, 1.0, 0.0]), Some(vec![1.0, 0.0, 0.0])] {
        if let Some(point) = &warm {
            let e = evaluate(&model, point, &Options::default().tolerances).unwrap();
            assert!(e.feasible_candidate);
            assert_eq!(e.primal_violation, delta * point[1]);
        }
        for presolve in [false, true] {
            for (arm, policy) in [IncumbentPolicy::Certified, IncumbentPolicy::Numerical]
                .into_iter()
                .enumerate()
            {
                let result = solve(
                    &model,
                    NativeOptions {
                        incumbent_policy: policy,
                        presolve,
                        mip_presolve: presolve,
                        ..Default::default()
                    },
                    warm.clone(),
                );
                eprintln!(
                    "ill-conditioned rows: warm={warm:?} presolve={presolve}, policy={policy:?}, status={:?}, objective={:?}, row activity={:?}, residual={:?}, bound={:?}",
                    result.status,
                    result.evaluation.as_ref().map(|e| e.objective),
                    result.evaluation.as_ref().map(|e| &e.row_activity),
                    result.evaluation.as_ref().map(|e| e.primal_violation),
                    result.best_bound,
                );
                assert_ne!(result.status, Status::Infeasible);
                if result.status == Status::Optimal
                    && result.evaluation.as_ref().unwrap().objective != 0.0
                {
                    wrong[arm] += 1;
                }
            }
        }
    }
    assert_eq!(
        wrong, [0; 2],
        "false convergence under the certified or numerical policy in the ill-conditioned fixture"
    );
}

#[test]
fn differently_supported_equalities_cannot_claim_the_wrong_continuous_optimum() {
    // The first two rows imply y=z. Substituting into the third row
    // gives 2^-47*z=0 in exact arithmetic, hence y=z=0.
    let delta = 2_f64.powi(-47);
    let model = Model::new(ModelData {
        sense: Sense::Maximize,
        objective: vec![0.0, 1.0, 0.0, 0.0],
        objective_offset: 0.0,
        variables: Bounds::new(vec![0.0; 4], vec![1.0; 4]),
        kinds: vec![
            VariableKind::Continuous,
            VariableKind::Continuous,
            VariableKind::Continuous,
            VariableKind::Binary,
        ],
        matrix: CsrMatrix::new(
            3,
            4,
            vec![0, 2, 4, 6],
            vec![0, 1, 0, 2, 1, 2],
            vec![1.0, 1.0, 1.0, 1.0, 1.0, -(1.0 + delta)],
        ),
        rows: Bounds::new(vec![1.0, 1.0, 0.0], vec![1.0, 1.0, 0.0]),
    })
    .unwrap();
    let deceptive = vec![0.0, 1.0, 1.0, 0.0];
    let e = evaluate(&model, &deceptive, &Options::default().tolerances).unwrap();
    assert!(e.feasible_candidate);
    assert_eq!(e.primal_violation, delta);
    let mut wrong = [0; 2];
    for warm in [None, Some(deceptive), Some(vec![1.0, 0.0, 0.0, 0.0])] {
        for presolve in [false, true] {
            for (arm, policy) in [IncumbentPolicy::Certified, IncumbentPolicy::Numerical]
                .into_iter()
                .enumerate()
            {
                let result = solve(
                    &model,
                    NativeOptions {
                        incumbent_policy: policy,
                        presolve,
                        mip_presolve: presolve,
                        ..Default::default()
                    },
                    warm.clone(),
                );
                eprintln!(
                    "different-support equalities: warm={warm:?} presolve={presolve}, policy={policy:?}, status={:?}, objective={:?}, row activity={:?}, residual={:?}, bound={:?}",
                    result.status,
                    result.evaluation.as_ref().map(|e| e.objective),
                    result.evaluation.as_ref().map(|e| &e.row_activity),
                    result.evaluation.as_ref().map(|e| e.primal_violation),
                    result.best_bound,
                );
                assert_ne!(result.status, Status::Infeasible);
                if result.status == Status::Optimal
                    && result.evaluation.as_ref().unwrap().objective != 0.0
                {
                    wrong[arm] += 1;
                }
            }
        }
    }
    eprintln!("different-support false-optimality counts [certified, numerical]: {wrong:?}");
    assert_eq!(
        wrong, [0; 2],
        "certified and numerical false-optimality counts"
    );
}

#[test]
fn active_sibling_keeps_the_best_valid_bound_on_interruption() {
    // y<=1+10*x and y<=18-8*x meet at x=17/18. The preferred up
    // branch has exact objective 10, the queued down branch only 1.
    let model = Model::new(ModelData {
        sense: Sense::Maximize,
        objective: vec![0.0, 1.0],
        objective_offset: 0.0,
        variables: Bounds::new(vec![0.0, 0.0], vec![1.0, 20.0]),
        kinds: vec![VariableKind::Binary, VariableKind::Continuous],
        matrix: CsrMatrix::from_dense(2, 2, &[-10.0, 1.0, 8.0, 1.0]).unwrap(),
        rows: Bounds::new(vec![f64::NEG_INFINITY; 2], vec![1.0, 18.0]),
    })
    .unwrap();
    let settings = NativeOptions {
        incumbent_policy: IncumbentPolicy::Numerical,
        node_selection: "hybrid".into(),
        reliability_branching: true,
        branch_probe_proofs: true,
        presolve: false,
        mip_presolve: false,
        decompose: false,
        incumbent_heuristic: false,
        reduced_cost_fixing: false,
        node_limit: Some(3),
        ..Default::default()
    };
    let result = solve(&model, settings, Some(vec![0.0, 0.0]));
    eprintln!(
        "active sibling: {} nodes={} objective={:?} bound={:?}",
        result.message,
        result.nodes,
        result.evaluation.as_ref().map(|e| e.objective),
        result.best_bound
    );
    assert_eq!(result.status, Status::NodeLimit, "{}", result.message);
    assert_eq!(result.evaluation.as_ref().unwrap().objective, 0.0);
    let bound = result.best_bound.unwrap();
    assert!(
        (10.0..=10.000001).contains(&bound),
        "reported upper bound {bound}"
    );
}
