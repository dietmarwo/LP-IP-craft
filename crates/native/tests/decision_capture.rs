#![cfg(feature = "decision-capture")]
//! With `decision-capture`, a solve writes one JSON line per search and per
//! decision to `LPIP_DECISION_FILE`. The model is
//! `benchmarks/exact-decisions/models/A.json`, where every decision recorded
//! here was checked with exact SCIP (see that directory's README).
use lp_ip_craft::*;
use lp_ip_craft_native::*;

fn model_a() -> Model {
    Model::new(ModelData {
        sense: Sense::Minimize,
        objective: vec![
            3.0, 3.0, 6.0, 4.0, -1.0, 5.0, -1.0, -1.0, -3.0, 4.0, 1.0, 0.0, -3.75, -3.5,
        ],
        objective_offset: 0.,
        variables: Bounds::new(
            vec![
                0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0,
            ],
            vec![
                1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 4.0, 3.0, 11.5, 10.25,
            ],
        ),
        kinds: vec![
            VariableKind::Binary,
            VariableKind::Binary,
            VariableKind::Binary,
            VariableKind::Binary,
            VariableKind::Binary,
            VariableKind::Binary,
            VariableKind::Binary,
            VariableKind::Binary,
            VariableKind::Binary,
            VariableKind::Binary,
            VariableKind::Integer,
            VariableKind::Integer,
            VariableKind::Continuous,
            VariableKind::Continuous,
        ],
        matrix: CsrMatrix::new(
            8,
            14,
            vec![0, 4, 7, 10, 13, 16, 22, 27, 32],
            vec![
                0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 8, 9, 12, 0, 9, 13, 0, 4, 8, 10, 12, 13, 0, 1, 3, 11,
                12, 0, 3, 8, 9, 12,
            ],
            vec![
                1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, -8.0, -3.5, 1.0, -7.5, -4.5, 1.0,
                5.0, 7.0, 6.0, 8.0, 2.75, 2.75, 1.0, 4.0, 8.0, 8.0, 0.75, 5.0, 4.0, 2.0, 4.0, 0.75,
            ],
        ),
        rows: Bounds::new(
            vec![
                1.0,
                1.0,
                1.0,
                f64::NEG_INFINITY,
                f64::NEG_INFINITY,
                f64::NEG_INFINITY,
                f64::NEG_INFINITY,
                f64::NEG_INFINITY,
            ],
            vec![1.0, 1.0, 1.0, 0.0, 0.0, 8.0, 12.5, 7.75],
        ),
    })
    .unwrap()
}

#[test]
fn a_solve_records_its_fixings_and_prunes() {
    let path = std::env::temp_dir().join(format!("lpip-decisions-{}.jsonl", std::process::id()));
    let _ = std::fs::remove_file(&path);
    // SAFETY: this test binary runs this single test, so no other thread
    // reads the environment concurrently.
    unsafe { std::env::set_var("LPIP_DECISION_FILE", &path) };
    let model = model_a();
    let start = WarmStart::from_primal(vec![
        0.0, 0.0, 1.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 1.0, 0.0, 0.0,
    ]);
    let settings = NativeOptions {
        branch_probe_proofs: true,
        scalable_branching: true,
        mixed_fix_trials: 64,
        mixed_fix_depth: 0,
        dual_cutoff_interval: 4,
        safe_node_pruning: true,
        reliability_max_probes: 1024,
        branch_probe_pivots: 64,
        component_threads: 1,
        node_limit: None,
        mip_absolute_gap: Some(0.),
        ..NativeOptions::default()
    };
    let result = NativeSolver::new(settings)
        .solve(
            &model,
            &Options::default(),
            Some(&start),
            &CancellationToken::default(),
        )
        .unwrap();
    unsafe { std::env::remove_var("LPIP_DECISION_FILE") };
    assert_eq!(result.status, Status::Optimal);
    let text = std::fs::read_to_string(&path).unwrap();
    let _ = std::fs::remove_file(&path);
    let lines: Vec<&str> = text.lines().collect();
    let count = |kind: &str| {
        lines
            .iter()
            .filter(|l| l.starts_with(&format!("{{\"kind\":\"{kind}\"")))
            .count()
    };
    assert_eq!(count("search"), 1, "{text}");
    assert!(lines[0].contains("\"n\":14,") && lines[0].contains("\"original_n\":14,"));
    assert!(count("fixings") > 0, "{text}");
    assert!(count("cutoff") > 0, "{text}");
    // Every box lists one bound per column, as a 16-digit hexadecimal double.
    for line in &lines[1..] {
        assert!(line.contains("\"proof"), "{line}");
        let start = line.find("\"node_box\":{\"lower\":[").unwrap() + 21;
        let end = start + line[start..].find(']').unwrap();
        let entries: Vec<&str> = line[start..end].split(',').collect();
        assert_eq!(entries.len(), 14);
        assert!(entries.iter().all(|e| e.len() == 18 && e.starts_with('"')));
    }
}
