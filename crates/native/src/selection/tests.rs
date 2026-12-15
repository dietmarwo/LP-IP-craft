use super::*;

struct Lcg(u64);

impl Lcg {
    fn next(&mut self) -> u64 {
        self.0 = self
            .0
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        self.0 >> 33
    }
    fn int(&mut self, lo: i64, hi: i64) -> i64 {
        lo + (self.next() % (hi - lo + 1) as u64) as i64
    }
}

fn random_model(rng: &mut Lcg, n: usize, maximize: bool) -> SelectionData {
    let mut data = SelectionData {
        model_id: "t".into(),
        maximize,
        ids: (0..n as u64).map(|i| 100 + 3 * i).collect(),
        costs: (0..n).map(|_| rng.int(-9, 12) as f64).collect(),
        row_ptr: vec![0],
        ..SelectionData::default()
    };
    let rows = rng.int(0, 3) as usize;
    for _ in 0..rows {
        let mut cols: Vec<usize> = (0..n).filter(|_| rng.int(0, 2) == 0).collect();
        if cols.is_empty() {
            cols.push(0);
        }
        cols.sort_unstable();
        for &j in &cols {
            data.row_index.push(j);
            data.row_value.push(rng.int(-3, 7) as f64);
        }
        data.row_ptr.push(data.row_index.len());
        let kind = rng.int(0, 2);
        let rhs = rng.int(0, 9) as f64;
        match kind {
            0 => {
                data.row_lower.push(f64::NEG_INFINITY);
                data.row_upper.push(rhs);
            }
            1 => {
                data.row_lower.push(rhs - 4.0);
                data.row_upper.push(f64::INFINITY);
            }
            _ => {
                data.row_lower.push(rhs - 2.0);
                data.row_upper.push(rhs + 2.0);
            }
        }
    }
    for _ in 0..rng.int(0, n as i64) {
        let i = rng.int(0, n as i64 - 1) as usize;
        let j = rng.int(0, n as i64 - 1) as usize;
        if i != j {
            data.conflicts.push((i, j));
        }
    }
    for _ in 0..rng.int(0, 4) {
        let i = rng.int(0, n as i64 - 1) as usize;
        let j = rng.int(0, n as i64 - 1) as usize;
        data.quadratic.push((i, j, rng.int(-5, 5) as f64));
    }
    if rng.int(0, 3) == 0 {
        data.fixed = (0..n)
            .map(|_| match rng.int(0, 5) {
                0 => Some(false),
                1 => Some(true),
                _ => None,
            })
            .collect();
    }
    data
}

fn brute_force(model: &SelectionModel) -> Option<f64> {
    let n = model.n();
    let mut best: Option<f64> = None;
    for mask in 0u32..(1 << n) {
        let x: Vec<bool> = (0..n).map(|j| mask >> j & 1 == 1).collect();
        if let Ok(objective) = model.check(&x) {
            let better = match best {
                None => true,
                Some(b) => {
                    if model.data.maximize {
                        objective > b
                    } else {
                        objective < b
                    }
                }
            };
            if better {
                best = Some(objective);
            }
        }
    }
    best
}

fn limits(work: u64) -> SelectionLimits {
    SelectionLimits {
        time_limit_seconds: None,
        max_work: work,
        ..SelectionLimits::default()
    }
}

#[test]
fn tiny_models_match_enumeration() {
    let mut rng = Lcg(20261214);
    let mut found = 0;
    let mut optimal = 0;
    for case in 0..400 {
        let n = 2 + case % 11;
        let data = random_model(&mut rng, n, case % 2 == 0);
        let model = SelectionModel::new(data).expect("valid model");
        let expected = brute_force(&model);
        let result = solve_selection(&model, None, &limits(400_000), case as u64).unwrap();
        match (expected, result.objective) {
            (None, Some(objective)) => panic!("case {case}: infeasible model returned {objective}"),
            (Some(_), None) => {}
            (Some(e), Some(got)) => {
                found += 1;
                let ids = result.selected_ids.as_ref().unwrap();
                let x: Vec<bool> = model.ids().iter().map(|id| ids.contains(id)).collect();
                assert_eq!(model.check(&x), Ok(got), "case {case}");
                let ok = if model.data.maximize {
                    got <= e
                } else {
                    got >= e
                };
                assert!(ok, "case {case}: {got} beats the optimum {e}");
                optimal += usize::from(got == e);
            }
            (None, None) => {}
        }
    }
    assert!(found >= 200, "only {found} feasible cases");
    assert!(
        optimal * 100 >= found * 97,
        "optimal on {optimal} of {found}"
    );
}

#[test]
fn a_feasible_start_survives_zero_effort() {
    let data = SelectionData {
        model_id: "k".into(),
        maximize: true,
        ids: vec![1, 2, 3],
        costs: vec![5.0, 4.0, 3.0],
        row_ptr: vec![0, 3],
        row_index: vec![0, 1, 2],
        row_value: vec![3.0, 2.0, 2.0],
        row_lower: vec![f64::NEG_INFINITY],
        row_upper: vec![4.0],
        conflicts: vec![(1, 2)],
        ..SelectionData::default()
    };
    let model = SelectionModel::new(data).unwrap();
    for work in [0, 1, 5] {
        let result = solve_selection(&model, Some(&[2]), &limits(work), 1).unwrap();
        assert!(result.diagnostics.start_feasible);
        assert!(result.objective.unwrap() >= 4.0);
    }
    let infeasible = solve_selection(&model, Some(&[2, 3]), &limits(0), 1).unwrap();
    assert!(!infeasible.diagnostics.start_feasible);
    assert!(infeasible.diagnostics.start_violation.is_some());
    assert!(infeasible.objective.is_none());
    let full = solve_selection(&model, None, &limits(100_000), 1).unwrap();
    assert_eq!(full.objective, Some(5.0));
}

#[test]
fn scaling_the_costs_scales_the_objective() {
    let mut rng = Lcg(7);
    for case in 0..40 {
        let data = random_model(&mut rng, 9, true);
        let mut scaled = data.clone();
        for c in &mut scaled.costs {
            *c *= 8.0;
        }
        for q in &mut scaled.quadratic {
            q.2 *= 8.0;
        }
        let a = solve_selection(
            &SelectionModel::new(data).unwrap(),
            None,
            &limits(200_000),
            case,
        )
        .unwrap();
        let b = solve_selection(
            &SelectionModel::new(scaled).unwrap(),
            None,
            &limits(200_000),
            case,
        )
        .unwrap();
        assert_eq!(a.objective.map(|v| 8.0 * v), b.objective, "case {case}");
    }
}

#[test]
fn equal_work_gives_equal_results() {
    let mut rng = Lcg(99);
    let data = random_model(&mut rng, 12, false);
    let model = SelectionModel::new(data).unwrap();
    let a = solve_selection(&model, None, &limits(50_000), 3).unwrap();
    let b = solve_selection(&model, None, &limits(50_000), 3).unwrap();
    assert_eq!(a.selected_ids, b.selected_ids);
    assert_eq!(a.diagnostics.iterations, b.diagnostics.iterations);
}

fn random_graph(rng: &mut Lcg, n: usize, density: i64) -> Vec<(usize, usize)> {
    let mut edges = Vec::new();
    for i in 0..n {
        for j in i + 1..n {
            if rng.int(0, 99) < density {
                edges.push((i, j));
            }
        }
    }
    edges
}

fn clique_number(n: usize, edges: &[(usize, usize)], weights: &[f64]) -> f64 {
    let mut adj = vec![0u32; n];
    for &(i, j) in edges {
        adj[i] |= 1 << j;
        adj[j] |= 1 << i;
    }
    let mut best = 0.0_f64;
    for mask in 0u32..(1 << n) {
        if (0..n).all(|v| mask >> v & 1 == 0 || (mask & !(1 << v)) & !adj[v] == 0) {
            let w: f64 = (0..n)
                .filter(|&v| mask >> v & 1 == 1)
                .map(|v| weights[v])
                .sum();
            best = best.max(w);
        }
    }
    best
}

#[test]
fn clique_mode_proves_small_optima() {
    let mut rng = Lcg(31);
    for case in 0..120 {
        let n = 3 + case % 14;
        let edges = random_graph(&mut rng, n, 20 + (case as i64 * 7) % 70);
        let weighted = case % 3 == 0;
        let weights: Vec<f64> = (0..n)
            .map(|_| if weighted { rng.int(0, 9) as f64 } else { 1.0 })
            .collect();
        let data = SelectionData {
            model_id: "c".into(),
            maximize: true,
            ids: (0..n as u64).collect(),
            costs: weights.clone(),
            row_ptr: vec![0],
            conflicts: edges.clone(),
            clique: true,
            ..SelectionData::default()
        };
        let model = SelectionModel::new(data).unwrap();
        let result = solve_selection(&model, None, &limits(10_000_000), case as u64).unwrap();
        let expected = clique_number(n, &edges, &weights);
        assert_eq!(
            result.stop_reason,
            SelectionStopReason::Proved,
            "case {case}"
        );
        assert_eq!(result.objective, Some(expected), "case {case}");
        assert_eq!(result.bound, Some(expected), "case {case}");
    }
}

#[test]
fn invalid_models_are_rejected() {
    let base = SelectionData {
        model_id: "x".into(),
        ids: vec![1, 2],
        costs: vec![1.0, 2.0],
        row_ptr: vec![0],
        ..SelectionData::default()
    };
    let mut bad = base.clone();
    bad.ids = vec![1, 1];
    assert!(SelectionModel::new(bad).is_err());
    let mut bad = base.clone();
    bad.costs[0] = f64::NAN;
    assert!(SelectionModel::new(bad).is_err());
    let mut bad = base.clone();
    bad.conflicts = vec![(0, 0)];
    assert!(SelectionModel::new(bad).is_err());
    let mut bad = base.clone();
    bad.clique = true;
    assert!(
        SelectionModel::new(bad).is_err(),
        "clique mode must maximize"
    );
    let mut bad = base;
    bad.row_ptr = vec![0, 1];
    bad.row_index = vec![2];
    bad.row_value = vec![1.0];
    bad.row_lower = vec![0.0];
    bad.row_upper = vec![1.0];
    assert!(SelectionModel::new(bad).is_err());
}
