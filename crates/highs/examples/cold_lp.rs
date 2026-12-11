//! JSON bridge for the cold panel. Infinity is encoded as null in bounds.
use std::io;

use lp_ip_craft::{
    Bounds, CancellationToken, CsrMatrix, LpIpSolver, Model, ModelData, Options, Sense,
    VariableKind,
};
use lp_ip_craft_highs::{HighsRustMipSolver, HighsRustSerialMipSolver, HighsRustSolver};
use serde::Deserialize;
use serde_json::json;

#[path = "../src/convert.rs"]
mod convert;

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
    kinds: Option<Vec<String>>,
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
    let mut integrality_tolerance = Options::default().tolerances.integrality;
    let mut mip = false;
    let mut serial_mip = false;
    let mut use_default_mip_options = false;
    let mut search_feasibility_tolerance = None;
    let mut dump_highs_lp = false;
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--initial-sweep" => presolve_limit = Some(0),
            "--mip" => mip = true,
            "--serial-mip" => {
                mip = true;
                serial_mip = true;
            }
            "--serial-mip-default-options" => {
                mip = true;
                serial_mip = true;
                use_default_mip_options = true;
            }
            "--dump-highs-lp" => dump_highs_lp = true,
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
            "--integrality-tolerance" => {
                integrality_tolerance = args
                    .next()
                    .ok_or("missing integrality tolerance")?
                    .parse()?;
            }
            "--mip-search-tolerance" => {
                search_feasibility_tolerance =
                    Some(args.next().ok_or("missing MIP search tolerance")?.parse()?);
            }
            _ if limit.is_none() => limit = Some(arg.parse()?),
            _ => return Err("unexpected argument".into()),
        }
    }
    if mip && (limit.is_some() || presolve_limit.is_some()) {
        return Err("the cold MIP path accepts only a solve time cap".into());
    }
    if search_feasibility_tolerance.is_some() && !serial_mip {
        return Err("the MIP search tolerance requires a serial MIP profile".into());
    }
    let input: Input = serde_json::from_reader(io::stdin().lock())?;
    let n = input.objective.len();
    let m = input.row_lower.len();
    let kinds = if mip {
        input
            .kinds
            .ok_or("missing MIP kinds")?
            .into_iter()
            .map(|kind| match kind.as_str() {
                "continuous" => Ok(VariableKind::Continuous),
                "integer" => Ok(VariableKind::Integer),
                "binary" => Ok(VariableKind::Binary),
                _ => Err("unrecognized variable kind"),
            })
            .collect::<Result<Vec<_>, _>>()?
    } else {
        vec![VariableKind::Continuous; n]
    };
    let model = Model::new(ModelData {
        sense: match input.sense.as_str() {
            "minimize" => Sense::Minimize,
            "maximize" => Sense::Maximize,
            _ => return Err("unrecognized sense".into()),
        },
        objective: input.objective,
        objective_offset: input.objective_offset,
        variables: bounds(input.variable_lower, input.variable_upper),
        kinds,
        rows: bounds(input.row_lower, input.row_upper),
        matrix: CsrMatrix::new(
            m,
            n,
            input.matrix.indptr,
            input.matrix.indices,
            input.matrix.values,
        ),
    })?;
    if dump_highs_lp {
        let lp = convert::to_highs_lp(&model)?;
        let record = json!({
            "sense": lp.sense_ as i32,
            "offset": lp.offset_,
            "cost": lp.col_cost_,
            "column_lower": lp.col_lower_,
            "column_upper": lp.col_upper_,
            "row_lower": lp.row_lower_,
            "row_upper": lp.row_upper_,
            "start": lp.a_matrix_.start_,
            "index": lp.a_matrix_.index_,
            "value": lp.a_matrix_.value_,
            "integrality": lp.integrality_.iter().map(|kind| *kind as i32).collect::<Vec<_>>(),
        });
        println!("{record}");
        return Ok(());
    }
    let mut solver = HighsRustSolver {
        time_limit_seconds: Some(cap),
        iteration_limit: limit,
    };
    let mut options = Options::default();
    options.tolerances.feasibility = tolerance;
    options.tolerances.integrality = integrality_tolerance;
    let cancel = CancellationToken::default();
    let result = if serial_mip {
        HighsRustSerialMipSolver {
            time_limit_seconds: Some(cap),
            use_default_mip_options,
            search_feasibility_tolerance,
        }
        .solve(&model, &options, None, &cancel)
    } else if mip {
        HighsRustMipSolver {
            time_limit_seconds: Some(cap),
        }
        .solve(&model, &options, None, &cancel)
    } else if let Some(limit) = presolve_limit {
        solver
            .with_presolve_limit(limit)
            .and_then(|mut solver| solver.solve(&model, &options, None, &cancel))
    } else {
        solver.solve(&model, &options, None, &cancel)
    };
    let record = match result {
        Ok(result) => {
            let mut record = json!({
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
            });
            if mip {
                record["nodes"] = json!(result.nodes);
                record["candidate"] = json!(result.candidate);
            }
            record
        }
        Err(error) => {
            let status = if mip && matches!(error, lp_ip_craft::Error::Unsupported(_)) {
                "unsupported"
            } else {
                "adapter_error"
            };
            json!({"status": status, "message": error.to_string()})
        }
    };
    println!("{record}");
    Ok(())
}
