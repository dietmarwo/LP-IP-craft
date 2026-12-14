use std::sync::Arc;

use lp_ip_craft_native::heuristic_program::{
    Capability, EXAMPLE_JSON, ExecutionEngine, Feature, MAX_SOURCE_BYTES, Operation, SCHEMA_JSON,
    ScoreScratch, compile_heuristic, compile_heuristic_uncached, operation_registry,
};
use lp_ip_craft_native::partition::{
    PartitionFeatures, PartitionLimits, PartitionRelaxation, PartitionSnapshot,
    PartitionStopReason, solve_partition_with_engine,
};
use serde_json::{Value, json};

const TARGET: &str = "exact_cover";

fn source(expression: Value, requires: &[&str], extra: Vec<Value>) -> Value {
    let mut steps = vec![json!({
        "op": "construct", "row": "fewest_candidates", "minimize": expression,
        "restarts": 2, "choice": {"top_k": 2}
    })];
    steps.extend(extra);
    json!({
        "schema": "lp-ip-craft/heuristic/1", "target": TARGET,
        "requires": requires, "steps": steps
    })
}

#[test]
fn example_registry_cache_and_capabilities() {
    let program = compile_heuristic(EXAMPLE_JSON, TARGET).unwrap();
    let equivalent: Value = serde_json::from_str(EXAMPLE_JSON).unwrap();
    let cached = compile_heuristic(&equivalent.to_string(), TARGET).unwrap();
    let cold = compile_heuristic_uncached(EXAMPLE_JSON, TARGET).unwrap();
    assert!(Arc::ptr_eq(&program, &cached));
    assert!(!Arc::ptr_eq(&program, &cold));
    assert_eq!(program.hash(), cold.hash());
    assert_eq!(program.hash().len(), 64);
    assert_eq!(
        program.required_capabilities(),
        &[Capability::RowDuals, Capability::LpPrimal]
    );
    assert_eq!(
        program
            .check_capabilities(&[Capability::RowDuals])
            .unwrap_err()
            .expected,
        "lp_primal"
    );
    assert!(
        program
            .check_capabilities(&[Capability::RowDuals, Capability::LpPrimal])
            .is_ok()
    );
    assert_eq!(program.max_operation_visits(), 66);
    let ids = |engine| {
        program
            .operations(engine)
            .map(Operation::id)
            .collect::<Vec<_>>()
    };
    assert_eq!(
        ids(ExecutionEngine::Reference),
        ids(ExecutionEngine::Bytecode)
    );
    assert_eq!(
        &ids(ExecutionEngine::Bytecode)[..4],
        &["construct", "destroy", "repair", "accept"]
    );
    assert_eq!(ids(ExecutionEngine::Bytecode).len(), 49);

    let schema: Value = serde_json::from_str(SCHEMA_JSON).unwrap();
    let alternatives = schema["$defs"]["operation"]["oneOf"].as_array().unwrap();
    assert_eq!(alternatives.len(), operation_registry().len());
    for operation in operation_registry() {
        let properties = schema["$defs"][operation.id]["properties"]
            .as_object()
            .unwrap();
        assert_eq!(properties.len(), operation.operands.len() + 1);
        assert_eq!(properties["op"]["const"], operation.id);
        assert!(
            operation
                .operands
                .iter()
                .all(|operand| properties.contains_key(operand.name))
        );
    }
}

#[test]
fn rejects_invalid_documents_with_paths() {
    let duplicate = EXAMPLE_JSON.replace("\"top_k\": 3", "\"top_k\": 3, \"top_\\u006b\": 4");
    let error = compile_heuristic(&duplicate, TARGET).unwrap_err();
    assert_eq!(error.path, "$.steps[0].choice.top_k");
    assert_eq!(error.reason, "duplicate key");
    for (expression, expected_path) in [
        (json!(["feature", "reduced_cost"]), "$.steps[0].minimize[1]"),
        (json!(["feature", "row_support"]), "$.steps[0].minimize[1]"),
        (json!(["feature", 0]), "$.steps[0].minimize[1]"),
        (json!(["add", 1]), "$.steps[0].minimize"),
        (json!(["mul", false, 1]), "$.steps[0].minimize[1]"),
        (json!(["div", 1, 0]), "$.steps[0].minimize"),
        (json!(["if", true, false, 0]), "$.steps[0].minimize[3]"),
        (json!(["lt", 0, 1]), "$.steps[0].minimize"),
        (json!(["call_python", "test"]), "$.steps[0].minimize[0]"),
    ] {
        let error =
            compile_heuristic(&source(expression, &[], vec![]).to_string(), TARGET).unwrap_err();
        assert_eq!(error.path, expected_path, "{error}");
    }
    let unknown = EXAMPLE_JSON.replace("\"top_k\": 3", "\"top_k\": 3, \"ignored\": null");
    assert_eq!(
        compile_heuristic(&unknown, TARGET).unwrap_err().path,
        "$.steps[0].choice.ignored"
    );
    for bad in ["1e999", "NaN", "Infinity"] {
        let bad = EXAMPLE_JSON.replace("0.3", bad);
        assert_eq!(
            compile_heuristic(&bad, TARGET).unwrap_err().path,
            "$.steps[0].minimize[2][1]"
        );
    }
    assert_eq!(
        compile_heuristic(EXAMPLE_JSON, "packing").unwrap_err().path,
        "$.target"
    );

    let destroy = json!({"op": "destroy", "order": "highest_cost", "columns": 1});
    let repair = json!({"op": "repair", "method": "exact_cover", "max_columns": 5});
    let accept = json!({"op": "accept", "rule": "strict_improvement"});
    for (bad, path) in [
        (vec![repair.clone()], "$.steps[1]"),
        (vec![destroy.clone()], "$.steps"),
        (vec![destroy.clone(), repair.clone()], "$.steps"),
        (
            vec![json!({"op": "repeat", "max_iterations": 3, "body": [destroy.clone()]})],
            "$.steps[1].body",
        ),
        (
            vec![
                destroy,
                json!({
                    "op": "if", "condition": {"counter": "stall_count", "cmp": "eq", "value": 0},
                    "body": [repair, accept],
                }),
            ],
            "$.steps[2]",
        ),
    ] {
        assert_eq!(
            compile_heuristic(&source(json!(1), &[], bad).to_string(), TARGET)
                .unwrap_err()
                .path,
            path
        );
    }
    let priced_destroy = vec![
        json!({"op": "destroy", "order": "lp_disagreement", "columns": 1}),
        json!({"op": "repair", "method": "exact_cover", "max_columns": 5}),
        json!({"op": "accept", "rule": "strict_improvement"}),
    ];
    let error = compile_heuristic(
        &source(json!(1), &[], priced_destroy.clone()).to_string(),
        TARGET,
    )
    .unwrap_err();
    assert_eq!(error.path, "$.steps[1].order");
    assert_eq!(error.expected, "lp_primal");
    assert!(
        compile_heuristic(
            &source(json!(1), &["lp_primal"], priced_destroy).to_string(),
            TARGET,
        )
        .is_ok()
    );
}

#[test]
fn rejects_source_depth_ast_and_expansion_limits() {
    let long = " ".repeat(MAX_SOURCE_BYTES + 1);
    assert!(
        compile_heuristic(&long, TARGET)
            .unwrap_err()
            .reason
            .contains("source size")
    );
    let nested = format!("{}0{}", "[".repeat(25), "]".repeat(25));
    assert!(
        compile_heuristic(&nested, TARGET)
            .unwrap_err()
            .reason
            .contains("nesting")
    );
    let many_values = format!("[{}0]", "0,".repeat(4096));
    assert!(
        compile_heuristic(&many_values, TARGET)
            .unwrap_err()
            .reason
            .contains("element limit")
    );
    let mut operands = vec![json!("add")];
    operands.resize(513, json!(1));
    let many_operands = source(json!(operands), &[], vec![]).to_string();
    assert!(
        compile_heuristic(&many_operands, TARGET)
            .unwrap_err()
            .reason
            .contains("expression budget")
    );
    let construct = source(json!(1), &[], vec![])["steps"][0].clone();
    let many_ops = source(json!(1), &[], vec![construct.clone(); 128]).to_string();
    assert!(
        compile_heuristic(&many_ops, TARGET)
            .unwrap_err()
            .reason
            .contains("operation budget")
    );
    let repeated = |count, body| json!({"op": "repeat", "max_iterations": count, "body": [body]});
    let excessive = repeated(64, repeated(64, construct.clone()));
    let source_text = source(json!(1), &[], vec![excessive]).to_string();
    assert!(
        compile_heuristic(&source_text, TARGET)
            .unwrap_err()
            .reason
            .contains("visit budget")
    );
    let too_deep = repeated(1, repeated(1, repeated(1, construct)));
    let source_text = source(json!(1), &[], vec![too_deep]).to_string();
    assert!(
        compile_heuristic(&source_text, TARGET)
            .unwrap_err()
            .reason
            .contains("loop depth")
    );
}

#[test]
fn scoring_preserves_lazy_choices_and_arithmetic_order() {
    let expression = json!([
        "if",
        ["lt", ["feature", "cost"], 3],
        ["div", 2, ["feature", "coverage_size"], -5],
        ["add", 1e100, -1e100, ["feature", "conflict_count"]]
    ]);
    let program = compile_heuristic(&source(expression, &[], vec![]).to_string(), TARGET).unwrap();
    for engine in [ExecutionEngine::Reference, ExecutionEngine::Bytecode] {
        let mut scratch = ScoreScratch::default();
        let Operation::Construct { score, .. } = program.operations(engine).next().unwrap() else {
            panic!()
        };
        let mut order = Vec::new();
        let value = score
            .evaluate(
                engine,
                |feature| {
                    order.push(feature);
                    match feature {
                        Feature::Cost => Some(0.0),
                        Feature::CoverageSize => Some(-0.0),
                        _ => None,
                    }
                },
                &mut scratch,
            )
            .unwrap();
        assert_eq!(value, -5.0);
        assert_eq!(order, [Feature::Cost, Feature::CoverageSize]);

        let value = score
            .evaluate(
                engine,
                |feature| match feature {
                    Feature::Cost => Some(3.0),
                    Feature::ConflictCount => Some(0.25),
                    _ => None,
                },
                &mut scratch,
            )
            .unwrap();
        assert_eq!(value, 0.25);
    }

    let overflow = json!([
        "if",
        ["lt", ["feature", "cost"], 0],
        2,
        ["mul", 1e300, 1e300]
    ]);
    let program = compile_heuristic(&source(overflow, &[], vec![]).to_string(), TARGET).unwrap();
    let evaluate = |engine, cost| {
        let Operation::Construct { score, .. } = program.operations(engine).next().unwrap() else {
            panic!()
        };
        score.evaluate(engine, |_| Some(cost), &mut ScoreScratch::default())
    };
    assert_eq!(evaluate(ExecutionEngine::Reference, -1.0).unwrap(), 2.0);
    assert_eq!(evaluate(ExecutionEngine::Bytecode, -1.0).unwrap(), 2.0);
    let error = evaluate(ExecutionEngine::Bytecode, 1.0).unwrap_err();
    assert_eq!(error.reason, "arithmetic overflow");
    assert_eq!(
        evaluate(ExecutionEngine::Reference, 1.0).unwrap_err(),
        error
    );
}

fn model(seed: u64) -> (PartitionSnapshot, Vec<usize>) {
    let rows = 4 + (seed as usize & 1);
    let masks = (1usize..(1 << rows))
        .filter(|mask| seed % 7 != 0 || mask.count_ones() > 1)
        .collect::<Vec<_>>();
    let mut indices = Vec::new();
    let mut indptr = vec![0];
    for &mask in &masks {
        indices.extend((0..rows).filter(|&row| mask & (1 << row) != 0));
        indptr.push(indices.len());
    }
    let costs = masks
        .iter()
        .map(|&mask| {
            let rank = (seed + mask as u64 * 101).wrapping_mul(0x9e3779b97f4a7c15);
            f64::from((rank >> 59) as u8) - 8.0
        })
        .collect();
    let snapshot = PartitionSnapshot {
        model_id: format!("compiler-fixture-{seed}"),
        revision: seed + 1,
        row_ids: (0..rows as u64).map(|row| 2 * row + 7).collect(),
        column_ids: masks.iter().map(|&mask| 1000 - 2 * mask as u64).collect(),
        indptr,
        indices,
        costs,
        incumbent_ids: None,
    };
    (snapshot, masks)
}

fn exact_cost(costs: &[f64], masks: &[usize], free: usize) -> f64 {
    if free == 0 {
        return 0.0;
    }
    let first = free & free.wrapping_neg();
    masks
        .iter()
        .zip(costs)
        .filter(|&(mask, _)| mask & first != 0 && mask & free == *mask)
        .map(|(&mask, &cost)| cost + exact_cost(costs, masks, free ^ mask))
        .fold(f64::INFINITY, f64::min)
}

#[test]
fn nonfinite_scores_leave_the_checked_start_intact() {
    let (snapshot, _) = model(1);
    let start = [*snapshot.column_ids.last().unwrap()];
    let bad = json!(["mul", 1e300, ["add", 1e300, ["feature", "cost"]]]);
    let program = compile_heuristic(&source(bad, &[], vec![]).to_string(), TARGET).unwrap();
    let limits = PartitionLimits {
        time_limit_seconds: None,
        ..PartitionLimits::default()
    };
    for engine in [ExecutionEngine::Reference, ExecutionEngine::Bytecode] {
        let result = solve_partition_with_engine(
            &snapshot,
            Some(&start),
            None,
            &limits,
            42,
            Some(&program),
            engine,
        )
        .unwrap();
        assert_eq!(result.stop_reason, PartitionStopReason::NumericalFailure);
        assert_eq!(result.selected_ids, Some(start.to_vec()));
        assert_eq!(result.objective, snapshot.costs.last().copied());
        assert!(result.diagnostics.start_accepted);
    }
}

#[test]
fn reference_and_bytecode_match_on_1024_generated_policies_and_models() {
    let mut improved = 0;
    for seed in 0..1024_u64 {
        let (snapshot, masks) = model(seed);
        let rows = snapshot.row_ids.len();
        let has_singletons = seed % 7 != 0;
        let (required, feature, bindings) = match seed % 4 {
            1 => {
                let primal = masks
                    .iter()
                    .map(|&mask| f64::from(mask == (1 << rows) - 1))
                    .collect();
                let bindings = PartitionFeatures {
                    model_id: snapshot.model_id.clone(),
                    revision: snapshot.revision,
                    row_ids: snapshot.row_ids.clone(),
                    column_ids: snapshot.column_ids.clone(),
                    convention: PartitionRelaxation::Nonnegative,
                    row_duals: Some(vec![-8.0; rows]),
                    lp_primal: Some(primal),
                };
                (
                    vec!["row_duals", "lp_primal"],
                    json!(["add", ["feature", "reduced_cost"], ["feature", "lp_value"]]),
                    Some(bindings),
                )
            }
            2 if has_singletons => (
                vec!["singleton_savings"],
                json!(["sub", 0, ["feature", "singleton_savings"]]),
                None,
            ),
            _ => (vec![], json!(["feature", "cost"]), None),
        };
        let score = json!([
            "if",
            ["gt", ["feature", "coverage_size"], 1 + seed % 3],
            ["sub", ["mul", -1, feature], ["feature", "conflict_count"]],
            [
                "div",
                ["add", feature, seed as f64 / 1024.0],
                ["sub", ["feature", "coverage_size"], 1],
                seed % 5
            ]
        ]);
        let order = match seed % 4 {
            0 => "highest_cost",
            1 => "lp_disagreement",
            2 => "overlap",
            _ => "random",
        };
        let mut policy = source(
            score,
            &required,
            vec![json!({
                "op": "repeat", "max_iterations": 1 + seed % 3,
                "body": [
                    {"op": "if", "condition": {"counter": "stall_count", "cmp": "lt", "value": seed % 5}, "body": [
                        {"op": "exchange", "max_columns": 24},
                        {"op": "accept", "rule": "strict_improvement"}
                    ]},
                    {"op": "destroy", "order": order, "columns": rows},
                    {"op": "repair", "method": "exact_cover", "max_columns": masks.len()},
                    {"op": "accept", "rule": "strict_improvement"}
                ]
            })],
        );
        policy["steps"][0]["restarts"] = json!(1 + seed % 5);
        policy["steps"][0]["choice"]["top_k"] = json!(1 + seed % 4);
        let program = compile_heuristic_uncached(&policy.to_string(), TARGET).unwrap();
        let limits = PartitionLimits {
            time_limit_seconds: None,
            ..PartitionLimits::default()
        };
        let run = |engine| {
            solve_partition_with_engine(
                &snapshot,
                None,
                bindings.as_ref(),
                &limits,
                seed,
                Some(&program),
                engine,
            )
            .unwrap()
        };
        let reference = run(ExecutionEngine::Reference);
        let bytecode = run(ExecutionEngine::Bytecode);
        assert_eq!(
            reference.stop_reason,
            PartitionStopReason::Completed,
            "seed {seed}"
        );
        assert_eq!(reference.stop_reason, bytecode.stop_reason, "seed {seed}");
        assert_eq!(reference.selected_ids, bytecode.selected_ids, "seed {seed}");
        assert_eq!(reference.objective, bytecode.objective, "seed {seed}");
        assert_eq!(reference.diagnostics, bytecode.diagnostics, "seed {seed}");
        improved += reference.diagnostics.accepted_improvements;

        let objective = reference.objective.unwrap();
        let mut union = 0;
        let mut total = 0.0;
        for id in reference.selected_ids.unwrap() {
            let index = snapshot
                .column_ids
                .iter()
                .position(|&candidate| candidate == id)
                .unwrap();
            assert_eq!(union & masks[index], 0, "seed {seed}");
            union |= masks[index];
            total += snapshot.costs[index];
        }
        assert_eq!(union, (1 << rows) - 1, "seed {seed}");
        assert_eq!(total, objective, "seed {seed}");
        assert_eq!(
            objective,
            exact_cost(&snapshot.costs, &masks, union),
            "seed {seed}"
        );
    }
    assert!(improved > 100);
}

#[test]
fn malformed_policy_mutations_are_handled() {
    let bytes = EXAMPLE_JSON.as_bytes();
    let mut rejected = 0;
    for seed in 0..512 {
        let position = seed * 697 % bytes.len();
        let mut mutated = bytes.to_vec();
        mutated[position] = b"{}[]:,\"-;\n"[seed % 10];
        let mutated = std::str::from_utf8(&mutated).unwrap();
        rejected += usize::from(compile_heuristic(mutated, TARGET).is_err());
    }
    assert!(rejected >= 400);
}
