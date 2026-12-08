//! Compare row activities and bound candidates with HiGHS HighsDomain.
use lp_ip_craft::{
    Bounds, CsrMatrix, Model, ModelData, Sense, Tolerances, VariableKind, evaluate, safe_dual_bound,
};
use lp_ip_craft_native::highs_layers::{
    BoundChange, BoundSide, DomainBox, DomainReason, DomainRow, HiGhsLp, HighsRandom, LayerCut,
    ModelDomain, Orientation, PropagationOptions, SerialCutPool, SparseMatrix, SweepOptions,
    row_propagation, separate_cliques,
};
use std::io::{self, Read};
mod highs_layers_support;
use highs_layers_support::solve_lp;

fn bytes<const N: usize>(input: &mut impl Read) -> [u8; N] {
    let mut bytes = [0; N];
    input.read_exact(&mut bytes).unwrap();
    bytes
}

fn number(input: &mut impl Read) -> f64 {
    f64::from_le_bytes(bytes(input))
}

fn count(input: &mut impl Read) -> usize {
    u32::from_le_bytes(bytes(input)) as usize
}

fn read_columns(input: &mut impl Read, size: usize) -> Vec<DomainBox> {
    (0..size)
        .map(|_| DomainBox {
            lower: number(input),
            upper: number(input),
            integral: bytes::<1>(input)[0] != 0,
        })
        .collect()
}

fn read_entries(input: &mut impl Read, size: usize) -> Vec<(usize, f64)> {
    (0..size).map(|_| (count(input), number(input))).collect()
}

fn read_change(input: &mut impl Read) -> BoundChange {
    let column = count(input);
    let side = if bytes::<1>(input)[0] == 0 {
        BoundSide::Lower
    } else {
        BoundSide::Upper
    };
    let value = number(input);
    BoundChange {
        column,
        side,
        value,
    }
}

fn model_domains(input: &mut impl Read, cases: usize, options: PropagationOptions) {
    for case in 0..cases {
        let cols = count(input);
        let rows = count(input);
        let branches = count(input);
        let conflicts = count(input);
        let columns = read_columns(input, cols);
        let rows = (0..rows)
            .map(|_| {
                let lower = number(input);
                let upper = number(input);
                let size = count(input);
                DomainRow {
                    lower,
                    upper,
                    entries: read_entries(input, size),
                }
            })
            .collect();
        let mut domain = ModelDomain::new(columns, rows, options);
        for _ in 0..conflicts {
            let size = count(input);
            domain.add_conflict((0..size).map(|_| read_change(input)).collect());
        }
        domain.propagate();
        for _ in 0..branches {
            let change = read_change(input);
            if domain.conflict.is_none() {
                domain.change_bound(change, DomainReason::Branch);
                domain.propagate();
            }
        }
        print!(
            "domain {case} infeasible {} changed",
            u8::from(domain.conflict.is_some())
        );
        for j in &domain.changed_columns {
            print!(" {j}");
        }
        println!();
        for record in domain.changes {
            let c = record.change;
            let label = if c.side == BoundSide::Upper { 'U' } else { 'L' };
            let (kind, index) = match record.reason {
                DomainReason::Branch => (-1, 0),
                DomainReason::Unspecified => (-2, 0),
                DomainReason::Row(row, BoundSide::Upper) => (-3, row),
                DomainReason::Row(row, BoundSide::Lower) => (-4, row),
                DomainReason::Clique(column, value) => (-5, 2 * column + usize::from(value)),
                DomainReason::ConflictingBounds(index) => (-6, index),
                DomainReason::Conflict(index) => (1, index),
                DomainReason::Cut(index) => (0, index),
            };
            let previous_record = record.previous_record.map_or(-1, |i| i as isize);
            println!(
                "{} {label} {} {kind} {index} {} {previous_record}",
                c.column,
                c.value.to_bits(),
                record.previous.to_bits()
            );
        }
    }
}

fn cut_pools(input: &mut impl Read, cases: usize, options: PropagationOptions) {
    for case in 0..cases {
        let cols = count(input);
        let age = count(input);
        let soft = count(input);
        let steps = count(input);
        let columns = read_columns(input, cols);
        let mut pool = SerialCutPool::new(age, soft);
        for step in 0..steps {
            let [action] = bytes::<1>(input);
            print!("{case} {step} {}", action as char);
            match action {
                b'I' => {
                    let size = count(input);
                    let rhs = number(input);
                    let entries = read_entries(input, size);
                    let id = pool
                        .insert(LayerCut { entries, rhs })
                        .map_or(-1, |i| i as isize);
                    print!(" {id}");
                }
                b'S' => {
                    let point: Vec<_> = (0..cols).map(|_| number(input)).collect();
                    for id in pool.separate(&point, &columns, options.feasibility) {
                        let cut = pool.cut(id).unwrap();
                        print!(" {id} {} {}", cut.rhs.to_bits(), cut.entries.len());
                        for &(column, value) in &cut.entries {
                            print!(" {column} {}", value.to_bits());
                        }
                    }
                }
                b'R' => pool.release(count(input)),
                b'A' => pool.age(),
                _ => panic!("unknown action {action}"),
            }
            let (total, available) = pool.counts();
            println!(" counts {total} {available}");
        }
    }
}

fn reduced_cost(input: &mut impl Read, cases: usize, options: PropagationOptions) {
    for case in 0..cases {
        let cols = count(input);
        let objective = number(input);
        let cutoff = number(input);
        let columns = read_columns(input, cols);
        let prices: Vec<_> = (0..cols).map(|_| number(input)).collect();
        let mut domain = ModelDomain::new(columns.clone(), Vec::new(), options);
        domain.propagate_reduced_cost(&columns, &prices, objective, cutoff);
        print!("redcost {case} {}", u8::from(domain.conflict.is_some()));
        for record in domain.changes {
            let c = record.change;
            let label = if c.side == BoundSide::Upper { 'U' } else { 'L' };
            print!(" {} {label} {}", c.column, c.value.to_bits());
        }
        println!();
    }
}

fn composed_cliques(input: &mut impl Read, cases: usize, options: PropagationOptions) {
    fn objective(lp: &HiGhsLp, x: &[f64]) -> f64 {
        lp.cost.iter().zip(x).map(|(a, b)| a * b).sum()
    }
    let sweep = SweepOptions::default();
    for case in 0..cases {
        let groups = count(input);
        assert!((1..=4).contains(&groups), "exhaustive binary checking");
        let n = 3 * groups;
        let cost: Vec<_> = (0..n).map(|_| number(input)).collect();
        let mut matrix = SparseMatrix {
            columns: n,
            rows: n,
            orientation: Orientation::Rowwise,
            start: vec![0],
            index: Vec::new(),
            value: Vec::new(),
        };
        let mut edges = Vec::new();
        for g in 0..groups {
            for (a, b) in [(0, 1), (0, 2), (1, 2)] {
                let (a, b) = (3 * g + a, 3 * g + b);
                edges.push((2 * a, 2 * b));
                matrix.index.extend([a, b]);
                matrix.value.extend([1., 1.]);
                matrix.start.push(matrix.index.len());
            }
        }
        let mut lp = HiGhsLp::new(
            matrix,
            Sense::Minimize,
            0.,
            cost,
            [vec![0.; n], vec![1.; n]],
            [vec![1.; n], vec![f64::INFINITY; n]],
        );
        let (parent, pivots) = solve_lp(&lp, sweep, None, 0.).expect("parent clique LP");
        println!(
            "warm {case} {pivots} {}",
            objective(&lp, &parent.point).to_bits()
        );
        let mut pool = SerialCutPool::new(30, 10000);
        let mut random = HighsRandom::seed(0);
        for cut in separate_cliques(
            &parent.point,
            &edges,
            options.feasibility,
            1000000 + 200 * n,
            &mut random,
        ) {
            assert!(
                (0..1_usize << n)
                    .filter(|&set| edges
                        .iter()
                        .all(|&(a, b)| { set & (1 << (a / 2)) != 0 || set & (1 << (b / 2)) != 0 }))
                    .all(|set| cut
                        .entries
                        .iter()
                        .filter(|&&(j, _)| set & (1 << j) != 0)
                        .map(|&(_, value)| value)
                        .sum::<f64>()
                        <= cut.rhs),
                "cut must hold for every feasible binary point"
            );
            assert!(pool.insert(cut).is_some());
        }
        let boxes = vec![
            DomainBox {
                lower: 0.,
                upper: 1.,
                integral: true
            };
            n
        ];
        let selected = pool.separate(&parent.point, &boxes, options.feasibility);
        assert!(!selected.is_empty());
        for id in selected {
            let cut = pool.cut(id).unwrap();
            print!("row {id} {}", cut.rhs.to_bits());
            for &(column, value) in &cut.entries {
                print!(" {column} {}", value.to_bits());
                lp.matrix.index.push(column);
                lp.matrix.value.push(value);
            }
            println!();
            lp.matrix.rows += 1;
            lp.matrix.start.push(lp.matrix.index.len());
            lp.row_lower.push(f64::NEG_INFINITY);
            lp.row_upper.push(cut.rhs);
        }
        let mut basis = parent.column_basis;
        basis.extend(parent.row_basis);
        basis.resize(n + lp.matrix.rows, 1);
        let (child, pivots) = solve_lp(&lp, sweep, Some(&basis), 0.).expect("warm cut LP");
        let model = Model::new(ModelData {
            sense: lp.sense,
            objective: lp.cost.clone(),
            objective_offset: lp.offset,
            variables: Bounds::new(lp.column_lower.clone(), lp.column_upper.clone()),
            kinds: vec![VariableKind::Continuous; n],
            matrix: CsrMatrix::new(
                lp.matrix.rows,
                n,
                lp.matrix.start.clone(),
                lp.matrix.index.clone(),
                lp.matrix.value.clone(),
            ),
            rows: Bounds::new(lp.row_lower.clone(), lp.row_upper.clone()),
        })
        .unwrap();
        let primal = evaluate(&model, &child.point, &Tolerances::default()).unwrap();
        assert!(primal.feasible_candidate);
        let bound = safe_dual_bound(&model, &child.prices)
            .unwrap()
            .bound
            .unwrap();
        assert!((primal.objective - bound).abs() <= options.feasibility);
        print!(
            "post {case} {pivots} {} point",
            objective(&lp, &child.point).to_bits()
        );
        for x in child.point {
            print!(" {}", (x + 0.).to_bits());
        }
        print!(" basis");
        for status in child.column_basis.into_iter().chain(child.row_basis) {
            print!(" {status}");
        }
        println!();
    }
}

fn main() {
    let mut input = io::stdin().lock();
    let options = PropagationOptions {
        feasibility: number(&mut input),
        epsilon: number(&mut input),
    };
    let cases = count(&mut input);
    if let Some(mode) = std::env::args_os().nth(1) {
        if mode == "--cuts" {
            cut_pools(&mut input, cases, options);
        } else if mode == "--redcost" {
            reduced_cost(&mut input, cases, options);
        } else if mode == "--compose" {
            composed_cliques(&mut input, cases, options);
        } else {
            model_domains(&mut input, cases, options);
        }
        return;
    }
    for case in 0..cases {
        let columns = count(&mut input);
        let size = count(&mut input);
        let lower = number(&mut input);
        let upper = number(&mut input);
        let boxes = read_columns(&mut input, columns);
        let entries = read_entries(&mut input, size);
        for (label, side, rhs) in [
            ('U', BoundSide::Upper, upper),
            ('L', BoundSide::Lower, lower),
        ] {
            if !rhs.is_finite() {
                continue;
            }
            let result = row_propagation(&boxes, &entries, rhs, side, options);
            print!(
                "{case} {label} {} {} {}",
                result.infinite,
                result.finite_activity.to_bits(),
                result.changes.len(),
            );
            for change in result.changes {
                let label = if change.side == BoundSide::Upper {
                    'U'
                } else {
                    'L'
                };
                print!(" {} {} {}", change.column, label, change.value.to_bits());
            }
            println!();
        }
    }
}
