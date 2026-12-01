//! A caller start that the root reductions accept within tolerance but the
//! user's model rejects must not become the incumbent. The model is seed 16
//! of `benchmarks/exact-decisions/models.py` (`gtoc12` structure, 19
//! columns); exact SCIP proves its optimum −41. The start rounds SciPy's
//! optimum, −41.00000034, and violates a row of the user's model by 3.6e-7.
use lp_ip_craft::*;
use lp_ip_craft_native::*;

fn seed_16() -> Model {
    Model::new(ModelData {
        sense: Sense::Minimize,
        objective: vec![
            1.0, 3.0, -2.0, 7.0, 5.0, 5.0, 3.0, -1.0, 8.0, 8.0, -1.0, 6.0, 4.0, 3.0, -1.0, 2.0,
            -2.5, -2.75, -3.25,
        ],
        objective_offset: 0.,
        variables: Bounds::new(
            vec![
                0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0,
                0.0, 0.0, 0.0,
            ],
            vec![
                1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 3.0,
                9.0, 4.25, 11.0,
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
            VariableKind::Binary,
            VariableKind::Binary,
            VariableKind::Binary,
            VariableKind::Binary,
            VariableKind::Binary,
            VariableKind::Integer,
            VariableKind::Continuous,
            VariableKind::Continuous,
            VariableKind::Continuous,
        ],
        matrix: CsrMatrix::new(
            10,
            19,
            vec![0, 4, 8, 11, 15, 19, 22, 25, 29, 33, 39],
            vec![
                0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 0, 2, 12, 16, 4, 9, 17, 0, 14,
                18, 0, 5, 9, 15, 2, 11, 12, 18, 2, 3, 5, 7, 10, 18,
            ],
            vec![
                1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, -7.0,
                -8.5, -9.0, 1.0, -4.0, -5.0, 1.0, -6.0, -5.0, 1.0, 8.0, 4.0, 3.0, 8.0, 6.0, 8.0,
                2.0, 1.0, 2.0, 3.0, 8.0, 8.0, 1.0, 2.5,
            ],
        ),
        rows: Bounds::new(
            vec![
                1.0,
                1.0,
                1.0,
                1.0,
                f64::NEG_INFINITY,
                f64::NEG_INFINITY,
                f64::NEG_INFINITY,
                f64::NEG_INFINITY,
                f64::NEG_INFINITY,
                f64::NEG_INFINITY,
            ],
            vec![1.0, 1.0, 1.0, 1.0, 0.0, 0.0, 0.0, 8.0, 11.75, 10.5],
        ),
    })
    .unwrap()
}

const START: [f64; 19] = [
    0.0,
    0.0,
    1.0,
    0.0,
    1.0,
    0.0,
    0.0,
    0.0,
    0.0,
    0.0,
    1.0,
    0.0,
    0.0,
    0.0,
    1.0,
    0.0,
    8.5,
    4.000000363636363,
    3.000000034224599,
];

#[test]
fn start_violating_the_user_model_is_not_the_incumbent() {
    let model = seed_16();
    let options = Options::default();
    assert!(
        !evaluate(&model, &START, &options.tolerances)
            .unwrap()
            .feasible_candidate
    );
    let result = NativeSolver::default()
        .solve(
            &model,
            &options,
            Some(&WarmStart::from_primal(START.to_vec())),
            &CancellationToken::default(),
        )
        .unwrap();
    assert_eq!(result.status, Status::Optimal, "{}", result.message);
    assert_eq!(result.backend.start_status, StartStatus::Rejected);
    assert!((result.evaluation.unwrap().objective + 41.).abs() < 1e-9);
}
