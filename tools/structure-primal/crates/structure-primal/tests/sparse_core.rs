use std::cell::Cell;
use std::time::{Duration, Instant};
use structure_primal::{
    normalize_row, propose, propose_csr, verify, verify_with_tolerances, Budget, InputError, Kind,
    Mode, Model, Row, RowNormalization, SparseInput, StopReason, Tolerances, VerifyError,
};

fn budget() -> Budget<'static> {
    Budget::new(Instant::now() + Duration::from_secs(5), 1_000_000)
}

fn sparse<'a>(offsets: &'a [i32], indices: &'a [i32], values: &'a [f64]) -> SparseInput<'a, i32> {
    SparseInput {
        kinds: &[Kind::Binary, Kind::Continuous],
        lower: &[0.0, f64::NEG_INFINITY],
        upper: &[1.0, f64::INFINITY],
        costs: &[2.0, 3.0],
        row_lower: &[3.0, f64::NEG_INFINITY, 0.0],
        row_upper: &[3.0, 6.0, 0.0],
        offsets,
        indices,
        values,
        maximize: true,
        offset: 7.0,
    }
}

#[test]
fn csr_and_csc_preserve_activity_and_objective() {
    let csr = sparse(&[0, 3, 5, 5], &[0, 1, 0, 0, 1], &[3.0, 1.0, -2.0, 0.0, 3.0]);
    let csc = sparse(&[0, 3, 5], &[0, 0, 1, 0, 1], &[3.0, -2.0, 0.0, 1.0, 3.0]);
    let csr_model = Model::from_csr(csr, &mut budget()).unwrap();
    let csc_model = Model::from_csc(csc, &mut budget()).unwrap();
    for model in [&csr_model, &csc_model] {
        assert!(model.maximize);
        assert!(model.rows[2].terms.is_empty());
        assert_eq!(model.rows[0].terms.len(), 3);
        assert!(model.rows[1].terms.iter().any(|term| term.1 == 0.0));
        let point = verify(model, &[1.0, 2.0], &mut budget()).unwrap();
        assert_eq!(point.objective(), 15.0);
        assert_eq!(point.violations().rows, 0.0);
        assert!(verify(model, &[1.0, 2.00001], &mut budget()).is_err());
    }
}

#[test]
fn malformed_compressed_arrays_are_rejected() {
    for input in [
        sparse(&[], &[], &[]),
        sparse(&[0, 1, 2, 1], &[0], &[1.0]),
        sparse(&[0, -1, 0, 1], &[0], &[1.0]),
        sparse(&[0, 0, 0, 1], &[-1], &[1.0]),
        sparse(&[0, 0, 0, 1], &[2], &[1.0]),
        sparse(&[0, 0, 0, 1], &[0], &[f64::INFINITY]),
        sparse(&[0, 0, 0, 1], &[0], &[f64::NAN]),
        sparse(&[0, 0, 0, 0], &[0], &[1.0]),
    ] {
        assert!(matches!(
            Model::from_csr(input, &mut budget()),
            Err(InputError::Invalid(_))
        ));
    }
    let mut invalid_bound = sparse(&[0, 0, 0, 0], &[], &[]);
    invalid_bound.row_lower = &[0.0, f64::INFINITY, 0.0];
    assert!(matches!(
        Model::from_csr(invalid_bound, &mut budget()),
        Err(InputError::Invalid(_))
    ));

    let mut feature_budget = budget();
    let report = propose_csr(
        sparse(&[], &[], &[]),
        Some(&[f64::NAN]),
        Mode::Off,
        &mut feature_budget,
        &mut |_| panic!("Off mode tried to publish a point"),
    )
    .unwrap();
    assert_eq!(report.work, 0);
    assert_eq!(report.reason, "off");
}

#[test]
fn signed_scaled_ranged_row_keeps_its_inverse() {
    let model = Model {
        kinds: vec![Kind::Binary, Kind::Binary, Kind::Continuous],
        lower: vec![0.0, 0.0, 3.0],
        upper: vec![1.0, 1.0, 3.0],
        costs: vec![0.0; 3],
        rows: vec![Row {
            lo: 2.0,
            hi: 22.0,
            terms: vec![(2, 2.0), (0, 2.0), (0, 2.0), (1, -8.0), (2, 0.0)],
        }],
        offset: 0.0,
        maximize: false,
    };
    let options = RowNormalization {
        scale: 4.0,
        reverse: true,
        complement_negative_binaries: true,
    };
    let view = normalize_row(&model, 0, options, &mut budget())
        .unwrap()
        .unwrap();
    assert_eq!(view.row_id, 0);
    assert_eq!(view.fixed, [(2, 3.0)]);
    assert_eq!(view.complemented, [0]);
    assert_eq!(view.constant_shift, 10.0);
    assert_eq!((view.lo, view.hi), (-3.0, 2.0));
    assert_eq!(view.terms, [(0, 1.0), (1, 2.0)]);
    for first in [0.0, 1.0] {
        for second in [0.0, 1.0] {
            let original = 4.0 * first - 8.0 * second + 6.0;
            let transformed = (1.0 - first) + 2.0 * second;
            assert_eq!(original, view.constant_shift - view.scale * transformed);
            assert_eq!(
                (2.0..=22.0).contains(&original),
                (view.lo..=view.hi).contains(&transformed)
            );
        }
    }
}

#[test]
fn normalization_rejects_rounding_and_keeps_subnormal_coefficients() {
    let tiny = f64::from_bits(1);
    let mut model = Model {
        kinds: vec![Kind::Continuous],
        lower: vec![0.0],
        upper: vec![1.0],
        costs: vec![0.0],
        rows: vec![Row {
            lo: 0.0,
            hi: tiny,
            terms: vec![(0, tiny)],
        }],
        offset: 0.0,
        maximize: false,
    };
    let row = normalize_row(&model, 0, RowNormalization::default(), &mut budget())
        .unwrap()
        .unwrap();
    assert_eq!(row.terms, [(0, tiny)]);
    let scale = RowNormalization {
        scale: 2.0,
        ..RowNormalization::default()
    };
    assert!(normalize_row(&model, 0, scale, &mut budget())
        .unwrap()
        .is_none());

    model.rows[0].terms.push((0, -tiny));
    let row = normalize_row(&model, 0, RowNormalization::default(), &mut budget())
        .unwrap()
        .unwrap();
    assert!(row.terms.is_empty());
    model.rows[0].terms = vec![(0, 1.0), (0, tiny)];
    assert!(
        normalize_row(&model, 0, RowNormalization::default(), &mut budget())
            .unwrap()
            .is_none()
    );
}

#[test]
fn work_limit_stops_repeatably_and_clock_interrupts_large_scan() {
    let nonzeros = 2_000usize;
    let offsets = [0, nonzeros as i32, nonzeros as i32, nonzeros as i32];
    let indices = vec![0; nonzeros];
    let values = vec![1.0; nonzeros];
    let input = sparse(&offsets, &indices, &values);
    for _ in 0..2 {
        let start = Instant::now();
        let same_time = || start;
        let mut budget = Budget::with_clock(start + Duration::from_secs(1), 800, &same_time);
        assert!(matches!(
            Model::from_csr(input, &mut budget),
            Err(InputError::Interrupted(StopReason::WorkLimit))
        ));
        assert_eq!(budget.work(), 7);
    }

    let start = Instant::now();
    let ticks = Cell::new(0);
    let ticking_clock = || {
        let tick = ticks.get();
        ticks.set(tick + 1);
        start + Duration::from_millis(tick)
    };
    let mut budget = Budget::with_clock(start + Duration::from_millis(8), u64::MAX, &ticking_clock);
    assert!(matches!(
        Model::from_csr(input, &mut budget),
        Err(InputError::Interrupted(StopReason::Deadline))
    ));
    assert!(budget.work() < nonzeros as u64);
}

#[test]
fn conservative_product_residual_uses_original_arithmetic() {
    let model = Model {
        kinds: vec![Kind::Continuous],
        lower: vec![0.0],
        upper: vec![1.0],
        costs: vec![1.0],
        rows: vec![Row {
            lo: 0.01,
            hi: 0.01,
            terms: vec![(0, 0.1)],
        }],
        offset: 0.0,
        maximize: false,
    };
    assert!(verify(&model, &[0.1], &mut budget()).is_ok());
    let exact = Tolerances {
        bounds: 0.0,
        integrality: 0.0,
        rows: 0.0,
    };
    assert!(matches!(
        verify_with_tolerances(&model, &[0.1], exact, &mut budget()),
        Err(VerifyError::InvalidPoint(_))
    ));
}

#[test]
fn verified_prior_survives_expiration_before_the_callback() {
    let model = Model {
        kinds: vec![],
        lower: vec![],
        upper: vec![],
        costs: vec![],
        rows: vec![],
        offset: 7.0,
        maximize: false,
    };
    let start = Instant::now();
    for deadline in 1..32 {
        let ticks = Cell::new(0);
        let clock = || {
            let tick = ticks.get();
            ticks.set(tick + 1);
            start + Duration::from_millis(tick)
        };
        let mut budget = Budget::with_clock(start + Duration::from_millis(deadline), 100, &clock);
        let mut observations = 0;
        let report = propose(&model, Some(&[]), Mode::Scan, &mut budget, &mut |_| {
            observations += 1;
        })
        .unwrap();
        if report.verified == 1 && observations == 0 {
            assert_eq!(report.stop, Some(StopReason::Deadline));
            assert_eq!(report.best.unwrap().objective(), 7.0);
            return;
        }
    }
    panic!("clock sweep did not exercise the gap before publication");
}
