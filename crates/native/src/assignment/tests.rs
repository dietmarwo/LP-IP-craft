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

fn random_model(rng: &mut Lcg, n: usize, m: usize, case: usize) -> AssignmentData {
    let dims = rng.int(0, 2) as usize;
    let mut data = AssignmentData {
        model_id: format!("a{case}"),
        maximize: case % 3 == 0,
        item_ids: (0..n as u64).map(|i| 10 + i).collect(),
        bin_ids: (0..m as u64).map(|b| 500 + 7 * b).collect(),
        dimensions: dims,
        weights: (0..n * dims).map(|_| rng.int(0, 6) as f64).collect(),
        capacity: (0..m * dims)
            .map(|_| {
                if rng.int(0, 4) == 0 {
                    f64::INFINITY
                } else {
                    rng.int(3, 12) as f64
                }
            })
            .collect(),
        min_open: 0,
        max_open: m,
        ..AssignmentData::default()
    };
    if rng.int(0, 2) == 0 {
        // Sparse eligibility with costs.
        data.item_ptr.push(0);
        for _ in 0..n {
            for b in 0..m {
                if rng.int(0, 3) != 0 {
                    data.pair_bin.push(b);
                    data.pair_cost.push(rng.int(-5, 9) as f64);
                }
            }
            data.item_ptr.push(data.pair_bin.len());
        }
    } else if rng.int(0, 1) == 0 {
        data.dense_cost = (0..n * m).map(|_| rng.int(-5, 9) as f64).collect();
    }
    if dims > 0 && rng.int(0, 3) == 0 {
        data.min_load = (0..m * dims).map(|_| rng.int(0, 3) as f64).collect();
    }
    if rng.int(0, 2) == 0 {
        data.optional = (0..n).map(|_| rng.int(0, 2) == 0).collect();
        data.unassigned_cost = (0..n).map(|_| rng.int(-3, 6) as f64).collect();
    }
    if rng.int(0, 1) == 0 {
        data.open_cost = (0..m).map(|_| rng.int(0, 8) as f64).collect();
    }
    if rng.int(0, 3) == 0 {
        data.min_open = rng.int(0, 2.min(m as i64)) as usize;
        data.max_open = (data.min_open + rng.int(0, 2) as usize)
            .min(m)
            .max(data.min_open);
    }
    for _ in 0..rng.int(0, n as i64) {
        let i = rng.int(0, n as i64 - 1) as usize;
        let j = rng.int(0, n as i64 - 1) as usize;
        if i != j {
            data.conflicts.push((i, j));
        }
    }
    if rng.int(0, 3) == 0 {
        data.classes = (0..n).map(|_| rng.int(0, 2) as u32).collect();
        data.max_classes = (0..m).map(|_| rng.int(1, 2) as u32).collect();
    }
    match rng.int(0, 4) {
        0 => {
            for _ in 0..rng.int(1, 5) {
                let i = rng.int(0, n as i64 - 1) as usize;
                let j = rng.int(0, n as i64 - 1) as usize;
                if i != j {
                    data.pair_weights.push((i, j, rng.int(-6, 6) as f64));
                }
            }
        }
        1 => {
            let mut w = vec![0.0; n * n];
            for i in 0..n {
                for j in 0..i {
                    let v = rng.int(-4, 4) as f64;
                    w[i * n + j] = v;
                    w[j * n + i] = v;
                }
            }
            data.dense_pair_weights = w;
        }
        2 if data.item_ptr.is_empty() => {
            data.product_a = (0..n * m).map(|_| rng.int(0, 4) as f64).collect();
            data.product_b = (0..n * m).map(|_| rng.int(-2, 4) as f64).collect();
        }
        _ => {}
    }
    data
}

fn brute_force(model: &AssignmentModel) -> Option<f64> {
    let (n, m) = (model.items(), model.bins());
    let base = m as u64 + 1;
    let total = base.pow(n as u32);
    let mut best: Option<f64> = None;
    let mut assign = vec![UNASSIGNED; n];
    for code in 0..total {
        let mut c = code;
        for slot in assign.iter_mut() {
            let digit = (c % base) as u32;
            c /= base;
            *slot = if digit as usize == m {
                UNASSIGNED
            } else {
                digit
            };
        }
        if let Ok(objective) = model.check(&assign) {
            let better = best.is_none_or(|b| {
                if model.data.maximize {
                    objective > b
                } else {
                    objective < b
                }
            });
            if better {
                best = Some(objective);
            }
        }
    }
    best
}

fn limits(work: u64) -> AssignmentLimits {
    AssignmentLimits {
        time_limit_seconds: None,
        max_work: work,
        ..AssignmentLimits::default()
    }
}

fn as_indices(model: &AssignmentModel, result: &AssignmentResult) -> Vec<u32> {
    result
        .assignment
        .as_ref()
        .unwrap()
        .iter()
        .map(|b| match b {
            None => UNASSIGNED,
            Some(id) => model.data.bin_ids.iter().position(|x| x == id).unwrap() as u32,
        })
        .collect()
}

#[test]
fn tiny_models_match_enumeration() {
    let mut rng = Lcg(14122026);
    let mut found = 0;
    let mut optimal = 0;
    for case in 0..300 {
        let n = 2 + case % 5;
        let m = 1 + case % 3;
        let data = random_model(&mut rng, n, m, case);
        let model = match AssignmentModel::new(data) {
            Ok(model) => model,
            Err(error) => panic!("case {case}: {error}"),
        };
        let expected = brute_force(&model);
        let result = solve_assignment(&model, None, &limits(300_000), case as u64).unwrap();
        match (expected, result.objective) {
            (None, Some(got)) => panic!("case {case}: infeasible model returned {got}"),
            (Some(e), Some(got)) => {
                found += 1;
                let assign = as_indices(&model, &result);
                assert_eq!(model.check(&assign), Ok(got), "case {case}");
                let ok = if model.data.maximize {
                    got <= e
                } else {
                    got >= e
                };
                assert!(ok, "case {case}: {got} beats the optimum {e}");
                optimal += usize::from(got == e);
            }
            _ => {}
        }
    }
    assert!(found >= 120, "only {found} feasible cases");
    assert!(
        optimal * 100 >= found * 95,
        "optimal on {optimal} of {found}"
    );
}

#[test]
fn p_median_matches_enumeration() {
    let mut rng = Lcg(5);
    for case in 0..30 {
        let n = 6 + case % 6;
        let p = 1 + case % 3;
        let points: Vec<(i64, i64)> = (0..n).map(|_| (rng.int(0, 50), rng.int(0, 50))).collect();
        let mut cost = vec![0.0; n * n];
        for i in 0..n {
            for j in 0..n {
                let (dx, dy) = (
                    (points[i].0 - points[j].0) as f64,
                    (points[i].1 - points[j].1) as f64,
                );
                cost[i * n + j] = (dx * dx + dy * dy).sqrt().round();
            }
        }
        let data = AssignmentData {
            model_id: "pm".into(),
            item_ids: (0..n as u64).collect(),
            bin_ids: (0..n as u64).collect(),
            dense_cost: cost.clone(),
            min_open: p,
            max_open: p,
            ..AssignmentData::default()
        };
        let model = AssignmentModel::new(data).unwrap();
        let result = solve_assignment(&model, None, &limits(2_000_000), case as u64).unwrap();
        assert_eq!(result.diagnostics.mode, "open_set");
        let mut best = f64::INFINITY;
        for mask in 0u32..(1 << n) {
            if mask.count_ones() as usize != p {
                continue;
            }
            let total: f64 = (0..n)
                .map(|i| {
                    (0..n)
                        .filter(|&j| mask >> j & 1 == 1)
                        .map(|j| cost[i * n + j])
                        .fold(f64::INFINITY, f64::min)
                })
                .sum();
            best = best.min(total);
        }
        assert_eq!(result.objective, Some(best), "case {case}");
    }
}

#[test]
fn colouring_and_bin_packing_use_the_bin_count_mode() {
    // Odd cycle of length 7 needs three colours.
    let n = 7;
    let data = AssignmentData {
        model_id: "c7".into(),
        item_ids: (0..n as u64).collect(),
        bin_ids: (0..n as u64).collect(),
        open_cost: vec![1.0; n],
        conflicts: (0..n).map(|i| (i, (i + 1) % n)).collect(),
        min_open: 0,
        max_open: n,
        ..AssignmentData::default()
    };
    let model = AssignmentModel::new(data).unwrap();
    let result = solve_assignment(&model, None, &limits(5_000_000), 1).unwrap();
    assert_eq!(result.diagnostics.mode, "bin_count");
    assert_eq!(result.objective, Some(3.0));
    // Weights 6,5,4,3,2 with capacity 10 fit in two bins.
    let weights = [6.0, 5.0, 4.0, 3.0, 2.0];
    let data = AssignmentData {
        model_id: "bp".into(),
        item_ids: (0..5).collect(),
        bin_ids: (0..5).collect(),
        dimensions: 1,
        weights: weights.to_vec(),
        capacity: vec![10.0; 5],
        open_cost: vec![1.0; 5],
        max_open: 5,
        ..AssignmentData::default()
    };
    let model = AssignmentModel::new(data).unwrap();
    let result = solve_assignment(&model, None, &limits(5_000_000), 2).unwrap();
    assert_eq!(result.objective, Some(2.0));
    assert_eq!(result.stop_reason, AssignmentStopReason::Proved);
}

#[test]
fn a_feasible_start_survives_and_invalid_input_is_rejected() {
    let data = AssignmentData {
        model_id: "s".into(),
        item_ids: vec![1, 2],
        bin_ids: vec![7, 8],
        dense_cost: vec![1.0, 5.0, 5.0, 1.0],
        max_open: 2,
        ..AssignmentData::default()
    };
    let model = AssignmentModel::new(data.clone()).unwrap();
    let result = solve_assignment(&model, Some(&[Some(8), Some(7)]), &limits(0), 1).unwrap();
    assert!(result.diagnostics.start_feasible);
    assert!(result.objective.unwrap() <= 10.0);
    let full = solve_assignment(&model, Some(&[Some(8), Some(7)]), &limits(100_000), 1).unwrap();
    assert_eq!(full.objective, Some(2.0));
    let mut bad = data.clone();
    bad.bin_ids = vec![7, 7];
    assert!(AssignmentModel::new(bad).is_err());
    let mut bad = data.clone();
    bad.dense_cost = vec![1.0];
    assert!(AssignmentModel::new(bad).is_err());
    let mut bad = data;
    bad.dense_pair_weights = vec![0.0, 1.0, 2.0, 0.0];
    assert!(AssignmentModel::new(bad).is_err());
}
