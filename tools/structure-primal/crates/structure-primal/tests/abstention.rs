use std::time::{Duration, Instant};
use structure_primal::{propose, verify, Budget, Kind, Mode, Model, PortfolioConfig, Row};

const WINDOW: Duration = Duration::from_secs(5);
const WORK_LIMIT: u64 = 20_000;

fn budget() -> Budget<'static> {
    Budget::new(Instant::now() + WINDOW, WORK_LIMIT)
}

fn row(lo: f64, hi: f64, terms: &[(usize, f64)]) -> Row {
    Row {
        lo,
        hi,
        terms: terms.to_vec(),
    }
}

fn equality(value: f64, terms: &[(usize, f64)]) -> Row {
    row(value, value, terms)
}

fn upper(value: f64, terms: &[(usize, f64)]) -> Row {
    row(f64::NEG_INFINITY, value, terms)
}

fn model(kind: Kind, costs: &[f64], rows: Vec<Row>) -> Model {
    Model {
        kinds: vec![kind; costs.len()],
        lower: vec![0.0; costs.len()],
        upper: vec![1.0; costs.len()],
        costs: costs.to_vec(),
        rows,
        maximize: false,
        offset: 0.0,
    }
}

fn assert_boundary(model: &Model, witness: &[f64], family: &str, reason: &str) {
    verify(model, witness, &mut budget()).expect("the original boundary fixture is feasible");
    for repair in [false, true] {
        let mut published = 0;
        let report = propose(
            model,
            None,
            Mode::PortfolioConfigured(PortfolioConfig {
                repair,
                time_limit: WINDOW,
                ..PortfolioConfig::default()
            }),
            &mut budget(),
            &mut |point| {
                verify(model, point.values(), &mut budget())
                    .expect("a published point must satisfy every original row");
                published += 1;
            },
        )
        .unwrap();
        assert!(
            report.portfolio_attempts.contains(&(family, reason)),
            "{report:?}"
        );
        assert!(report.work <= WORK_LIMIT, "{report:?}");
        assert!(report.stop.is_none(), "{report:?}");
        assert_eq!(report.published, published);
        assert_eq!(report.repair_attempted, repair);
        match (repair, report.best.as_ref()) {
            (true, Some(point)) => {
                assert_eq!(report.reason, "verified");
                assert!(published > 0);
                verify(model, point.values(), &mut budget()).unwrap();
            }
            (_, None) => {
                assert_eq!(report.reason, "portfolio construction miss");
                assert_eq!(published, 0);
            }
            (false, Some(_)) => panic!("unsupported constructor returned a point: {report:?}"),
        }
    }
}

#[test]
fn two_flow_components_compete_for_one_shared_lane_quota() {
    // Each component sends one unit on either its preferred lane or a detour.
    // Both preferred lanes share a unit quota, so one component must detour.
    let model = model(
        Kind::Integer,
        &[0.0, 3.0, 0.0, 2.0],
        vec![
            equality(-1.0, &[(0, -1.0), (1, -1.0)]),
            equality(1.0, &[(0, 1.0), (1, 1.0)]),
            equality(-1.0, &[(2, -1.0), (3, -1.0)]),
            equality(1.0, &[(2, 1.0), (3, 1.0)]),
            upper(1.0, &[(0, 1.0), (2, 1.0)]),
        ],
    );
    assert_boundary(
        &model,
        &[1.0, 0.0, 0.0, 1.0],
        "flow",
        "unsupported coupling across flow components",
    );
}

#[test]
fn facility_capacity_depends_on_two_free_activation_columns() {
    // Columns 4 and 5 open a facility and its district. The facility capacity
    // row includes both indicators, in addition to the district opening link.
    let model = model(
        Kind::Binary,
        &[0.0, 4.0, 0.0, 5.0, 1.0, 2.0],
        vec![
            equality(1.0, &[(0, 1.0), (1, 1.0)]),
            equality(1.0, &[(2, 1.0), (3, 1.0)]),
            upper(0.0, &[(0, 2.0), (2, 3.0), (4, -4.0), (5, -2.0)]),
            upper(0.0, &[(4, 1.0), (5, -1.0)]),
        ],
    );
    assert_boundary(
        &model,
        &[1.0, 0.0, 0.0, 1.0, 1.0, 1.0],
        "assignment",
        "assignment capacity has multiple guards",
    );
}

#[test]
fn choice_groups_have_conflicting_capacity_literal_orientations() {
    // The first capacity requires agreeing group orientations. The second
    // requires opposite orientations, although the original choices are feasible.
    let model = model(
        Kind::Binary,
        &[0.0, 3.0, 0.0, 2.0],
        vec![
            equality(1.0, &[(0, 1.0), (1, 1.0)]),
            equality(1.0, &[(2, 1.0), (3, 1.0)]),
            upper(1.0, &[(0, 1.0), (2, 1.0)]),
            upper(0.0, &[(1, 1.0), (3, -1.0)]),
        ],
    );
    assert_boundary(
        &model,
        &[1.0, 0.0, 0.0, 1.0],
        "assignment",
        "incompatible assignment literal polarities",
    );
}
