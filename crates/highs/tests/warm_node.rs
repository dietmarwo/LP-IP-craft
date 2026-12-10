#![cfg(feature = "simplex-ab")]

use lp_ip_craft::{CancellationToken, Status};
use lp_ip_craft_highs::simplex_ab::factory;
use lp_ip_craft_native::simplex_ab::{BoundEdit, Matrix, Request, Side};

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

    let again = engine
        .solve(request(cold.basis.clone(), 10., [1., 3.], None), &cancel)
        .unwrap();
    assert_eq!(again.status, Status::Optimal);
    assert_eq!(again.iterations, 0);
    assert_eq!(again.values, cold.values);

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

#[test]
fn sparse_warm_requests_match_full_requests() {
    let matrix = || Matrix {
        cols: 2,
        rows: 1,
        starts: vec![0, 1, 2],
        indices: vec![0, 0],
        values: vec![1., 1.],
    };
    let mut full = factory(matrix()).unwrap();
    let mut sparse = factory(matrix()).unwrap();
    let cancel = CancellationToken::default();
    let cold = || {
        request(
            vec![Side::Lower, Side::Lower, Side::Basic],
            10.,
            [1., 3.],
            None,
        )
    };
    let mut basis = full.solve(cold(), &cancel).unwrap().basis;
    assert_eq!(sparse.solve(cold(), &cancel).unwrap().basis, basis);
    for (upper, row_lower, expected) in
        [(2., 5., [2., 3.]), (10., 4., [4., 0.]), (2., 5., [2., 3.])]
    {
        let mut current = request(basis.clone(), upper, [1., 3.], None);
        current.lower[2] = row_lower;
        let edits = [
            BoundEdit {
                index: 0,
                lower: 0.,
                upper,
            },
            BoundEdit {
                index: 2,
                lower: row_lower,
                upper: f64::INFINITY,
            },
        ];
        let changed = sparse
            .solve_bound_edits(&edits, &basis, current.limits(), &cancel)
            .unwrap()
            .unwrap();
        let complete = full.solve(current, &cancel).unwrap();
        assert_eq!(changed.status, Status::Optimal);
        assert_eq!(changed.status, complete.status);
        assert_eq!(changed.iterations, complete.iterations);
        assert_eq!(changed.basis, complete.basis);
        assert_eq!(changed.values, complete.values);
        assert_eq!(changed.values[..2], expected);
        assert_eq!(changed.reduced_costs, complete.reduced_costs);
        assert_eq!(changed.row_duals, complete.row_duals);
        basis = changed.basis;
    }
}

#[test]
fn a_partial_basis_still_uses_the_basis_repair_path() {
    let mut engine = factory(Matrix {
        cols: 2,
        rows: 1,
        starts: vec![0, 1, 2],
        indices: vec![0, 0],
        values: vec![1., 1.],
    })
    .unwrap();
    let cancel = CancellationToken::default();
    let parent = engine
        .solve(request(vec![Side::Lower; 3], 10., [1., 3.], None), &cancel)
        .unwrap();
    assert_eq!(parent.status, Status::Optimal);
    assert_eq!(parent.values[..2], [5., 0.]);
    engine.keep_parent_basis();
    let child = engine
        .solve(request(parent.basis.clone(), 2., [1., 3.], None), &cancel)
        .unwrap();
    assert_eq!(child.status, Status::Optimal);
    assert_eq!(child.values[..2], [2., 3.]);
    let sibling = engine
        .solve(request(parent.basis, 8., [1., 3.], None), &cancel)
        .unwrap();
    assert_eq!(sibling.status, Status::Optimal);
    assert_eq!(sibling.iterations, 0);
    assert_eq!(sibling.values[..2], [5., 0.]);
}
