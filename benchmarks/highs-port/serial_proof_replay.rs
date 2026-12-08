//! Subprocess adapter for captured root and tree proof states.
mod replay_model;

use lp_ip_craft::{Bounds, CancellationToken, Options};
use lp_ip_craft_native::{
    NativeOptions,
    decision_capture::serial_proof::{self, LpStep, Operation, RootSetup},
};
use replay_model::{bounds, floats, indices, model};
use serde_json::{Value, json};
use std::io::{self, Read};

fn domain(value: &Bounds) -> Value {
    json!({"lower":value.lower, "upper":value.upper})
}

fn root(step: RootSetup) -> Value {
    json!({
        "eligibility":step.eligibility, "checked_objective":step.checked_objective,
        "certified_objective": step.certified_objective, "certified_point":step.certified_point, "carrier":step.carrier,
        "oriented_cutoff":step.oriented_cutoff, "cap_domain":step.cap_domain.as_ref().map(domain),
        "complete":step.complete, "conflict":step.conflict,
        "projected_domain":step.projected_domain.as_ref().map(domain),
        "deductions": step.deductions.iter().map(|c| json!({
            "column":c.column, "lower":c.lower, "upper":c.upper, "reason":format!("{:?}", c.reason),
        })).collect::<Vec<_>>()
    })
}

fn response(step: LpStep) -> Value {
    json!({
        "bounds":domain(&step.bounds), "status":step.status.as_str(), "point":step.point, "row_duals":step.row_duals,
        "basis":serde_json::from_str::<Value>(&step.basis).expect("basis JSON"),
        "objective":step.objective, "safe_bound":step.safe_bound,
        "farkas_margin":step.farkas_margin, "pivots":step.pivots, "lp_seconds":step.lp_seconds,
        "verification_seconds":step.verification_seconds
    })
}

fn run(value: &Value) -> Value {
    let model = model(&value["model"]);
    let cap = value["seconds"].as_f64().expect("wall backstop");
    assert!(cap.is_finite() && cap > 0.);
    let settings = NativeOptions {
        time_limit_seconds: Some(cap),
        iteration_limit: Some(value["pivot_cap"].as_u64().expect("pivot cap")),
        ..NativeOptions::default()
    };
    let cancel = CancellationToken::default();
    match value["mode"].as_str().expect("replay mode") {
        "setup" => root(
            serial_proof::setup(
                &model,
                &floats(&value["start"], f64::NAN),
                &Options::default(),
                &settings,
                &cancel,
            )
            .expect("check root setup"),
        ),
        "root_proof" => {
            let proof = serial_proof::root_proof(
                &model,
                &floats(&value["start"], f64::NAN),
                &settings,
                &cancel,
            )
            .expect("serial root proof");
            json!({
                "setup":root(proof.setup), "first_lp":proof.first_lp.map(response),
                "restart_lp":proof.restart_lp.map(response), "fixed_rows":proof.fixed_rows,
                "verified_original_bound":proof.verified_original_bound, "pivots":proof.pivots
            })
        }
        "root_lp" => {
            let (step, folded) = serial_proof::root_lp(
                &model,
                &bounds(&value["domain"], "lower", "upper"),
                value["restart"].as_bool().expect("restart flag"),
                &settings,
                &cancel,
            )
            .expect("root LP");
            json!({"lp":response(step), "fixed_rows":folded})
        }
        "repaired_dual" => json!({"safe_bound":serial_proof::repaired_dual_bound(
            &model,
            &bounds(&value["domain"], "lower", "upper"),
            floats(&value["row_dual"], f64::NAN),
        ).expect("recheck dual proposal")}),
        "farkas" => json!({"farkas_margin":serial_proof::farkas(
            &model, &bounds(&value["domain"], "lower", "upper"),
            &floats(&value["row_dual"], f64::NAN),
        ).expect("common Farkas response")}),
        "tree" | "common_tree" => {
            let events = value["events"].as_array().expect("tree sequence");
            let ops: Vec<_> = events
                .iter()
                .map(|event| {
                    let side = event["op"].as_str().expect("operation");
                    match side {
                        "root" => Operation::Root,
                        "restore" => Operation::Restore,
                        "down" | "up" => {
                            let col = event["column"].as_u64().expect("column") as usize;
                            let threshold = event["value"].as_f64().expect("split threshold");
                            if side == "down" {
                                Operation::Down(col, threshold)
                            } else {
                                Operation::Up(col, threshold)
                            }
                        }
                        _ => panic!("operation"),
                    }
                })
                .collect();
            if value["mode"] == "tree" {
                let basis = (!value["basis"].is_null()).then(|| indices(&value["basis"]));
                let order =
                    (!value["basic_order"].is_null()).then(|| indices(&value["basic_order"]));
                let weights = (!value["edge_weights"].is_null())
                    .then(|| floats(&value["edge_weights"], f64::NAN));
                let pricing = order.as_deref().zip(weights.as_deref());
                assert_eq!(order.is_some(), weights.is_some());
                assert!(pricing.is_none() || basis.is_some());
                let trace =
                    serial_proof::tree(&model, &ops, basis.as_deref(), pricing, &settings, &cancel)
                        .expect("native tree replay");
                json!(trace.into_iter().map(response).collect::<Vec<_>>())
            } else {
                let mut current = model.variables().clone();
                let mut ancestry = Vec::new();
                let trace: Vec<_> = events
                    .iter()
                    .zip(ops)
                    .map(|(event, op)| {
                        match op {
                            Operation::Root => (),
                            Operation::Restore => current = ancestry.pop().expect("restore parent"),
                            _ => {
                                let child = op.domain(&current).expect("child domain");
                                ancestry.push(std::mem::replace(&mut current, child));
                            }
                        }
                        let expected = bounds(&event["domain"], "lower", "upper");
                        let matched = expected == current;
                        let dual = floats(&event["row_dual"], f64::NAN);
                        let instant = std::time::Instant::now();
                        let safe =
                            serial_proof::dual_bound(&model, &current, &dual).expect("dual check");
                        json!({"domain_matched":matched, "safe_bound":safe,
                           "verification_seconds":instant.elapsed().as_secs_f64()})
                    })
                    .collect();
                json!(trace)
            }
        }
        _ => panic!("mode"),
    }
}

fn main() {
    let mut raw = String::new();
    io::stdin().read_to_string(&mut raw).expect("read fixture");
    let value = serde_json::from_str(&raw).expect("parse fixture JSON");
    println!("{}", run(&value));
}
