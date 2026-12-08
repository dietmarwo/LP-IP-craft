//! Read a frozen original-coordinate LP state and run the native deduction path.
mod replay_model;

use lp_ip_craft::{CancellationToken, Duals};
use lp_ip_craft_native::{NativeOptions, replay_root_deductions};
use replay_model::{bounds, floats, model};
use serde_json::{Value, json};
use std::io::{self, Read};

fn main() {
    let mut raw = String::new();
    io::stdin().read_to_string(&mut raw).expect("read fixture");
    let fixture: Value = serde_json::from_str(&raw).expect("parse fixture JSON");
    let model = model(&fixture["model"]);
    let domain = bounds(&fixture, "lower", "upper");
    let point = floats(&fixture["x"], f64::NAN);
    let dual = Duals {
        row_duals: floats(&fixture["row_dual"], f64::NAN),
        reduced_costs: floats(&fixture["column_dual"], f64::NAN),
    };
    let incumbent =
        (!fixture["incumbent"].is_null()).then(|| floats(&fixture["incumbent"], f64::NAN));
    let cutoff = fixture["cutoff"].as_f64().expect("oriented cutoff");
    let time = fixture["seconds"].as_f64().expect("finite time allowance");
    assert!(time.is_finite() && time > 0.0);
    let settings = NativeOptions {
        time_limit_seconds: Some(time),
        ..NativeOptions::default()
    };
    let t = std::time::Instant::now();
    let replay = replay_root_deductions(
        &model,
        &domain,
        &point,
        &dual,
        incumbent.as_deref(),
        cutoff,
        &settings,
        &CancellationToken::default(),
    )
    .expect("native replay");
    let changes = replay
        .changes
        .iter()
        .map(|change| {
            json!({
                "column": change.column, "lower": change.lower, "upper": change.upper,
                "reason": format!("{:?}", change.reason), "cutoff": change.cutoff,
            })
        })
        .collect::<Vec<_>>();
    println!(
        "{}",
        json!({
            "safe_bound": replay.safe_bound, "complete": replay.complete,
            "conflict": replay.conflict.map(|reason| format!("{reason:?}")), "tests": replay.tests,
            "changes": changes, "lower": replay.bounds.lower, "upper": replay.bounds.upper,
            "seconds": t.elapsed().as_secs_f64(),
        })
    );
}
