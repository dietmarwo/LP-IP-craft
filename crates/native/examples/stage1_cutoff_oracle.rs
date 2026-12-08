//! Replay the scalar cutoff routine used by the live numerical policy.

#[cfg(feature = "decision-capture")]
fn main() {
    use lp_ip_craft::{Bounds, CsrMatrix, Model, ModelData, Sense, VariableKind};
    use lp_ip_craft_native::decision_capture::{
        numerical_objective_spacing, numerical_upper_limit,
    };
    use std::io::{self, BufRead};

    for line in io::stdin().lock().lines() {
        let line = line.expect("read fixture");
        let values = line
            .split_whitespace()
            .map(|bits| f64::from_bits(u64::from_str_radix(bits, 16).expect("binary64 hex")))
            .collect::<Vec<_>>();
        let [
            value,
            offset,
            margin,
            scale,
            absolute,
            relative,
            first_cost,
            second_cost,
            second_integral,
        ] = values.as_slice()
        else {
            panic!("expected nine binary64 inputs");
        };
        let model = Model::new(ModelData {
            sense: Sense::Minimize,
            objective: vec![*first_cost, *second_cost],
            objective_offset: *offset,
            variables: Bounds::new(vec![0.0; 2], vec![1.0; 2]),
            kinds: vec![
                VariableKind::Integer,
                if *second_integral == 1.0 {
                    VariableKind::Integer
                } else {
                    VariableKind::Continuous
                },
            ],
            matrix: CsrMatrix::new(0, 2, vec![0], vec![], vec![]),
            rows: Bounds::new(vec![], vec![]),
        })
        .expect("valid fixture model");
        let detected = numerical_objective_spacing(&model).unwrap_or(0.0);
        let spacing = (*scale != 0.0).then(|| scale.recip());
        let improvement = numerical_upper_limit(*value, *offset, *margin, spacing, 0.0, 0.0);
        let gap = numerical_upper_limit(*value, *offset, *margin, spacing, *absolute, *relative);
        println!(
            "{:016x} {:016x} {:016x}",
            improvement.to_bits(),
            gap.to_bits(),
            detected.to_bits()
        );
    }
}

#[cfg(not(feature = "decision-capture"))]
fn main() {
    eprintln!("build this example with --features decision-capture");
    std::process::exit(2);
}
