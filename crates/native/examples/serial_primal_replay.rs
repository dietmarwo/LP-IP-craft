//! A subprocess adapter for the experimental serial controller replay.
use lp_ip_craft::{
    Bounds, CancellationToken, CsrMatrix, Model, ModelData, Sense, Tolerances, VariableKind,
};
use lp_ip_craft_native::NativeOptions;
use lp_ip_craft_native::decision_capture::serial_primal::{self, Trial};
use std::io::{self, Read};

fn line<T: std::str::FromStr>(lines: &mut std::str::Lines<'_>) -> Vec<T>
where
    T::Err: std::fmt::Debug,
{
    lines
        .next()
        .expect("missing input line")
        .split_ascii_whitespace()
        .map(|token| token.parse().expect("bad input token"))
        .collect()
}

fn floats(lines: &mut std::str::Lines<'_>) -> Vec<f64> {
    line::<String>(lines)
        .iter()
        .map(|bits| f64::from_bits(u64::from_str_radix(bits, 16).expect("binary64")))
        .collect()
}

fn main() {
    let mut body = String::new();
    io::stdin().read_to_string(&mut body).expect("replay input");
    let mut lines = body.lines();
    assert_eq!(lines.next(), Some("serial-primal/1"));
    let mode = lines.next().expect("replay mode");
    let dims = line::<usize>(&mut lines);
    let parameters = floats(&mut lines);
    let sense = match lines.next().expect("sense") {
        "minimize" => Sense::Minimize,
        "maximize" => Sense::Maximize,
        _ => panic!("invalid sense"),
    };
    let objective = floats(&mut lines);
    let kinds = line::<usize>(&mut lines)
        .into_iter()
        .map(|kind| match kind {
            0 => VariableKind::Continuous,
            1 => VariableKind::Integer,
            2 => VariableKind::Binary,
            _ => panic!("invalid integrality"),
        })
        .collect();
    let variables = Bounds::new(floats(&mut lines), floats(&mut lines));
    let rows = Bounds::new(floats(&mut lines), floats(&mut lines));
    let matrix = CsrMatrix::new(
        dims[0],
        dims[1],
        line(&mut lines),
        line(&mut lines),
        floats(&mut lines),
    );
    let model = Model::new(ModelData {
        sense,
        objective,
        kinds,
        matrix,
        rows,
        variables,
        objective_offset: parameters[0],
    })
    .expect("validated model");
    let tolerances = Tolerances {
        feasibility: parameters[1],
        integrality: parameters[1],
    };
    let settings = NativeOptions {
        time_limit_seconds: Some(parameters[2]),
        ..NativeOptions::default()
    };
    let cancel = CancellationToken::default();
    let trials = match mode {
        "box" | "conflict" | "learn" => {
            let point = floats(&mut lines);
            let order = line(&mut lines);
            if let Some(col) = serial_primal::stage6_first_box_column(&model, &point, tolerances) {
                println!("stage6_first {col}");
            }
            let conflict = if mode == "conflict" {
                let clause = line::<i64>(&mut lines);
                assert!(!clause.is_empty() && clause.len() % 3 == 0);
                clause
                    .chunks_exact(3)
                    .map(|triple| {
                        assert!([0, 1].contains(&triple[1]));
                        (
                            usize::try_from(triple[0]).expect("conflict column"),
                            triple[1] == 1,
                            triple[2],
                        )
                    })
                    .collect::<Vec<_>>()
            } else {
                Vec::new()
            };
            serial_primal::box_prefix(
                &model,
                serial_primal::Batch {
                    point: &point,
                    order: &order,
                    max_sides: 128,
                    conflict: &conflict,
                    learn_endpoints: mode == "learn",
                },
                tolerances,
                &settings,
                &cancel,
            )
            .expect("box replay")
        }
        "check_box" => vec![
            serial_primal::check_box(&model, tolerances, &settings, &cancel)
                .expect("assumption box replay"),
        ],
        "split" | "stopped_split" => {
            if mode == "stopped_split" {
                cancel.cancel();
            }
            serial_primal::binary_sides(
                &model,
                line::<usize>(&mut lines)[0],
                tolerances,
                &settings,
                &cancel,
            )
            .expect("binary split")
            .into()
        }
        _ => panic!("unknown replay mode"),
    };
    assert!(lines.next().is_none());
    for trial in trials {
        write_trial(&trial);
    }
}

fn write_trial(trial: &Trial) {
    println!(
        "trial {} {} {:016x} {} {} {} {} {} {}",
        trial.side(),
        trial.col,
        trial.value.to_bits(),
        trial.outcome.label(),
        trial.exact_rows,
        trial.exact_terms,
        trial.mixed_rows,
        trial.mixed_terms,
        trial.propagation_limited,
    );
    for &j in &trial.changed {
        println!(
            "change {} {:016x} {:016x}",
            j,
            trial.bounds.lower[j].to_bits(),
            trial.bounds.upper[j].to_bits()
        );
    }
    if let Some((anchor, value)) = trial.discovered_endpoint {
        println!("learned {anchor} {:016x}", value.to_bits());
    }
    println!("end");
}
