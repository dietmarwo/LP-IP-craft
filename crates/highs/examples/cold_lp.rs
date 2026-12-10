//! JSON bridge for the cold panel. Infinity is encoded as null in bounds.
use std::io;

use lp_ip_craft::{
    Bounds, CancellationToken, CsrMatrix, LpIpSolver, Model, ModelData, Options, Sense,
    VariableKind,
};
use lp_ip_craft_highs::HighsRustSolver;
use serde::Deserialize;
use serde_json::json;

#[derive(Deserialize)]
struct Csr {
    indptr: Vec<usize>,
    indices: Vec<usize>,
    values: Vec<f64>,
}

#[derive(Deserialize)]
struct Input {
    sense: String,
    objective: Vec<f64>,
    objective_offset: f64,
    variable_lower: Vec<Option<f64>>,
    variable_upper: Vec<Option<f64>>,
    row_lower: Vec<Option<f64>>,
    row_upper: Vec<Option<f64>>,
    matrix: Csr,
}

fn bounds(lower: Vec<Option<f64>>, upper: Vec<Option<f64>>) -> Bounds {
    Bounds::new(
        lower
            .into_iter()
            .map(|b| b.unwrap_or(f64::NEG_INFINITY))
            .collect(),
        upper
            .into_iter()
            .map(|b| b.unwrap_or(f64::INFINITY))
            .collect(),
    )
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut args = std::env::args().skip(1);
    let cap = args.next().ok_or("missing solve time cap")?.parse()?;
    let mut presolve_limit = None;
    let mut limit = None;
    let mut tolerance = 1e-8;
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--initial-sweep" => presolve_limit = Some(0),
            "--presolve-reduction-limit" => {
                presolve_limit = Some(
                    args.next()
                        .ok_or("missing presolve reduction limit")?
                        .parse()?,
                );
            }
            "--feasibility-tolerance" => {
                tolerance = args
                    .next()
                    .ok_or("missing feasibility tolerance")?
                    .parse()?;
            }
            _ if limit.is_none() => limit = Some(arg.parse()?),
            _ => return Err("unexpected argument".into()),
        }
    }
    let input: Input = serde_json::from_reader(io::stdin().lock())?;
    let n = input.objective.len();
    let m = input.row_lower.len();
    let model = Model::new(ModelData {
        sense: match input.sense.as_str() {
            "minimize" => Sense::Minimize,
            "maximize" => Sense::Maximize,
            _ => return Err("unrecognized sense".into()),
        },
        objective: input.objective,
        objective_offset: input.objective_offset,
        variables: bounds(input.variable_lower, input.variable_upper),
        kinds: vec![VariableKind::Continuous; n],
        rows: bounds(input.row_lower, input.row_upper),
        matrix: CsrMatrix::new(
            m,
            n,
            input.matrix.indptr,
            input.matrix.indices,
            input.matrix.values,
        ),
    })?;
    let mut solver = HighsRustSolver {
        time_limit_seconds: Some(cap),
        iteration_limit: limit,
    };
    let mut options = Options::default();
    options.tolerances.feasibility = tolerance;
    let cancel = CancellationToken::default();
    let result = if let Some(limit) = presolve_limit {
        solver
            .with_presolve_limit(limit)
            .and_then(|mut solver| solver.solve(&model, &options, None, &cancel))
    } else {
        solver.solve(&model, &options, None, &cancel)
    };
    let record = match result {
        Ok(result) => json!({
            "status": result.status.as_str(),
            "raw_status": result.backend.raw_status,
            "version": result.backend.version,
            "objective": result.evaluation.as_ref().map(|e| e.objective),
            "feasible": result.evaluation.as_ref().map(|e| e.feasible_candidate),
            "bound": result.best_bound,
            "pivots": result.iterations,
            "wall": result.backend.total_seconds,
            "solve_seconds": result.backend.solve_seconds,
            "conversion_seconds": result.backend.conversion_seconds,
            "check_seconds": result.backend.check_seconds,
            "presolve": result.backend.effective_options.iter()
                .filter_map(|(key, value)| key.strip_prefix("diagnostics.highs.")
                    .map(|key| (key, value)))
                .collect::<std::collections::BTreeMap<_, _>>(),
            "message": result.message,
        }),
        Err(error) => json!({"status": "adapter_error", "message": error.to_string()}),
    };
    println!("{record}");
    Ok(())
}
