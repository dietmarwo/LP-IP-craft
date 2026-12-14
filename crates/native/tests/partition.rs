use lp_ip_craft::{Bounds, CancellationToken, CsrMatrix, Model, ModelData, Sense, VariableKind};
use lp_ip_craft_native::heuristic_program::{ExecutionEngine, compile_heuristic};
use lp_ip_craft_native::partition::{
    DestroyOrder, PartitionFeatures, PartitionLimits, PartitionOperation, PartitionRelaxation,
    PartitionScoring, PartitionSnapshot, PartitionStatus, PartitionStopReason, RepairMethod,
    solve_partition, solve_partition_direct, solve_partition_with_engine,
};

fn snapshot(rows: usize, columns: &[(Vec<usize>, f64)]) -> PartitionSnapshot {
    let mut indptr = vec![0];
    let mut indices = Vec::new();
    for (support, _) in columns {
        indices.extend(support);
        indptr.push(indices.len());
    }
    PartitionSnapshot {
        model_id: "fixture".into(),
        revision: 3,
        row_ids: (0..rows as u64).map(|row| 1005 - 11 * row).collect(),
        column_ids: (0..columns.len() as u64)
            .map(|column| 71 + 17 * column)
            .collect(),
        indptr,
        indices,
        costs: columns.iter().map(|&(_, cost)| cost).collect(),
        incumbent_ids: None,
    }
}

fn limits() -> PartitionLimits {
    PartitionLimits {
        time_limit_seconds: None,
        ..PartitionLimits::default()
    }
}

fn policy(steps: &str, requires: &str) -> String {
    format!(
        r#"{{"schema":"lp-ip-craft/heuristic/1","target":"exact_cover","requires":{requires},"steps":{steps}}}"#
    )
}

fn exact_repair() -> &'static str {
    r#"[
        {"op":"destroy","order":"highest_cost","columns":12},
        {"op":"repair","method":"exact_cover","max_columns":500},
        {"op":"accept","rule":"strict_improvement"}
    ]"#
}

fn oracle(rows: usize, columns: &[(Vec<usize>, f64)]) -> f64 {
    let mut best = f64::INFINITY;
    for subset in 0..(1_u64 << columns.len()) {
        let mut cover = vec![0; rows];
        let mut cost = 0.0;
        for (column, (support, value)) in columns.iter().enumerate() {
            if subset & (1 << column) == 0 {
                continue;
            }
            cost += value;
            for &row in support {
                cover[row] += 1;
            }
        }
        if cover.iter().all(|&count| count == 1) {
            best = best.min(cost);
        }
    }
    best
}

fn assert_cover(model: &PartitionSnapshot, selected: &[u64], objective: f64) {
    let mut cover = vec![0; model.row_ids.len()];
    let mut cost = 0.0;
    for &id in selected {
        let column = model
            .column_ids
            .iter()
            .position(|&value| value == id)
            .unwrap();
        cost += model.costs[column];
        for &row in &model.indices[model.indptr[column]..model.indptr[column + 1]] {
            cover[row] += 1;
        }
    }
    assert!(cover.iter().all(|&count| count == 1));
    assert_eq!(cost, objective);
}

#[test]
fn strict_model_recognition_and_snapshot_validation() {
    for (coefficient, equality, kind, expected) in [
        (1.0, true, VariableKind::Binary, true),
        (1.0 + 1e-12, true, VariableKind::Binary, false),
        (1.0, false, VariableKind::Binary, false),
        (1.0, true, VariableKind::Continuous, false),
    ] {
        let model = Model::new(ModelData {
            sense: Sense::Minimize,
            objective: vec![0.0],
            objective_offset: 0.0,
            variables: Bounds::new(vec![0.0], vec![1.0]),
            kinds: vec![kind],
            matrix: CsrMatrix::new(1, 1, vec![0, 1], vec![0], vec![coefficient]),
            rows: Bounds::new(vec![if equality { 1.0 } else { 0.0 }], vec![1.0]),
        })
        .unwrap();
        assert_eq!(
            PartitionSnapshot::from_model(&model, "one".into(), 0, vec![7], vec![19]).is_ok(),
            expected
        );
    }
    let mut malformed = snapshot(2, &[(vec![1, 0], 0.0)]);
    assert!(solve_partition(&malformed, None, None, &limits(), 0, None).is_err());
    malformed.indices = vec![0, 1];
    malformed.indptr = vec![0, 3];
    assert!(solve_partition(&malformed, None, None, &limits(), 0, None).is_err());
    malformed.indptr = vec![0, 2];
    malformed.row_ids[1] = malformed.row_ids[0];
    assert!(solve_partition(&malformed, None, None, &limits(), 0, None).is_err());

    let uncovered = snapshot(2, &[(vec![1], -2.0)]);
    let found = solve_partition(&uncovered, None, None, &limits(), 0, None).unwrap();
    assert_eq!(found.status, PartitionStatus::NoIncumbent);
    assert_eq!(found.stop_reason, PartitionStopReason::Completed);
    assert_eq!(found.diagnostics.uncovered_row, Some(uncovered.row_ids[0]));
}

#[test]
fn preprocessing_preserves_forced_chains_disjoint_components_and_stable_ids() {
    let model = snapshot(
        6,
        &[
            (vec![0, 1], 4.0),
            (vec![0, 1], -2.0),
            (vec![1, 2], -10.0),
            (vec![2], 1.0),
            (vec![3, 4, 5], -1.0),
            (vec![3], 7.0),
            (vec![4], 8.0),
            (vec![5], 9.0),
        ],
    );
    let found = solve_partition(&model, None, None, &limits(), 7, None).unwrap();
    assert_eq!(found.objective, Some(-2.0));
    assert_eq!(found.selected_ids, Some(vec![88, 122, 139]));
    assert_eq!(found.diagnostics.duplicate_columns, 1);
    assert_eq!(found.diagnostics.forced_columns, 2);
    assert_eq!(found.diagnostics.components, 1);
}

#[test]
fn bounded_exact_repair_agrees_with_original_exhaustive_oracle() {
    let program = compile_heuristic(&policy(exact_repair(), "[]"), "exact_cover").unwrap();
    let mut seed = 71_u64;
    for fixture in 0..128 {
        let mut columns: Vec<_> = (0..5).map(|row| (vec![row], 7.0)).collect();
        for _ in 0..8 {
            seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1);
            let mask = ((seed >> 48) & 31).max(1);
            let support = (0..5).filter(|row| mask & (1 << row) != 0).collect();
            let cost = ((seed >> 32) % 29) as f64 - 14.0;
            columns.push((support, cost));
        }
        let model = snapshot(5, &columns);
        let start = &model.column_ids[..5];
        let found = solve_partition(
            &model,
            Some(start),
            None,
            &limits(),
            fixture,
            Some(&program),
        )
        .unwrap();
        let objective = oracle(5, &columns);
        assert_eq!(found.objective, Some(objective));
        assert_cover(&model, found.selected_ids.as_deref().unwrap(), objective);
        assert_eq!(found.stop_reason, PartitionStopReason::Completed);
    }
}

#[test]
fn interruption_never_publishes_partial_trial_and_zero_budget_preserves_start() {
    let program = compile_heuristic(&policy(exact_repair(), "[]"), "exact_cover").unwrap();
    let model = snapshot(
        3,
        &[
            (vec![0], 5.0),
            (vec![1], 5.0),
            (vec![2], 5.0),
            (vec![0, 1], -1.0),
            (vec![1, 2], -2.0),
            (vec![0, 1, 2], -3.0),
        ],
    );
    let start = &model.column_ids[..3];
    let full = solve_partition(&model, Some(start), None, &limits(), 0, Some(&program)).unwrap();
    assert_eq!(full.objective, Some(-3.0));
    let mut interrupted_open_trials = 0;
    for max_work in 0..full.diagnostics.work {
        let found = solve_partition(
            &model,
            Some(start),
            None,
            &PartitionLimits {
                max_work,
                ..limits()
            },
            0,
            Some(&program),
        )
        .unwrap();
        assert_eq!(found.stop_reason, PartitionStopReason::WorkLimit);
        assert_eq!(found.objective, Some(15.0));
        assert_eq!(found.selected_ids.as_deref(), Some(start));
        interrupted_open_trials += found.diagnostics.rollbacks;
    }
    assert!(interrupted_open_trials > 10);

    let cancellation = CancellationToken::default();
    cancellation.cancel();
    let found = solve_partition(
        &model,
        Some(start),
        None,
        &PartitionLimits {
            cancellation,
            ..limits()
        },
        0,
        Some(&program),
    )
    .unwrap();
    assert_eq!(found.stop_reason, PartitionStopReason::Cancelled);
    assert_eq!(found.selected_ids.as_deref(), Some(start));
    assert!(found.diagnostics.start_accepted);
}

#[test]
fn direct_and_program_share_construction_decisions() {
    let mut model = snapshot(
        4,
        &[
            (vec![0, 1], -10.0),
            (vec![0, 2], 5.0),
            (vec![1, 3], 4.0),
            (vec![1, 2], 3.0),
            (vec![0, 3], 8.0),
            (vec![0, 2, 3], 12.0),
        ],
    );
    model.row_ids = vec![40, 10, 20, 30];
    let program = compile_heuristic(&policy(r#"[{
        "op":"construct","row":"fewest_candidates","minimize":["feature","cost"],"restarts":1,"choice":{"top_k":1}
    }]"#, "[]"), "exact_cover").unwrap();
    let limits = PartitionLimits {
        construction_restarts: 1,
        improvement_iterations: 0,
        ..limits()
    };
    let direct = solve_partition(&model, None, None, &limits, 91, None).unwrap();
    assert_eq!(direct.objective, Some(11.0));
    assert!(direct.diagnostics.backtracks > 0);
    let typed = solve_partition_direct(
        &model,
        None,
        None,
        &limits,
        91,
        &[PartitionOperation::Construct {
            scoring: PartitionScoring::Cheapest,
            restarts: 1,
            top_k: 1,
        }],
    )
    .unwrap();
    assert_eq!(direct.diagnostics, typed.diagnostics);
    assert_eq!(direct.selected_ids, typed.selected_ids);
    for engine in [ExecutionEngine::Reference, ExecutionEngine::Bytecode] {
        let found =
            solve_partition_with_engine(&model, None, None, &limits, 91, Some(&program), engine)
                .unwrap();
        assert_eq!(direct.diagnostics, found.diagnostics);
        assert_eq!(direct.selected_ids, found.selected_ids);
        assert_eq!(direct.stop_reason, found.stop_reason);
    }
}

#[test]
fn feature_binding_rejects_missing_and_stale_data() {
    let model = snapshot(2, &[(vec![0], 4.0), (vec![1], 5.0), (vec![0, 1], 8.0)]);
    let program = compile_heuristic(&policy(r#"[{
        "op":"construct","row":"fewest_candidates","minimize":["feature","reduced_cost"],"restarts":1,"choice":{"top_k":1}
    }]"#, r#"["row_duals"]"#), "exact_cover").unwrap();
    let mut features = PartitionFeatures {
        model_id: model.model_id.clone(),
        revision: model.revision,
        row_ids: model.row_ids.clone(),
        column_ids: model.column_ids.clone(),
        convention: PartitionRelaxation::Nonnegative,
        row_duals: Some(vec![4.0, 4.0]),
        lp_primal: Some(vec![0.0, 0.0, 1.0]),
    };
    assert!(solve_partition(&model, None, None, &limits(), 0, Some(&program)).is_err());
    let found =
        solve_partition(&model, None, Some(&features), &limits(), 0, Some(&program)).unwrap();
    assert_eq!(found.status, PartitionStatus::Feasible);
    features.revision += 1;
    assert!(solve_partition(&model, None, Some(&features), &limits(), 0, Some(&program)).is_err());
    features.revision = model.revision;
    features.row_ids.swap(0, 1);
    assert!(solve_partition(&model, None, Some(&features), &limits(), 0, Some(&program)).is_err());
    features.row_ids.swap(0, 1);
    features.lp_primal.as_mut().unwrap()[0] = 1.0;
    assert!(solve_partition(&model, None, Some(&features), &limits(), 0, Some(&program)).is_err());
}

#[test]
fn overlap_and_lp_disagreement_free_the_attractive_pair() {
    let model = snapshot(
        3,
        &[
            (vec![0], 100.0),
            (vec![1], 5.0),
            (vec![2], 5.0),
            (vec![1, 2], 2.0),
        ],
    );
    let features = PartitionFeatures {
        model_id: model.model_id.clone(),
        revision: model.revision,
        row_ids: model.row_ids.clone(),
        column_ids: model.column_ids.clone(),
        convention: PartitionRelaxation::Nonnegative,
        row_duals: Some(vec![100.0, 1.0, 1.0]),
        lp_primal: Some(vec![1.0, 0.0, 0.0, 1.0]),
    };
    let start = &model.column_ids[..3];
    let run = |order, features, method, max_columns| {
        solve_partition_direct(
            &model,
            Some(start),
            features,
            &limits(),
            19,
            &[
                PartitionOperation::Destroy { order, columns: 2 },
                PartitionOperation::Repair {
                    method,
                    max_columns,
                },
                PartitionOperation::Accept,
            ],
        )
    };
    let highest = run(
        DestroyOrder::HighestCost,
        None,
        RepairMethod::ExactCover,
        16,
    )
    .unwrap();
    assert_eq!(highest.objective, Some(110.0));
    let overlap = run(DestroyOrder::Overlap, None, RepairMethod::ExactCover, 16).unwrap();
    assert_eq!(overlap.objective, Some(102.0));
    assert!(
        run(
            DestroyOrder::LpDisagreement,
            None,
            RepairMethod::ExactCover,
            16
        )
        .is_err()
    );
    let disagreement = run(
        DestroyOrder::LpDisagreement,
        Some(&features),
        RepairMethod::ResidualMip,
        16,
    )
    .unwrap();
    assert_eq!(disagreement.objective, Some(102.0));
    let capped = run(
        DestroyOrder::LpDisagreement,
        Some(&features),
        RepairMethod::ExactCover,
        2,
    )
    .unwrap();
    assert_eq!(capped.selected_ids.as_deref(), Some(start));
    assert!(capped.diagnostics.truncated_repairs > 0);
    assert!(capped.diagnostics.rollbacks > 0);
}

#[test]
fn ejection_repairs_within_the_union_of_the_removed_incumbent_columns() {
    let model = snapshot(
        4,
        &[
            (vec![0, 1], 9.0),
            (vec![2], 9.0),
            (vec![3], 5.0),
            (vec![0, 2], 1.0),
            (vec![1], 1.0),
            (vec![1, 3], 20.0),
        ],
    );
    let start = &model.column_ids[..3];
    let found = solve_partition_direct(
        &model,
        Some(start),
        None,
        &limits(),
        19,
        &[
            PartitionOperation::Exchange { max_columns: 4 },
            PartitionOperation::Accept,
        ],
    )
    .unwrap();
    assert_eq!(found.objective, Some(7.0));
    assert_eq!(found.trace.last().unwrap().operation, "ejection");
    assert_cover(&model, found.selected_ids.as_deref().unwrap(), 7.0);
}
