use std::time::{Duration, Instant};
use structure_primal::{
    propose, propose_csr, verify, Budget, Kind, Mode, Model, Report, Row, SparseInput, StopReason,
};

fn budget() -> Budget<'static> {
    Budget::new(Instant::now() + Duration::from_secs(5), 1_000_000)
}

fn network(balances: &[i64], arcs: &[(usize, usize, f64, f64)]) -> Model {
    let mut model = Model {
        kinds: vec![Kind::Integer; arcs.len()],
        lower: Vec::new(),
        upper: Vec::new(),
        costs: vec![0.0; arcs.len()],
        rows: balances
            .iter()
            .map(|&rhs| Row {
                lo: rhs as f64,
                hi: rhs as f64,
                terms: Vec::new(),
            })
            .collect(),
        maximize: false,
        offset: 0.0,
    };
    for (column, &(tail, head, lo, hi)) in arcs.iter().enumerate() {
        model.lower.push(lo);
        model.upper.push(hi);
        model.rows[tail].terms.push((column, -1.0));
        model.rows[head].terms.push((column, 1.0));
    }
    model
}

fn packing(terms: &[(usize, f64)], hi: f64) -> Row {
    Row {
        lo: f64::NEG_INFINITY,
        hi,
        terms: terms.to_vec(),
    }
}

fn add_flag(model: &mut Model, cost: f64) -> usize {
    let column = model.kinds.len();
    model.kinds.push(Kind::Binary);
    model.lower.push(0.0);
    model.upper.push(1.0);
    model.costs.push(cost);
    column
}

fn run(model: &Model) -> (Report, Vec<Vec<f64>>) {
    let mut published = Vec::new();
    let report = propose(model, None, Mode::Flow, &mut budget(), &mut |point| {
        assert_eq!(point.origin(), "flow");
        verify(model, point.values(), &mut budget()).unwrap();
        published.push(point.values().to_vec());
    })
    .unwrap();
    (report, published)
}

fn assert_flow(model: &Model, expected: &[f64]) {
    let (report, published) = run(model);
    assert!(report.recognized, "{report:?}");
    assert_eq!(report.best.unwrap().values(), expected);
    assert_eq!(published, [expected]);
}

fn assert_unsupported(model: &Model, reason: &str) {
    let (report, published) = run(model);
    assert!(!report.recognized, "{report:?}");
    assert_eq!(report.reason, reason);
    assert!(report.best.is_none());
    assert!(published.is_empty());
}

#[test]
fn sparse_transportation_certifies_scaled_memberships_and_duplicate_entries() {
    // The source balances use the transportation convention of positive
    // memberships. Row 1 is then multiplied by -7, and all other rows by
    // distinct scales. The three available lanes force shipments 2, 1, 1.
    let input = SparseInput {
        kinds: &[Kind::Continuous; 3],
        lower: &[0.0, 0.0, 0.0],
        upper: &[3.0, 3.0, 3.0],
        costs: &[5.0, -2.0, 4.0],
        row_lower: &[9.0, -7.0, 4.0, 10.0],
        row_upper: &[9.0, -7.0, 4.0, 10.0],
        offsets: &[0, 4, 5, 6, 8],
        indices: &[1, 0, 2, 0, 2, 0, 1, 2],
        values: &[3.0, 4.0, 0.0, -1.0, -7.0, 2.0, 5.0, 5.0],
        maximize: true,
        offset: 11.0,
    };
    let mut published = 0;
    let report = propose_csr(input, None, Mode::Flow, &mut budget(), &mut |point| {
        assert_eq!(point.values(), &[2.0, 1.0, 1.0]);
        assert_eq!(point.objective(), 23.0);
        published += 1;
    })
    .unwrap();
    assert_eq!(published, 1, "{report:?}");
    assert_eq!(report.best.unwrap().values(), &[2.0, 1.0, 1.0]);
}

#[test]
fn transshipment_restores_arc_lower_bounds_and_fixed_shipments() {
    let model = network(
        &[-4, 0, 4],
        &[
            (0, 1, 2.0, 4.0),
            (1, 2, 1.0, f64::INFINITY),
            (0, 2, 1.0, 1.0),
        ],
    );
    assert_flow(&model, &[3.0, 3.0, 1.0]);
    assert_flow(&network(&[2, -2], &[(0, 1, -3.0, 0.0)]), &[-2.0]);
}

#[test]
fn reverse_residual_edge_moves_a_shipment_off_the_first_chosen_lane() {
    // The first shortest path ships A to C. The only completion is to
    // cancel that shipment, send A to D and give B the C lane.
    let model = network(
        &[-1, -1, 1, 1],
        &[(0, 2, 0.0, 1.0), (0, 3, 0.0, 1.0), (1, 2, 0.0, 1.0)],
    );
    assert_flow(&model, &[0.0, 1.0, 1.0]);
}

#[test]
fn packing_reflow_sends_only_the_required_units_on_the_direct_lane() {
    let mut model = network(
        &[-4, 0, 4],
        &[(0, 2, 0.0, 4.0), (0, 1, 1.0, 3.0), (1, 2, 1.0, 3.0)],
    );
    // At most three units can detour, and each direct unit uses more of the
    // shared packing capacity. The feasible split is one direct unit.
    model.rows.push(packing(&[(0, 3.0), (1, 2.0)], 9.0));
    assert_flow(&model, &[1.0, 3.0, 3.0]);

    // Reorder columns and reverse and fractionally scale the same packing row.
    model.rows.pop();
    model.rows.reverse();
    for row in &mut model.rows {
        for (column, _) in &mut row.terms {
            *column = (*column + 2) % 3;
        }
    }
    model.lower.rotate_left(1);
    model.upper.rotate_left(1);
    model.rows.push(Row {
        lo: -2.25,
        hi: f64::INFINITY,
        terms: vec![(0, -0.5), (2, -0.75)],
    });
    assert_flow(&model, &[3.0, 3.0, 1.0]);
}

#[test]
fn least_cost_augmentation_can_credit_a_reversed_shipment() {
    let mut model = network(
        &[-1, -1, 1, 1],
        &[
            (0, 2, 0.0, 1.0),
            (0, 3, 0.0, 1.0),
            (1, 2, 0.0, 1.0),
            (1, 3, 0.0, 1.0),
        ],
    );
    // The individual cheapest lane is A to C. Its use must be reversed to
    // replace the eleven units of capacity used by the initial two lanes.
    model
        .rows
        .push(packing(&[(0, 1.0), (1, 2.0), (2, 2.0), (3, 10.0)], 4.0));
    assert_flow(&model, &[0.0, 1.0, 1.0, 0.0]);
}

#[test]
fn balances_are_checked_per_component_and_through_the_residual_capacity() {
    let lanes = [(0, 1, 0.0, 3.0), (2, 3, 0.0, 3.0)];
    assert_flow(&network(&[-2, 2, -1, 1], &lanes), &[2.0, 1.0]);
    let (report, published) = run(&network(&[-2, 1, -1, 2], &lanes));
    assert!(report.recognized);
    assert_eq!(
        report.reason,
        "flow component has unbalanced supply and demand"
    );
    assert!(report.best.is_none());
    assert!(published.is_empty());

    let (report, published) = run(&network(&[-4, 4], &[(0, 1, 0.0, 3.0)]));
    assert!(report.recognized);
    assert_eq!(report.reason, "flow residual network cannot meet demand");
    assert!(report.best.is_none());
    assert!(published.is_empty());
}

#[test]
fn rejects_gains_and_contradictory_two_positive_memberships() {
    let mut gains = network(&[-1, 0, 2], &[(0, 1, 0.0, 2.0), (1, 2, 0.0, 2.0)]);
    gains.rows[1].terms[1].1 = -0.5;
    assert_unsupported(&gains, "unsupported flow coefficient gain");

    let mut odd_cycle = network(
        &[2, 2, 2],
        &[(0, 1, 0.0, 2.0), (1, 2, 0.0, 2.0), (2, 0, 0.0, 2.0)],
    );
    for row in &mut odd_cycle.rows {
        for (_, value) in &mut row.terms {
            *value = 1.0;
        }
    }
    assert_unsupported(&odd_cycle, "contradictory flow row orientations");
}

#[test]
fn linked_fixed_charge_opens_once_and_other_side_rows_are_verified() {
    let mut model = network(&[-2, 0, 2], &[(0, 1, 0.0, 2.0), (1, 2, 0.0, 2.0)]);
    let shared = add_flag(&mut model, 13.0);
    let spare = add_flag(&mut model, 99.0);
    model.rows.extend([
        Row {
            lo: 0.0,
            hi: f64::INFINITY,
            terms: vec![(0, -2.0), (shared, 4.0)],
        },
        Row {
            lo: 0.0,
            hi: f64::INFINITY,
            terms: vec![(1, -3.0), (shared, 6.0)],
        },
        packing(&[(0, 1.0), (spare, -2.0)], 2.0),
        packing(&[(0, 1.0), (1, 1.0)], 4.0),
    ]);
    let (report, published) = run(&model);
    assert_eq!(published, [vec![2.0, 2.0, 1.0, 0.0]]);
    assert_eq!(report.best.unwrap().objective(), 13.0);

    model.rows.last_mut().unwrap().hi = 3.0;
    let (report, published) = run(&model);
    assert_eq!(report.constructed, 1);
    assert_eq!(report.candidate_rejections.len(), 1);
    assert!(report.best.is_none());
    assert!(published.is_empty());
}

#[test]
fn shared_capacity_across_commodities_abstains() {
    let mut model = network(&[-1, 1, -1, 1], &[(0, 1, 0.0, 2.0), (2, 3, 0.0, 2.0)]);
    assert_flow(&model, &[1.0, 1.0]);
    model.rows.push(packing(&[(0, 1.0), (1, 1.0)], 2.0));
    assert_unsupported(&model, "unsupported coupling across flow components");
}

#[test]
fn work_limit_interrupts_the_constructor_without_publishing() {
    let model = network(
        &[-1, -1, 1, 1],
        &[(0, 2, 0.0, 1.0), (0, 3, 0.0, 1.0), (1, 2, 0.0, 1.0)],
    );
    let (complete, _) = run(&model);
    // Calibration uses deterministic charged work from the same input. The
    // limit is ample for validation and still cuts off construction.
    let mut short = Budget::new(Instant::now() + Duration::from_secs(5), complete.work / 2);
    let stopped = propose(&model, None, Mode::Flow, &mut short, &mut |_| {
        panic!("interrupted flow published a point")
    })
    .unwrap();
    assert_eq!(stopped.stop, Some(StopReason::WorkLimit));
    assert_eq!(stopped.attempted, 1);
    assert_eq!(stopped.constructed, 0);
    assert!(stopped.best.is_none());
}
