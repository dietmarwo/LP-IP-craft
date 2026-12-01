//! LP relaxations of time-indexed scheduling models. They are fully dual
//! degenerate at the critical-path bound, so the dual simplex perturbs costs
//! early and perturbed logical columns enter the basis. Before 0.35.0 the
//! recomputed prices ignored a basic logical's perturbed cost, the updated
//! reduced costs drifted from them at every refactorization, and seeds 37
//! and 48 ended with `numerical_failure`.
//! With the prices fixed, seed 76 still failed until a Harris step clamped at
//! zero also shifted the entering column's cost.
//!
//! The projects are synthetic (4 renewable resources) and built
//! like the PSPLIB benchmark in `benchmarks/scheduling`: one binary per job
//! and start time in the job's window, an exactly-one row per job, one
//! aggregated row per precedence arc and one capacity row per resource and
//! period. The optima are HiGHS 1.16's.
use lp_ip_craft::*;
use lp_ip_craft_native::*;

struct Project {
    duration: &'static [u32],
    successors: &'static [&'static [usize]],
    demand: &'static [[u32; 4]],
    capacity: [u32; 4],
    horizon: u32,
    optimum: f64,
    /// HiGHS 1.16's MIP optimum: the makespan.
    makespan: f64,
    size: (usize, usize),
}

/// Seed 37 of the generator, with 12 jobs.
const SEED_37: Project = Project {
    duration: &[0, 2, 8, 7, 7, 3, 1, 10, 8, 3, 4, 9, 5, 0],
    successors: &[
        &[1, 2, 3, 4, 8],
        &[2, 5, 6, 8],
        &[5, 6],
        &[4, 5],
        &[6, 7, 9, 11],
        &[13],
        &[10],
        &[13],
        &[13],
        &[13],
        &[13],
        &[12],
        &[13],
        &[],
    ],
    demand: &[
        [0, 0, 0, 0],
        [7, 8, 0, 1],
        [7, 4, 7, 8],
        [9, 6, 0, 8],
        [10, 8, 0, 0],
        [0, 6, 7, 8],
        [3, 8, 0, 0],
        [0, 7, 9, 0],
        [6, 7, 6, 3],
        [9, 3, 0, 3],
        [5, 0, 0, 7],
        [7, 7, 0, 0],
        [0, 10, 4, 0],
        [0, 0, 0, 0],
    ],
    capacity: [17, 20, 10, 20],
    horizon: 32,
    optimum: 28.75,
    makespan: 32.,
    size: (165, 162),
};

/// Seed 48 of the generator, with 12 jobs.
const SEED_48: Project = Project {
    duration: &[0, 2, 4, 5, 6, 7, 6, 1, 7, 10, 7, 9, 9, 0],
    successors: &[
        &[1, 2, 3, 6, 8],
        &[2, 3, 4, 5, 9],
        &[3, 6, 12],
        &[13],
        &[9, 10, 11],
        &[7, 8, 9],
        &[11],
        &[13],
        &[12],
        &[13],
        &[11],
        &[13],
        &[13],
        &[],
    ],
    demand: &[
        [0, 0, 0, 0],
        [9, 0, 2, 5],
        [0, 0, 3, 2],
        [9, 1, 6, 6],
        [7, 0, 10, 8],
        [0, 0, 0, 3],
        [6, 0, 0, 7],
        [3, 0, 3, 6],
        [8, 7, 8, 3],
        [0, 7, 5, 7],
        [0, 4, 4, 10],
        [4, 0, 0, 3],
        [0, 0, 8, 6],
        [0, 0, 0, 0],
    ],
    capacity: [23, 16, 11, 10],
    horizon: 50,
    optimum: 31.988396874260008,
    makespan: 50.,
    size: (235, 410),
};

/// Seed 76 of the generator, with 20 jobs.
const SEED_76: Project = Project {
    duration: &[
        0, 6, 9, 5, 10, 5, 7, 10, 8, 10, 1, 1, 4, 3, 6, 3, 10, 9, 3, 9, 4, 0,
    ],
    successors: &[
        &[1, 2, 3, 6, 11],
        &[11],
        &[4, 8, 10, 12, 13, 14],
        &[10, 11, 15],
        &[5, 7, 9],
        &[15],
        &[12, 13],
        &[14, 16],
        &[10, 16, 17, 19],
        &[14],
        &[21],
        &[21],
        &[18, 20],
        &[16],
        &[15],
        &[21],
        &[17, 20],
        &[19],
        &[21],
        &[21],
        &[21],
        &[],
    ],
    demand: &[
        [0, 0, 0, 0],
        [4, 0, 10, 3],
        [9, 0, 0, 0],
        [9, 8, 7, 8],
        [9, 10, 4, 4],
        [10, 4, 0, 9],
        [3, 6, 1, 3],
        [5, 8, 2, 0],
        [2, 8, 0, 2],
        [0, 0, 0, 0],
        [6, 0, 7, 1],
        [9, 10, 3, 0],
        [5, 10, 6, 10],
        [0, 1, 0, 8],
        [8, 0, 10, 0],
        [9, 1, 2, 0],
        [0, 0, 1, 10],
        [4, 5, 6, 3],
        [0, 8, 4, 8],
        [0, 10, 2, 0],
        [1, 0, 0, 10],
        [0, 0, 0, 0],
    ],
    capacity: [21, 10, 15, 13],
    horizon: 75,
    optimum: 58.33311433595486,
    makespan: 75.,
    size: (363, 836),
};

/// The time-indexed model with a continuous relaxation of every binary.
fn relaxation(p: &Project) -> Model {
    model(p, VariableKind::Continuous)
}

fn model(p: &Project, kind: VariableKind) -> Model {
    let n = p.duration.len();
    let mut predecessors = vec![Vec::new(); n];
    for (i, s) in p.successors.iter().enumerate() {
        for &j in *s {
            predecessors[j].push(i);
        }
    }
    // Jobs are numbered topologically.
    let mut earliest = vec![0u32; n];
    for j in 0..n {
        for &i in &predecessors[j] {
            earliest[j] = earliest[j].max(earliest[i] + p.duration[i]);
        }
    }
    let mut tail = vec![0u32; n];
    for j in (0..n).rev() {
        let longest = p.successors[j].iter().map(|&s| tail[s]).max().unwrap_or(0);
        tail[j] = p.duration[j] + longest;
    }
    let window = |j: usize| earliest[j]..=p.horizon - tail[j];
    let mut first = Vec::with_capacity(n);
    let mut columns = Vec::new();
    for j in 0..n {
        first.push(columns.len());
        columns.extend(window(j).map(|t| (j, t)));
    }
    let column = |j: usize, t: u32| first[j] + (t - earliest[j]) as usize;
    let mut rows: Vec<Vec<(usize, f64)>> = Vec::new();
    let (mut lower, mut upper) = (Vec::new(), Vec::new());
    for j in 0..n {
        rows.push(window(j).map(|t| (column(j, t), 1.)).collect());
        lower.push(1.);
        upper.push(1.);
    }
    for i in 0..n {
        for &j in p.successors[i] {
            let mut row: Vec<(usize, f64)> = window(j)
                .filter(|&t| t != 0)
                .map(|t| (column(j, t), f64::from(t)))
                .chain(
                    window(i)
                        .filter(|&t| t != 0)
                        .map(|t| (column(i, t), -f64::from(t))),
                )
                .collect();
            row.sort_by_key(|e| e.0);
            rows.push(row);
            lower.push(f64::from(p.duration[i]));
            upper.push(f64::INFINITY);
        }
    }
    for k in 0..4 {
        for t in 0..p.horizon {
            let mut row = Vec::new();
            for j in 0..n {
                let (d, r) = (p.duration[j], p.demand[j][k]);
                if d == 0 || r == 0 {
                    continue;
                }
                for s in window(j).filter(|&s| s + d > t && s <= t) {
                    row.push((column(j, s), f64::from(r)));
                }
            }
            if !row.is_empty() {
                row.sort_by_key(|e| e.0);
                rows.push(row);
                lower.push(f64::NEG_INFINITY);
                upper.push(f64::from(p.capacity[k]));
            }
        }
    }
    let (mut start, mut index, mut value) = (vec![0], Vec::new(), Vec::new());
    for row in &rows {
        for &(c, v) in row {
            index.push(c);
            value.push(v);
        }
        start.push(index.len());
    }
    let sink = n - 1;
    let objective = columns
        .iter()
        .map(|&(j, t)| if j == sink { f64::from(t) } else { 0. })
        .collect();
    let nc = columns.len();
    Model::new(ModelData {
        sense: Sense::Minimize,
        objective,
        objective_offset: 0.,
        variables: Bounds::new(vec![0.; nc], vec![1.; nc]),
        kinds: vec![kind; nc],
        matrix: CsrMatrix::new(rows.len(), nc, start, index, value),
        rows: Bounds::new(lower, upper),
    })
    .unwrap()
}

#[test]
fn degenerate_scheduling_relaxations_solve() {
    for p in [&SEED_37, &SEED_48, &SEED_76] {
        let model = relaxation(p);
        assert_eq!((model.m(), model.n()), p.size);
        let result = NativeSolver::default()
            .solve(
                &model,
                &Options::default(),
                None,
                &CancellationToken::default(),
            )
            .unwrap();
        assert_eq!(result.status, Status::Optimal, "{}", result.message);
        let objective = result.evaluation.unwrap().objective;
        assert!(
            (objective - p.optimum).abs() < 1e-6,
            "{objective} vs {}",
            p.optimum
        );
    }
}

/// The precedence rows link two exactly-one groups, so the root separates
/// clique cuts from them; the optimum must not change. (Seeds 48 and 76 are
/// hard MIPs for both settings.)
#[test]
fn group_conflict_cuts_keep_the_optimum() {
    for p in [&SEED_37] {
        let m = model(p, VariableKind::Binary);
        let mut cuts = 0;
        for on in [true, false] {
            let result = NativeSolver::new(NativeOptions {
                group_conflict_cuts: on,
                ..Default::default()
            })
            .solve(&m, &Options::default(), None, &CancellationToken::default())
            .unwrap();
            assert_eq!(result.status, Status::Optimal, "{}", result.message);
            assert_eq!(result.evaluation.unwrap().objective, p.makespan);
            let added = result
                .backend
                .effective_options
                .iter()
                .find(|(k, _)| k == "diagnostics.group_conflict_cuts");
            if on {
                cuts = added.map_or(0, |(_, v)| v.parse::<u64>().unwrap());
            } else {
                assert!(added.is_none());
            }
        }
        assert!(cuts > 0);
    }
}

/// Clique rows that the model already has are not separated again.
#[test]
fn supplied_cliques_are_not_added_again() {
    let base = model(&SEED_37, VariableKind::Binary);
    let solver = || {
        NativeSolver::new(NativeOptions {
            group_conflict_cuts: true,
            ..Default::default()
        })
    };
    let first = solver()
        .solve(
            &base,
            &Options::default(),
            None,
            &CancellationToken::default(),
        )
        .unwrap();
    let diagnostic = |r: &SolveResult, key: &str| -> u64 {
        r.backend
            .effective_options
            .iter()
            .find(|(k, _)| k == &format!("diagnostics.{key}"))
            .map_or(0, |(_, v)| v.parse().unwrap())
    };
    assert!(diagnostic(&first, "group_conflict_cuts") > 0);
    // Every step of every precedence row, as explicit rows.
    let n = base.n();
    let mut data = base.data().clone();
    let steps = all_steps(&base);
    for clique in &steps {
        data.matrix.pattern.indices.extend(clique);
        data.matrix
            .values
            .extend(std::iter::repeat_n(1., clique.len()));
        data.matrix.pattern.indptr.push(data.matrix.values.len());
        data.matrix.pattern.rows += 1;
        data.rows.lower.push(f64::NEG_INFINITY);
        data.rows.upper.push(1.);
    }
    let supplied = Model::new(data).unwrap();
    assert_eq!(supplied.n(), n);
    let second = solver()
        .solve(
            &supplied,
            &Options::default(),
            None,
            &CancellationToken::default(),
        )
        .unwrap();
    assert_eq!(second.status, Status::Optimal);
    assert_eq!(
        second.evaluation.as_ref().unwrap().objective,
        SEED_37.makespan
    );
    // The root reductions tighten some precedence rows, which can expose a
    // few steps beyond the supplied ones; the supplied ones are not re-added.
    assert!(diagnostic(&second, "group_conflict_duplicates") >= steps.len() as u64);
    assert!(
        10 * diagnostic(&second, "group_conflict_cuts") < diagnostic(&first, "group_conflict_cuts")
    );
}

/// The maximal steps of the precedence rows, written out independently:
/// for an arc i -> j with duration d and each successor start b (keeping
/// only b where the predecessor set changes at b + 1), the predecessor
/// starts a > b - d and the successor starts up to b.
fn all_steps(model: &Model) -> Vec<Vec<usize>> {
    let p = &SEED_37;
    let n = p.duration.len();
    // Rebuild the column map: group rows come first, one per job.
    let a = model.matrix();
    let mut columns: Vec<Vec<(u32, usize)>> = (0..n)
        .map(|j| {
            let range = a.pattern.indptr[j]..a.pattern.indptr[j + 1];
            a.pattern.indices[range].iter().map(|&c| (0, c)).collect()
        })
        .collect();
    // Start times from the objective-free window: the k-th column of a job
    // starts at its earliest start plus k.
    let mut earliest = vec![0u32; n];
    for j in 0..n {
        for i in 0..n {
            if p.successors[i].contains(&j) {
                earliest[j] = earliest[j].max(earliest[i] + p.duration[i]);
            }
        }
    }
    for (job, start) in columns.iter_mut().zip(&earliest) {
        for (k, c) in job.iter_mut().enumerate() {
            c.0 = start + k as u32;
        }
    }
    let mut out = Vec::new();
    for i in 0..n {
        for &j in p.successors[i] {
            let d = p.duration[i];
            let starts: Vec<u32> = columns[j].iter().map(|c| c.0).collect();
            for (k, &b) in starts.iter().enumerate() {
                let pred = |b: u32| -> Vec<usize> {
                    columns[i]
                        .iter()
                        .filter(|c| c.0 + d > b)
                        .map(|c| c.1)
                        .collect()
                };
                let here = pred(b);
                if here.is_empty() {
                    continue;
                }
                if k + 1 < starts.len() && pred(starts[k + 1]).len() == here.len() {
                    continue;
                }
                let mut clique = here;
                clique.extend(columns[j].iter().filter(|c| c.0 <= b).map(|c| c.1));
                clique.sort_unstable();
                out.push(clique);
            }
        }
    }
    out
}
