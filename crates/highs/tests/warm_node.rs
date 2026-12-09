#![cfg(feature = "simplex-ab")]

use lp_ip_craft::{CancellationToken, Status};
use lp_ip_craft_highs::simplex_ab::factory;
use lp_ip_craft_native::simplex_ab::{Matrix, Request, Side};

fn request(basis: Vec<Side>, upper: f64, costs: [f64; 2], seconds: Option<f64>) -> Request {
    Request {
        lower: vec![0., 0., 5.],
        upper: vec![upper, 10., f64::INFINITY],
        costs: costs.to_vec(),
        basis,
        seconds,
        iterations: 100,
        primal_tolerance: 1e-8,
        dual_tolerance: 1e-8,
        unweighted: false,
    }
}

#[test]
fn warm_node_replays_edits_after_a_stopped_solve() {
    let mut engine = factory(Matrix {
        cols: 2,
        rows: 1,
        starts: vec![0, 1, 2],
        indices: vec![0, 0],
        values: vec![1., 1.],
    })
    .unwrap();
    let cancel = CancellationToken::default();
    let cold = engine
        .solve(
            request(
                vec![Side::Lower, Side::Lower, Side::Basic],
                10.,
                [1., 3.],
                None,
            ),
            &cancel,
        )
        .unwrap();
    assert_eq!(cold.status, Status::Optimal);
    assert_eq!(cold.values[..2], [5., 0.]);

    let stopped = engine
        .solve(request(cold.basis.clone(), 2., [1., 2.], Some(0.)), &cancel)
        .unwrap();
    assert_eq!(stopped.status, Status::TimeLimit);
    let restored = engine
        .solve(request(cold.basis, 10., [1., 3.], None), &cancel)
        .unwrap();
    assert_eq!(restored.status, Status::Optimal);
    assert_eq!(restored.values[..2], [5., 0.]);

    let next = engine
        .solve(request(restored.basis, 2., [1., 2.], None), &cancel)
        .unwrap();
    assert_eq!(next.status, Status::Optimal);
    assert_eq!(next.values[..2], [2., 3.]);
    let repriced = engine
        .solve(request(next.basis, 2., [4., 2.], None), &cancel)
        .unwrap();
    assert_eq!(repriced.status, Status::Optimal);
    assert_eq!(repriced.values[..2], [0., 5.]);
    let mut row = [0.];
    assert!(engine.tableau_row(0, &mut row));
    assert_eq!(row, [1.]);
}
