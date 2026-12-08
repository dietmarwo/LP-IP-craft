//! Differential checks for the frozen serial dual simplex paths.
use lp_ip_craft::{
    Bounds, CsrMatrix, CsrPattern, Model, ModelData, Sense, Tolerances, VariableKind, evaluate,
    safe_dual_bound,
};
use lp_ip_craft_native::highs_layers::{
    FactorClock, FactorHint, HiGhsLp, HighsRandom, LeavingRows, Orientation, Phase2Options,
    PriceEntry, PriceStrategy, PricingMatrix, RatioFailure, RatioPivot, RatioTest, ScaleStrategy,
    SerialPhase2, SolveDensities, SparseMatrix, empty_vector,
};
use std::fs::File;
use std::io::{self, BufReader, Read};

struct Tape<R>(R);
impl<R: Read> Tape<R> {
    fn bytes<const N: usize>(&mut self) -> [u8; N] {
        let mut bytes = [0; N];
        self.0
            .read_exact(&mut bytes)
            .expect("complete simplex event");
        bytes
    }
    fn i32(&mut self) -> i32 {
        i32::from_le_bytes(self.bytes())
    }
    fn u64(&mut self) -> u64 {
        u64::from_le_bytes(self.bytes())
    }
    fn f64(&mut self) -> f64 {
        f64::from_le_bytes(self.bytes())
    }
    fn flag(&mut self) -> bool {
        self.bytes::<1>()[0] != 0
    }
    fn len(&mut self) -> usize {
        usize::try_from(self.i32()).expect("nonnegative length")
    }
    fn vec<T>(&mut self, read: fn(&mut Self) -> T) -> Vec<T> {
        let size = self.u64();
        assert!(size <= 20_000_000, "unexpected tape length");
        (0..size).map(|_| read(self)).collect()
    }
    fn entries(&mut self) -> Vec<(usize, f64)> {
        (0..self.len()).map(|_| (self.len(), self.f64())).collect()
    }
    fn next(&mut self) -> io::Result<Option<u8>> {
        let mut byte = [0];
        match self.0.read(&mut byte)? {
            0 => Ok(None),
            _ => Ok(Some(byte[0])),
        }
    }
}

fn equal_bits(actual: f64, expected: f64, stage: &str, event: usize) {
    assert_eq!(
        actual.to_bits(),
        expected.to_bits(),
        "{stage} event={event}: {actual:?} != {expected:?}"
    );
}

fn random_init(tape: &mut Tape<impl Read>, event: usize, first: bool) {
    let seed = tape.len() as u32;
    let start = tape.u64();
    let mut random = HighsRandom::from_state(start);
    if first {
        assert_eq!(
            random,
            HighsRandom::seed(seed),
            "initial seed event={event}"
        );
    }
    for _ in 0..2 {
        let expected = tape.vec(Tape::len);
        let mut actual: Vec<_> = (0..expected.len()).collect();
        random.shuffle(&mut actual);
        for (i, (actual, expected)) in actual.into_iter().zip(expected).enumerate() {
            assert_eq!(actual, expected, "permutation slot={i} event={event}");
        }
    }
    for value in tape.vec(Tape::f64) {
        equal_bits(random.fraction(), value, "initial random fraction", event);
    }
    assert_eq!(
        random.state(),
        tape.u64(),
        "initial random state event={event}"
    );
}

fn list(tape: &mut Tape<impl Read>, event: usize) {
    let iteration = tape.i32();
    let density = tape.f64();
    let infeasibility = tape.vec(Tape::f64);
    let weight = tape.vec(Tape::f64);
    let expected_count = tape.i32();
    let expected_cutoff = tape.f64();
    let actual = LeavingRows::build(&infeasibility, &weight, density);
    equal_bits(actual.cutoff(), expected_cutoff, "list cutoff", event);
    assert_eq!(
        actual.dense(),
        expected_count < 0,
        "list density iteration={iteration}"
    );
    if expected_count > 0 {
        let expected = tape.vec(Tape::len);
        assert_eq!(actual.rows(), expected, "list order iteration={iteration}");
    } else if expected_count == 0 {
        assert!(
            actual.rows().is_empty(),
            "expected empty list iteration={iteration}"
        );
    }
}

fn leaving(tape: &mut Tape<impl Read>, event: usize) {
    let iteration = tape.i32();
    let size = tape.len();
    let count = tape.i32();
    let cutoff = tape.f64();
    let mut rng = HighsRandom::from_state(tape.u64());
    let post_seed = tape.u64();
    let expected_start = tape.len();
    let expected_choice = usize::try_from(tape.i32()).ok();
    let expected_merit = tape.f64();
    let expected_refresh = tape.flag();
    let mut infeasibility = vec![0.; size];
    let mut weight = vec![1.; size];
    let mut rows = Vec::with_capacity(count.unsigned_abs() as usize);
    for _ in 0..count.unsigned_abs() {
        let row = tape.len();
        infeasibility[row] = tape.f64();
        weight[row] = tape.f64();
        rows.push(row);
    }
    let scan = LeavingRows::from_snapshot(rows, count < 0, cutoff, size).scan(
        &infeasibility,
        &weight,
        &mut rng,
    );
    assert_eq!(scan.start, expected_start, "rotation iteration={iteration}");
    assert_eq!(rng.state(), post_seed, "random state iteration={iteration}");
    assert_eq!(
        scan.row, expected_choice,
        "leaving row iteration={iteration}"
    );
    equal_bits(scan.merit, expected_merit, "leaving merit", event);
    assert_eq!(
        scan.refresh, expected_refresh,
        "refresh iteration={iteration}"
    );
}

fn matrix(tape: &mut Tape<impl Read>) -> PricingMatrix {
    let columns = tape.len();
    let rows = tape.len();
    let matrix = SparseMatrix {
        columns,
        rows,
        orientation: Orientation::Columnwise,
        start: tape.vec(Tape::len),
        index: tape.vec(Tape::len),
        value: tape.vec(Tape::f64),
    };
    PricingMatrix::new(matrix, tape.vec(|t| i8::from_le_bytes(t.bytes())))
}

fn price_strategy(tape: &mut Tape<impl Read>) -> PriceStrategy {
    match tape.i32() {
        0 => PriceStrategy::Columns,
        1 => PriceStrategy::Rows,
        2 => PriceStrategy::RowsSwitch,
        3 => PriceStrategy::RowsSwitchColumns,
        value => panic!("unsupported PRICE strategy {value}"),
    }
}

fn price(tape: &mut Tape<impl Read>, matrix: &PricingMatrix, event: usize) -> Vec<(usize, f64)> {
    let iteration = tape.i32();
    assert!(!tape.flag(), "quad precision PRICE iteration={iteration}");
    let strategy = price_strategy(tape);
    let history = tape.f64();
    let mut ep = empty_vector(matrix.matrix.rows);
    for (row, value) in tape.entries() {
        ep.values[row] = value;
        ep.index.push(row);
    }
    let actual = matrix.price(&ep, history, strategy);
    let expected = tape.entries();
    assert_eq!(
        actual.index.len(),
        expected.len(),
        "PRICE count iteration={iteration}"
    );
    for (&got, (want, value)) in actual.index.iter().zip(expected) {
        assert_eq!(got, want, "PRICE order iteration={iteration}");
        equal_bits(actual.values[got], value, "PRICE coefficient", event);
    }
    let mut packed: Vec<_> = actual
        .index
        .into_iter()
        .map(|j| (j, actual.values[j]))
        .collect();
    packed.extend(
        ep.index
            .into_iter()
            .map(|r| (matrix.matrix.columns + r, ep.values[r])),
    );
    packed
}

fn ratio_input(
    tape: &mut Tape<impl Read>,
    composed_price: Vec<(usize, f64)>,
    event: usize,
) -> Result<RatioPivot, RatioFailure> {
    let iteration = tape.i32();
    let updates = tape.len();
    let delta = tape.f64();
    let tolerance = tape.f64();
    let len = tape.len();
    assert_eq!(
        len,
        composed_price.len(),
        "priced input length iteration={iteration}"
    );
    let packed: Vec<_> = composed_price
        .into_iter()
        .map(|(variable, coefficient)| {
            assert_eq!(variable, tape.len(), "packed index iteration={iteration}");
            equal_bits(coefficient, tape.f64(), "packed coefficient", event);
            PriceEntry {
                variable,
                coefficient,
                movement: i8::from_le_bytes(tape.bytes()),
                reduced_cost: tape.f64(),
                bound_range: tape.f64(),
                permutation: tape.len(),
            }
        })
        .collect();
    let test = RatioTest::prepare(&packed, delta, tolerance, updates);
    equal_bits(test.expanded_step(), tape.f64(), "expanded theta", event);
    let expected = tape.entries();
    assert_eq!(
        test.candidates().len(),
        expected.len(),
        "candidates iteration={iteration}"
    );
    for (p, (variable, alpha)) in test.candidates().iter().zip(expected) {
        assert_eq!(
            p.entry.variable, variable,
            "candidate order iteration={iteration}"
        );
        equal_bits(p.alpha, alpha, "candidate coefficient", event);
    }
    test.choose()
}

fn ratio_output(
    tape: &mut Tape<impl Read>,
    output: Result<RatioPivot, RatioFailure>,
    event: usize,
) -> usize {
    let status = tape.i32();
    if status != 0 {
        assert_eq!(
            output.unwrap_err(),
            RatioFailure::NoBreakpoint,
            "no breakpoint event={event}"
        );
        return 0;
    }
    let pivot = output.unwrap_or_else(|error| panic!("entering column event={event}: {error:?}"));
    assert_eq!(pivot.entering, tape.len(), "entering column event={event}");
    equal_bits(pivot.alpha, tape.f64(), "signed pivot", event);
    equal_bits(pivot.theta, tape.f64(), "dual step", event);
    let flips = tape.entries();
    assert_eq!(pivot.flips.len(), flips.len(), "flip count event={event}");
    for (&(actual, shift), (expected, delta)) in pivot.flips.iter().zip(flips) {
        assert_eq!(actual, expected, "flip order event={event}");
        equal_bits(shift, delta, "flip magnitude", event);
    }
    pivot.flips.len()
}

struct Problem {
    step: usize,
    seed: u32,
    scale: ScaleStrategy,
    scale_limit: i32,
    perturbation: f64,
    col_lo: Vec<f64>,
    col_hi: Vec<f64>,
    row_lo: Vec<f64>,
    row_hi: Vec<f64>,
    cost: Vec<f64>,
    basis: Option<Vec<u8>>,
}

fn problem(tape: &mut Tape<impl Read>) -> Problem {
    let step = tape.len();
    let seed = tape.len() as u32;
    let scale = match tape.i32() {
        0 => ScaleStrategy::Off,
        1 => ScaleStrategy::Choose,
        2 => ScaleStrategy::Equilibration,
        3 => ScaleStrategy::ForcedEquilibration,
        4 => ScaleStrategy::MaxValue,
        n => panic!("unsupported scale strategy {n}"),
    };
    let scale_limit = tape.i32();
    let perturbation = tape.f64();
    let cost = tape.vec(Tape::f64);
    let col_lo = tape.vec(Tape::f64);
    let col_hi = tape.vec(Tape::f64);
    let row_lo = tape.vec(Tape::f64);
    let row_hi = tape.vec(Tape::f64);
    let valid = tape.flag();
    let mut columns = tape.vec(|r| r.bytes::<1>()[0]);
    columns.extend(tape.vec(|r| r.bytes::<1>()[0]));
    let basis = valid.then_some(columns);
    Problem {
        step,
        seed,
        scale,
        scale_limit,
        perturbation,
        col_lo,
        col_hi,
        row_lo,
        row_hi,
        cost,
        basis,
    }
}

impl Problem {
    fn model(&self, scaling: &Scaling) -> HiGhsLp {
        let mut matrix = scaling.matrix.clone();
        matrix.value.clone_from(&scaling.original_coefficients);
        let mut lp = HiGhsLp::new(
            matrix,
            Sense::Minimize,
            0.,
            self.cost.clone(),
            [self.col_lo.clone(), self.col_hi.clone()],
            [self.row_lo.clone(), self.row_hi.clone()],
        );
        lp.consider_scaling(self.scale, self.scale_limit);
        assert_eq!(
            lp.scaling(),
            (scaling.columns.as_slice(), scaling.rows.as_slice()),
            "Rust scale factors"
        );
        assert_eq!(lp.matrix.start, scaling.matrix.start, "Rust matrix starts");
        assert_eq!(lp.matrix.index, scaling.matrix.index, "Rust matrix indices");
        assert_eq!(lp.matrix.value.len(), scaling.matrix.value.len());
        for (i, (got, want)) in lp
            .matrix
            .value
            .iter()
            .zip(&scaling.matrix.value)
            .enumerate()
        {
            assert_eq!(got.to_bits(), want.to_bits(), "Rust matrix value={i}");
        }
        lp
    }
}

struct Scaling {
    matrix: SparseMatrix,
    columns: Vec<f64>,
    rows: Vec<f64>,
    original_coefficients: Vec<f64>,
}

fn scaling(path: std::ffi::OsString) -> Scaling {
    let report = std::fs::read_to_string(path).expect("Stage 1 Rust representation");
    let lines: Vec<_> = report.lines().take(30).collect();
    let ints = |line: usize, key: &str| {
        let mut tokens = lines[line].split_whitespace();
        assert_eq!(tokens.next(), Some(key), "Stage 1 data");
        tokens.map(|t| t.parse::<usize>().unwrap()).collect()
    };
    let floats = |line: usize, key: &str| {
        let mut tokens = lines[line].split_whitespace();
        assert_eq!(tokens.next(), Some(key), "Stage 1 data");
        tokens
            .map(|t| f64::from_bits(u64::from_str_radix(t, 16).unwrap()))
            .collect::<Vec<_>>()
    };
    assert_eq!(lines[15], "stage 1 1 3 1");
    let column_scale = floats(19, "col-scale");
    let row_scale = floats(20, "row-scale");
    assert!(floats(10, "cost").iter().all(|&x| x == 0.));
    assert_eq!(floats(11, "offset"), [0.]);
    Scaling {
        matrix: SparseMatrix {
            columns: column_scale.len(),
            rows: row_scale.len(),
            orientation: Orientation::Columnwise,
            start: ints(16, "start"),
            index: ints(17, "index"),
            value: floats(18, "value"),
        },
        columns: column_scale,
        rows: row_scale,
        original_coefficients: floats(3, "value"),
    }
}

fn phase_entry(
    tape: &mut Tape<impl Read>,
    reference_pricing: &PricingMatrix,
    problems: &[Problem],
    scaling: &Scaling,
) -> SerialPhase2 {
    assert_eq!(tape.i32(), 2, "phase boundary");
    assert_eq!(tape.i32(), 2, "steepest-edge branch");
    assert!(tape.flag(), "scaled simplex branch");
    let force_phase_two = tape.flag();
    let square_infeasibility = tape.flag();
    let options = Phase2Options {
        pricing: price_strategy(tape),
        primal_tolerance: tape.f64(),
        dual_tolerance: tape.f64(),
        growth_tolerance: tape.f64(),
        factor_threshold: tape.f64(),
        factor_tolerance: tape.f64(),
        skip_unnecessary_reinversion: tape.flag(),
        force_phase_two,
        square_infeasibility,
        update_limit: 0,
    };
    let random = HighsRandom::from_state(tape.u64());
    let iteration = tape.len();
    let options = Phase2Options {
        update_limit: tape.len(),
        ..options
    };
    let clock = FactorClock {
        updates: tape.len(),
        build_ticks: tape.f64(),
        total_ticks: tape.f64(),
    };
    let density = SolveDensities {
        row: tape.f64(),
        price: tape.f64(),
        entering: tape.f64(),
        flips: tape.f64(),
        edge: tape.f64(),
        primal: tape.f64(),
        dual: tape.f64(),
    };
    let basic = tape.vec(Tape::len);
    let movement = tape.vec(|t| i8::from_le_bytes(t.bytes()));
    let permutation = tape.vec(Tape::len);
    let lower = tape.vec(Tape::f64);
    let upper = tape.vec(Tape::f64);
    let range = tape.vec(Tape::f64);
    let costs = tape.vec(Tape::f64);
    let shifts = tape.vec(Tape::f64);
    let nonbasic_value = tape.vec(Tape::f64);
    let reduced_cost = tape.vec(Tape::f64);
    let basic_value = tape.vec(Tape::f64);
    let weight = tape.vec(Tape::f64);
    let infeasibility = tape.vec(Tape::f64);
    let count = tape.i32();
    let cutoff = tape.f64();
    let rows = if count > 0 {
        tape.vec(Tape::len)
    } else {
        Vec::new()
    };
    let child = problems.last().expect("phase 2 LP input");
    assert_eq!(child.step, 2, "child step");
    let first = problems.first().unwrap();
    let model = first.model(scaling);
    let mut engine = SerialPhase2::new(&model, first.basis.as_deref(), options, first.seed)
        .expect("native basis setup");
    let first_optimal = engine
        .prepare(&model, first.perturbation)
        .expect("first native LP");
    if problems.len() == 2 {
        assert_eq!(first.step, 1, "parent visit");
        assert!(first_optimal, "warm parent has a feasible basis");
        assert!(
            !engine
                .prepare(&child.model(scaling), child.perturbation)
                .expect("native warm reoptimization"),
            "child requires phase 2"
        );
    } else {
        assert_eq!(problems.len(), 1, "one cold solve");
        assert!(!first_optimal, "cold child requires phase 2");
    }
    assert_eq!(
        engine.pricing.nonbasic(),
        reference_pricing.nonbasic(),
        "native nonbasic partition"
    );
    assert_eq!(engine.clock.updates, clock.updates, "initial update count");
    equal_bits(
        engine.clock.build_ticks,
        clock.build_ticks,
        "initial build tick",
        0,
    );
    equal_bits(
        engine.clock.total_ticks,
        clock.total_ticks,
        "initial total tick",
        0,
    );
    let got = &engine.state;
    assert_eq!(got.random, random, "initial composed RNG state");
    assert_eq!(got.iteration, iteration, "initial iteration");
    assert!(got.basic == basic, "initial ordered basis");
    assert!(got.movement == movement, "initial movement");
    assert!(got.permutation == permutation, "initial permutation");
    assert_eq!(got.leaving_rows.dense(), count < 0, "initial dense flag");
    if count >= 0 {
        assert_eq!(got.leaving_rows.rows(), rows, "initial row candidates");
    }
    equal_bits(
        got.leaving_rows.cutoff(),
        cutoff,
        "initial leaving cutoff",
        0,
    );
    for (name, actual, expected) in [
        ("lower", &got.lower, &lower),
        ("upper", &got.upper, &upper),
        ("range", &got.range, &range),
        ("cost", &got.costs, &costs),
        ("shift", &got.shifts, &shifts),
        ("nonbasic value", &got.nonbasic_value, &nonbasic_value),
        ("reduced cost", &got.reduced_cost, &reduced_cost),
        ("basic value", &got.basic_value, &basic_value),
        ("weight", &got.weight, &weight),
        ("infeasibility", &got.infeasibility, &infeasibility),
    ] {
        assert_eq!(actual.len(), expected.len(), "initial {name} length");
        for (i, (&got, &want)) in actual.iter().zip(expected).enumerate() {
            equal_bits(got, want, name, i);
        }
    }
    for (name, got, want) in [
        ("row", got.density.row, density.row),
        ("price", got.density.price, density.price),
        ("entering", got.density.entering, density.entering),
        ("flips", got.density.flips, density.flips),
        ("edge", got.density.edge, density.edge),
        ("primal", got.density.primal, density.primal),
        ("dual", got.density.dual, density.dual),
    ] {
        equal_bits(got, want, name, 0);
    }
    engine
}

fn fingerprint<T>(values: &[T], bits: impl Fn(&T) -> u64) -> u64 {
    const FACTOR: u64 = 1099511628211;
    let start = (14695981039346656037_u64 ^ values.len() as u64).wrapping_mul(FACTOR);
    values
        .iter()
        .fold(start, |h, x| (h ^ bits(x)).wrapping_mul(FACTOR))
}

fn phase_pivot(tape: &mut Tape<impl Read>, engine: &mut SerialPhase2) -> bool {
    let iter = tape.len();
    let pivot = engine
        .step()
        .unwrap_or_else(|error| panic!("native phase 2 iteration {iter}: {error:?}"))
        .unwrap_or_else(|| panic!("native optimal too early at {iter}"));
    let state = &engine.state;
    assert_eq!(state.iteration, iter, "iteration count");
    assert_eq!(pivot.row, tape.len(), "native leaving row iteration {iter}");
    assert_eq!(
        pivot.ratio.entering,
        tape.len(),
        "native entering column iteration {iter}"
    );
    assert_eq!(
        pivot.leaving,
        tape.len(),
        "native outgoing column iteration {iter}"
    );
    assert_eq!(
        pivot.hint as i32,
        tape.i32(),
        "native rebuild hint iteration {iter}"
    );
    assert_eq!(
        state.random.state(),
        tape.u64(),
        "composed random stream iteration {iter}"
    );
    let fields = [
        ("basis", fingerprint(&state.basic, |i| *i as u64)),
        (
            "movement",
            fingerprint(&state.movement, |m| *m as u8 as u64),
        ),
        (
            "basic value",
            fingerprint(&state.basic_value, |x| x.to_bits()),
        ),
        (
            "reduced cost",
            fingerprint(&state.reduced_cost, |x| x.to_bits()),
        ),
        ("DSE weight", fingerprint(&state.weight, |x| x.to_bits())),
        (
            "nonbasic value",
            fingerprint(&state.nonbasic_value, |x| x.to_bits()),
        ),
        ("cost shift", fingerprint(&state.shifts, |x| x.to_bits())),
    ];
    for (field, got) in fields {
        assert_eq!(got, tape.u64(), "{field} state iteration {iter}");
    }
    if pivot.hint != FactorHint::None {
        engine
            .rebuild(pivot.hint)
            .unwrap_or_else(|error| panic!("native reinversion at {iter}: {error:?}"));
        true
    } else {
        false
    }
}

struct Terminal {
    step: usize,
    iterations: usize,
    objective: f64,
    point: Vec<f64>,
    prices: Vec<f64>,
}

fn terminal(tape: &mut Tape<impl Read>) -> Terminal {
    let step = tape.len();
    assert_eq!(tape.i32(), 7, "reference optimal status");
    Terminal {
        step,
        iterations: tape.len(),
        objective: tape.f64(),
        point: tape.vec(Tape::f64),
        prices: tape.vec(Tape::f64),
    }
}

fn verify_original(
    engine: &mut SerialPhase2,
    original: &Problem,
    scale: &Scaling,
    terminal: Terminal,
) {
    assert!(engine.step().expect("native terminal row check").is_none());
    engine
        .rebuild(FactorHint::None)
        .expect("native final rebuild");
    assert!(
        engine
            .step()
            .expect("native fresh terminal row check")
            .is_none()
    );
    assert_eq!(
        terminal.iterations, engine.state.iteration,
        "verified iteration count"
    );
    engine.state.costs[..scale.matrix.columns].clone_from_slice(
        &original
            .cost
            .iter()
            .zip(&scale.columns)
            .map(|(&c, &s)| c * s)
            .collect::<Vec<_>>(),
    );
    engine.state.costs[scale.matrix.columns..].fill(0.);
    engine.state.shifts.fill(0.);
    let y = engine.recompute_dual();
    let values = engine.values();
    let point: Vec<_> = values
        .iter()
        .zip(&scale.columns)
        .map(|(x, s)| x * s)
        .collect();
    let prices: Vec<_> = y
        .values
        .iter()
        .zip(&scale.rows)
        .map(|(y, r)| y * r)
        .collect();
    let mut original_matrix = scale.matrix.clone();
    original_matrix
        .value
        .clone_from(&scale.original_coefficients);
    original_matrix.set_orientation(Orientation::Rowwise);
    let model = Model::new(ModelData {
        sense: Sense::Minimize,
        objective: original.cost.clone(),
        objective_offset: 0.,
        variables: Bounds::new(original.col_lo.clone(), original.col_hi.clone()),
        kinds: vec![VariableKind::Continuous; scale.matrix.columns],
        matrix: CsrMatrix {
            pattern: CsrPattern {
                rows: original_matrix.rows,
                cols: original_matrix.columns,
                indptr: original_matrix.start,
                indices: original_matrix.index,
            },
            values: original_matrix.value,
        },
        rows: Bounds::new(original.row_lo.clone(), original.row_hi.clone()),
    })
    .expect("original LP");
    let tolerances = Tolerances::default();
    let primal = evaluate(&model, &point, &tolerances).expect("native primal evaluation");
    assert!(
        primal.feasible_candidate,
        "original maximum violation {}",
        primal.primal_violation
    );
    assert_eq!(primal.objective, terminal.objective, "native objective");
    let bound = safe_dual_bound(&model, &prices).expect("native dual bound");
    assert_eq!(
        bound.bound,
        Some(terminal.objective),
        "verified native dual bound"
    );
    assert_eq!(point.len(), terminal.point.len());
    assert_eq!(prices.len(), terminal.prices.len());
    let distance = |actual: &[f64], expected: &[f64]| {
        actual
            .iter()
            .zip(expected)
            .map(|(a, b)| (a - b).abs())
            .fold(0., f64::max)
    };
    let max_point = distance(&point, &terminal.point);
    let max_price = distance(&prices, &terminal.prices);
    assert!(
        max_point <= engine.options.primal_tolerance,
        "original reference point difference {max_point:e}"
    );
    assert!(
        max_price <= engine.options.dual_tolerance,
        "original reference price difference {max_price:e}"
    );
    println!(
        "original_objective={} safe_dual_bound={} original_primal_violation={:e} max_point_difference={max_point:e} max_price_difference={max_price:e}",
        primal.objective,
        bound.bound.unwrap(),
        primal.primal_violation
    );
}

fn main() {
    let mut args = std::env::args_os().skip(1);
    let path = args.next().expect("simplex tape path");
    let scale = scaling(args.next().expect("Stage 1 composed scaling"));
    assert!(args.next().is_none());
    let mut tape = Tape(BufReader::new(File::open(path).unwrap()));
    let mut event = 0;
    let mut rng_init = 0;
    let mut lists = 0;
    let mut scans = 0;
    let mut prices = 0;
    let mut matrix_updates = 0;
    let mut candidates = 0;
    let mut ratios = 0;
    let mut no_candidates = 0;
    let mut flips = 0;
    let mut ratio = None;
    let mut pricing_matrix = None;
    let mut packed_price = None;
    let mut engine = None;
    let mut problems = Vec::new();
    let mut composed_pivots = 0;
    let mut composed_reinversions = 0;
    let mut final_report = None;
    while let Some(tag) = tape.next().expect("read simplex tape") {
        event += 1;
        match tag {
            b'O' => problems.push(problem(&mut tape)),
            b'T' => {
                let report = terminal(&mut tape);
                if report.step == 2 {
                    assert!(final_report.replace(report).is_none());
                } else {
                    assert_eq!(report.iterations, 0, "warm parent had no pivots");
                }
            }
            b'R' => {
                random_init(&mut tape, event, rng_init == 0);
                rng_init += 1;
            }
            b'K' => {
                list(&mut tape, event);
                lists += 1;
            }
            b'L' => {
                leaving(&mut tape, event);
                scans += 1;
            }
            b'S' => {
                assert!(engine.is_none(), "phase 2 entry");
                engine = Some(phase_entry(
                    &mut tape,
                    pricing_matrix.as_ref().expect("native PRICE matrix"),
                    &problems,
                    &scale,
                ))
            }
            b'Z' => {
                composed_reinversions += usize::from(phase_pivot(
                    &mut tape,
                    engine.as_mut().expect("native phase 2"),
                ));
                composed_pivots += 1;
            }
            b'J' => pricing_matrix = Some(matrix(&mut tape)),
            b'M' => {
                let current = pricing_matrix.as_mut().expect("PRICE matrix");
                current.update(tape.len(), tape.len());
                matrix_updates += 1;
            }
            b'P' => {
                packed_price = Some(price(
                    &mut tape,
                    pricing_matrix.as_ref().expect("PRICE matrix"),
                    event,
                ));
                prices += 1;
            }
            b'Q' => {
                assert!(ratio.is_none(), "unfinished ratio event={event}");
                let output = ratio_input(
                    &mut tape,
                    packed_price.take().expect("Rust PRICE pack"),
                    event,
                );
                if matches!(output, Err(RatioFailure::NonpositiveStepOrNoCandidates)) {
                    no_candidates += 1;
                } else {
                    ratio = Some(output);
                }
                candidates += 1;
            }
            b'E' => {
                flips += ratio_output(&mut tape, ratio.take().expect("ratio inputs"), event);
                ratios += 1;
            }
            other => panic!("unknown simplex event={event} tag={other}"),
        }
    }
    assert!(rng_init > 0 && lists > 0 && scans > 0 && ratios > 0 && ratio.is_none());
    assert_eq!(composed_pivots, matrix_updates, "unverified phase 2 pivots");
    verify_original(
        engine.as_mut().expect("native phase 2"),
        problems.last().unwrap(),
        &scale,
        final_report.expect("reference terminal result"),
    );
    println!("composed_pivots={composed_pivots} reinversions={composed_reinversions}");
    println!(
        "events={event} random_inits={rng_init} list_builds={lists} leaving_scans={scans} prices={prices} matrix_updates={matrix_updates} candidate_sets={candidates} ratio_tests={ratios} no_candidates={no_candidates} flips={flips}"
    );
}
