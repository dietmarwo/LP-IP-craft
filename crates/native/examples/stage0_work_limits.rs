//! Reproducible serial fixture for work-limit and decision-capture comparisons.
use lp_ip_craft::{
    Bounds, CancellationToken, CsrMatrix, LpIpSolver, Model, ModelData, Options, Sense, Status,
    VariableKind, WarmStart,
};
use lp_ip_craft_native::{NativeOptions, NativeSolver};
#[cfg(feature = "work-budget")]
use {
    lp_ip_craft::check,
    lp_ip_craft_native::{WorkKind, WorkLimits},
};

fn main() {
    // Three knapsack rows yield multiple fractional root columns. The rows
    // share the last variable, keeping the unmodified control in one search.
    let model = Model::new(ModelData {
        sense: Sense::Maximize,
        objective: vec![10., 4., 2., 10., 4., 2., 10., 4., 2., 1.],
        objective_offset: 3.5,
        variables: Bounds::new(vec![0.; 10], vec![1.; 10]),
        kinds: vec![VariableKind::Binary; 10],
        matrix: CsrMatrix::from_dense(
            3,
            10,
            &[
                6., 4., 3., 0., 0., 0., 0., 0., 0., 1., 0., 0., 0., 6., 4., 3., 0., 0., 0., 1., 0.,
                0., 0., 0., 0., 0., 6., 4., 3., 1.,
            ],
        )
        .unwrap(),
        rows: Bounds::new(vec![f64::NEG_INFINITY; 3], vec![9.; 3]),
    })
    .unwrap();
    let args = std::env::args().skip(1).collect::<Vec<_>>();
    let gate = args.first().map_or("work", String::as_str);
    let mut solver = NativeSolver::new(NativeOptions {
        time_limit_seconds: Some(match gate {
            "wall" | "ordinary-wall" => 0.,
            "wall-tiny" => 1e-9,
            _ => 10.,
        }),
        decompose: false,
        component_threads: 1,
        gmi_cuts: true,
        mip_cut_rounds: 1,
        mip_cut_limit: 1,
        mip_implications: true,
        reliability_branching: true,
        root_heuristics: true,
        root_probe_limit: 2,
        ..Default::default()
    });
    let options = Options::default();
    let start = WarmStart::from_primal(vec![0.; 10]);
    let cancel = CancellationToken::default();
    if matches!(gate, "ordinary" | "ordinary-wall") {
        let result = solver
            .solve(&model, &options, Some(&start), &cancel)
            .unwrap();
        let expected = if gate == "ordinary" {
            Status::Optimal
        } else {
            Status::TimeLimit
        };
        assert_eq!(result.status, expected);
        println!(
            r#"{{"status":"{}","nodes":{},"iterations":{},"seconds":{}}}"#,
            result.status.as_str(),
            result.nodes,
            result.iterations,
            result.backend.total_seconds,
        );
        return;
    }
    #[cfg(not(feature = "work-budget"))]
    panic!("work profiles require the work-budget feature");
    #[cfg(feature = "work-budget")]
    run_work_limits(solver, &model, &options, &start, &cancel, &args);
}

#[cfg(feature = "work-budget")]
fn run_work_limits(
    mut solver: NativeSolver,
    model: &Model,
    options: &Options,
    start: &WarmStart,
    cancel: &CancellationToken,
    args: &[String],
) {
    let gate = args.first().map_or("work", String::as_str);
    let mut limits = WorkLimits {
        pivots: 1000,
        propagation: 50_000,
        probes: 1000,
        cut_scores: 1000,
        heuristic: 1000,
    };
    let expected = match gate {
        "pivots" => {
            limits.pivots = 0;
            Some(WorkKind::Pivot)
        }
        "propagation" | "propagation-partial" => {
            limits.propagation = if gate == "propagation" { 0 } else { 18 };
            Some(WorkKind::Propagation)
        }
        "probes" | "probes-partial" => {
            limits.probes = if gate == "probes" { 0 } else { 1 };
            Some(WorkKind::Probe)
        }
        "cut_scores" | "cut_scores-partial" => {
            limits.cut_scores = if gate == "cut_scores" { 0 } else { 1 };
            Some(WorkKind::CutScore)
        }
        "heuristic" | "heuristic-partial" => {
            limits.heuristic = if gate == "heuristic" { 0 } else { 1 };
            Some(WorkKind::Heuristic)
        }
        "limited" => {
            limits.pivots = args[1].parse().unwrap();
            Some(WorkKind::Pivot)
        }
        "parallel" => {
            solver.settings.tree_threads = 2;
            assert!(
                solver
                    .solve_with_work_limits(model, options, Some(start), cancel, limits)
                    .is_err()
            );
            println!(r#"{{"parallel_route":"rejected"}}"#);
            return;
        }
        "work" | "wall" | "wall-tiny" => None,
        _ => panic!("unknown gate {gate}"),
    };
    let (result, report) = solver
        .solve_with_work_limits(model, options, Some(start), cancel, limits)
        .unwrap();
    assert_eq!(report.exhausted, expected);
    let optimum = 39.5;
    if gate == "work" {
        assert_eq!(result.status, Status::Optimal);
        assert_eq!(result.evaluation.as_ref().unwrap().objective, optimum);
        assert!(report.consumed.pivots > 0);
        assert!(report.consumed.propagation > 0);
        assert!(report.consumed.probes > 0);
        assert!(report.consumed.cut_scores > 0);
        assert!(report.heuristic_lp_attempts > 0);
    } else {
        if gate == "limited" {
            assert_eq!(report.consumed.pivots, limits.pivots);
            assert!(report.consumed.propagation > 0);
            assert!(report.consumed.probes > 0);
            assert!(report.consumed.cut_scores > 0);
            assert!(report.heuristic_lp_attempts > 0);
        }
        assert_eq!(
            result.status,
            if matches!(gate, "wall" | "wall-tiny") {
                Status::TimeLimit
            } else {
                Status::IterationLimit
            }
        );
        assert!(result.best_bound.is_none_or(|bound| bound >= optimum));
    }
    let candidate = result.candidate.unwrap();
    assert!(
        check::evaluate(model, &candidate, &options.tolerances)
            .unwrap()
            .feasible_candidate
    );
    let number = |x: f64| format!(r#""{:016x}""#, x.to_bits());
    let bound = result.best_bound.map_or_else(|| "null".into(), number);
    let candidate = candidate
        .into_iter()
        .map(number)
        .collect::<Vec<_>>()
        .join(",");
    let stop = report
        .exhausted
        .map_or("null".into(), |kind| format!(r#""{}""#, kind.as_str()));
    println!(
        concat!(
            r#"{{"status":"{}","work_limit":{},"work":{{"pivots":{},"propagation":{},"#,
            r#""probes":{},"cut_scores":{},"heuristic":{},"heuristic_lp_attempts":{},"heuristic_pivots":{}}},"#,
            r#""nodes":{},"iterations":{},"bound":{},"objective":{},"candidate":[{}]}}"#
        ),
        report.status.as_str(),
        stop,
        report.consumed.pivots,
        report.consumed.propagation,
        report.consumed.probes,
        report.consumed.cut_scores,
        report.consumed.heuristic,
        report.heuristic_lp_attempts,
        report.heuristic_pivots,
        result.nodes,
        result.iterations,
        bound,
        number(result.evaluation.unwrap().objective),
        candidate,
    );
}
