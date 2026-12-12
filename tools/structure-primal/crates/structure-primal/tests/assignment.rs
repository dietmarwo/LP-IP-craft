use std::time::{Duration, Instant};
use structure_primal::{propose, Budget, Kind, Mode, Model, Report, Row, StopReason};

fn model(costs: &[f64]) -> Model {
    let n = costs.len();
    Model {
        kinds: vec![Kind::Binary; n],
        lower: vec![0.0; n],
        upper: vec![1.0; n],
        costs: costs.to_vec(),
        rows: Vec::new(),
        maximize: false,
        offset: 5.0,
    }
}

fn row(lo: f64, hi: f64, terms: &[(usize, f64)]) -> Row {
    Row {
        lo,
        hi,
        terms: terms.to_vec(),
    }
}

fn quota(columns: &[usize]) -> Row {
    row(
        1.0,
        1.0,
        &columns
            .iter()
            .map(|&column| (column, 1.0))
            .collect::<Vec<_>>(),
    )
}

fn upper(hi: f64, terms: &[(usize, f64)]) -> Row {
    row(f64::NEG_INFINITY, hi, terms)
}

fn run(model: &Model, work: u64) -> (Report, Vec<Vec<f64>>) {
    let mut budget = Budget::new(Instant::now() + Duration::from_secs(10), work);
    let mut published = Vec::new();
    let report = propose(model, None, Mode::Assignment, &mut budget, &mut |point| {
        let values = point.values();
        assert_eq!(values.len(), model.kinds.len());
        for (i, &value) in values.iter().enumerate() {
            assert!((model.lower[i]..=model.upper[i]).contains(&value));
            if model.kinds[i] != Kind::Continuous {
                assert_eq!(value, value.round());
            }
        }
        for row in &model.rows {
            let activity = row.terms.iter().map(|&(i, a)| a * values[i]).sum::<f64>();
            assert!((row.lo..=row.hi).contains(&activity));
        }
        assert_eq!(
            point.objective(),
            model.offset
                + model
                    .costs
                    .iter()
                    .zip(values)
                    .map(|(c, x)| c * x)
                    .sum::<f64>()
        );
        published.push(values.to_vec());
    })
    .unwrap();
    (report, published)
}

fn point(model: &Model) -> Vec<f64> {
    let (report, published) = run(model, 1_000_000);
    assert_eq!(report.published, 1, "{report:?}");
    assert_eq!(report.constructed, 1, "{report:?}");
    let values = published.into_iter().next().unwrap();
    assert_eq!(report.best.unwrap().values(), &values);
    values
}

#[test]
fn scarcity_then_regret_then_stable_order() {
    // The costly second choice makes the second group take the shared capacity.
    let mut assignment = model(&[0.0, 2.0, 0.0, 20.0]);
    assignment.rows = vec![
        quota(&[0, 1]),
        quota(&[2, 3]),
        upper(1.0, &[(0, 1.0), (2, 1.0)]),
    ];
    assert_eq!(point(&assignment), [0.0, 1.0, 1.0, 0.0]);
    // Equal regret uses the original group order.
    assignment.costs[3] = 2.0;
    assert_eq!(point(&assignment), [1.0, 0.0, 0.0, 1.0]);
    // The second group is now a singleton after substituting its forbidden column.
    assignment.upper[3] = 0.0;
    assert_eq!(point(&assignment), [0.0, 1.0, 1.0, 0.0]);
}

#[test]
fn weighted_options_share_and_reuse_one_activation_charge() {
    let mut assignment = model(&[0.0, 6.0, 0.0, 3.0, 4.0]);
    assignment.rows = vec![
        quota(&[0, 1]),
        quota(&[2, 3]),
        upper(0.0, &[(0, 1.0), (2, 2.0), (4, -10.0)]),
        upper(0.0, &[(0, 3.0), (2, 1.0), (4, -10.0)]),
        upper(8.0, &[(0, 2.0), (3, 1.0)]),
    ];
    assert_eq!(point(&assignment), [1.0, 0.0, 1.0, 0.0, 1.0]);
}

#[test]
fn normalized_quota_literals_fixed_columns_duplicates_and_row_reversal() {
    let mut assignment = model(&[-30.0, 0.0, 0.0, 0.0, 9.0, 0.0, 0.0, 0.0]);
    assignment.lower[2] = 1.0;
    assignment.upper[6] = 0.25;
    assignment.kinds[7] = Kind::Continuous;
    assignment.lower[7] = 3.0;
    assignment.upper[7] = 3.0;
    assignment.rows = vec![
        row(
            10.0,
            10.0,
            &[(7, 2.0), (0, -0.5), (1, 2.0), (0, -1.5), (2, 4.0), (6, 0.0)],
        ),
        row(-8.0, -8.0, &[(3, -4.0), (4, -4.0), (5, -4.0), (6, -4.0)]),
        upper(0.0, &[(0, -3.0), (3, 2.0)]),
        row(-3.0, f64::INFINITY, &[(1, -3.0), (4, -2.0)]),
    ];
    let values = point(&assignment);
    assert_eq!(values[0], values[1]);
    assert_eq!(values[2], 1.0);
    assert_eq!(values[3] + values[4] + values[5], 2.0);
    assert_eq!(values[6], 0.0);
    assert_eq!(values[7], 3.0);
    for row in &mut assignment.rows {
        (row.lo, row.hi) = (-row.hi * 2.0, -row.lo * 2.0);
        for (_, a) in &mut row.terms {
            *a *= -2.0;
        }
    }
    assert_eq!(point(&assignment), values);
}

#[test]
fn lower_utilization_repair_fills_an_open_resource() {
    let mut assignment = model(&[0.0, 30.0, 8.0, 0.0, 4.0]);
    assignment.rows = vec![
        quota(&[0, 1]),
        quota(&[2, 3]),
        upper(0.0, &[(0, 1.0), (2, 1.0), (4, -4.0)]),
        row(0.0, f64::INFINITY, &[(0, 1.0), (2, 1.0), (4, -2.0)]),
        upper(1.0, &[(1, 1.0), (3, 1.0)]),
    ];
    assert_eq!(point(&assignment), [1.0, 0.0, 1.0, 0.0, 1.0]);

    // Substitute the complement of the activation column in both rows and
    // express the same preference as a maximization objective.
    for row in &mut assignment.rows {
        for (column, coefficient) in &mut row.terms {
            if *column == 4 {
                row.lo -= *coefficient;
                row.hi -= *coefficient;
                *coefficient = -*coefficient;
            }
        }
    }
    assignment.offset += assignment.costs[4];
    assignment.costs[4] = -assignment.costs[4];
    assignment.maximize = true;
    assignment.offset = -assignment.offset;
    for cost in &mut assignment.costs {
        *cost = -*cost;
    }
    assert_eq!(point(&assignment), [1.0, 0.0, 1.0, 0.0, 0.0]);
}

#[test]
fn blocked_group_can_relocate_one_incumbent() {
    let mut assignment = model(&[0.0, 20.0, 0.0, 0.0]);
    assignment.rows = vec![
        quota(&[0, 1]),
        quota(&[2, 3]),
        upper(1.0, &[(0, 1.0), (2, 1.0), (3, 1.0)]),
    ];
    assert_eq!(point(&assignment), [0.0, 1.0, 1.0, 0.0]);
}

#[test]
fn blocked_group_can_exchange_two_incumbents() {
    // The first group takes the second capacity. That leaves only the first
    // capacity for the next group. The final group needs an exchange.
    let mut assignment = model(&[0.0, 100.0, 0.0, 30.0, 0.0, 0.0]);
    assignment.rows = vec![
        quota(&[0, 1]),
        quota(&[2, 3]),
        quota(&[4, 5]),
        upper(3.0, &[(1, 1.0), (2, 3.0), (4, 2.0), (5, 2.0)]),
        upper(3.0, &[(0, 3.0), (3, 3.0)]),
    ];
    assert_eq!(point(&assignment), [0.0, 1.0, 0.0, 1.0, 1.0, 0.0]);
}

#[test]
fn depth_two_ejection_rolls_back_an_unsuccessful_branch() {
    // The first blocked choice also occupies the final capacity in the chain.
    // The second blocked choice can be inserted after both incumbent moves.
    let mut assignment = model(&[0.0, 100.0, 0.0, 30.0, 0.0, 1.0]);
    assignment.rows = vec![
        quota(&[0, 1]),
        quota(&[2, 3]),
        quota(&[4, 5]),
        upper(3.0, &[(2, 3.0), (4, 2.0), (5, 2.0)]),
        upper(3.0, &[(0, 3.0), (3, 3.0)]),
        upper(1.0, &[(1, 1.0), (4, 1.0)]),
    ];
    assert_eq!(point(&assignment), [0.0, 1.0, 0.0, 1.0, 0.0, 1.0]);
}

#[test]
fn overlapping_choices_abstain_and_impossible_capacity_misses() {
    let mut assignment = model(&[0.0; 4]);
    assignment.rows = vec![quota(&[0, 1]), quota(&[1, 2])];
    let (report, published) = run(&assignment, 1_000_000);
    assert!(!report.recognized);
    assert!(report.reason.contains("overlapping"), "{report:?}");
    assert!(published.is_empty());

    assignment.rows = vec![
        quota(&[0, 1]),
        quota(&[2, 3]),
        upper(1.0, &[(0, 1.0), (1, 1.0), (2, 1.0), (3, 1.0)]),
    ];
    let (report, published) = run(&assignment, 1_000_000);
    assert!(report.recognized);
    assert!(report.reason.contains("capacity repair"), "{report:?}");
    assert_eq!(report.constructed, 0);
    assert!(published.is_empty());

    let (report, published) = run(&assignment, 75);
    assert_eq!(report.stop, Some(StopReason::WorkLimit));
    assert!(published.is_empty());
}
