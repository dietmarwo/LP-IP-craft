use lp_ip_craft::{Bounds, CsrMatrix, Model, ModelData, Sense, VariableKind};
use serde_json::Value;

pub fn floats(value: &Value, null: f64) -> Vec<f64> {
    value
        .as_array()
        .expect("float vector")
        .iter()
        .map(|item| {
            if item.is_null() {
                null
            } else {
                item.as_f64().expect("number")
            }
        })
        .collect()
}

pub fn indices(value: &Value) -> Vec<usize> {
    value
        .as_array()
        .expect("index vector")
        .iter()
        .map(|item| {
            usize::try_from(item.as_u64().expect("nonnegative index")).expect("valid usize")
        })
        .collect()
}

pub fn bounds(value: &Value, lower: &str, upper: &str) -> Bounds {
    Bounds::new(
        floats(&value[lower], f64::NEG_INFINITY),
        floats(&value[upper], f64::INFINITY),
    )
}

pub fn model(value: &Value) -> Model {
    assert_eq!(value["schema_version"], "lp-ip.model/1");
    let variables = bounds(value, "variable_lower", "variable_upper");
    let rows = bounds(value, "row_lower", "row_upper");
    let a = &value["matrix"];
    let matrix = CsrMatrix::new(
        rows.lower.len(),
        variables.lower.len(),
        indices(&a["indptr"]),
        indices(&a["indices"]),
        floats(&a["values"], f64::NAN),
    );
    let sense = match value["sense"].as_str().expect("objective sense") {
        "minimize" => Sense::Minimize,
        "maximize" => Sense::Maximize,
        _ => panic!("unsupported objective sense"),
    };
    let kinds = value["kinds"]
        .as_array()
        .expect("kinds")
        .iter()
        .map(|item| match item.as_str().expect("kind") {
            "continuous" => VariableKind::Continuous,
            "integer" => VariableKind::Integer,
            "binary" => VariableKind::Binary,
            name => panic!("unsupported kind {name}"),
        })
        .collect();
    Model::new(ModelData {
        sense,
        kinds,
        variables,
        rows,
        matrix,
        objective: floats(&value["objective"], f64::NAN),
        objective_offset: value["objective_offset"].as_f64().expect("offset"),
    })
    .expect("valid frozen replay model")
}
