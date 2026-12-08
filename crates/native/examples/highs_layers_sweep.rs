//! Compare initial LP presolve reductions and postsolve against HiGHS.
use lp_ip_craft::{
    Bounds, CsrMatrix, Model, ModelData, Sense, Tolerances, VariableKind, evaluate, safe_dual_bound,
};
use lp_ip_craft_native::highs_layers::{
    HiGhsLp, Orientation, SparseMatrix, SubstitutionSide, SweepOptions, SweepReduction,
    SweepSolution, SweepStatus, initial_sweep,
};
use std::fs::File;
use std::io::{BufReader, Read};
mod highs_layers_support;
use highs_layers_support::solve_lp;

struct ReadTape(BufReader<File>);
impl ReadTape {
    fn bytes<const N: usize>(&mut self) -> [u8; N] {
        let mut bytes = [0; N];
        self.0.read_exact(&mut bytes).unwrap();
        bytes
    }
    fn u64(&mut self) -> u64 {
        u64::from_le_bytes(self.bytes())
    }
    fn i32(&mut self) -> i32 {
        i32::from_le_bytes(self.bytes())
    }
    fn len(&mut self) -> usize {
        usize::try_from(self.i32()).unwrap()
    }
    fn f64(&mut self) -> f64 {
        f64::from_le_bytes(self.bytes())
    }
    fn u8(&mut self) -> u8 {
        self.bytes::<1>()[0]
    }
    fn vec<T>(&mut self, f: fn(&mut Self) -> T) -> Vec<T> {
        let n = self.u64();
        assert!(n < 20_000_000);
        (0..n).map(|_| f(self)).collect()
    }
    fn lp(&mut self) -> HiGhsLp {
        let columns = self.len();
        let rows = self.len();
        let sense = match self.i32() {
            1 => Sense::Minimize,
            -1 => Sense::Maximize,
            value => panic!("unknown reference sense {value}"),
        };
        let offset = self.f64();
        let cost = self.vec(Self::f64);
        let col_lo = self.vec(Self::f64);
        let col_hi = self.vec(Self::f64);
        let row_lo = self.vec(Self::f64);
        let row_hi = self.vec(Self::f64);
        let matrix = SparseMatrix {
            columns,
            rows,
            orientation: Orientation::Columnwise,
            start: self.vec(Self::len),
            index: self.vec(Self::len),
            value: self.vec(Self::f64),
        };
        HiGhsLp::new(
            matrix,
            sense,
            offset,
            cost,
            [col_lo, col_hi],
            [row_lo, row_hi],
        )
    }
    fn solution(&mut self) -> SweepSolution {
        SweepSolution {
            point: self.vec(Self::f64),
            reduced_cost: self.vec(Self::f64),
            prices: self.vec(Self::f64),
            column_basis: self.vec(Self::u8),
            row_basis: self.vec(Self::u8),
        }
    }
}

fn equal_bits(actual: &[f64], expected: &[f64], field: &str) {
    assert_eq!(actual.len(), expected.len(), "{field} length");
    for (i, (&a, &b)) in actual.iter().zip(expected).enumerate() {
        assert_eq!(a.to_bits(), b.to_bits(), "{field}[{i}] {a:?} != {b:?}");
    }
}

fn objective(lp: &HiGhsLp, point: &[f64]) -> f64 {
    lp.offset + lp.cost.iter().zip(point).map(|(c, x)| c * x).sum::<f64>()
}

fn original_model(lp: &HiGhsLp) -> Model {
    let mut matrix = lp.matrix.clone();
    matrix.set_orientation(Orientation::Rowwise);
    Model::new(ModelData {
        sense: lp.sense,
        objective: lp.cost.clone(),
        objective_offset: lp.offset,
        variables: Bounds::new(lp.column_lower.clone(), lp.column_upper.clone()),
        kinds: vec![VariableKind::Continuous; matrix.columns],
        matrix: CsrMatrix::new(
            matrix.rows,
            matrix.columns,
            matrix.start,
            matrix.index,
            matrix.value,
        ),
        rows: Bounds::new(lp.row_lower.clone(), lp.row_upper.clone()),
    })
    .unwrap()
}

fn main() {
    let path = std::env::args_os().nth(1).expect("initial sweep tape");
    let mut tape = ReadTape(BufReader::new(File::open(path).unwrap()));
    let original = tape.lp();
    let options = SweepOptions::default();
    let mut native = initial_sweep(&original, options);
    let mut fixed = 0;
    let mut singleton = 0;
    let mut redundant = 0;
    for (i, reduction) in native.reductions.iter().enumerate() {
        match reduction {
            SweepReduction::Fixed {
                column,
                value,
                cost,
                ..
            } => {
                assert_eq!(tape.u8(), b'F', "fixed-column record {i}");
                assert_eq!(tape.len(), *column, "fixed column {i}");
                equal_bits(
                    &[tape.f64(), tape.f64()],
                    &[*value, *cost],
                    "fixed-column operands",
                );
                fixed += 1;
            }
            SweepReduction::RedundantRow { row } => {
                assert_eq!(tape.u8(), b'R', "redundant row record {i}");
                assert_eq!(tape.len(), *row, "redundant row {i}");
                redundant += 1;
            }
            SweepReduction::Singleton {
                row,
                column,
                coefficient,
                lower,
                upper,
                ..
            } => {
                assert_eq!(tape.u8(), b'S', "singleton row record {i}");
                assert_eq!(
                    (tape.len(), tape.len()),
                    (*row, *column),
                    "singleton coordinates {i}"
                );
                equal_bits(&[tape.f64()], &[*coefficient], "singleton coefficient");
                assert_eq!(
                    (tape.u8() != 0, tape.u8() != 0),
                    (*lower, *upper),
                    "singleton bound sides {i}"
                );
                singleton += 1;
            }
            SweepReduction::ZeroCostSingleton { .. }
            | SweepReduction::LinearTransform { .. }
            | SweepReduction::AffineSubstitution { .. }
            | SweepReduction::FreeSingleton { .. }
            | SweepReduction::Doubleton { .. }
            | SweepReduction::ImpliedEquation { .. }
            | SweepReduction::ParallelRow { .. } => {
                unreachable!("zero-cost column rule follows the initial sweep")
            }
        }
    }
    assert_eq!(
        tape.u8(),
        b'T',
        "reference retained an additional reduction"
    );
    let status = match tape.i32() {
        0 => SweepStatus::Complete,
        1 => SweepStatus::Infeasible,
        2 => SweepStatus::DualInfeasible,
        other => panic!("unexpected reference status {other}"),
    };
    assert_eq!(native.status, status);
    let Some(reduced) = &native.reduced else {
        println!("status={status:?} fixed={fixed} singleton={singleton} redundant={redundant}");
        return;
    };
    assert_eq!(
        native.reductions.len(),
        tape.u64() as usize,
        "reference stack size"
    );
    let expected = tape.lp();
    assert_eq!(expected.sense, reduced.sense);
    assert_eq!(expected.matrix.columns, reduced.matrix.columns);
    assert_eq!(expected.matrix.rows, reduced.matrix.rows);
    assert_eq!(expected.matrix.start, reduced.matrix.start);
    assert_eq!(expected.matrix.index, reduced.matrix.index);
    for (a, b, field) in [
        (&[expected.offset][..], &[reduced.offset][..], "offset"),
        (&expected.matrix.value, &reduced.matrix.value, "matrix"),
        (&expected.cost, &reduced.cost, "cost"),
        (
            &expected.column_lower,
            &reduced.column_lower,
            "column lower",
        ),
        (
            &expected.column_upper,
            &reduced.column_upper,
            "column upper",
        ),
        (&expected.row_lower, &reduced.row_lower, "row lower"),
        (&expected.row_upper, &reduced.row_upper, "row upper"),
    ] {
        equal_bits(a, b, field);
    }
    assert_eq!(tape.vec(ReadTape::len), native.columns);
    assert_eq!(tape.vec(ReadTape::len), native.rows);
    let restore = tape.u8() != 0;
    if restore {
        let solution = tape.solution();
        let reduced_objective = objective(reduced, &solution.point);
        let restored = native.restore(&original, solution, options);
        let expected = tape.solution();
        equal_bits(&restored.point, &expected.point, "restored point");
        equal_bits(&restored.prices, &expected.prices, "restored row prices");
        equal_bits(
            &restored.reduced_cost,
            &expected.reduced_cost,
            "restored reduced costs",
        );
        assert_eq!(
            restored.column_basis, expected.column_basis,
            "restored column basis"
        );
        assert_eq!(restored.row_basis, expected.row_basis, "restored row basis");
        let model = original_model(&original);
        let check = evaluate(&model, &restored.point, &Tolerances::default()).unwrap();
        let original_min = if original.sense == Sense::Minimize {
            check.objective
        } else {
            -check.objective
        };
        assert!(
            (original_min - reduced_objective).abs() <= 1e-7,
            "original objective"
        );
        assert!(
            check.feasible_candidate,
            "restored primal violation {}",
            check.primal_violation
        );
        print!(
            "objective={original_min:e} residual={:e} ",
            check.primal_violation
        );
    }
    println!(
        "status={status:?} fixed={fixed} singleton={singleton} redundant={redundant} rows={} cols={} nnz={} undo={restore}",
        reduced.matrix.rows,
        reduced.matrix.columns,
        reduced.matrix.index.len()
    );
    if let Some(path) = std::env::args_os().nth(2) {
        let rules = std::fs::read_to_string(path).unwrap();
        let mut autonomous = verify_initial_column_scan(&original, options, &rules);
        let parallel_start = autonomous.reductions.len();
        autonomous.scan_parallel_rows(options);
        autonomous.scan_after_parallel_rows(parallel_start, options);
        compare_reduction_order(&autonomous, parallel_start, &rules);
        let native_solution = verify_native_lp(&autonomous, &original, options);
        if let Some(path) = std::env::args_os().nth(3) {
            print!("autonomous ");
            verify_full(
                &autonomous,
                &original,
                ReadTape(BufReader::new(File::open(path).unwrap())),
                options,
                Some(native_solution),
            );
        }
        compose_column_prefix(&mut native, &rules);
    }
    if let Some(path) = std::env::args_os().nth(3) {
        verify_full(
            &native,
            &original,
            ReadTape(BufReader::new(File::open(path).unwrap())),
            options,
            None,
        );
    }
}

fn verify_native_lp(
    presolve: &lp_ip_craft_native::highs_layers::SweepResult,
    original: &HiGhsLp,
    options: SweepOptions,
) -> (SweepSolution, usize) {
    let (point, pivots) = solve_lp(presolve.reduced.as_ref().unwrap(), options, None, 1.)
        .expect("native solve of the independently presolved LP");
    let restored = presolve.restore(original, point, options);
    let original = original_model(original);
    let checked = evaluate(&original, &restored.point, &Tolerances::default()).unwrap();
    assert!(
        checked.feasible_candidate,
        "native solve primal residual {}",
        checked.primal_violation
    );
    let bound = safe_dual_bound(&original, &restored.prices)
        .expect("checked native LP bound")
        .bound
        .unwrap();
    assert!((bound - checked.objective).abs() <= options.dual_tolerance);
    println!(
        "native_presolve_simplex_postsolve_pivots={pivots} objective={:e} bound={bound:e} residual={:e}",
        checked.objective, checked.primal_violation
    );
    (restored, pivots)
}

fn verify_initial_column_scan(
    original: &HiGhsLp,
    options: SweepOptions,
    rules: &str,
) -> lp_ip_craft_native::highs_layers::SweepResult {
    // Construct and run the candidate before reading the reference decisions.
    let mut result = initial_sweep(original, options);
    let initial = result.reductions.len();
    let initial_changed = result.initial_implied_row_notifications(options);
    result.scan_initial_columns(options);
    let got: Vec<_> = result.reductions[initial..]
        .iter()
        .map(|reduction| match reduction {
            SweepReduction::Fixed { column, status, .. } => (
                if *status == Some(0) {
                    "fixed-lower"
                } else {
                    "fixed-upper"
                },
                *column,
            ),
            SweepReduction::FreeSingleton { column, .. } => ("free-singleton", *column),
            SweepReduction::ZeroCostSingleton { column, .. } => ("zero-singleton", *column),
            rule => panic!("unexpected initial column reduction {rule:?}"),
        })
        .collect();
    let expected: Vec<_> = rules
        .lines()
        .zip(rules.lines().skip(1))
        .filter_map(|(rule, boundary)| {
            if !boundary.starts_with("col ") {
                return None;
            }
            let mut tokens = rule.split_whitespace();
            let kind = tokens.next().unwrap();
            let mut column = tokens.next().unwrap().parse().unwrap();
            if matches!(kind, "free-singleton" | "zero-singleton") {
                column = tokens.next().unwrap().parse().unwrap();
            }
            Some((kind, column))
        })
        .collect();
    let matched = got
        .iter()
        .zip(&expected)
        .take_while(|(a, b)| a == b)
        .count();
    println!(
        "independent_initial_columns={matched}/{} actual_count={} next_rust={:?} next_highs={:?}",
        expected.len(),
        got.len(),
        got.get(matched),
        expected.get(matched),
    );
    let before_rows = result.reductions.len();
    result.scan_projected_rows(initial, initial_changed, options);
    let before_columns = result.reductions.len();
    result.scan_projected_columns(initial, options);
    result.scan_projected_rows(before_columns, Vec::new(), options);
    let got: Vec<_> = result.reductions[before_rows..]
        .iter()
        .filter_map(|edit| match edit {
            SweepReduction::RedundantRow { row } => Some(("main-redundant", *row)),
            SweepReduction::Singleton { row, .. } => Some(("main-singleton", *row)),
            SweepReduction::Fixed { column, status, .. } => Some((
                if *status == Some(0) {
                    "fixed-lower"
                } else {
                    "fixed-upper"
                },
                *column,
            )),
            _ => None,
        })
        .collect();
    let expected: Vec<_> = rules
        .lines()
        .skip(
            rules
                .lines()
                .enumerate()
                .filter(|(_, line)| line.starts_with("col "))
                .last()
                .map_or(0, |(i, _)| i + 1),
        )
        .take_while(|line| line.starts_with("main-") || line.starts_with("fixed-"))
        .map(|line| {
            let mut tokens = line.split_whitespace();
            (
                tokens.next().unwrap(),
                tokens.next().unwrap().parse().unwrap(),
            )
        })
        .collect();
    let matched = got
        .iter()
        .zip(&expected)
        .take_while(|(a, b)| a == b)
        .count();
    println!(
        "projected_row_worklist={matched}/{} actual_count={} next_rust={:?} next_highs={:?}",
        expected.len(),
        got.len(),
        got.get(matched),
        expected.get(matched),
    );
    result
}

fn compare_reduction_order(
    native: &lp_ip_craft_native::highs_layers::SweepResult,
    start: usize,
    rules: &str,
) {
    let seen: Vec<_> = native.reductions[start..]
        .iter()
        .map(|edit| match edit {
            SweepReduction::ParallelRow {
                retained, removed, ..
            } => ("parallel-row", *retained, Some(*removed)),
            SweepReduction::Doubleton {
                row, eliminated, ..
            } => ("doubleton", *row, Some(*eliminated)),
            SweepReduction::RedundantRow { row } => ("main-redundant", *row, None),
            SweepReduction::Singleton { row, column, .. } => {
                ("main-singleton", *row, Some(*column))
            }
            SweepReduction::ZeroCostSingleton { row, column, .. } => {
                ("zero-singleton", *row, Some(*column))
            }
            edit => panic!("unsupported later reduction {edit:?}"),
        })
        .collect();
    let expected: Vec<_> = rules
        .lines()
        .skip_while(|line| !line.starts_with("parallel-row "))
        .filter_map(|line| {
            let mut tokens = line.split_whitespace();
            let kind = tokens.next().unwrap();
            if kind == "doubleton-input" {
                return None;
            }
            let first = tokens.next().unwrap().parse().unwrap();
            let second = if kind == "main-redundant" {
                None
            } else {
                Some(tokens.next().unwrap().parse().unwrap())
            };
            Some((kind, first, second))
        })
        .collect();
    let matched = seen
        .iter()
        .zip(&expected)
        .take_while(|(a, b)| a == b)
        .count();
    println!(
        "independent_parallel_and_tail={matched}/{} actual_count={} next_rust={:?} next_highs={:?}",
        expected.len(),
        seen.len(),
        seen.get(matched),
        expected.get(matched),
    );
}

fn compose_column_prefix(native: &mut lp_ip_craft_native::highs_layers::SweepResult, rules: &str) {
    let mut matches = 0;
    let mut first_unsupported = None;
    let mut root = None;
    let mut checked_parallel = false;
    let options = SweepOptions::default();
    for line in rules.lines() {
        let mut parts = line.split_whitespace();
        let kind = parts.next().unwrap();
        match kind {
            "doubleton-input" => {
                let row: usize = parts.next().unwrap().parse().unwrap();
                let j: usize = parts.next().unwrap().parse().unwrap();
                root = Some((row, j));
            }
            "doubleton" => {
                let row: usize = parts.next().unwrap().parse().unwrap();
                let eliminated: usize = parts.next().unwrap().parse().unwrap();
                let retained: usize = parts.next().unwrap().parse().unwrap();
                let expected: Vec<f64> = parts.map(|t| t.parse().unwrap()).collect();
                let (input_row, original_root) = root.take().unwrap();
                assert_eq!(input_row, row);
                let current_row = native.rows.binary_search(&row).ok();
                let current_root = native.columns.binary_search(&original_root).ok();
                if !current_row
                    .zip(current_root)
                    .is_some_and(|(r, j)| native.substitute_doubleton(r, j, options))
                {
                    first_unsupported = Some(format!("doubleton assembly at original row {row}"));
                    break;
                }
                let Some(SweepReduction::Doubleton {
                    eliminated: removed,
                    retained: kept,
                    decision,
                    rhs,
                    ..
                }) = native.reductions.last()
                else {
                    unreachable!()
                };
                assert_eq!((*removed, *kept), (eliminated, retained));
                equal_bits(
                    &[
                        decision.eliminated.coefficient,
                        decision.retained.coefficient,
                        *rhs,
                        u8::from(decision.lower_tightened) as f64,
                        u8::from(decision.upper_tightened) as f64,
                        decision.lower,
                        decision.upper,
                    ],
                    &expected,
                    "composed doubleton",
                );
                matches += 1;
            }
            "parallel-row" => {
                if !checked_parallel {
                    verify_parallel_scan(native, options, rules);
                    checked_parallel = true;
                }
                let stay: usize = parts.next().unwrap().parse().unwrap();
                let drop: usize = parts.next().unwrap().parse().unwrap();
                let values: Vec<f64> = parts.map(|t| t.parse().unwrap()).collect();
                let (i, j) = (
                    native.rows.binary_search(&stay).ok(),
                    native.rows.binary_search(&drop).ok(),
                );
                if !i
                    .zip(j)
                    .is_some_and(|(i, j)| native.merge_parallel_rows(i, j, options))
                {
                    first_unsupported = Some(format!(
                        "parallel-row eligibility on original rows {stay}, {drop}"
                    ));
                    break;
                }
                let Some(SweepReduction::ParallelRow {
                    scale,
                    lower_tightened,
                    upper_tightened,
                    ..
                }) = native.reductions.last()
                else {
                    unreachable!()
                };
                let i = native.rows.binary_search(&stay).unwrap();
                let reduced = native.reduced.as_ref().unwrap();
                equal_bits(
                    &[
                        *scale,
                        u8::from(*lower_tightened) as f64,
                        u8::from(*upper_tightened) as f64,
                        reduced.row_lower[i],
                        reduced.row_upper[i],
                    ],
                    &values,
                    "composed parallel rows",
                );
                matches += 1;
            }
            "implied-equation" => {
                let row: usize = parts.next().unwrap().parse().unwrap();
                let at_lower = parts.next().unwrap() == "1";
                let rhs: f64 = parts.next().unwrap().parse().unwrap();
                let row = native.rows.binary_search(&row).unwrap();
                let actual = native.make_implied_equation(row, at_lower).unwrap();
                equal_bits(&[actual], &[rhs], "composed implied equation");
                matches += 1;
            }
            "main-redundant" | "main-singleton" => {
                let row: usize = parts.next().unwrap().parse().unwrap();
                let r = native.rows.binary_search(&row).unwrap();
                if !native.reduce_row(r, options) {
                    first_unsupported = Some(format!("{kind} eligibility at original row {row}"));
                    break;
                }
                match native.reductions.last().unwrap() {
                    SweepReduction::RedundantRow { .. } => assert_eq!(kind, "main-redundant"),
                    SweepReduction::Singleton {
                        column,
                        coefficient,
                        lower,
                        upper,
                        ..
                    } => {
                        assert_eq!(kind, "main-singleton");
                        assert_eq!(*column, parts.next().unwrap().parse::<usize>().unwrap());
                        let expected: Vec<f64> = parts.map(|t| t.parse().unwrap()).collect();
                        let j = native.columns.binary_search(column).unwrap();
                        let lp = native.reduced.as_ref().unwrap();
                        equal_bits(
                            &[
                                *coefficient,
                                u8::from(*lower) as f64,
                                u8::from(*upper) as f64,
                                lp.column_lower[j],
                                lp.column_upper[j],
                            ],
                            &expected,
                            "composed row singleton",
                        );
                    }
                    _ => unreachable!(),
                }
                matches += 1;
            }
            "row" => {
                let row: usize = parts.next().unwrap().parse().unwrap();
                if native.rows.binary_search(&row).is_ok() {
                    first_unsupported =
                        Some(format!("additional row reduction on original row {row}"));
                    break;
                }
            }
            "col" => {
                let j: usize = parts.next().unwrap().parse().unwrap();
                if native.columns.binary_search(&j).is_ok() {
                    first_unsupported = Some(format!(
                        "additional column reduction on original column {j}"
                    ));
                    break;
                }
            }
            "fixed-lower" | "fixed-upper" => {
                let j: usize = parts.next().unwrap().parse().unwrap();
                let column = native.columns.binary_search(&j).unwrap();
                let expected = kind == "fixed-lower";
                if native.fix_monotone_column(column, options) != Some(expected) {
                    first_unsupported = Some(format!("non-monotone fixing on original column {j}"));
                    break;
                }
                let expected: f64 = parts.next().unwrap().parse().unwrap();
                let Some(SweepReduction::Fixed { value, .. }) = native.reductions.last() else {
                    unreachable!()
                };
                equal_bits(&[*value], &[expected], "composed fixing");
                matches += 1;
            }
            "free-singleton" => {
                let row: usize = parts.next().unwrap().parse().unwrap();
                let j: usize = parts.next().unwrap().parse().unwrap();
                let side = match parts.next() {
                    Some("0") => SubstitutionSide::Lower,
                    Some("1") => SubstitutionSide::Upper,
                    Some("2") => SubstitutionSide::Equality,
                    _ => panic!("reference row side"),
                };
                let reference: Vec<f64> = parts.map(|t| t.parse().unwrap()).collect();
                let column = native.columns.binary_search(&j).unwrap();
                if !native.substitute_free_singleton(column, side) {
                    first_unsupported =
                        Some(format!("implied-free singleton at original column {j}"));
                    break;
                }
                let Some(SweepReduction::FreeSingleton {
                    row: actual_row,
                    rhs,
                    coefficient,
                    cost,
                    ..
                }) = native.reductions.last()
                else {
                    unreachable!()
                };
                assert_eq!(*actual_row, row);
                equal_bits(
                    &[*rhs, *coefficient, *cost],
                    &reference,
                    "composed free singleton",
                );
                matches += 1;
            }
            "zero-singleton" => {
                let row: usize = parts.next().unwrap().parse().unwrap();
                let j: usize = parts.next().unwrap().parse().unwrap();
                let reference: Vec<f64> = parts.map(|t| t.parse().unwrap()).collect();
                let column = native.columns.binary_search(&j).unwrap();
                if !native.project_zero_cost_singleton(column) {
                    first_unsupported =
                        Some(format!("singleton eligibility at original column {j}"));
                    break;
                }
                let Some(SweepReduction::ZeroCostSingleton {
                    row: actual_row,
                    coefficient,
                    column_bounds,
                    original_sides,
                    projected_sides,
                    ..
                }) = native.reductions.last()
                else {
                    unreachable!()
                };
                assert_eq!(*actual_row, row);
                equal_bits(
                    &[
                        *coefficient,
                        column_bounds.0,
                        column_bounds.1,
                        original_sides.0,
                        original_sides.1,
                        projected_sides.0,
                        projected_sides.1,
                    ],
                    &reference,
                    "composed zero-cost projection",
                );
                matches += 1;
            }
            _ => {
                first_unsupported = Some(line.to_owned());
                break;
            }
        }
    }
    let reduced = native.reduced.as_ref().unwrap();
    println!(
        "composed_post_sweep_reductions={matches} rows={} cols={} nnz={} next={}",
        reduced.matrix.rows,
        reduced.matrix.columns,
        reduced.matrix.index.len(),
        first_unsupported
            .as_deref()
            .unwrap_or("end of traced reduction prefix")
    );
}

fn verify_parallel_scan(
    input: &lp_ip_craft_native::highs_layers::SweepResult,
    options: SweepOptions,
    rules: &str,
) {
    let mut native = input.clone();
    native.scan_parallel_rows(options);
    let got: Vec<_> = native.reductions[input.reductions.len()..]
        .iter()
        .map(|edit| match edit {
            SweepReduction::ParallelRow {
                retained, removed, ..
            } => (*retained, *removed),
            _ => unreachable!(),
        })
        .collect();
    let expected: Vec<_> = rules
        .lines()
        .skip_while(|rule| !rule.starts_with("parallel-row "))
        .take_while(|rule| rule.starts_with("parallel-row "))
        .map(|rule| {
            let mut tokens = rule.split_whitespace().skip(1);
            (
                tokens.next().unwrap().parse().unwrap(),
                tokens.next().unwrap().parse().unwrap(),
            )
        })
        .collect();
    let matched = got
        .iter()
        .zip(&expected)
        .take_while(|(a, b)| a == b)
        .count();
    println!(
        "independent_parallel_rows={matched}/{} actual_count={} next_rust={:?} next_highs={:?}",
        expected.len(),
        got.len(),
        got.get(matched),
        expected.get(matched),
    );
}

fn verify_full(
    native: &lp_ip_craft_native::highs_layers::SweepResult,
    original: &HiGhsLp,
    mut tape: ReadTape,
    options: SweepOptions,
    native_solution: Option<(SweepSolution, usize)>,
) {
    let reduced = native.reduced.as_ref().unwrap();
    let reference = tape.lp();
    assert_eq!(
        reduced.matrix.columns, reference.matrix.columns,
        "full column count"
    );
    assert_eq!(reduced.matrix.rows, reference.matrix.rows, "full row count");
    assert_eq!(native.columns, tape.vec(ReadTape::len), "full column map");
    assert_eq!(native.rows, tape.vec(ReadTape::len), "full row map");
    assert_eq!(reduced.sense, reference.sense, "full objective sense");
    for (got, expected, field) in [
        (
            &[reduced.offset][..],
            &[reference.offset][..],
            "full offset",
        ),
        (&reduced.cost, &reference.cost, "full cost"),
        (
            &reduced.column_lower,
            &reference.column_lower,
            "full column lower",
        ),
        (
            &reduced.column_upper,
            &reference.column_upper,
            "full column upper",
        ),
        (&reduced.row_lower, &reference.row_lower, "full row lower"),
        (&reduced.row_upper, &reference.row_upper, "full row upper"),
    ] {
        assert_eq!(got.len(), expected.len());
        for (i, (&got, &expected)) in got.iter().zip(expected).enumerate() {
            assert_eq!(got, expected, "{field} at reduced index {i}");
        }
    }
    let mut raw_order_diff = 0;
    for col in 0..reduced.matrix.columns {
        let column = |a: &SparseMatrix| {
            (a.start[col]..a.start[col + 1])
                .map(|i| (a.index[i], a.value[i]))
                .collect::<Vec<_>>()
        };
        let mut actual = column(&reduced.matrix);
        let mut expected = column(&reference.matrix);
        raw_order_diff += usize::from(actual != expected);
        actual.sort_unstable_by_key(|e| e.0);
        expected.sort_unstable_by_key(|e| e.0);
        assert_eq!(
            actual, expected,
            "full matrix coefficients at original column {}",
            native.columns[col]
        );
    }
    let restored = tape.u8() != 0;
    if restored {
        let reference_pivots = tape.len();
        let source = tape.solution();
        let reduced_objective = objective(reduced, &source.point);
        let actual = native.restore(original, source, options);
        let expected = tape.solution();
        let original_value = objective(original, &actual.point);
        let sign = if original.sense == Sense::Minimize {
            1.
        } else {
            -1.
        };
        assert!((sign * original_value - reduced_objective).abs() <= options.primal_tolerance);
        for (got, want, field, tol) in [
            (
                &actual.point,
                &expected.point,
                "full point",
                options.primal_tolerance,
            ),
            (
                &actual.reduced_cost,
                &expected.reduced_cost,
                "full reduced cost",
                options.dual_tolerance,
            ),
            (
                &actual.prices,
                &expected.prices,
                "full price",
                options.dual_tolerance,
            ),
        ] {
            assert_eq!(got.len(), want.len());
            for (i, (a, b)) in got.iter().zip(want).enumerate() {
                assert!(
                    (a - b).abs() <= tol,
                    "{field} {i}: Rust {a} versus HiGHS {b}"
                );
            }
        }
        for (i, (a, b)) in actual
            .column_basis
            .iter()
            .zip(expected.column_basis)
            .enumerate()
        {
            assert_eq!(*a, b, "full column basis at {i}");
        }
        for (i, (a, b)) in actual.row_basis.iter().zip(expected.row_basis).enumerate() {
            assert_eq!(*a, b, "full row basis at {i}");
        }
        if let Some((native, native_pivots)) = native_solution {
            let point_delta = native
                .point
                .iter()
                .zip(&expected.point)
                .map(|(a, b)| (a - b).abs())
                .fold(0., f64::max);
            let price_delta = native
                .prices
                .iter()
                .zip(&expected.prices)
                .map(|(a, b)| (a - b).abs())
                .fold(0., f64::max);
            let basis_diff = native
                .column_basis
                .iter()
                .chain(&native.row_basis)
                .zip(actual.column_basis.iter().chain(&actual.row_basis))
                .filter(|(a, b)| a != b)
                .count();
            println!(
                "reference_simplex_pivots={reference_pivots} native_simplex_pivots={native_pivots} original_point_delta={point_delta:e} original_price_delta={price_delta:e} original_basis_differences={basis_diff}",
            );
            assert_eq!(
                reference_pivots, native_pivots,
                "composed simplex iteration count"
            );
            assert_eq!(basis_diff, 0, "composed original basis");
            assert!(point_delta <= options.primal_tolerance);
            assert!(price_delta <= options.dual_tolerance);
        }
    }
    println!(
        "full_matrix_and_maps=true columns_with_raw_order_difference={raw_order_diff} full_undo={restored}"
    );
}
