use std::cell::Cell;
use std::time::{Duration, Instant};

use structure_primal::{
    propose, verify, Budget, Kind, Mode, Model, Report, Row, StopReason, VerifyError,
};

struct Cover {
    model: Model,
    demands: Vec<i64>,
    capacity: i64,
    paths: usize,
    arcs: Vec<Vec<Option<usize>>>,
    starts: Vec<usize>,
    ends: Vec<usize>,
    states: Vec<usize>,
}

impl Cover {
    fn new(demands: &[i64], capacity: i64, paths: usize) -> Self {
        let n = demands.len();
        let mut model = Model {
            kinds: Vec::new(),
            lower: Vec::new(),
            upper: Vec::new(),
            costs: Vec::new(),
            rows: Vec::new(),
            maximize: false,
            offset: 17.0,
        };
        let mut arcs = vec![vec![None; n]; n];
        for (tail, outgoing) in arcs.iter_mut().enumerate() {
            for (head, arc) in outgoing.iter_mut().enumerate() {
                if tail != head {
                    *arc = Some(push_column(
                        &mut model,
                        Kind::Binary,
                        0.0,
                        1.0,
                        (100 * head + tail + 1) as f64,
                    ));
                }
            }
        }
        let starts: Vec<_> = (0..n)
            .map(|state| push_column(&mut model, Kind::Binary, 0.0, 1.0, state as f64))
            .collect();
        let ends: Vec<_> = (0..n)
            .map(|state| push_column(&mut model, Kind::Binary, 0.0, 1.0, (n - state) as f64))
            .collect();
        let states: Vec<_> = demands
            .iter()
            .map(|&demand| {
                push_column(
                    &mut model,
                    Kind::Continuous,
                    demand as f64,
                    capacity as f64,
                    0.0,
                )
            })
            .collect();

        for state in 0..n {
            let incoming = arcs.iter().filter_map(|outgoing| outgoing[state]);
            let outgoing = arcs[state].iter().flatten().copied();
            model.rows.push(quota(1, incoming.chain([starts[state]])));
            model.rows.push(quota(1, outgoing.chain([ends[state]])));
        }
        model.rows.push(quota(paths, starts.iter().copied()));
        model.rows.push(quota(paths, ends.iter().copied()));
        for (tail, outgoing) in arcs.iter().enumerate() {
            for (head, arc) in outgoing.iter().enumerate() {
                if let Some(arc) = arc {
                    model.rows.push(Row {
                        lo: (demands[head] - capacity) as f64,
                        hi: f64::INFINITY,
                        terms: vec![
                            (states[head], 1.0),
                            (states[tail], -1.0),
                            (*arc, -(capacity as f64)),
                        ],
                    });
                }
            }
        }
        Self {
            model,
            demands: demands.to_vec(),
            capacity,
            paths,
            arcs,
            starts,
            ends,
            states,
        }
    }

    fn witness(&self, routes: &[&[usize]]) -> Vec<f64> {
        let mut values = vec![0.0; self.model.kinds.len()];
        for route in routes {
            values[self.starts[route[0]]] = 1.0;
            values[self.ends[*route.last().unwrap()]] = 1.0;
            let mut load = 0;
            for &state in *route {
                load += self.demands[state];
                values[self.states[state]] = load as f64;
            }
            for edge in route.windows(2) {
                values[self.arcs[edge[0]][edge[1]].unwrap()] = 1.0;
            }
        }
        values
    }

    fn check(&self, values: &[f64]) {
        let mut seen = vec![false; self.states.len()];
        let mut paths = 0;
        for (start, column) in self.starts.iter().enumerate() {
            if values[*column] != 1.0 {
                continue;
            }
            paths += 1;
            let mut state = start;
            let mut load = 0;
            loop {
                assert!(!seen[state]);
                seen[state] = true;
                load += self.demands[state];
                assert!(load <= self.capacity);
                assert_eq!(values[self.states[state]], load as f64);
                let successors: Vec<_> = self.arcs[state]
                    .iter()
                    .enumerate()
                    .filter(|(_, arc)| arc.is_some_and(|arc| values[arc] == 1.0))
                    .map(|(head, _)| head)
                    .collect();
                if values[self.ends[state]] == 1.0 {
                    assert!(successors.is_empty());
                    break;
                }
                assert_eq!(successors.len(), 1);
                state = successors[0];
            }
        }
        assert_eq!(paths, self.paths);
        assert!(seen.into_iter().all(|visited| visited));
    }
}

fn push_column(model: &mut Model, kind: Kind, lower: f64, upper: f64, cost: f64) -> usize {
    let column = model.kinds.len();
    model.kinds.push(kind);
    model.lower.push(lower);
    model.upper.push(upper);
    model.costs.push(cost);
    column
}

fn quota(size: usize, columns: impl IntoIterator<Item = usize>) -> Row {
    Row {
        lo: size as f64,
        hi: size as f64,
        terms: columns.into_iter().map(|column| (column, 1.0)).collect(),
    }
}

fn budget() -> Budget<'static> {
    Budget::new(Instant::now() + Duration::from_secs(10), 1_000_000)
}

fn independent_objective(model: &Model, values: &[f64]) -> f64 {
    assert_eq!(values.len(), model.costs.len());
    for (column, &value) in values.iter().enumerate() {
        assert!(value.is_finite());
        assert!((model.lower[column]..=model.upper[column]).contains(&value));
        if matches!(model.kinds[column], Kind::Binary | Kind::Integer) {
            assert_eq!(value, value.round());
        }
    }
    for row in &model.rows {
        let activity: f64 = row.terms.iter().map(|&(i, a)| a * values[i]).sum();
        assert!((row.lo..=row.hi).contains(&activity));
    }
    model.offset
        + model
            .costs
            .iter()
            .zip(values)
            .map(|(cost, value)| cost * value)
            .sum::<f64>()
}

fn run(model: &Model, prior: Option<&[f64]>, mode: Mode) -> (Report, Vec<(Vec<f64>, f64)>) {
    let mut published = Vec::new();
    let report = propose(model, prior, mode, &mut budget(), &mut |point| {
        assert_eq!(
            independent_objective(model, point.values()),
            point.objective()
        );
        published.push((point.values().to_vec(), point.objective()));
    })
    .unwrap();
    (report, published)
}

#[test]
fn anonymous_cover_handles_other_sizes_and_fleets() {
    for cover in [
        Cover::new(&[4, 3, 2], 5, 2),
        Cover::new(&[7, 6, 5, 4, 3, 2, 1], 10, 3),
    ] {
        let (scan, published) = run(&cover.model, None, Mode::Scan);
        let n = cover.states.len();
        assert!(scan.recognized);
        assert_eq!(scan.groups, 2 * n + 2);
        assert_eq!(scan.links, n * (n - 1));
        assert_eq!(scan.paths, cover.paths);
        assert_eq!(scan.capacity, cover.capacity as f64);
        assert!(scan.best.is_none());
        assert!(published.is_empty());

        let (basic, _) = run(&cover.model, None, Mode::Basic);
        let (ordered, published) = run(&cover.model, None, Mode::Ordered);
        let basic = basic.best.unwrap();
        let ordered = ordered.best.unwrap();
        assert_eq!(published.first().unwrap().0, basic.values());
        cover.check(basic.values());
        cover.check(ordered.values());
        assert!(ordered.objective() < basic.objective());
        assert_eq!(published.last().unwrap().0, ordered.values());
    }
}

#[test]
fn normalization_preserves_original_indices_and_fixed_column_cost() {
    let cover = Cover::new(&[5, 3, 2], 5, 2);
    let (reference, _) = run(&cover.model, None, Mode::Ordered);
    let reference = reference.best.unwrap();
    let mut transformed = cover.model.clone();
    let fixed = push_column(&mut transformed, Kind::Continuous, 3.0, 3.0, -7.0);
    let columns = transformed.kinds.len();
    transformed.kinds.reverse();
    transformed.lower.reverse();
    transformed.upper.reverse();
    transformed.costs.reverse();
    transformed.rows.reverse();
    for (index, row) in transformed.rows.iter_mut().enumerate() {
        let scale = [0.125, -0.75, 4.5][index % 3];
        row.terms.push((fixed, 2.0));
        row.lo += 6.0;
        row.hi += 6.0;
        for (column, factor) in &mut row.terms {
            *column = columns - 1 - *column;
            *factor *= scale;
        }
        row.terms.reverse();
        row.lo *= scale;
        row.hi *= scale;
        if scale < 0.0 {
            std::mem::swap(&mut row.lo, &mut row.hi);
        }
    }
    let (report, _) = run(&transformed, None, Mode::Ordered);
    let point = report.best.unwrap();
    assert_eq!(point.values()[0], 3.0);
    assert_eq!(point.objective(), reference.objective() - 21.0);
    let mut recovered = point.values()[1..].to_vec();
    recovered.reverse();
    assert_eq!(recovered, reference.values());
    cover.check(&recovered);
}

#[test]
fn capacity_equal_demands_form_singleton_paths() {
    let cover = Cover::new(&[2, 2, 2], 2, 3);
    let expected = cover.witness(&[&[0], &[1], &[2]]);
    let (report, _) = run(&cover.model, None, Mode::Ordered);
    assert!(report.recognized);
    assert_eq!(report.paths, 3);
    let point = report.best.unwrap();
    assert_eq!(point.values(), expected);
    cover.check(point.values());
}

#[test]
fn maximizing_cover_keeps_better_prior_and_rejects_damaged_prior() {
    let mut cover = Cover::new(&[4, 3, 2], 5, 2);
    let (minimum, _) = run(&cover.model, None, Mode::Ordered);
    let minimum = minimum.best.unwrap();
    cover.model.maximize = true;
    for cost in &mut cover.model.costs {
        *cost = -*cost;
    }
    let (maximum, published) = run(&cover.model, None, Mode::Ordered);
    let maximum = maximum.best.unwrap();
    assert_eq!(maximum.values(), minimum.values());
    assert_eq!(
        maximum.objective(),
        2.0 * cover.model.offset - minimum.objective()
    );
    assert!(maximum.objective() > published.first().unwrap().1);

    let (better_prior, _) = run(&cover.model, Some(maximum.values()), Mode::Basic);
    assert_eq!(better_prior.best.unwrap().values(), maximum.values());
    let mut damaged = maximum.values().to_vec();
    damaged[cover.arcs[2][1].unwrap()] = 0.0;
    let (recovered, published) = run(&cover.model, Some(&damaged), Mode::Basic);
    assert_eq!(published.len(), 1);
    assert_ne!(recovered.best.as_ref().unwrap().values(), damaged);
    cover.check(recovered.best.unwrap().values());
}

#[test]
fn greedy_partition_can_miss_a_feasible_cover() {
    let cover = Cover::new(&[3, 3, 2, 2, 2], 6, 2);
    let witness = cover.witness(&[&[0, 1], &[2, 3, 4]]);
    independent_objective(&cover.model, &witness);

    let (scan, _) = run(&cover.model, None, Mode::Scan);
    assert_eq!(scan.paths, 2);
    let (miss, published) = run(&cover.model, None, Mode::Basic);
    assert!(miss.recognized);
    assert_eq!(miss.attempted, 1);
    assert_eq!(miss.constructed, 0);
    assert!(miss.best.is_none());
    assert!(published.is_empty());

    let (preserved, published) = run(&cover.model, Some(&witness), Mode::Ordered);
    assert_eq!(preserved.best.unwrap().values(), witness);
    assert_eq!(published.len(), 1);
}

#[test]
fn deceptive_full_size_matrices_abstain_without_publication() {
    let cover = Cover::new(&[4, 3, 2], 5, 2);
    let first_guard = 2 * cover.states.len() + 2;
    let mut duplicate_witness = cover.model.clone();
    duplicate_witness.rows[first_guard + 1] = duplicate_witness.rows[first_guard].clone();

    let mut inconsistent_membership = cover.model.clone();
    let into_first = cover.arcs[2][0].unwrap();
    let into_second = cover.arcs[0][1].unwrap();
    for (row, old, new) in [(0, into_first, into_second), (2, into_second, into_first)] {
        let entry = inconsistent_membership.rows[row]
            .terms
            .iter_mut()
            .find(|(column, _)| *column == old)
            .unwrap();
        entry.0 = new;
    }

    let mut inconsistent_fleet = cover.model.clone();
    inconsistent_fleet.rows[first_guard - 1] = quota(3, cover.ends.iter().copied());

    let mut unsafe_off_guard = cover.model.clone();
    let guard = &mut unsafe_off_guard.rows[first_guard];
    guard.lo += 1.0;
    guard.terms[2].1 += 1.0;

    let mut perturbed_state = cover.model.clone();
    perturbed_state.rows[first_guard].terms[0].1 += 1e-8;

    for (case, model) in [
        ("duplicate witness", duplicate_witness),
        ("diagonal membership", inconsistent_membership),
        ("mismatched fleet", inconsistent_fleet),
        ("unsafe inactive guard", unsafe_off_guard),
        ("unequal state coefficients", perturbed_state),
    ] {
        let (scan, _) = run(&model, None, Mode::Scan);
        assert!(!scan.recognized, "{case}");
        let (report, published) = run(&model, None, Mode::Ordered);
        assert!(report.best.is_none(), "{case}");
        assert!(published.is_empty(), "{case}");
    }
}

fn verifier_inputs() -> (Model, Vec<f64>) {
    let model = Model {
        kinds: vec![
            Kind::Binary,
            Kind::Integer,
            Kind::Continuous,
            Kind::Continuous,
        ],
        lower: vec![0.0, -3.0, f64::NEG_INFINITY, 8.0],
        upper: vec![1.0, 3.0, f64::INFINITY, 8.0],
        costs: vec![3.0, -4.0, 2.0, 1.0],
        rows: vec![
            Row {
                lo: 0.0,
                hi: 0.0,
                terms: vec![(3, 2.0), (3, -2.0), (2, 0.0)],
            },
            Row {
                lo: -1.5,
                hi: -0.5,
                terms: vec![(1, 0.5), (1, 0.5), (2, 1.0)],
            },
            Row {
                lo: f64::NEG_INFINITY,
                hi: 1.0,
                terms: vec![(0, 1.0)],
            },
            Row {
                lo: 0.5,
                hi: f64::INFINITY,
                terms: vec![(2, 1.0)],
            },
            Row {
                lo: -1.0,
                hi: 0.0,
                terms: vec![],
            },
        ],
        maximize: true,
        offset: -9.0,
    };
    (model, vec![1.0, -2.0, 0.5, 8.0])
}

#[test]
fn verifier_checks_full_original_point_and_objective() {
    let (model, values) = verifier_inputs();
    let point = verify(&model, &values, &mut budget()).unwrap();
    assert_eq!(point.objective(), 11.0);
    assert_eq!(point.objective(), independent_objective(&model, &values));
    assert_eq!(point.values(), values);

    for (column, replacement) in [(0, 0.5), (1, -2.25), (2, 0.25), (3, 7.0), (2, f64::NAN)] {
        let mut corrupt = values.clone();
        corrupt[column] = replacement;
        assert!(verify(&model, &corrupt, &mut budget()).is_err());
    }
    let mut swapped = values.clone();
    swapped.swap(1, 2);
    assert!(verify(&model, &swapped, &mut budget()).is_err());
    assert!(verify(&model, &values[..3], &mut budget()).is_err());

    let mut uncovered = model.clone();
    uncovered.rows.last_mut().unwrap().lo = 0.25;
    uncovered.rows.last_mut().unwrap().hi = 1.0;
    let (report, published) = run(&uncovered, Some(&values), Mode::Basic);
    assert!(report.best.is_none());
    assert!(published.is_empty());
}

#[test]
fn duplicate_terms_preserve_exact_and_fractional_cancellation_residuals() {
    let extreme = 2_f64.powi(54);
    let mut model = Model {
        kinds: vec![Kind::Binary],
        lower: vec![0.0],
        upper: vec![1.0],
        costs: vec![2.0],
        rows: vec![Row {
            lo: 1.0,
            hi: 1.0,
            terms: vec![(0, extreme), (0, 1.0), (0, -extreme)],
        }],
        maximize: false,
        offset: -3.0,
    };
    let point = verify(&model, &[1.0], &mut budget()).unwrap();
    assert_eq!(point.violations().rows, 0.0);
    assert_eq!(point.objective(), -1.0);

    let row = &mut model.rows[0];
    row.lo = 0.125;
    row.hi = 0.125;
    row.terms[1].1 = 0.125;
    let compensated = verify(&model, &[1.0], &mut budget()).unwrap();
    assert_eq!(compensated.violations().rows, 0.0);

    model.rows[0].lo = 0.0;
    model.rows[0].hi = 0.0;
    assert!(matches!(
        verify(&model, &[1.0], &mut budget()),
        Err(VerifyError::InvalidPoint(_))
    ));
}

#[test]
fn fractional_term_preserves_previous_integer_product_rounding_error() {
    let large: i64 = 134_217_729;
    let rounded = (large * large - 1) as f64;
    let mut model = Model {
        kinds: vec![Kind::Integer, Kind::Binary],
        lower: vec![large as f64, 0.0],
        upper: vec![large as f64, 1.0],
        costs: vec![0.0, 0.0],
        rows: vec![Row {
            lo: 1.125,
            hi: 1.125,
            terms: vec![(0, large as f64), (1, -rounded), (1, 0.125)],
        }],
        maximize: false,
        offset: 0.0,
    };
    let values = [large as f64, 1.0];
    assert!(verify(&model, &values, &mut budget()).is_ok());

    model.rows[0].lo = 0.125;
    model.rows[0].hi = 0.125;
    assert!(matches!(
        verify(&model, &values, &mut budget()),
        Err(VerifyError::InvalidPoint(_))
    ));
}

#[test]
fn malformed_model_cannot_publish_even_with_a_prior() {
    let (model, values) = verifier_inputs();
    let mut incompatible = model.clone();
    incompatible.upper[1] = -4.0;
    let mut short = model.clone();
    short.costs.pop();
    let mut bad_index = model.clone();
    bad_index.rows[0].terms.push((values.len(), 0.0));
    let mut nonfinite = model.clone();
    nonfinite.rows[0].terms.push((0, f64::INFINITY));
    let mut nan = model.clone();
    nan.rows[0].hi = f64::NAN;
    for invalid in [incompatible, short, bad_index, nonfinite, nan] {
        assert!(verify(&invalid, &values, &mut budget()).is_err());
        assert!(propose(
            &invalid,
            Some(&values),
            Mode::Basic,
            &mut budget(),
            &mut |_| { panic!("a malformed model published a point") }
        )
        .is_err());
        let mut no_work = Budget::new(Instant::now(), 0);
        let off = propose(
            &invalid,
            Some(&values),
            Mode::Off,
            &mut no_work,
            &mut |_| panic!("off mode published a point"),
        )
        .unwrap();
        assert_eq!(off.work, 0);
        assert!(off.best.is_none());
    }
}

#[test]
fn prior_survives_cancellation_triggered_after_publication() {
    let cover = Cover::new(&[4, 3, 2], 5, 2);
    let prior = cover.witness(&[&[0], &[2, 1]]);
    let cancelled = Cell::new(false);
    let should_cancel = || cancelled.get();
    let mut budget = budget().with_cancellation(&should_cancel);
    let report = propose(
        &cover.model,
        Some(&prior),
        Mode::Ordered,
        &mut budget,
        &mut |point| {
            assert!(!cancelled.replace(true));
            assert_eq!(point.values(), prior);
            assert_eq!(
                point.objective(),
                independent_objective(&cover.model, &prior)
            );
        },
    )
    .unwrap();
    assert!(cancelled.get());
    assert_eq!(report.stop, Some(StopReason::Cancelled));
    assert_eq!(report.best.unwrap().values(), prior);
}

#[test]
fn verification_honors_exhaustion_and_deadlines() {
    let (mut model, values) = verifier_inputs();
    model.rows.extend((0..600).map(|_| Row {
        lo: 1.0,
        hi: 1.0,
        terms: vec![(0, 1.0)],
    }));
    let mut full = budget();
    verify(&model, &values, &mut full).unwrap();
    assert!(full.work() > 2);

    let work_limit = full.work() / 2;
    let mut partial = Budget::new(Instant::now() + Duration::from_secs(10), work_limit);
    assert!(matches!(
        verify(&model, &values, &mut partial),
        Err(VerifyError::Interrupted(StopReason::WorkLimit))
    ));
    assert!(partial.work() <= work_limit);

    let mut expired = Budget::new(Instant::now(), full.work());
    let report = propose(
        &model,
        Some(&values),
        Mode::Basic,
        &mut expired,
        &mut |_| panic!("expired work published a point"),
    )
    .unwrap();
    assert_eq!(report.stop, Some(StopReason::Deadline));
    assert!(report.best.is_none());
}
