//! Differential fixtures for the opt-in serial MIP port.
mod highs_layers_support;
use lp_ip_craft::{
    Bounds, CancellationToken, CsrMatrix, LpIpSolver, Model, ModelData, Options, Sense,
    SolveResult, Tolerances, VariableKind, evaluate,
};
use lp_ip_craft_native::highs_layers::{
    BoundChange, BoundSide, BranchCandidate, ChildInferences, DomainBox, DomainReason, DomainRow,
    HiGhsLp, MipCutoff, MipProbing, MipRowPrefix, ModelDomain, OpenMipNode, Orientation,
    PropagationOptions, RensInterval, SeparationModel, SerialNodeQueue, SerialPseudocost,
    SweepOptions, SweepReduction, SweepSolution, mip_presolve_bounds, rens_interval_pass,
    select_branch_candidate,
};
use lp_ip_craft_native::{NativeOptions, NativeSolver};
use std::io::{self, BufWriter, Read, Write};
use std::str::{FromStr, SplitWhitespace};
use std::time::Instant;

fn stage6_elapsed(label: &str, started: Instant) {
    if std::env::var_os("LPIP_LAYER_STAGE6_TIMES").is_some() {
        eprintln!("stage6-time {label} {:.6}", started.elapsed().as_secs_f64());
    }
}

fn read<T: FromStr>(tokens: &mut SplitWhitespace<'_>) -> T
where
    T::Err: std::fmt::Debug,
{
    tokens
        .next()
        .expect("complete search tape")
        .parse()
        .unwrap()
}

fn side(tokens: &mut SplitWhitespace<'_>) -> BoundSide {
    match read::<char>(tokens) {
        'L' => BoundSide::Lower,
        'U' => BoundSide::Upper,
        value => panic!("unexpected side {value}"),
    }
}

fn bound_change(tokens: &mut SplitWhitespace<'_>) -> BoundChange {
    BoundChange {
        column: read(tokens),
        side: side(tokens),
        value: read(tokens),
    }
}

fn queue_replay(mut tokens: SplitWhitespace<'_>) {
    let columns = read(&mut tokens);
    let mut queue = SerialNodeQueue::new(columns);
    while let Some(command) = tokens.next() {
        print!("{command}");
        match command {
            "I" => {
                let lower_bound = read(&mut tokens);
                let estimate = read(&mut tokens);
                let depth = read(&mut tokens);
                let count: usize = read(&mut tokens);
                let changes = (0..count).map(|_| bound_change(&mut tokens)).collect();
                let branch_positions = vec![read(&mut tokens)];
                let (_, weight) = queue.insert(OpenMipNode {
                    changes,
                    branch_positions,
                    lower_bound,
                    estimate,
                    depth,
                });
                print!(" {}", weight.to_bits());
            }
            "L" => queue.set_optimality_limit(read(&mut tokens)),
            "P" => print!(" {}", queue.perform_bounding(read(&mut tokens)).to_bits()),
            "G" => {
                let j = read(&mut tokens);
                let lb = read(&mut tokens);
                let ub = read(&mut tokens);
                let tol = read(&mut tokens);
                print!(" {}", queue.check_global_bounds(j, lb, ub, tol).to_bits());
            }
            "Q" => {
                let [up, down] = queue.branch_counts_at(read(&mut tokens), read(&mut tokens));
                print!(" {up} {down}");
            }
            "B" | "E" => {
                let node = if command == "B" {
                    queue.pop_best_bound()
                } else {
                    queue.pop_best_estimate()
                };
                print!(
                    " {}",
                    node.map_or(-1, |node| node.branch_positions[0] as isize)
                );
            }
            _ => panic!("unknown queue operation {command}"),
        }
        print!(
            " state {} {} {} {}",
            queue.len(),
            queue.active_len(),
            queue.best_lower_bound().to_bits(),
            queue
                .best_bound_change_count()
                .map_or(-1, |count| count as isize)
        );
        for column in 0..columns {
            let [up, down] = queue.branch_counts(column);
            print!(" {up} {down}");
        }
        println!();
    }
}

fn score_replay(mut tokens: SplitWhitespace<'_>) {
    let mut score = SerialPseudocost::new(read(&mut tokens), read(&mut tokens));
    while let Some(command) = tokens.next() {
        match command {
            "A" => score.age_conflicts(),
            "D" => score.set_degeneracy(read(&mut tokens)),
            "M" => score.set_minimum_observations(read(&mut tokens)),
            _ => {
                let col = read(&mut tokens);
                match command {
                    "G" => score.observe_gain(col, read(&mut tokens), read(&mut tokens)),
                    "I" => score.observe_inferences(col, side(&mut tokens), read(&mut tokens)),
                    "C" => score.observe_cutoff(col, side(&mut tokens)),
                    "F" => score.observe_conflict(col, side(&mut tokens)),
                    "Q" => {
                        let point = read(&mut tokens);
                        let offset = read(&mut tokens);
                        let [nup, ndown] = score.observations(col);
                        let [rup, rdown] = score.reliable(col).map(u8::from);
                        print!("Q {col} {nup} {ndown} {rup} {rdown}");
                        for value in [score.average_cost()]
                            .into_iter()
                            .chain(score.predicted_gain(col, point, None))
                            .chain(score.predicted_gain(col, point, Some(offset)))
                            .chain([score.score(col, score.predicted_gain(col, point, None))])
                            .chain(score.directional_scores(col, point))
                        {
                            print!(" {}", value.to_bits());
                        }
                        println!();
                    }
                    _ => panic!("unknown pseudocost operation {command}"),
                }
            }
        }
    }
}

fn cutoff_replay(mut tokens: SplitWhitespace<'_>) {
    while let Some(case) = tokens.next() {
        let scale = read(&mut tokens);
        let cutoff = MipCutoff {
            objective_scale: (scale != 0.).then_some(scale),
            offset: read(&mut tokens),
            feasibility: read(&mut tokens),
            epsilon: read(&mut tokens),
        };
        let upper = read(&mut tokens);
        let absolute = read(&mut tokens);
        let relative = read(&mut tokens);
        println!(
            "{case} {} {}",
            cutoff.limit(upper, 0., 0.).to_bits(),
            cutoff.limit(upper, absolute, relative).to_bits()
        );
    }
}

fn branch_replay(mut tokens: SplitWhitespace<'_>) {
    while let Some(case) = tokens.next() {
        let columns = read(&mut tokens);
        let final_selection = read::<u8>(&mut tokens) != 0;
        let tolerance = read(&mut tokens);
        let mut minimum = read(&mut tokens);
        let mut score = SerialPseudocost::new(columns, 8);
        let mut candidates = (0..columns)
            .map(|column| {
                let point = read(&mut tokens);
                score.observe_gain(column, read(&mut tokens), read(&mut tokens));
                BranchCandidate {
                    column,
                    point,
                    gains: [read(&mut tokens), read(&mut tokens)],
                    reliable: [read::<u8>(&mut tokens) != 0, read::<u8>(&mut tokens) != 0],
                    open_nodes: [read(&mut tokens), read(&mut tokens)],
                }
            })
            .collect::<Vec<_>>();
        let selected = select_branch_candidate(
            &mut candidates,
            &score,
            tolerance,
            &mut minimum,
            final_selection,
        );
        print!(
            "{case} {} {}",
            selected.map_or(-1, |j| j as isize),
            minimum.to_bits()
        );
        for candidate in candidates {
            let [up, down] = candidate.reliable.map(u8::from);
            print!(" {up} {down}");
        }
        println!();
    }
}

fn rens_replay(mut tokens: SplitWhitespace<'_>, learn: bool) {
    let n = read(&mut tokens);
    let m = read(&mut tokens);
    let nclauses = read(&mut tokens);
    let norder = read(&mut tokens);
    let feasibility = read(&mut tokens);
    let target = read(&mut tokens);
    let columns = (0..n)
        .map(|_| DomainBox {
            lower: read(&mut tokens),
            upper: read(&mut tokens),
            integral: read::<u8>(&mut tokens) != 0,
        })
        .collect();
    let rows = (0..m)
        .map(|_| DomainRow {
            lower: read(&mut tokens),
            upper: read(&mut tokens),
            entries: (0..read::<usize>(&mut tokens))
                .map(|_| (read(&mut tokens), read(&mut tokens)))
                .collect(),
        })
        .collect();
    let mut domain = ModelDomain::new(
        columns,
        rows,
        PropagationOptions {
            feasibility,
            epsilon: 1e-9,
        },
    );
    for _ in 0..nclauses {
        let literals = (0..read::<usize>(&mut tokens))
            .map(|_| bound_change(&mut tokens))
            .collect();
        domain.add_conflict(literals);
    }
    let point = (0..n).map(|_| read(&mut tokens)).collect::<Vec<_>>();
    let order = (0..norder).map(|_| read(&mut tokens)).collect::<Vec<_>>();
    domain.propagate();
    show_rens_box(&domain);
    let settings = NativeOptions {
        time_limit_seconds: Some(5.),
        ..NativeOptions::default()
    };
    let cancel = CancellationToken::default();
    let proofs = rens_interval_pass(
        &mut domain,
        RensInterval {
            order: &order,
            point: &point,
            feasibility,
            target,
        },
        learn.then_some((&settings, &cancel)),
        |change, domain| {
            println!("side {} {:?} {}", change.column, change.side, change.value);
            show_rens_box(domain);
        },
    );
    println!("proofs {proofs}");
}

fn bounds_replay(mut tokens: SplitWhitespace<'_>) {
    while let Some(case) = tokens.next() {
        let n = read::<usize>(&mut tokens);
        let m = read::<usize>(&mut tokens);
        let tolerance = read(&mut tokens);
        let mut columns = (0..n)
            .map(|_| DomainBox {
                lower: read(&mut tokens),
                upper: read(&mut tokens),
                integral: read::<u8>(&mut tokens) != 0,
            })
            .collect::<Vec<_>>();
        let rows = (0..m)
            .map(|_| [read(&mut tokens), read(&mut tokens)])
            .collect::<Vec<_>>();
        let viable = mip_presolve_bounds(&mut columns, &rows, tolerance).is_ok();
        print!("{case} {}", u8::from(viable));
        for col in columns {
            print!(" {} {}", col.lower.to_bits(), col.upper.to_bits());
        }
        println!();
    }
}

fn show_rens_box(domain: &ModelDomain) {
    print!("box {}", u8::from(domain.conflict.is_some()));
    for col in &domain.columns {
        print!(" {} {}", col.lower, col.upper);
    }
    println!();
}

fn read_model(mut tokens: SplitWhitespace<'_>) -> Model {
    let sense = match tokens.next() {
        Some("minimize") => Sense::Minimize,
        Some("maximize") => Sense::Maximize,
        _ => panic!("expected objective sense"),
    };
    let offset = read(&mut tokens);
    let n = read(&mut tokens);
    let m = read(&mut tokens);
    let mut objective = Vec::with_capacity(n);
    let mut col_lo = Vec::with_capacity(n);
    let mut col_hi = Vec::with_capacity(n);
    let mut kinds = Vec::with_capacity(n);
    for _ in 0..n {
        objective.push(read(&mut tokens));
        col_lo.push(read(&mut tokens));
        col_hi.push(read(&mut tokens));
        kinds.push(match tokens.next() {
            Some("continuous") => VariableKind::Continuous,
            Some("integer") => VariableKind::Integer,
            Some("binary") => VariableKind::Binary,
            _ => panic!("unexpected variable type"),
        });
    }
    let mut row_lo = Vec::with_capacity(m);
    let mut row_hi = Vec::with_capacity(m);
    let mut start = vec![0];
    let mut columns = Vec::new();
    let mut values = Vec::new();
    for _ in 0..m {
        row_lo.push(read(&mut tokens));
        row_hi.push(read(&mut tokens));
        for _ in 0..read::<usize>(&mut tokens) {
            columns.push(read(&mut tokens));
            values.push(read(&mut tokens));
        }
        start.push(columns.len());
    }
    Model::new(ModelData {
        sense,
        objective,
        objective_offset: offset,
        variables: Bounds::new(col_lo, col_hi),
        kinds,
        matrix: CsrMatrix::new(m, n, start, columns, values),
        rows: Bounds::new(row_lo, row_hi),
    })
    .unwrap()
}

type CliqueSubstitution = (usize, usize, f64, f64);

struct RensBranch {
    domain: lp_ip_craft_native::highs_layers::DomainSearchCheckpoint,
    change: BoundChange,
    earlier_conflicts: usize,
    basis: usize,
    has_sibling: bool,
}

fn recover_rens_sibling(
    path: &mut Vec<RensBranch>,
    local: &mut ModelDomain,
    global: &ModelDomain,
    learned: &mut Vec<lp_ip_craft_native::highs_layers::LearnedConflict>,
    retry_depth: Option<usize>,
) -> Option<usize> {
    loop {
        let branch = path.pop()?;
        local.restore_search_checkpoint(branch.domain);
        for conflict in &learned[branch.earlier_conflicts..] {
            local.add_conflict(conflict.literals.clone());
        }
        if !branch.has_sibling || retry_depth.is_some_and(|depth| path.len() + 2 > depth) {
            continue;
        }
        if retry_depth.is_none() {
            local.propagate();
            if local.conflict.is_some() {
                continue;
            }
        }
        let sibling = match branch.change.side {
            BoundSide::Lower => BoundChange {
                side: BoundSide::Upper,
                value: (branch.change.value - 0.5).floor(),
                ..branch.change
            },
            BoundSide::Upper => BoundChange {
                side: BoundSide::Lower,
                value: (branch.change.value + 0.5).ceil(),
                ..branch.change
            },
        };
        let checkpoint = local.search_checkpoint();
        local.change_bound(sibling, DomainReason::Branch);
        local.propagate();
        if local.conflict.is_none() {
            path.push(RensBranch {
                domain: checkpoint,
                change: sibling,
                earlier_conflicts: learned.len(),
                basis: branch.basis,
                has_sibling: false,
            });
            return Some(branch.basis);
        }
        learned.extend(local.analyze_conflict(global));
    }
}

#[derive(Clone, Copy, Eq, PartialEq)]
enum ChildPresolve {
    Inherited,
    Aggregate,
    BeforeParallel,
    Parallel,
    Fast,
    Strengthen,
    AfterStrengthen,
    Enumeration,
    BinaryEnumeration,
    EnumerationCliques,
    EnumerationFast,
    EnumerationParallel,
    BeforeProbing,
    ChildProbing,
}

impl ChildPresolve {
    fn boundary(phase: Option<&str>) -> Option<Self> {
        match phase {
            Some("inherited") => Some(Self::Inherited),
            Some("aggregate") => Some(Self::Aggregate),
            Some("child-before-parallel") => Some(Self::BeforeParallel),
            Some("child-parallel") => Some(Self::Parallel),
            Some("child-fast") => Some(Self::Fast),
            Some("child-strengthen") => Some(Self::Strengthen),
            Some("child-after-strengthen") => Some(Self::AfterStrengthen),
            Some("child-enumeration") => Some(Self::Enumeration),
            Some("child-binary-enumeration") => Some(Self::BinaryEnumeration),
            Some("child-enumeration-cliques") => Some(Self::EnumerationCliques),
            Some("child-enumeration-fast") => Some(Self::EnumerationFast),
            Some("child-enumeration-parallel") => Some(Self::EnumerationParallel),
            Some("child-before-probing") => Some(Self::BeforeProbing),
            Some("child-probing") => Some(Self::ChildProbing),
            _ => None,
        }
    }

    fn run(
        self,
        prefix: &mut MipRowPrefix,
        integral: &[bool],
        options: SweepOptions,
        inherited: &[CliqueSubstitution],
        inferences: &ChildInferences,
    ) {
        if prefix.fast_scan(integral, options, |_, _| {}).is_err() {
            return;
        }
        prefix.apply_inherited_clique_substitutions(inherited, options);
        if self == Self::Inherited {
            return;
        }
        let completed = prefix.aggregate_implied_doubletons(
            integral,
            options,
            |row, col, rhs, kind, degree, [(j, a), (k, b)]| {
                println!("child-aggregate {row} {col} {rhs} {kind} 2 {degree} {j} {a} {k} {b}");
            },
        );
        if !completed || self == Self::Aggregate {
            return;
        }
        // The sparsifier first drains singletons and doubletons created by
        // inherited substitutions. No coefficient cancellation is required
        // on the checkpointed child inputs.
        if !prefix.sparsify_prelude(integral, options) || self == Self::BeforeParallel {
            return;
        }
        prefix.merge_parallel_rows(options);
        if self == Self::Parallel
            || prefix.fast_scan(integral, options, |_, _| {}).is_err()
            || self == Self::Fast
        {
            return;
        }
        let strengthened = if let Some(path) =
            std::env::var_os("LPIP_LAYER_STRENGTHEN_ORDER_REPLAY")
        {
            let trace = std::fs::read_to_string(path).expect("strengthening traversal tape");
            let order: std::collections::BTreeMap<_, _> = trace
                .lines()
                .map(|line| {
                    let mut fields = line.split_whitespace();
                    let row = read::<usize>(&mut fields);
                    let columns = fields
                        .map(|word| word.parse::<usize>().unwrap())
                        .collect::<Vec<_>>();
                    (row, columns)
                })
                .collect();
            prefix.strengthen_inequalities_with_order(integral, options, |row, columns, entries| {
                if let Some(order) = order.get(&row) {
                    assert_eq!(entries.len(), order.len(), "row {row}: traversal length");
                    entries.sort_unstable_by_key(|&(col, _)| {
                        order
                            .iter()
                            .position(|&id| id == columns[col])
                            .unwrap_or_else(|| panic!("row {row}: missing column {}", columns[col]))
                    });
                    assert!(
                        entries
                            .iter()
                            .zip(order)
                            .all(|(&(col, _), &id)| columns[col] == id)
                    );
                }
            })
        } else if let Some(path) = std::env::var_os("LPIP_LAYER_STRENGTHEN_NATIVE_ORDER") {
            let mut output = BufWriter::new(std::fs::File::create(path).unwrap());
            prefix.strengthen_inequalities_with_order(integral, options, |row, columns, entries| {
                write!(output, "{row}").unwrap();
                for &(column, _) in entries.iter() {
                    write!(output, " {}", columns[column]).unwrap();
                }
                writeln!(output).unwrap();
            })
        } else {
            prefix.strengthen_inequalities(integral, options)
        };
        if strengthened.is_err() || self == Self::Strengthen {
            return;
        }
        if prefix.fast_scan(integral, options, |_, _| {}).is_err() {
            return;
        }
        match self {
            Self::Enumeration => {
                prefix.substitute_binary_edges(integral, options);
            }
            Self::BinaryEnumeration
            | Self::EnumerationCliques
            | Self::EnumerationFast
            | Self::EnumerationParallel
            | Self::BeforeProbing
            | Self::ChildProbing => {
                let mut probing =
                    MipProbing::for_binary_enumeration(prefix, integral, options, inferences);
                if std::env::var_os("LPIP_LAYER_ENUMERATION_SCORES").is_some() {
                    for (&column, (lower, upper, down, up)) in
                        prefix.state.columns.iter().zip(probing.binary_row_scores())
                    {
                        println!("enum-column {column} {lower} {upper} {down} {up}");
                    }
                }
                let observe = |step: &lp_ip_craft_native::highs_layers::BinaryRowEnumeration| {
                    print!("enum-row {} {}", step.row, step.columns.len());
                    for column in &step.columns {
                        print!(" {column}");
                    }
                    print!(" {}", step.feasible_assignments.len());
                    for mask in &step.feasible_assignments {
                        print!(" {mask}");
                    }
                    println!();
                    println!(
                        "enum-deductions {} {} {} {}",
                        step.row,
                        step.changed_columns,
                        step.clique_change,
                        step.new_clique_substitutions
                    );
                };
                let result = if let Some(path) = std::env::var_os("LPIP_LAYER_ENUMERATION_REPLAY") {
                    let tape = std::fs::read_to_string(path).expect("enumeration traversal tape");
                    let rows: Vec<_> = tape
                        .split_whitespace()
                        .map(|token| token.parse().unwrap())
                        .collect();
                    probing.replay_binary_rows(prefix, &rows, options.primal_tolerance, observe)
                } else {
                    probing.enumerate_binary_rows(prefix, 0, options.primal_tolerance, observe)
                };
                println!("enum-end {result:?}");
                if result.is_err() {
                    return;
                }
                if self == Self::BinaryEnumeration {
                    prefix.apply_probing(&probing, options);
                    return;
                }
                if !prefix.apply_enumeration_cliques(&probing, options)
                    || self == Self::EnumerationCliques
                    || prefix.fast_scan(integral, options, |_, _| {}).is_err()
                    || self == Self::EnumerationFast
                {
                    return;
                }
                prefix.merge_parallel_rows(options);
                if self == Self::EnumerationParallel
                    || prefix.fast_scan(integral, options, |_, _| {}).is_err()
                    || self == Self::BeforeProbing
                {
                    return;
                }
                child_probing(prefix, integral, options);
            }
            _ => (),
        }
    }
}

fn child_probing(prefix: &mut MipRowPrefix, integral: &[bool], options: SweepOptions) {
    let snapshot = |label: &str, prefix: &MipRowPrefix| {
        if let Some(stem) = std::env::var_os("LPIP_LAYER_NATIVE_PROBING_STATE") {
            let mut filename = stem;
            filename.push(format!(".{label}"));
            let output = std::fs::File::create(filename).unwrap();
            write_presolve_state(&prefix.state, integral, BufWriter::new(output)).unwrap();
        }
    };
    for pass in 1..=3 {
        let mut enumeration = MipProbing::for_search(prefix, integral, options);
        if enumeration
            .enumerate_binary_rows(prefix, 0, options.primal_tolerance, |_| {})
            .is_err()
            || !prefix.apply_probing(&enumeration, options)
        {
            return;
        }
        snapshot(&format!("input-{pass}"), prefix);
        // Dual fixing is disabled on HiGHS sub-MIPs.
        let probing =
            MipProbing::for_search(prefix, integral, options).run_child(0, prefix, options);
        let stop = probing.stop();
        println!(
            "child-probe-stop {pass} {} {} {}",
            stop.probes, stop.reductions, stop.contingent
        );
        if probing.domain().conflict.is_some() {
            println!(
                "child-probe-conflict {pass} {:?}",
                probing.domain().conflict
            );
            return;
        }
        if !prefix.apply_probing(&probing, options) {
            return;
        }
        snapshot(&format!("after-{pass}"), prefix);
        if prefix.fast_scan(integral, options, |_, _| {}).is_err() {
            return;
        }
        prefix.merge_parallel_rows(options);
        if prefix.fast_scan(integral, options, |_, _| {}).is_err() {
            return;
        }
    }
}

fn read_child_inferences(path: std::ffi::OsString) -> ChildInferences {
    let text = std::fs::read_to_string(path).expect("child inference tape");
    let mut inherited = ChildInferences::default();
    for line in text.lines() {
        let mut fields = line.split_whitespace();
        match fields.next() {
            Some("edge") => inherited.edges.push([
                (read(&mut fields), read::<u8>(&mut fields) == 1),
                (read(&mut fields), read::<u8>(&mut fields) == 1),
            ]),
            Some("bound") => {
                let from = read(&mut fields);
                let value = read::<u8>(&mut fields) == 1;
                let target = BoundChange {
                    column: read(&mut fields),
                    side: if read::<u8>(&mut fields) == 1 {
                        BoundSide::Upper
                    } else {
                        BoundSide::Lower
                    },
                    value: read(&mut fields),
                };
                inherited.implications.push((from, value, target));
            }
            _ => panic!("invalid child inference record"),
        }
    }
    inherited
}

fn diagnostic_inferences() -> ChildInferences {
    std::env::var_os("LPIP_LAYER_CHILD_INFERENCES")
        .map(read_child_inferences)
        .unwrap_or_default()
}

fn write_child_inferences(path: std::ffi::OsString, index: usize, inferences: ChildInferences) {
    let mut path = path;
    path.push(format!(".{index}"));
    let mut output = BufWriter::new(std::fs::File::create(path).unwrap());
    for [(a, av), (b, bv)] in inferences.edges {
        writeln!(output, "edge {a} {} {b} {}", u8::from(av), u8::from(bv)).unwrap();
    }
    for (from, value, change) in inferences.implications {
        let side = u8::from(change.side == BoundSide::Upper);
        writeln!(
            output,
            "bound {from} {} {} {side} {}",
            u8::from(value),
            change.column,
            change.value
        )
        .unwrap();
    }
}

fn read_child_lp(tokens: &mut SplitWhitespace<'_>) -> (HiGhsLp, Vec<bool>) {
    use lp_ip_craft_native::highs_layers::{Orientation, SparseMatrix};
    let columns = read(tokens);
    let rows = read(tokens);
    let (mut costs, mut lower, mut upper, mut integral) = (vec![], vec![], vec![], vec![]);
    for _ in 0..columns {
        costs.push(read(tokens));
        lower.push(read(tokens));
        upper.push(read(tokens));
        integral.push(read::<u8>(tokens) != 0);
    }
    let (row_lower, row_upper) = (0..rows)
        .map(|_| (read::<f64>(tokens), read::<f64>(tokens)))
        .unzip();
    let mut matrix = SparseMatrix {
        columns,
        rows,
        orientation: Orientation::Columnwise,
        start: vec![0],
        index: vec![],
        value: vec![],
    };
    for _ in 0..columns {
        for _ in 0..read::<usize>(tokens) {
            matrix.index.push(read(tokens));
            matrix.value.push(read(tokens));
        }
        matrix.start.push(matrix.index.len());
    }
    (
        HiGhsLp::new(
            matrix,
            Sense::Minimize,
            0.,
            costs,
            [lower, upper],
            [row_lower, row_upper],
        ),
        integral,
    )
}

fn presolve_prefix(
    lp: HiGhsLp,
    integral: Vec<bool>,
    phase: Option<&str>,
    inherited: &[CliqueSubstitution],
) {
    let started = Instant::now();
    let options = SweepOptions {
        primal_tolerance: 1e-6,
        ..SweepOptions::default()
    };
    let quick_feasibility = phase == Some("root-feasibility");
    let original = (quick_feasibility
        || (phase == Some("root-lp") && std::env::var_os("LPIP_LAYER_RENS_CHILD_SOLVE").is_some()))
    .then(|| lp.clone());
    let mut prefix = lp_ip_craft_native::highs_layers::mip_initial_row_prefix_with_order(
        lp,
        &integral,
        options,
        matches!(
            ChildPresolve::boundary(phase),
            Some(
                ChildPresolve::Strengthen
                    | ChildPresolve::AfterStrengthen
                    | ChildPresolve::Enumeration
                    | ChildPresolve::BinaryEnumeration
                    | ChildPresolve::EnumerationCliques
                    | ChildPresolve::EnumerationFast
                    | ChildPresolve::EnumerationParallel
                    | ChildPresolve::BeforeProbing
                    | ChildPresolve::ChildProbing
            )
        ),
    )
    .unwrap();
    if prefix.pending_row.is_none() {
        let steps = match phase {
            None => 0,
            Some("columns") => 1,
            Some("fast") => 2,
            phase if ChildPresolve::boundary(phase).is_some() => 2,
            Some("parallel") => 3,
            Some("after-parallel") => 4,
            Some("strengthen") => 5,
            Some("after-strengthen") => 6,
            Some("enumeration") => 7,
            Some("after-enumeration") => 8,
            Some("parallel-after-enumeration") => 9,
            Some("before-probing") => 10,
            // Probing can supply the deductions for a first feasibility
            // attempt as soon as the first parallel rows have been merged.
            Some("root-feasibility") => 3,
            Some("probing-input" | "probing-order" | "live-probing" | "root-lp" | "ipx-prefix") => {
                11
            }
            Some(other) => panic!("unknown presolve boundary {other}"),
        };
        if steps > 0 {
            let pending = prefix.scan_columns(&integral, options);
            eprintln!("presolve column scan pending at {pending:?}");
            if pending.is_none() {
                if let Some(child) = ChildPresolve::boundary(phase) {
                    child.run(
                        &mut prefix,
                        &integral,
                        options,
                        inherited,
                        &diagnostic_inferences(),
                    );
                    if let Some((row, [lower, upper])) = prefix.empty_row_conflict() {
                        println!("child-empty-conflict {row} {lower} {upper}");
                    }
                } else {
                    run_presolve_prefix(&mut prefix, &integral, options, steps);
                }
            }
        }
    }
    if matches!(
        phase,
        Some("live-probing" | "root-lp" | "ipx-prefix" | "root-feasibility")
    ) {
        stage6_elapsed("initial-presolve", started);
        let started = Instant::now();
        live_probing(
            &mut prefix,
            &integral,
            options,
            if quick_feasibility { 2 } else { 3 },
        );
        stage6_elapsed("root-probing", started);
        if quick_feasibility {
            let original = original.as_ref().expect("original feasibility model");
            if original.cost.iter().all(|&cost| cost == 0.)
                && let Some((point, _, work)) =
                    solve_child_rows(original, &integral, &prefix, options, 30)
            {
                report_original_mip(original, &integral, &point, options, work);
            }
            return;
        }
        if phase == Some("ipx-prefix") {
            trace_ipx_prefix(prefix.state.reduced.as_ref().expect("presolved MIP"));
        }
        if phase == Some("root-lp") {
            let started = Instant::now();
            if let Some((point, pivots)) = root_lp(
                prefix.state.reduced.as_ref().expect("presolved MIP"),
                options,
            ) {
                stage6_elapsed("first-root-lp", started);
                let domain = prefix.model_domain(&integral, options);
                let mut rounding = RootRounding {
                    order: lp_ip_craft_native::highs_layers::rounding_order(
                        &domain,
                        options.primal_tolerance,
                    ),
                    rng: lp_ip_craft_native::highs_layers::HighsRandom::seed(0),
                };
                let mut local = domain.clone();
                rounding.trace(&mut local, &point.point, options, "root-round");
                let conflicts = local.analyze_conflict(&domain);
                let started = Instant::now();
                let closed = trace_root_implied_bounds(
                    &prefix, &integral, options, &point, pivots, rounding, conflicts,
                );
                stage6_elapsed("root-continuation", started);
                if let (Some(original), Some((point, work))) = (original, closed) {
                    let restored = restore_mip_point(&prefix, &original, point, options);
                    report_original_mip(&original, &integral, &restored, options, work);
                }
            }
        }
        return;
    }
    if phase == Some("probing-order") {
        for (column, product, count, draw) in prefix.initial_probing_order(&integral, options, 0) {
            println!(
                "probing-rank {column} {} {} {draw}",
                -(product as i32),
                -(count as i32)
            );
        }
        return;
    }
    let state = prefix.state;
    if let Some(path) = std::env::var_os("LPIP_LAYER_NATIVE_PRESOLVE_STATE") {
        let output = std::fs::File::create(path).unwrap();
        write_presolve_state(&state, &integral, BufWriter::new(output)).unwrap();
    }
    if let Some(lp) = &state.reduced {
        let next_row = prefix.pending_row.map(|r| state.rows[r]);
        eprintln!(
            "presolve scan stopped at row {:?}, {} columns, {} rows",
            next_row, lp.matrix.columns, lp.matrix.rows
        );
        if let Some(row) = prefix.pending_row {
            eprint!(
                "row {} {} {}",
                state.rows[row], lp.row_lower[row], lp.row_upper[row]
            );
            for (column, &original) in state.columns.iter().enumerate() {
                for p in lp.matrix.start[column]..lp.matrix.start[column + 1] {
                    if lp.matrix.index[p] == row {
                        eprint!(
                            " {original} {} {} {}",
                            lp.matrix.value[p], lp.column_lower[column], lp.column_upper[column]
                        );
                    }
                }
            }
            eprintln!();
        }
    }
    for reduction in state.reductions {
        match reduction {
            SweepReduction::Singleton {
                row,
                column,
                coefficient,
                lower,
                upper,
                bounds: [lo, hi],
            } => {
                println!(
                    "main-singleton {row} {column} {coefficient} {} {} {lo} {hi}",
                    u8::from(lower),
                    u8::from(upper)
                );
            }
            SweepReduction::Fixed {
                column,
                value,
                status: Some(status),
                ..
            } => {
                let side = match status {
                    0 => "lower",
                    2 => "upper",
                    _ => "zero",
                };
                println!("fixed-{side} {column} {value}");
            }
            SweepReduction::Fixed {
                column,
                value,
                cost,
                coefficients,
                status: None,
            } => {
                print!("mip-fixed {column} {value} {cost}");
                for (row, coefficient) in coefficients {
                    print!(" {row} {coefficient}");
                }
                println!();
            }
            SweepReduction::LinearTransform {
                column,
                scale,
                constant,
            } => {
                println!("mip-transform {column} {scale} {constant}");
            }
            SweepReduction::AffineSubstitution {
                eliminated,
                retained,
                scale,
                constant,
            } => {
                println!("mip-substitution {eliminated} {retained} {scale} {constant}");
            }
            SweepReduction::Doubleton {
                row,
                eliminated,
                retained,
                decision,
                rhs,
                ..
            } => {
                println!(
                    "doubleton {row} {eliminated} {retained} {} {} {rhs} {} {} {} {}",
                    decision.eliminated.coefficient,
                    decision.retained.coefficient,
                    u8::from(decision.lower_tightened),
                    u8::from(decision.upper_tightened),
                    decision.lower,
                    decision.upper
                );
            }
            SweepReduction::ParallelRow {
                retained,
                removed,
                scale,
                lower_tightened,
                upper_tightened,
            } => println!(
                "parallel-row {retained} {removed} {scale} {} {}",
                u8::from(lower_tightened),
                u8::from(upper_tightened)
            ),
            SweepReduction::RedundantRow { row } => println!("main-redundant {row}"),
            _ => unreachable!("unsupported MIP prefix rule"),
        }
    }
}

fn run_presolve_prefix(
    prefix: &mut lp_ip_craft_native::highs_layers::MipRowPrefix,
    integral: &[bool],
    options: SweepOptions,
    steps: usize,
) {
    let observe = |pass, state: &lp_ip_craft_native::highs_layers::SweepResult| {
        eprintln!(
            "presolve-fast {pass} {} {} {} {}",
            state.columns.len(),
            state.rows.len(),
            state.reduced.as_ref().unwrap().matrix.value.len(),
            state.reductions.len()
        );
    };
    if steps < 2 {
        return;
    }
    let fast = prefix.fast_scan(integral, options, observe);
    eprintln!("presolve fast result {fast:?}");
    if steps < 3 || fast.is_err() {
        return;
    }
    prefix.merge_parallel_rows(options);
    if steps < 4 {
        return;
    }
    let after_parallel = prefix.fast_scan(integral, options, observe);
    eprintln!("presolve fast after parallel result {after_parallel:?}");
    if steps < 5 || after_parallel.is_err() {
        return;
    }
    let before_strengthen = prefix.fast_scan(integral, options, observe);
    eprintln!("presolve fast before strengthen result {before_strengthen:?}");
    if before_strengthen.is_err() {
        return;
    }
    let strengthened = prefix.strengthen_inequalities(integral, options);
    eprintln!("presolve strengthen result {strengthened:?}");
    if steps < 6 || strengthened.is_err() {
        return;
    }
    let after_strengthen = prefix.fast_scan(integral, options, observe);
    eprintln!("presolve fast after strengthen result {after_strengthen:?}");
    if steps < 7 || after_strengthen.is_err() {
        return;
    }
    let substitutions = prefix.substitute_binary_edges(integral, options);
    eprintln!("presolve binary substitutions {substitutions}");
    if steps < 8 {
        return;
    }
    let after_enumeration = prefix.fast_scan(integral, options, observe);
    eprintln!("presolve fast after enumeration result {after_enumeration:?}");
    if steps < 9 || after_enumeration.is_err() {
        return;
    }
    prefix.merge_parallel_rows(options);
    if steps < 10 {
        return;
    }
    let before_probing = prefix.fast_scan(integral, options, observe);
    eprintln!("presolve fast before probing result {before_probing:?}");
    if steps < 11 || before_probing.is_err() {
        return;
    }
    prefix.merge_parallel_rows(options);
    let fast = prefix.fast_scan(integral, options, observe);
    eprintln!("presolve fast before second strengthening {fast:?}");
    if fast.is_err() {
        return;
    }
    let strengthened = prefix.strengthen_inequalities(integral, options);
    eprintln!("presolve second strengthen result {strengthened:?}");
    if strengthened.is_err() {
        return;
    }
    let fast = prefix.fast_scan(integral, options, observe);
    eprintln!("presolve fast after second strengthening {fast:?}");
    if fast.is_ok() {
        let substitutions = prefix.substitute_binary_edges(integral, options);
        eprintln!("presolve binary substitutions before probing {substitutions}");
    }
}

fn live_probing(
    prefix: &mut lp_ip_craft_native::highs_layers::MipRowPrefix,
    integral: &[bool],
    options: SweepOptions,
    passes: usize,
) {
    let snapshot = |suffix: &str, state: &lp_ip_craft_native::highs_layers::SweepResult| {
        if let Some(stem) = std::env::var_os("LPIP_LAYER_NATIVE_PROBING_STATE") {
            let mut filename = stem;
            filename.push(".");
            filename.push(suffix);
            let output = std::fs::File::create(filename).unwrap();
            write_presolve_state(state, integral, BufWriter::new(output)).unwrap();
        }
    };
    let observe = |_: &str, _: &lp_ip_craft_native::highs_layers::SweepResult| {};
    for pass in 1..=passes {
        let probing = MipProbing::new(prefix, integral, options);
        let (before, after) = match pass {
            1 => ("probing-input", "after-first-probing"),
            2 => ("second-probing-input", "after-second-probing"),
            _ => ("third-probing-input", "after-third-probing"),
        };
        snapshot(before, &prefix.state);
        for (column, product, count, draw) in probing.order(prefix, 0) {
            println!(
                "probing-rank {column} {} {} {draw}",
                -(product as i32),
                -(count as i32)
            );
        }
        let probing = probing.run(0, prefix, options, |decision| {
            print_probing_decision(prefix, decision, "");
            true
        });
        let stop = probing.stop();
        println!(
            "probe-pass-stop {} {} {} {} {} {} {} {}",
            stop.probes,
            stop.contingent,
            stop.reductions,
            u8::from(stop.early),
            stop.queries,
            stop.query_limit,
            stop.failures,
            stop.candidates
        );
        let reduction_start = prefix.state.reductions.len();
        assert!(prefix.apply_probing(&probing, options));
        for reduction in &prefix.state.reductions[reduction_start..] {
            match reduction {
                SweepReduction::Fixed { column, value, .. } => {
                    println!("probe-undo-fixed {column} {value}");
                }
                SweepReduction::AffineSubstitution {
                    eliminated,
                    retained,
                    scale,
                    constant,
                } => {
                    println!("probe-undo-substituted {eliminated} {retained} {scale} {constant}");
                }
                _ => (),
            }
        }
        let lp = prefix.state.reduced.as_ref().expect("active MIP");
        println!(
            "probe-pass-end {pass} {} {} {} {}",
            lp.matrix.columns,
            lp.matrix.rows,
            lp.matrix.value.len(),
            prefix.state.reductions.len()
        );
        snapshot(after, &prefix.state);
        if pass < passes {
            prefix.fast_scan(integral, options, observe).unwrap();
            if pass == 1 {
                snapshot("after-probing-fast", &prefix.state);
                prefix.merge_parallel_rows(options);
                snapshot("after-probing-parallel", &prefix.state);
                prefix.fast_scan(integral, options, observe).unwrap();
                snapshot("after-probing-parallel-fast", &prefix.state);
            }
            prefix.strengthen_inequalities(integral, options).unwrap();
            prefix.fast_scan(integral, options, observe).unwrap();
            prefix.substitute_binary_edges(integral, options);
        }
    }
}

fn print_root_lp_input(lp: &HiGhsLp, options: SweepOptions, basis: bool) {
    let matrix = &lp.matrix;
    println!(
        "root-lp-input {} {} {} {}",
        matrix.columns,
        matrix.rows,
        matrix.value.len(),
        lp.offset
    );
    println!(
        "root-lp-options {} 2 3 {} {} 1",
        u8::from(basis),
        options.primal_tolerance,
        options.dual_tolerance
    );
    for j in 0..matrix.columns {
        println!(
            "root-lp-col {j} {} {} {}",
            lp.column_lower[j], lp.column_upper[j], lp.cost[j]
        );
    }
    for i in 0..matrix.rows {
        println!("root-lp-row {i} {} {}", lp.row_lower[i], lp.row_upper[i]);
    }
    for j in 0..matrix.columns {
        for k in matrix.start[j]..matrix.start[j + 1] {
            println!("root-lp-entry {j} {} {}", matrix.index[k], matrix.value[k]);
        }
    }
}

fn root_lp(lp: &HiGhsLp, mut options: SweepOptions) -> Option<(SweepSolution, usize)> {
    println!("root-lp-call 0");
    options.dual_tolerance = options.primal_tolerance * 0.1;
    print_root_lp_input(lp, options, false);
    let matrix = &lp.matrix;
    let mut presolve = lp_ip_craft_native::highs_layers::initial_sweep(lp, options);
    let continuous = vec![false; matrix.columns];
    let diagnostics = |pass, state: &lp_ip_craft_native::highs_layers::SweepResult| {
        if let Some(reduced) = &state.reduced {
            println!(
                "root-lp-native-presolve {pass} {} {} {} {}",
                reduced.matrix.columns,
                reduced.matrix.rows,
                reduced.matrix.value.len(),
                state.reductions.len()
            );
            if let Some(stem) = std::env::var_os("LPIP_LAYER_ROOT_PRESOLVE_STATE") {
                let mut output = stem;
                output.push(format!(".{pass}"));
                let file = std::fs::File::create(output).unwrap();
                write_presolve_state(state, &continuous, BufWriter::new(file)).unwrap();
            }
        }
    };
    diagnostics("initial-sweep", &presolve);
    let initial = presolve.reductions.len();
    let changed = presolve.initial_implied_row_notifications(options);
    presolve.scan_initial_columns(options);
    diagnostics("initial-columns", &presolve);
    presolve.scan_projected_rows(initial, changed, options);
    let before_columns = presolve.reductions.len();
    presolve.scan_projected_columns(initial, options);
    presolve.scan_projected_rows(before_columns, Vec::new(), options);
    diagnostics("first-fast", &presolve);
    let parallel_start = presolve.reductions.len();
    presolve.scan_parallel_rows(options);
    diagnostics("parallel", &presolve);
    presolve.scan_after_parallel_rows(parallel_start, options);
    diagnostics("final", &presolve);
    let Some(reduced) = &presolve.reduced else {
        println!("root-lp-presolve-status {:?}", presolve.status);
        return None;
    };
    let result =
        highs_layers_support::solve_lp_observed(reduced, options, None, 1., print_lp_event);
    match result {
        Ok((result, iterations)) => {
            let result = presolve.restore(lp, result, options);
            let mut activity = vec![0.; matrix.rows];
            let mut violation: f64 = 0.;
            for (j, &value) in result.point.iter().enumerate() {
                assert!(value.is_finite());
                violation = violation
                    .max(lp.column_lower[j] - value)
                    .max(value - lp.column_upper[j]);
                for k in matrix.start[j]..matrix.start[j + 1] {
                    activity[matrix.index[k]] += matrix.value[k] * value;
                }
            }
            for (row, value) in activity.into_iter().enumerate() {
                violation = violation
                    .max(lp.row_lower[row] - value)
                    .max(value - lp.row_upper[row]);
            }
            println!("root-lp-primal-violation {violation}");
            assert!(violation <= options.primal_tolerance);
            let objective = lp.offset
                + lp.cost
                    .iter()
                    .zip(&result.point)
                    .map(|(c, x)| c * x)
                    .sum::<f64>();
            println!("root-lp-finish 7 {iterations} {objective}");
            for (j, (&value, &basis)) in result.point.iter().zip(&result.column_basis).enumerate() {
                println!("root-lp-point {j} {value} {basis}");
            }
            for (i, &basis) in result.row_basis.iter().enumerate() {
                println!("root-lp-row-basis {i} {basis}");
            }
            Some((result, iterations))
        }
        Err(failure) => {
            println!("root-lp-failure {failure:?}");
            None
        }
    }
}

struct RootRounding {
    order: Vec<lp_ip_craft_native::highs_layers::RoundCandidate>,
    rng: lp_ip_craft_native::highs_layers::HighsRandom,
}

impl RootRounding {
    fn trace(
        &mut self,
        domain: &mut lp_ip_craft_native::highs_layers::ModelDomain,
        point: &[f64],
        options: SweepOptions,
        label: &str,
    ) {
        println!("{label}-start {}", self.order.len());
        for candidate in &self.order {
            println!(
                "{label}-rank {} {} {} {} {}",
                candidate.column,
                candidate.locks[0],
                candidate.locks[1],
                candidate.implications[0],
                candidate.implications[1],
            );
        }
        lp_ip_craft_native::highs_layers::randomized_rounding(
            domain,
            point,
            &self.order,
            &mut self.rng,
            options.primal_tolerance,
            |step| {
                println!(
                    "{label}-fix {} {} {} {}",
                    step.column,
                    step.value,
                    u8::from(step.infeasible),
                    step.changes.len()
                );
                for item in step.changes {
                    let change = item.change;
                    println!(
                        "{label}-change {} {} {}",
                        change.column,
                        u8::from(change.side == BoundSide::Upper),
                        change.value
                    );
                    let (kind, origin) = match item.reason {
                        DomainReason::Branch => (-1, 0),
                        DomainReason::Row(row, BoundSide::Upper) => (-3, row),
                        DomainReason::Row(row, BoundSide::Lower) => (-4, row),
                        DomainReason::Clique(j, value) => (-5, 2 * j + usize::from(value)),
                        DomainReason::Conflict(id) => (1, id),
                        DomainReason::Cut(id) => (0, id),
                        _ => (-2, 0),
                    };
                    println!("{label}-reason {kind} {origin}");
                }
            },
        );
    }
}

fn trace_root_implied_bounds(
    prefix: &lp_ip_craft_native::highs_layers::MipRowPrefix,
    integral: &[bool],
    mut options: SweepOptions,
    solution: &SweepSolution,
    cold_pivots: usize,
    mut rounding: RootRounding,
    conflicts: Vec<lp_ip_craft_native::highs_layers::LearnedConflict>,
) -> Option<(Vec<f64>, u64)> {
    use lp_ip_craft_native::highs_layers::initial_fractional_integers;
    let point = &solution.point;
    let domain = prefix.model_domain(integral, options);
    let fractional = initial_fractional_integers(&domain, point, options.primal_tolerance);
    for &(column, value) in &fractional {
        println!("root-fractional {column} {value}");
    }
    let mut probing = MipProbing::for_search(prefix, integral, options);
    print_learned_conflicts(probing.domain_mut(), conflicts, "search");
    println!("root-round-end");
    let cuts = probing.separate_implied_bounds(prefix, &fractional, point, options, |decision| {
        print_probing_decision(prefix, decision, "");
    });
    let mut pool = lp_ip_craft_native::highs_layers::SerialCutPool::new(30, 10_000);
    for mut cut in cuts {
        cut.entries.sort_unstable_by_key(|&(column, _)| column);
        let accepted = pool
            .insert_with_integrality(
                cut.clone(),
                cut.entries
                    .iter()
                    .all(|&(j, a)| probing.domain().columns[j].integral && a.fract() == 0.),
            )
            .is_some();
        print!("root-implied-cut {}", cut.rhs);
        for (column, coefficient) in cut.entries {
            print!(" {column} {coefficient}");
        }
        println!(" {}", u8::from(accepted));
    }
    if probing.domain().changed_columns.is_empty() {
        return None;
    }
    let root = prefix.state.reduced.as_ref().expect("root LP");
    let mut changed = root.clone();
    for &column in &probing.domain().changed_columns {
        let bound = probing.domain().columns[column];
        changed.column_lower[column] = bound.lower;
        changed.column_upper[column] = bound.upper;
        println!(
            "root-lp-warm-bound {column} {} {}",
            bound.lower, bound.upper
        );
    }
    let basis = solution
        .column_basis
        .iter()
        .chain(&solution.row_basis)
        .copied()
        .collect::<Vec<_>>();
    options.dual_tolerance = options.primal_tolerance * 0.1;
    println!("root-lp-call 1");
    match highs_layers_support::warm_lp_observed(root, &changed, options, &basis, print_lp_event) {
        Ok(warm) => {
            let solved = &warm.solution;
            let iterations = warm.iterations;
            let objective = changed.offset
                + changed
                    .cost
                    .iter()
                    .zip(&solved.point)
                    .map(|(c, x)| c * x)
                    .sum::<f64>();
            println!("root-lp-finish 7 {iterations} {objective}");
            for (j, (&value, &status)) in solved.point.iter().zip(&solved.column_basis).enumerate()
            {
                println!("root-lp-point {j} {value} {status}");
            }
            for (i, &status) in solved.row_basis.iter().enumerate() {
                println!("root-lp-row-basis {i} {status}");
            }
            let edges: Vec<_> = probing.domain().active_clique_edges().collect();
            let mut rng = lp_ip_craft_native::highs_layers::HighsRandom::seed(0);
            let query_allowance = 1_000_000 + 100 * changed.matrix.value.len();
            let query_budget = query_allowance + 1000 * cold_pivots;
            trace_clique_budget(&edges, query_budget, &probing);
            let (cuts, clique_queries) =
                lp_ip_craft_native::highs_layers::separate_cliques_with_work(
                    &solved.point,
                    &edges,
                    options.primal_tolerance,
                    query_budget,
                    &mut rng,
                );
            for mut cut in cuts {
                cut.entries.sort_unstable_by_key(|&(j, _)| j);
                let accepted = pool
                    .insert_with_integrality(
                        cut.clone(),
                        cut.entries
                            .iter()
                            .all(|&(j, a)| probing.domain().columns[j].integral && a.fract() == 0.),
                    )
                    .is_some();
                print!("root-clique-cut {} {}", cut.rhs, u8::from(accepted));
                for (j, a) in cut.entries {
                    print!(" {j} {a}");
                }
                println!();
            }
            println!("root-clique-queries {clique_queries}");
            probing.record_clique_search_work(clique_queries);
            println!("root-native-pool-count {}", pool.counts().0);
            let mut attempts = 0;
            let admitted = trace_root_separators(
                (prefix, probing.domain(), &[]),
                &warm,
                &mut pool,
                &mut attempts,
                options,
                cold_pivots + iterations,
                1,
            );
            let density_limit = (0.1 * changed.matrix.columns as f64)
                .max(2. * changed.matrix.value.len() as f64 / changed.matrix.rows as f64);
            register_separator_cuts(&mut probing, admitted, density_limit, options);
            let rounds = std::env::var("LPIP_LAYER_SEPARATOR_ROUNDS")
                .ok()
                .and_then(|value| value.parse::<usize>().ok())
                .unwrap_or(2);
            let mut model = changed;
            let mut relaxation = warm;
            let mut active_rows = Vec::new();
            let mut pivots = cold_pivots + iterations;
            let mut fractional_peak = fractional.len().max(
                lp_ip_craft_native::highs_layers::fractional_integers(
                    probing.domain(),
                    &relaxation.solution.point,
                    options.primal_tolerance,
                    fractional.len(),
                )
                .len(),
            );
            probing.domain_mut().clear_changed_columns();
            for round in 1..=rounds {
                let selected = select_root_cuts(&mut pool, probing.domain(), &relaxation, options);
                probing
                    .domain_mut()
                    .retain_propagated_cuts(|id| pool.cut(id).is_some());
                let Some((cut_model, cut_lp)) =
                    trace_cut_relaxation(&model, &relaxation, &pool, &selected, options, round + 1)
                else {
                    break;
                };
                pivots += cut_lp.iterations;
                active_rows.extend(selected);
                model = cut_model;
                relaxation = cut_lp;
                let point = &relaxation.solution;
                let next_fractional = lp_ip_craft_native::highs_layers::fractional_integers(
                    probing.domain(),
                    &point.point,
                    options.primal_tolerance,
                    fractional_peak,
                );
                if next_fractional.is_empty() {
                    break;
                }
                fractional_peak = fractional_peak.max(next_fractional.len());
                let mut local = probing.domain().clone();
                rounding.trace(&mut local, &point.point, options, "root-next-round");
                let conflicts = local.analyze_conflict(probing.domain());
                print_learned_conflicts(probing.domain_mut(), conflicts, "root-next");
                println!("root-next-round-end");
                if round == 5
                    && let Some(center) = diagnostic_center(root)
                {
                    trace_central_rounding(
                        probing.domain_mut(),
                        &rounding,
                        &solution.point,
                        &center,
                        options,
                    );
                }
                if round == rounds {
                    if std::env::var_os("LPIP_LAYER_RENS_LIVE").is_some() {
                        if let Some((point, work)) = trace_live_rens_prefix(
                            &probing,
                            &rounding,
                            &model,
                            root.matrix.rows,
                            &relaxation,
                            options,
                        ) {
                            return Some((point, pivots as u64 + work));
                        }
                    }
                    break;
                }
                for &(j, value) in &next_fractional {
                    println!("root-next-fractional {j} {value}");
                }
                let cuts = probing.separate_implied_bounds(
                    prefix,
                    &next_fractional,
                    &point.point,
                    options,
                    |decision| {
                        print_probing_decision(prefix, decision, "root-next-");
                    },
                );
                for mut cut in cuts {
                    cut.entries.sort_unstable_by_key(|&(column, _)| column);
                    let accepted = pool
                        .insert_with_integrality(
                            cut.clone(),
                            cut.entries.iter().all(|&(j, a)| {
                                probing.domain().columns[j].integral && a.fract() == 0.
                            }),
                        )
                        .is_some();
                    print!("root-next-implied-cut {}", cut.rhs);
                    for (j, a) in cut.entries {
                        print!(" {j} {a}");
                    }
                    println!(" {}", u8::from(accepted));
                }
                if !probing.domain().changed_columns.is_empty() {
                    println!("root-replay-stop bounds-changed {}", round + 1);
                    break;
                }
                let edges: Vec<_> = probing.domain().active_clique_edges().collect();
                let available =
                    (query_allowance + 1000 * pivots).checked_sub(probing.neighbourhood_queries());
                let (cuts, work) = available.map_or_else(
                    || (Vec::new(), 0),
                    |query_budget| {
                        trace_clique_budget(&edges, query_budget, &probing);
                        lp_ip_craft_native::highs_layers::separate_cliques_with_work(
                            &point.point,
                            &edges,
                            options.primal_tolerance,
                            query_budget,
                            &mut rng,
                        )
                    },
                );
                for mut cut in cuts {
                    cut.entries.sort_unstable_by_key(|&(column, _)| column);
                    let accepted = pool
                        .insert_with_integrality(
                            cut.clone(),
                            cut.entries.iter().all(|&(j, a)| {
                                probing.domain().columns[j].integral && a.fract() == 0.
                            }),
                        )
                        .is_some();
                    print!("root-next-clique-cut {} {}", cut.rhs, u8::from(accepted));
                    for (j, a) in cut.entries {
                        print!(" {j} {a}");
                    }
                    println!();
                }
                probing.record_clique_search_work(work);
                println!("root-clique-queries {work}");
                println!("root-next-pool-count {}", pool.counts().0);
                println!("root-next-separators");
                let admitted = trace_root_separators(
                    (prefix, probing.domain(), &active_rows),
                    &relaxation,
                    &mut pool,
                    &mut attempts,
                    options,
                    pivots,
                    round + 1,
                );
                register_separator_cuts(&mut probing, admitted, density_limit, options);
            }
        }
        Err(failure) => println!("root-lp-failure {failure:?}"),
    }
    None
}

fn trace_live_rens_prefix(
    probing: &MipProbing,
    rounding: &RootRounding,
    model: &HiGhsLp,
    model_rows: usize,
    parent: &highs_layers_support::WarmLp,
    options: SweepOptions,
) -> Option<(Vec<f64>, u64)> {
    let started = Instant::now();
    let mut path = Vec::new();
    let mut learned = Vec::new();
    let domain = probing.domain();
    let mut local = domain.clone();
    let order = rounding
        .order
        .iter()
        .map(|candidate| candidate.column)
        .filter(|&j| local.columns[j].lower != local.columns[j].upper)
        .collect::<Vec<_>>();
    // This is the first call, before RENS has observations of earlier sub-MIPs.
    let mut target = 0.6;
    let basis_status = |solution: &SweepSolution| {
        solution
            .column_basis
            .iter()
            .chain(&solution.row_basis)
            .copied()
            .collect::<Vec<_>>()
    };
    let basis = basis_status(&parent.solution);
    // HiGHS passes the unscaled model and basis statuses to a new LP solver.
    let mut private_lp = model.clone();
    private_lp.consider_scaling(
        lp_ip_craft_native::highs_layers::ScaleStrategy::Equilibration,
        20,
    );
    let mut relaxation = match highs_layers_support::solve_scaled_lp_state(
        private_lp,
        options,
        Some(&basis),
        1.,
        |_| {},
    ) {
        Ok(relaxation) => relaxation,
        Err(reason) => {
            println!("rens-stop {reason:?}");
            return None;
        }
    };
    println!(
        "rens-start 0 {} {} {target}",
        model.matrix.columns, model.matrix.rows
    );
    print!("rens-order");
    for &j in &order {
        print!(" {j}");
    }
    println!();
    let visits = std::env::var("LPIP_LAYER_RENS_VISITS")
        .ok()
        .and_then(|n| n.parse::<usize>().ok())
        .unwrap_or(2);
    let mut recorded = local.changes.len();
    let mut private_model = model.clone();
    let mut work = relaxation.iterations;
    let mut saved_bases = vec![basis_status(&relaxation.solution)];
    let mut checkpoint_index = 0;
    let mut launches = 0;
    let fixing_rate = |local: &ModelDomain| {
        let fixed = order
            .iter()
            .filter(|&&j| local.columns[j].lower == local.columns[j].upper)
            .count();
        fixed as f64 / order.len().max(1) as f64
    };
    for visit in 1..=visits {
        let rate = fixing_rate(&local);
        let depth = 1 + path.len();
        let infeasible = local.conflict.is_some();
        println!("rens-eval {depth} {} {rate} {work}", u8::from(infeasible));
        let mut out = io::stdout().lock();
        write!(out, "rens-domain").unwrap();
        for bounds in &local.columns {
            write!(out, " {} {}", bounds.lower, bounds.upper).unwrap();
        }
        writeln!(out).unwrap();
        ipx_vector(&mut out, "rens-point", &relaxation.solution.point);
        drop(out);
        let mut recovered = None;
        if !infeasible && rate >= target {
            launches += 1;
            if let Some(path) = std::env::var_os("LPIP_LAYER_RENS_INFERENCE_PREFIX") {
                write_child_inferences(path, launches, probing.child_inferences(&local));
            }
            let retained = relaxation
                .solution
                .row_basis
                .iter()
                .enumerate()
                .filter_map(|(i, &status)| (i < model_rows || status != 1).then_some(i))
                .collect::<Vec<_>>();
            private_model.retain_rows(&retained);
            let row_basis = retained
                .iter()
                .map(|&i| relaxation.solution.row_basis[i])
                .collect::<Vec<_>>();
            let child = trace_submip_launch(
                &private_model,
                &local,
                &relaxation.solution.column_basis,
                &row_basis,
                rate,
            );
            let inherited: Vec<_> = probing.inherited_clique_substitutions().collect();
            for &(column, related, scale, constant) in &inherited {
                println!("submip-alias {column} {related} {scale} {constant}");
            }
            println!("submip-alias-end");
            if std::env::var_os("LPIP_LAYER_RENS_CHILD_PRESOLVE").is_none() {
                break;
            }
            let integral = local.columns.iter().map(|b| b.integral).collect::<Vec<_>>();
            let solve_child = std::env::var_os("LPIP_LAYER_RENS_CHILD_SOLVE").is_some();
            stage6_elapsed("rens-through-child-launch", started);
            let child_started = Instant::now();
            let Ok(mut prefix) =
                lp_ip_craft_native::highs_layers::mip_initial_row_prefix_with_order(
                    child.clone(),
                    &integral,
                    options,
                    solve_child,
                )
            else {
                break;
            };
            if prefix.pending_row.is_some() || prefix.scan_columns(&integral, options).is_some() {
                break;
            }
            let (phase, inferences) = if solve_child {
                (
                    ChildPresolve::BeforeProbing,
                    probing.child_inferences(&local),
                )
            } else {
                (ChildPresolve::Fast, ChildInferences::default())
            };
            phase.run(&mut prefix, &integral, options, &inherited, &inferences);
            let Some((row, [lower, upper])) = prefix.empty_row_conflict() else {
                if solve_child {
                    stage6_elapsed("third-child-presolve", child_started);
                    let started = Instant::now();
                    if let Some((point, nodes, iterations)) =
                        solve_child_rows(&child, &integral, &prefix, options, 30)
                    {
                        stage6_elapsed("third-child-solve", started);
                        println!("submip-result 1 feasible {nodes}");
                        return Some((point, work as u64 + iterations));
                    }
                }
                break;
            };
            println!("child-empty-conflict {row} {lower} {upper}");
            println!("submip-result 1 infeasible 0");
            let retry_depth = depth / 2;
            if visit == visits || retry_depth <= 1 {
                break;
            }
            target = rate * 0.5;
            println!("rens-retry {retry_depth} {target}");
            if retained.len() < relaxation.scaled.matrix.rows {
                let basis: Vec<_> = relaxation
                    .solution
                    .column_basis
                    .iter()
                    .copied()
                    .chain(row_basis)
                    .collect();
                let mut scaled = relaxation.scaled;
                scaled.retain_rows(&retained);
                // Deleting rows clears HEkk's solver data. The remaining
                // basis and scaling survive, but the simplex RNG restarts.
                relaxation = match highs_layers_support::solve_scaled_lp_state(
                    scaled,
                    options,
                    Some(&basis),
                    1.,
                    |_| {},
                ) {
                    Ok(relaxation) => relaxation,
                    Err(reason) => {
                        println!("rens-stop cut-row deletion {reason:?}");
                        break;
                    }
                };
            }
            let Some(index) = recover_rens_sibling(
                &mut path,
                &mut local,
                domain,
                &mut learned,
                Some(retry_depth),
            ) else {
                break;
            };
            recovered = Some(index);
            recorded = local.changes.len();
        } else if visit == visits || order.is_empty() {
            break;
        } else if infeasible {
            learned.extend(local.analyze_conflict(domain));
            recovered = recover_rens_sibling(&mut path, &mut local, domain, &mut learned, None);
            recovered?;
            recorded = local.changes.len();
        } else {
            let mut checkpoint = Some(local.search_checkpoint());
            let last_depth = path.len();
            rens_interval_pass(
                &mut local,
                RensInterval {
                    order: &order,
                    point: &relaxation.solution.point,
                    feasibility: options.primal_tolerance,
                    target: (target - rate) / (1. - rate),
                },
                None,
                |change, current| {
                    path.push(RensBranch {
                        domain: checkpoint.take().expect("open parent"),
                        change,
                        earlier_conflicts: learned.len(),
                        basis: checkpoint_index,
                        has_sibling: true,
                    });
                    let side = u8::from(change.side == BoundSide::Upper);
                    let records = &current.changes[recorded..];
                    println!(
                        "rens-interval {} {side} {} {} {}",
                        change.column,
                        change.value,
                        u8::from(current.conflict.is_some()),
                        records.len()
                    );
                    for record in records {
                        let bound = record.change;
                        let side = u8::from(bound.side == BoundSide::Upper);
                        println!("rens-bound {} {side} {}", bound.column, bound.value);
                        if std::env::var_os("LPIP_LAYER_RENS_REASONS").is_some() {
                            println!("rens-bound-reason {:?}", record.reason);
                        }
                    }
                    recorded = current.changes.len();
                    if current.conflict.is_none() {
                        checkpoint = Some(current.search_checkpoint());
                    }
                },
            );
            if path.len() == last_depth {
                break;
            }
            if local.conflict.is_some() {
                continue;
            }
        }
        let lower = local.columns.iter().map(|b| b.lower).collect::<Vec<_>>();
        let upper = local.columns.iter().map(|b| b.upper).collect::<Vec<_>>();
        let current_basis = basis_status(&relaxation.solution);
        recovered = recovered.filter(|&index| saved_bases[index].len() == current_basis.len());
        let restored = recovered.map(|index| saved_bases[index].as_slice());
        print!("rens-lp-basis");
        for &status in restored.unwrap_or(&current_basis) {
            print!(" {status}");
        }
        println!();
        match highs_layers_support::reoptimize_bounds(
            &mut relaxation,
            &lower,
            &upper,
            restored,
            print_lp_event,
        ) {
            Ok(()) => {
                work += relaxation.iterations;
                // Recovering a sibling marks its checkpoint as stored.
                // The next evaluation keeps that snapshot until another
                // batch changes the LP bounds.
                checkpoint_index = recovered.unwrap_or_else(|| {
                    let index = saved_bases.len();
                    saved_bases.push(basis_status(&relaxation.solution));
                    index
                });
            }
            Err(reason) => {
                println!("rens-stop {reason:?}");
                break;
            }
        }
    }
    None
}

fn trace_submip_launch(
    model: &HiGhsLp,
    domain: &ModelDomain,
    column_basis: &[u8],
    row_basis: &[u8],
    fixing_rate: f64,
) -> HiGhsLp {
    // The first serial RENS call runs before any top-level tree nodes.
    println!(
        "submip-launch 1 {} {} {fixing_rate} 500 200 12 inf",
        model.matrix.columns, model.matrix.rows
    );
    for (j, (&bounds, &status)) in domain.columns.iter().zip(column_basis).enumerate() {
        println!(
            "submip-col {j} {} {} {} {} {status}",
            bounds.lower,
            bounds.upper,
            model.cost[j],
            u8::from(bounds.integral),
        );
    }
    for (i, &status) in row_basis.iter().enumerate() {
        println!(
            "submip-row {i} {} {} {}",
            model.row_lower[i], model.row_upper[i], status
        );
    }
    let a = &model.matrix;
    for j in 0..a.columns {
        for k in a.start[j]..a.start[j + 1] {
            println!("submip-entry {j} {} {}", a.index[k], a.value[k]);
        }
    }
    println!("submip-launch-end");
    HiGhsLp::new(
        model.matrix.clone(),
        Sense::Minimize,
        0.,
        model.cost.clone(),
        [
            domain.columns.iter().map(|bound| bound.lower).collect(),
            domain.columns.iter().map(|bound| bound.upper).collect(),
        ],
        [model.row_lower.clone(), model.row_upper.clone()],
    )
}

fn trace_ipx_prefix(lp: &HiGhsLp) {
    use lp_ip_craft_native::highs_layers::IpxModel;
    let model = IpxModel::primal(lp).expect("primal IPX model");
    let file = std::env::var_os("LPIP_LAYER_IPX_STATE").expect("IPX state trace path");
    let file = std::fs::File::create(file).expect("create IPX state trace");
    let mut out = BufWriter::new(file);
    let a = &model.matrix;
    let mut last = 0;
    let result = model.diagonal_prefix(200, |iteration, work, point| {
        last = iteration;
        let (primal, dual, mu) = point.metrics(&model);
        writeln!(
            out,
            "iterate {iteration} {} {} 0 {work} {primal} {dual} {mu}",
            model.structural_columns, a.rows
        )
        .unwrap();
        if iteration == 0 {
            writeln!(out, "matrix {}", a.value.len()).unwrap();
            for j in 0..a.columns {
                write!(out, "column {j}").unwrap();
                for k in a.start[j]..a.start[j + 1] {
                    write!(out, " {} {}", a.index[k], a.value[k]).unwrap();
                }
                writeln!(out).unwrap();
            }
            for (key, values) in [
                ("b", &model.rhs),
                ("lb", &model.lower),
                ("ub", &model.upper),
            ] {
                ipx_vector(&mut out, key, values);
            }
        }
        for (key, values) in [
            ("x", &point.x),
            ("xl", &point.xl),
            ("xu", &point.xu),
            ("y", &point.y),
            ("zl", &point.zl),
            ("zu", &point.zu),
        ] {
            ipx_vector(&mut out, key, values);
        }
    });
    match result {
        Ok((point, reason)) => {
            writeln!(out, "phase diagonal {last} {reason:?}").unwrap();
            if let Ok(guess) = model.crash_candidates(&point) {
                write!(out, "crash-guess").unwrap();
                for &column in &guess {
                    write!(out, " {column}").unwrap();
                }
                writeln!(out).unwrap();
                match model.crash_fixed_exchanges(&point, guess) {
                    Ok(basis) => {
                        write!(out, "crash-final").unwrap();
                        for &column in &basis {
                            write!(out, " {column}").unwrap();
                        }
                        writeln!(out).unwrap();
                        match model.first_maxvolume_basis(&point, basis.clone()) {
                            Ok(basis) => {
                                write!(out, "basis-first").unwrap();
                                for column in basis {
                                    write!(out, " {column}").unwrap();
                                }
                                writeln!(out).unwrap();
                            }
                            Err(reason) => writeln!(out, "basis-stop {reason:?}").unwrap(),
                        }
                        let result =
                            model.basis_prefix(point, basis, 200 - last, |progress, point, _| {
                                writeln!(
                                    out,
                                    "basis-iterate {} {} {} {}",
                                    last + progress.iterations,
                                    progress.work,
                                    progress.changes,
                                    progress.dual_dropped
                                )
                                .unwrap();
                                for (key, values) in [
                                    ("x", &point.x),
                                    ("xl", &point.xl),
                                    ("xu", &point.xu),
                                    ("y", &point.y),
                                    ("zl", &point.zl),
                                    ("zu", &point.zu),
                                ] {
                                    ipx_vector(&mut out, key, values);
                                }
                            });
                        match result {
                            Ok((point, progress)) => {
                                writeln!(
                                    out,
                                    "basis-live-finish {} {} {}",
                                    last + progress.iterations,
                                    u8::from(progress.finished),
                                    u8::from(progress.centered)
                                )
                                .unwrap();
                                ipx_vector(&mut out, "center", &model.unscale_point(&point.x));
                            }
                            Err(reason) => writeln!(out, "basis-live-stop {reason:?}").unwrap(),
                        }
                    }
                    Err(reason) => writeln!(out, "crash-stop {reason:?}").unwrap(),
                }
            }
        }
        Err(reason) => writeln!(out, "phase failed {last} {reason:?}").unwrap(),
    }
}

fn ipx_vector(out: &mut impl Write, key: &str, values: &[f64]) {
    write!(out, "{key}").unwrap();
    for value in values {
        write!(out, " {value}").unwrap();
    }
    writeln!(out).unwrap();
}

fn read_center_lp(mut tokens: SplitWhitespace<'_>) -> HiGhsLp {
    use lp_ip_craft_native::highs_layers::{Orientation, SparseMatrix};
    let columns: usize = read(&mut tokens);
    let rows: usize = read(&mut tokens);
    let mut bounds = |count| {
        (0..count)
            .map(|_| (read::<f64>(&mut tokens), read::<f64>(&mut tokens)))
            .unzip()
    };
    let (col_lower, col_upper) = bounds(columns);
    let (row_lower, row_upper) = bounds(rows);
    let mut matrix = SparseMatrix {
        columns,
        rows,
        orientation: Orientation::Columnwise,
        start: vec![0],
        index: Vec::new(),
        value: Vec::new(),
    };
    for _ in 0..columns {
        let count: usize = read(&mut tokens);
        for _ in 0..count {
            matrix.index.push(read::<usize>(&mut tokens));
            matrix.value.push(read::<f64>(&mut tokens));
        }
        matrix.start.push(matrix.index.len());
    }
    HiGhsLp::new(
        matrix,
        Sense::Minimize,
        0.,
        vec![0.; columns],
        [col_lower, col_upper],
        [row_lower, row_upper],
    )
}

fn diagnostic_center(lp: &HiGhsLp) -> Option<Vec<f64>> {
    if std::env::var_os("LPIP_LAYER_CENTRE_NATIVE").is_some() {
        use lp_ip_craft_native::highs_layers::IpxModel;
        return match IpxModel::primal(lp).and_then(|model| model.analytic_center()) {
            Ok(center) => {
                println!(
                    "root-center-native {} {}",
                    center.iterations,
                    u8::from(center.centered)
                );
                Some(center.point)
            }
            Err(error) => {
                eprintln!("native IPX center stopped: {error:?}");
                None
            }
        };
    }
    let data = if let Some(path) = std::env::var_os("LPIP_LAYER_CENTRE_REPLAY") {
        std::fs::read(path).expect("analytic center tape")
    } else if let Some(path) = std::env::var_os("LPIP_LAYER_CENTRE_ORACLE") {
        use lp_ip_craft_native::highs_layers::Orientation;
        use std::process::{Command, Stdio};
        let mut matrix = lp.matrix.clone();
        matrix.set_orientation(Orientation::Columnwise);
        let mut child = Command::new(path)
            .arg("center")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .expect("center oracle");
        {
            let mut tape = BufWriter::new(child.stdin.take().expect("center oracle stdin"));
            writeln!(tape, "{} {}", matrix.columns, matrix.rows).unwrap();
            for (&lower, &upper) in lp
                .column_lower
                .iter()
                .zip(&lp.column_upper)
                .chain(lp.row_lower.iter().zip(&lp.row_upper))
            {
                writeln!(tape, "{lower} {upper}").unwrap();
            }
            for col in 0..matrix.columns {
                let entries = matrix.start[col]..matrix.start[col + 1];
                write!(tape, "{}", entries.len()).unwrap();
                for k in entries {
                    write!(tape, " {} {}", matrix.index[k], matrix.value[k]).unwrap();
                }
                writeln!(tape).unwrap();
            }
            tape.flush().expect("write center input");
        }
        let output = child.wait_with_output().expect("center oracle output");
        assert!(
            output.status.success(),
            "center oracle failed: {}",
            output.status
        );
        output.stdout
    } else {
        return None;
    };
    Some(
        std::str::from_utf8(&data)
            .expect("center values")
            .split_whitespace()
            .map(|value| value.parse().expect("center value"))
            .collect(),
    )
}

fn ipx_kkt_replay(tape: &str) {
    use lp_ip_craft_native::highs_layers::IpxModel;
    let (lp, solves) = tape.split_once("\nkkt\n").expect("IPX basis tape");
    let model = IpxModel::primal(&read_center_lp(lp.split_whitespace())).expect("primal IPX model");
    let mut tokens = solves.split_whitespace();
    let mut output = BufWriter::new(io::stdout().lock());
    while let Some(label) = tokens.next() {
        let tolerance = read::<f64>(&mut tokens);
        let basic = (0..model.matrix.rows)
            .map(|_| read::<usize>(&mut tokens))
            .collect();
        let scale = (0..model.matrix.columns)
            .map(|_| read::<f64>(&mut tokens))
            .collect::<Vec<_>>();
        let first = (0..model.matrix.columns)
            .map(|_| read::<f64>(&mut tokens))
            .collect::<Vec<_>>();
        let second = (0..model.matrix.rows)
            .map(|_| read::<f64>(&mut tokens))
            .collect::<Vec<_>>();
        match model.solve_basis_kkt(basic, &scale, &first, &second, tolerance) {
            Ok(result) => {
                writeln!(output, "solve {label} {}", result.iterations).unwrap();
                ipx_vector(&mut output, "x", &result.x);
                ipx_vector(&mut output, "y", &result.y);
            }
            Err(reason) => writeln!(output, "solve {label} {reason:?}").unwrap(),
        }
    }
}

fn trace_central_rounding(
    domain: &mut ModelDomain,
    rounding: &RootRounding,
    point: &[f64],
    center: &[f64],
    options: SweepOptions,
) {
    use lp_ip_craft_native::highs_layers::{central_rounding, fix_rounding_column};
    assert!(domain.columns.iter().all(|bounds| bounds.integral));
    println!("root-central-rounding {}", center.len());
    print!("root-central-point");
    for &x in center {
        print!(" {x}");
    }
    println!();
    central_rounding(
        point,
        center,
        &rounding.order,
        options.primal_tolerance,
        |alpha, trial| {
            println!("root-central-alpha {alpha}");
            let mut local = domain.clone();
            for candidate in &rounding.order {
                let j = candidate.column;
                fix_rounding_column(&mut local, j, trial[j]);
                if local.conflict.is_some() {
                    let conflicts = local.analyze_conflict(domain);
                    print_learned_conflicts(domain, conflicts, "search");
                    return false;
                }
            }
            true
        },
    );
    println!("root-central-end");
}

fn print_learned_conflicts(
    domain: &mut ModelDomain,
    conflicts: Vec<lp_ip_craft_native::highs_layers::LearnedConflict>,
    label: &str,
) {
    for conflict in conflicts {
        let id = domain.add_conflict(conflict.literals.clone());
        if conflict.reconvergence {
            print!("{label}-reconvergence {id} {}", conflict.literals.len());
        } else {
            print!("{label}-conflict {}", conflict.literals.len());
        }
        for change in conflict.literals {
            print!(
                " {} {} {}",
                change.column,
                u8::from(change.side == BoundSide::Upper),
                change.value
            );
        }
        println!();
    }
}

fn trace_clique_budget(edges: &[(usize, usize)], budget: usize, probing: &MipProbing) {
    println!(
        "root-clique-budget {budget} {}",
        probing.neighbourhood_queries()
    );
    if std::env::var_os("LPIP_LAYER_CLIQUE_GRAPH").is_some() {
        for &(a, b) in edges {
            println!("root-clique-edge {a} {b}");
        }
    }
}

fn select_root_cuts(
    pool: &mut lp_ip_craft_native::highs_layers::SerialCutPool,
    domain: &ModelDomain,
    relaxation: &highs_layers_support::WarmLp,
    options: SweepOptions,
) -> Vec<usize> {
    let selected = pool.separate(
        &relaxation.solution.point,
        &domain.columns,
        options.primal_tolerance,
    );
    println!("root-cuts-selected {}", selected.len());
    for &id in &selected {
        let cut = pool.cut(id).expect("selected pool row");
        print!("root-cut-selected {id} {}", cut.rhs);
        for &(j, a) in &cut.entries {
            print!(" {j} {a}");
        }
        println!();
    }
    selected
}

fn register_separator_cuts(
    probing: &mut MipProbing,
    cuts: Vec<(usize, lp_ip_craft_native::highs_layers::LayerCut)>,
    density_limit: f64,
    options: SweepOptions,
) {
    for (id, cut) in cuts {
        probing.extract_cut_cliques(&cut, options.primal_tolerance);
        if (cut.entries.len() as f64) < density_limit {
            probing.domain_mut().admit_propagated_cut(id, cut);
        }
    }
    probing.domain_mut().propagate();
}

fn trace_root_separators(
    input: (
        &lp_ip_craft_native::highs_layers::MipRowPrefix,
        &ModelDomain,
        &[usize],
    ),
    warm: &highs_layers_support::WarmLp,
    pool: &mut lp_ip_craft_native::highs_layers::SerialCutPool,
    attempts: &mut usize,
    options: SweepOptions,
    pivots: usize,
    round: usize,
) -> Vec<(usize, lp_ip_craft_native::highs_layers::LayerCut)> {
    let (prefix, domain, active_rows) = input;
    let model = SeparationModel::new(domain, pool, active_rows, options.small_matrix_value);
    let solved = &warm.solution;
    let converter = lp_ip_craft_native::highs_layers::TableauTransform::new(
        prefix,
        &model,
        &warm.scaled,
        &warm.engine,
        &solved.reduced_cost,
        options,
    );
    let num_rows = warm.scaled.matrix.rows;
    for row in num_rows - active_rows.len()..num_rows {
        let bounds = converter.slack_bounds(row);
        println!(
            "root-cut-row {row} {} {} {}",
            u8::from(bounds.integral),
            bounds.lower,
            bounds.upper
        );
    }
    let mut selected_count = 0;
    let mut admitted = Vec::new();
    let rows = lp_ip_craft_native::highs_layers::rank_tableau_rows(
        &model,
        &warm.scaled,
        &warm.engine,
        *attempts,
        (5000 + round * 50 + pivots / 10).saturating_sub(*attempts),
        options,
        |candidate| {
            selected_count += 1;
            println!(
                "root-tableau-selected {} {} {}",
                candidate.basis_position, candidate.basic_variable, candidate.fractionality
            );
        },
    );
    *attempts += selected_count;
    for row in &rows {
        println!(
            "root-tableau-ranked {} {} {} {}",
            row.candidate.basis_position,
            row.candidate.basic_variable,
            row.score,
            row.weights.len()
        );
    }
    let mut cover_rng =
        lp_ip_craft_native::highs_layers::HighsRandom::seed((pivots + pool.counts().0) as u32);
    let initial_cuts = pool.counts().0;
    let mut best_score = 0.;
    for row in rows {
        let added = pool.counts().0 - initial_cuts;
        let score_factor = if added >= 50 { 0.01 } else { 0.0025 };
        if added >= 1000 || row.score < score_factor * best_score {
            break;
        }
        let entries = lp_ip_craft_native::highs_layers::aggregate_tableau_row(
            &model,
            &row.weights,
            options.small_matrix_value,
        );
        print!("root-tableau-aggregate {}", row.candidate.basis_position);
        for &(j, a) in &entries {
            print!(" {j} {a}");
        }
        println!();
        let ncols = domain.columns.len();
        if entries.len().saturating_sub(row.weights.len()) * 10 > 10_000 + ncols {
            continue;
        }
        if entries.len() > row.weights.len() {
            let mut minimum = f64::INFINITY;
            let mut maximum: f64 = 0.;
            for &(_, a) in entries.iter().filter(|&&(j, _)| j < ncols) {
                minimum = minimum.min(a.abs());
                maximum = maximum.max(a.abs());
            }
            if maximum / minimum > 1e6 {
                continue;
            }
        }
        let basis_position = row.candidate.basis_position;
        for sign in [1_i32, -1] {
            let Ok(transformed) =
                converter
                    .transform(&entries, f64::from(sign))
                    .inspect_err(|reason| {
                        println!("root-tableau-transform-stop {basis_position} {sign} {reason:?}")
                    })
            else {
                continue;
            };
            print!(
                "root-tableau-transformed {basis_position} {sign} {} {}",
                transformed.rhs,
                u8::from(transformed.integers_positive)
            );
            for term in &transformed.terms {
                print!(
                    " {} {} {} {}",
                    term.index, term.coefficient, term.upper, term.point
                );
            }
            println!();
            let Ok(preprocessed) = converter.preprocess(transformed).inspect_err(|reason| {
                println!("root-tableau-preprocess-stop {basis_position} {sign} {reason:?}")
            }) else {
                continue;
            };
            print!(
                "root-tableau-preprocessed {basis_position} {sign} {} {} {} {}",
                preprocessed.rhs,
                u8::from(preprocessed.unbounded_integers),
                u8::from(preprocessed.general_integers),
                u8::from(preprocessed.continuous)
            );
            for term in &preprocessed.terms {
                print!(
                    " {} {} {} {}",
                    term.index, term.coefficient, term.upper, term.point
                );
            }
            println!();
            if let Some(cut) = lp_ip_craft_native::highs_layers::select_tableau_cut(
                &preprocessed,
                &mut cover_rng,
                options.primal_tolerance,
                options.small_matrix_value,
            ) {
                print!("root-tableau-lifted {basis_position} {sign} {}", cut.rhs);
                for term in &cut.terms {
                    print!(" {} {}", term.index, term.coefficient);
                }
                println!();
                if let Some((mut cut, integral)) = converter.restore_cut(&model, cut, &solved.point)
                {
                    cut.entries.sort_unstable_by_key(|&(j, _)| j);
                    if let Some(id) = pool.insert_with_integrality(cut.clone(), integral) {
                        print!("root-tableau-cut {basis_position} {sign} {}", cut.rhs);
                        for &(j, a) in &cut.entries {
                            print!(" {j} {a}");
                        }
                        println!();
                        admitted.push((id, cut));
                    }
                }
            }
        }
        if best_score == 0. && pool.counts().0 > initial_cuts {
            best_score = row.score;
        }
    }
    println!("root-tableau-pool-count {}", pool.counts().0);
    trace_root_single_row_paths(
        &model,
        warm,
        &converter,
        pool,
        options,
        pivots,
        &mut admitted,
    );
    use lp_ip_craft_native::highs_layers::{HighsRandom, ModkEvent, separate_modk};
    let mut modk_rng = HighsRandom::seed((pivots + pool.counts().0) as u32);
    separate_modk(
        &model,
        (&warm.scaled, &warm.engine, &solved.point),
        &converter,
        pool,
        &mut modk_rng,
        options,
        |event| {
            match event {
                ModkEvent::Equation(row, scale, entries) => {
                    print!("root-modk-equation {row} {scale}");
                    for &(j, a) in entries {
                        print!(" {j} {a}");
                    }
                }
                ModkEvent::Weights(k, weights) => {
                    print!("root-modk-weight {k}");
                    for &(j, w) in weights {
                        print!(" {j} {w}");
                    }
                }
                ModkEvent::Cut(k, sign, id, cut) => {
                    print!("root-modk-cut {k} {sign} {}", cut.rhs);
                    for &(j, a) in &cut.entries {
                        print!(" {j} {a}");
                    }
                    admitted.push((id, cut.clone()));
                }
            }
            println!();
        },
    );
    println!("root-modk-pool-count {}", pool.counts().0);
    admitted
}

fn trace_cut_relaxation(
    root: &lp_ip_craft_native::highs_layers::HiGhsLp,
    parent: &highs_layers_support::WarmLp,
    pool: &lp_ip_craft_native::highs_layers::SerialCutPool,
    selected: &[usize],
    options: SweepOptions,
    call: usize,
) -> Option<(HiGhsLp, highs_layers_support::WarmLp)> {
    if selected.is_empty() {
        return None;
    }
    let mut model = root.clone();
    let (n, m) = (root.matrix.columns, root.matrix.rows);
    let mut new_columns = vec![Vec::new(); n];
    for (row, &id) in selected.iter().enumerate() {
        let cut = pool.cut(id).expect("selected pool row");
        model.row_lower.push(f64::NEG_INFINITY);
        model.row_upper.push(cut.rhs);
        for &(j, a) in &cut.entries {
            new_columns[j].push((m + row, a));
        }
    }
    model.matrix.rows += selected.len();
    model.matrix.start.clear();
    model.matrix.index.clear();
    model.matrix.value.clear();
    model.matrix.start.push(0);
    for (column, new_entries) in new_columns.into_iter().enumerate() {
        let range = root.matrix.start[column]..root.matrix.start[column + 1];
        model
            .matrix
            .index
            .extend_from_slice(&root.matrix.index[range.clone()]);
        model
            .matrix
            .value
            .extend_from_slice(&root.matrix.value[range]);
        for (row, coefficient) in new_entries {
            model.matrix.index.push(row);
            model.matrix.value.push(coefficient);
        }
        model.matrix.start.push(model.matrix.index.len());
    }
    let mut basis = parent.solution.column_basis.clone();
    basis.extend_from_slice(&parent.solution.row_basis);
    basis.resize(n + model.matrix.rows, 1);
    println!("root-lp-call {call}");
    print_root_lp_input(&model, options, true);
    let mut scaled = model.clone();
    scaled.scale_appended_rows(&parent.scaled, 20);
    let result = highs_layers_support::solve_scaled_lp_state(
        scaled,
        options,
        Some(&basis),
        1.,
        print_lp_event,
    );
    match result {
        Ok(warm) => {
            let solution = &warm.solution;
            let iterations = warm.iterations;
            let objective = model.offset
                + model
                    .cost
                    .iter()
                    .zip(&solution.point)
                    .map(|(c, x)| c * x)
                    .sum::<f64>();
            println!("root-lp-finish 7 {iterations} {objective}");
            for (j, (&value, &status)) in solution
                .point
                .iter()
                .zip(&solution.column_basis)
                .enumerate()
            {
                println!("root-lp-point {j} {value} {status}");
            }
            for (i, &status) in solution.row_basis.iter().enumerate() {
                println!("root-lp-row-basis {i} {status}");
            }
            Some((model, warm))
        }
        Err(failure) => {
            println!("root-lp-failure {failure:?}");
            None
        }
    }
}

fn trace_root_single_row_paths(
    model: &SeparationModel<'_>,
    warm: &highs_layers_support::WarmLp,
    converter: &lp_ip_craft_native::highs_layers::TableauTransform,
    pool: &mut lp_ip_craft_native::highs_layers::SerialCutPool,
    options: SweepOptions,
    pivots: usize,
    admitted: &mut Vec<(usize, lp_ip_craft_native::highs_layers::LayerCut)>,
) {
    use lp_ip_craft_native::highs_layers::{
        HighsRandom, aggregate_tableau_row, select_tableau_cut, single_row_paths,
    };
    let mut rng = HighsRandom::seed((pivots + pool.counts().0) as u32);
    for (i, scale) in single_row_paths(
        model,
        &warm.scaled,
        &warm.engine,
        &warm.solution.prices,
        options,
    ) {
        let entries = aggregate_tableau_row(model, &[(i, scale)], options.small_matrix_value);
        print!("root-path-aggregate {i} {scale} 1");
        for &(j, a) in &entries {
            print!(" {j} {a}");
        }
        println!();
        for sign in [1_i32, -1] {
            let Ok(base) = converter.transform(&entries, f64::from(sign)) else {
                continue;
            };
            print!(
                "root-path-transformed {i} {sign} {} {}",
                base.rhs,
                u8::from(base.integers_positive),
            );
            print_tableau_terms(&base);
            let Ok(base) = converter.preprocess(base) else {
                continue;
            };
            print!(
                "root-path-preprocessed {i} {sign} {} {} {} {}",
                base.rhs,
                u8::from(base.unbounded_integers),
                u8::from(base.general_integers),
                u8::from(base.continuous),
            );
            print_tableau_terms(&base);
            let Some(cut) = select_tableau_cut(
                &base,
                &mut rng,
                options.primal_tolerance,
                options.small_matrix_value,
            ) else {
                continue;
            };
            print!("root-path-lifted {i} {sign} {}", cut.rhs);
            for term in &cut.terms {
                print!(" {} {}", term.index, term.coefficient);
            }
            println!();
            let Some((mut cut, integral)) = converter.restore_cut(model, cut, &warm.solution.point)
            else {
                continue;
            };
            cut.entries.sort_unstable_by_key(|&(j, _)| j);
            if let Some(id) = pool.insert_with_integrality(cut.clone(), integral) {
                print!("root-path-cut {i} {sign} {}", cut.rhs);
                for &(j, a) in &cut.entries {
                    print!(" {j} {a}");
                }
                println!();
                admitted.push((id, cut));
            }
        }
    }
    println!("root-path-pool-count {}", pool.counts().0);
}

fn print_tableau_terms(row: &lp_ip_craft_native::highs_layers::TableauInequality) {
    for term in &row.terms {
        print!(
            " {} {} {} {}",
            term.index, term.coefficient, term.upper, term.point
        );
    }
    println!();
}

fn print_lp_event(event: highs_layers_support::LpEvent<'_>) {
    match event {
        highs_layers_support::LpEvent::Rebuild(iteration, reason) => {
            println!("root-lp-rebuild {iteration} 2 {reason}");
        }
        highs_layers_support::LpEvent::Pivot(iteration, pivot) => {
            println!(
                "root-lp-pivot {iteration} {} {} {} {} {} {} {}",
                pivot.row,
                pivot.leaving,
                pivot.ratio.entering,
                pivot.delta,
                pivot.weight,
                pivot.ratio.alpha,
                pivot.ratio.theta
            );
            for &(column, change) in &pivot.ratio.flips {
                println!("root-lp-flip {iteration} {column} {change}");
            }
        }
    }
}

fn print_probing_decision(
    prefix: &lp_ip_craft_native::highs_layers::MipRowPrefix,
    decision: &lp_ip_craft_native::highs_layers::MipProbingDecision,
    trace_prefix: &str,
) {
    for branch in &decision.sides {
        println!(
            "{trace_prefix}native-side {} {} {} {} {}",
            decision.column,
            u8::from(branch.value),
            u8::from(branch.infeasible),
            branch.records.len(),
            branch.safe_end.map_or(-1, |end| end as i64)
        );
        for record in &branch.records {
            let model = &prefix.state;
            let bound = record.change;
            let (reason, source) = match record.reason {
                DomainReason::Row(row, BoundSide::Upper) => (-3, model.rows[row] as i64),
                DomainReason::Row(row, BoundSide::Lower) => (-4, model.rows[row] as i64),
                DomainReason::Clique(column, value) => {
                    (-5, (2 * model.columns[column] + usize::from(value)) as i64)
                }
                DomainReason::Conflict(_) => (1, -1),
                DomainReason::Cut(_) => (0, -1),
                _ => (-2, -1),
            };
            println!(
                "{trace_prefix}probe-bound {} {} {} {} {} {}",
                decision.column,
                u8::from(branch.value),
                model.columns[bound.column],
                bound.value,
                u8::from(bound.side == BoundSide::Upper),
                reason
            );
            println!("{trace_prefix}probe-reason {source}");
        }
    }
    for change in &decision.global_changes {
        println!(
            "{trace_prefix}native-global {} {} {} {}",
            decision.column,
            prefix.state.columns[change.column],
            change.value,
            u8::from(change.side == BoundSide::Upper)
        );
    }
}

fn write_presolve_state(
    state: &lp_ip_craft_native::highs_layers::SweepResult,
    integral: &[bool],
    mut out: impl Write,
) -> io::Result<()> {
    let lp = state.reduced.as_ref().expect("admitted MIP");
    let matrix = &lp.matrix;
    writeln!(
        out,
        "model {} {} {} {}",
        matrix.columns,
        matrix.rows,
        matrix.value.len(),
        lp.offset
    )?;
    for (j, &column) in state.columns.iter().enumerate() {
        writeln!(
            out,
            "col {column} {} {} {} {}",
            lp.column_lower[j],
            lp.column_upper[j],
            lp.cost[j],
            u8::from(integral[column])
        )?;
    }
    for (i, &row) in state.rows.iter().enumerate() {
        writeln!(out, "row {row} {} {}", lp.row_lower[i], lp.row_upper[i])?;
    }
    for (j, &column) in state.columns.iter().enumerate() {
        for p in matrix.start[j]..matrix.start[j + 1] {
            writeln!(
                out,
                "entry {column} {} {}",
                state.rows[matrix.index[p]], matrix.value[p]
            )?;
        }
    }
    out.flush()
}

// This mode locates the boundary in the existing native driver while the
// opt-in components are still being composed.
fn solve_native_mip(
    model: &Model,
    presolve: bool,
    node_limit: u64,
    portfolio: Option<u64>,
) -> SolveResult {
    let settings = portfolio.map_or_else(NativeOptions::default, |seed| NativeOptions {
        stage6_primal_portfolio: true,
        stage6_endpoint_learning: true,
        local_mip_effort: 30_000_000,
        local_mip_seed: seed,
        ..NativeOptions::foundation()
    });
    let settings = NativeOptions {
        decompose: false,
        presolve,
        node_limit: Some(node_limit),
        time_limit_seconds: Some(45.),
        mip_diagnostics: true,
        ..settings
    };
    NativeSolver::new(settings)
        .solve(
            model,
            &Options {
                tolerances: Tolerances {
                    feasibility: 1e-6,
                    integrality: 1e-6,
                },
                threads: 1,
            },
            None,
            &CancellationToken::default(),
        )
        .unwrap()
}

fn legacy_mip(model: &Model, presolve: bool, node_limit: u64, portfolio: Option<u64>) {
    let solve = solve_native_mip(model, presolve, node_limit, portfolio);
    for (key, name) in [
        ("presolve_removed_columns", "removed_columns"),
        ("presolve_removed_rows", "removed_rows"),
        ("cold_lp_solves", "cold_lp_solves"),
    ] {
        if let Some((_, value)) = solve
            .backend
            .effective_options
            .iter()
            .find(|(k, _)| k == key)
        {
            println!("{name} {value}");
        }
    }
    if let Some(point) = solve.candidate {
        print!("point");
        for value in point {
            print!(" {value}");
        }
        println!();
    }
    println!(
        "finish {:?} {} {} {:?} {:?}",
        solve.status,
        solve.nodes,
        solve.iterations,
        solve.evaluation.map(|eval| eval.objective),
        solve.best_bound
    );
}

fn stage6_core_model(lp: &HiGhsLp, kinds: impl Iterator<Item = bool>) -> Model {
    let mut matrix = lp.matrix.clone();
    matrix.set_orientation(Orientation::Rowwise);
    let kinds = kinds
        .map(|integral| {
            if integral {
                VariableKind::Integer
            } else {
                VariableKind::Continuous
            }
        })
        .collect();
    Model::new(ModelData {
        sense: lp.sense,
        objective: lp.cost.clone(),
        objective_offset: lp.offset,
        variables: Bounds::new(lp.column_lower.clone(), lp.column_upper.clone()),
        kinds,
        matrix: CsrMatrix::new(
            matrix.rows,
            matrix.columns,
            matrix.start,
            matrix.index,
            matrix.value,
        ),
        rows: Bounds::new(lp.row_lower.clone(), lp.row_upper.clone()),
    })
    .expect("active child MIP")
}

fn solve_child_rows(
    original: &HiGhsLp,
    integral: &[bool],
    prefix: &MipRowPrefix,
    options: SweepOptions,
    node_limit: u64,
) -> Option<(Vec<f64>, u64, u64)> {
    let lp = prefix.state.reduced.as_ref()?;
    let model = stage6_core_model(lp, prefix.state.columns.iter().map(|&j| integral[j]));
    let solve = solve_native_mip(&model, true, node_limit, Some(0));
    println!(
        "child-tree-finish {:?} {} {}",
        solve.status, solve.nodes, solve.iterations
    );
    let point = solve.candidate?;
    let restored = restore_mip_point(prefix, original, point, options);
    let model = stage6_core_model(original, integral.iter().copied());
    let checked = evaluate(
        &model,
        &restored,
        &Tolerances {
            feasibility: options.primal_tolerance,
            integrality: options.primal_tolerance,
        },
    )
    .ok()?;
    println!(
        "child-tree-check {} {} {}",
        checked.objective, checked.primal_violation, checked.integrality_violation
    );
    checked
        .feasible_candidate
        .then_some((restored, solve.nodes, solve.iterations))
}

fn restore_mip_point(
    prefix: &MipRowPrefix,
    original: &HiGhsLp,
    point: Vec<f64>,
    options: SweepOptions,
) -> Vec<f64> {
    let lp = prefix.state.reduced.as_ref().expect("active MIP");
    prefix
        .state
        .restore(
            original,
            SweepSolution {
                point,
                reduced_cost: vec![0.; lp.matrix.columns],
                prices: vec![0.; lp.matrix.rows],
                column_basis: vec![0; lp.matrix.columns],
                row_basis: vec![1; lp.matrix.rows],
            },
            options,
        )
        .point
}

fn report_original_mip(
    lp: &HiGhsLp,
    integral: &[bool],
    point: &[f64],
    options: SweepOptions,
    work: u64,
) {
    let model = stage6_core_model(lp, integral.iter().copied());
    let Ok(result) = evaluate(
        &model,
        point,
        &Tolerances {
            feasibility: options.primal_tolerance,
            integrality: options.primal_tolerance,
        },
    ) else {
        return;
    };
    println!(
        "original-mip-check {} {} {}",
        result.objective, result.primal_violation, result.integrality_violation
    );
    if result.feasible_candidate {
        ipx_vector(&mut io::stdout().lock(), "point", point);
        // A constant objective is itself a global bound.
        if lp.cost.iter().all(|&cost| cost == 0.) {
            println!("finish 7 1 {work} {} {}", result.objective, lp.offset);
        }
    }
}

fn main() {
    let mut text = String::new();
    io::stdin().read_to_string(&mut text).unwrap();
    let mut args = std::env::args().skip(1);
    match args.next().as_deref() {
        Some("queue") => queue_replay(text.split_whitespace()),
        Some("score") => score_replay(text.split_whitespace()),
        Some("cutoff") => cutoff_replay(text.split_whitespace()),
        Some("branch") => branch_replay(text.split_whitespace()),
        Some("bounds") => bounds_replay(text.split_whitespace()),
        Some("ipx-prefix") => trace_ipx_prefix(&read_center_lp(text.split_whitespace())),
        Some("ipx-kkt") => ipx_kkt_replay(&text),
        Some("rens") => rens_replay(
            text.split_whitespace(),
            args.next().as_deref() == Some("learn"),
        ),
        Some("mip-presolve-prefix") => {
            let model = read_model(text.split_whitespace());
            let integral = model
                .kinds()
                .iter()
                .map(|kind| kind.is_integral())
                .collect();
            presolve_prefix(HiGhsLp::from(&model), integral, args.next().as_deref(), &[])
        }
        Some("mip-presolve-csc") => {
            let mut tokens = text.split_whitespace();
            let (lp, integral) = read_child_lp(&mut tokens);
            let mut inherited = Vec::new();
            while let Some(column) = tokens.next() {
                inherited.push((
                    column.parse().expect("alias column"),
                    read(&mut tokens),
                    read(&mut tokens),
                    read(&mut tokens),
                ));
            }
            presolve_prefix(lp, integral, args.next().as_deref(), &inherited);
        }
        Some("child-solve") => {
            let mut tokens = text.split_whitespace();
            let (lp, integral) = read_child_lp(&mut tokens);
            let mut aliases = Vec::new();
            while let Some(column) = tokens.next() {
                aliases.push((
                    column.parse().unwrap(),
                    read(&mut tokens),
                    read(&mut tokens),
                    read(&mut tokens),
                ));
            }
            let phase =
                ChildPresolve::boundary(args.next().as_deref()).expect("child presolve boundary");
            let limit = args.next().expect("node limit").parse().unwrap();
            let options = SweepOptions {
                primal_tolerance: 1e-6,
                ..SweepOptions::default()
            };
            if let Ok(mut prefix) =
                lp_ip_craft_native::highs_layers::mip_initial_row_prefix_with_order(
                    lp.clone(),
                    &integral,
                    options,
                    true,
                )
            {
                if prefix.pending_row.is_some() || prefix.scan_columns(&integral, options).is_some()
                {
                    return;
                }
                phase.run(
                    &mut prefix,
                    &integral,
                    options,
                    &aliases,
                    &diagnostic_inferences(),
                );
                if let Some((point, _, _)) =
                    solve_child_rows(&lp, &integral, &prefix, options, limit)
                {
                    ipx_vector(&mut io::stdout().lock(), "child-tree-point", &point);
                }
            }
        }
        Some("child-root-lp") => {
            let mut tokens = text.split_whitespace();
            let (lp, _) = read_child_lp(&mut tokens);
            let mut basis: Vec<u8> = tokens.map(|token| token.parse().unwrap()).collect();
            for (status, (&lower, &upper)) in basis.iter_mut().zip(
                lp.column_lower
                    .iter()
                    .chain(&lp.row_lower)
                    .zip(lp.column_upper.iter().chain(&lp.row_upper)),
            ) {
                if *status == 4 {
                    *status = if lower == upper || lower.abs() < upper.abs() {
                        0
                    } else if upper.is_finite() {
                        2
                    } else {
                        3
                    };
                }
            }
            let basis = (!basis.is_empty()).then_some(basis.as_slice());
            let options = SweepOptions {
                primal_tolerance: 1e-6,
                ..SweepOptions::default()
            };
            match highs_layers_support::solve_lp_observed(&lp, options, basis, 1., print_lp_event) {
                Ok((solution, iterations)) => {
                    println!("child-root-lp-finish {iterations}");
                    ipx_vector(
                        &mut io::stdout().lock(),
                        "child-root-lp-point",
                        &solution.point,
                    );
                }
                Err(reason) => println!("child-root-lp-failure {reason:?}"),
            }
        }
        Some("legacy-mip") => legacy_mip(
            &read_model(text.split_whitespace()),
            args.next().as_deref() == Some("on"),
            args.next().expect("node limit").parse().unwrap(),
            args.next()
                .map(|seed| seed.parse().expect("portfolio seed")),
        ),
        _ => panic!("unknown stage 6 diagnostic"),
    }
}
