use std::io::{BufRead, BufReader};
use std::path::Path;

use lp_ip_craft::{
    Bounds, CancellationToken, CsrMatrix, Model, ModelData, Sense, Tolerances, VariableKind,
    evaluate,
};
use lp_ip_craft_highs::simplex_ab::factory;
use lp_ip_craft_native::NativeOptions;
use lp_ip_craft_native::simplex_ab::{ReplayNode, replay_nodes};
use serde::Deserialize;

#[derive(Deserialize)]
struct Capture {
    cols: usize,
    rows: usize,
    start: Vec<usize>,
    index: Vec<usize>,
    value: Vec<String>,
    cost: Vec<String>,
    lower: Vec<String>,
    upper: Vec<String>,
    basis: Vec<usize>,
    order: Vec<usize>,
    weights: Vec<String>,
}

fn floats(hex: &[String]) -> Vec<f64> {
    hex.iter()
        .map(|x| f64::from_bits(u64::from_str_radix(x, 16).unwrap()))
        .collect()
}

impl Capture {
    fn same_lp(&self, next: &Self) -> bool {
        self.cols == next.cols
            && self.rows == next.rows
            && self.start == next.start
            && self.index == next.index
            && self.value == next.value
            && self.cost == next.cost
            && self.lower[self.cols..] == next.lower[next.cols..]
            && self.upper[self.cols..] == next.upper[next.cols..]
    }

    fn model(&self) -> Model {
        let values = floats(&self.value);
        let mut rows = vec![Vec::new(); self.rows];
        for col in 0..self.cols {
            for k in self.start[col]..self.start[col + 1] {
                rows[self.index[k]].push((col, values[k]));
            }
        }
        let mut indptr = vec![0];
        let (mut index, mut value) = (Vec::new(), Vec::new());
        for row in rows {
            for (j, a) in row {
                index.push(j);
                value.push(a);
            }
            indptr.push(index.len());
        }
        Model::new(ModelData {
            matrix: CsrMatrix::new(self.rows, self.cols, indptr, index, value),
            objective: floats(&self.cost),
            kinds: vec![VariableKind::Continuous; self.cols],
            // Each node applies its captured box before installing its basis.
            variables: Bounds::new(
                vec![f64::NEG_INFINITY; self.cols],
                vec![f64::INFINITY; self.cols],
            ),
            rows: Bounds::new(
                floats(&self.lower[self.cols..]),
                floats(&self.upper[self.cols..]),
            ),
            sense: Sense::Minimize,
            objective_offset: 0.,
        })
        .unwrap()
    }

    fn node(&self) -> ReplayNode {
        ReplayNode {
            bounds: Bounds::new(
                floats(&self.lower[..self.cols]),
                floats(&self.upper[..self.cols]),
            ),
            basis: self.basis.clone(),
            order: self.order.clone(),
            weights: floats(&self.weights),
        }
    }
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let path = std::env::args_os()
        .nth(1)
        .ok_or("expected a node capture JSONL path")?;
    let repeats: usize = std::env::args()
        .nth(2)
        .unwrap_or_else(|| "1".into())
        .parse()?;
    let capture = BufReader::new(std::fs::File::open(Path::new(&path))?)
        .lines()
        .map(|line| -> Result<Capture, Box<dyn std::error::Error>> {
            Ok(serde_json::from_str(&line?)?)
        })
        .collect::<Result<Vec<_>, _>>()?;
    let settings = NativeOptions::default();
    let cancel = CancellationToken::default();
    let tolerances = Tolerances::default();
    println!(
        "repeat,engine,node,status,pivots,preparation_seconds,lp_seconds,verified_bound,objective,max_primal_violation"
    );
    for repeat in 0..repeats {
        let mut engines = [
            ("native", None),
            (
                "highs-rust",
                Some(factory as lp_ip_craft_native::simplex_ab::Factory),
            ),
        ];
        if repeat % 2 == 1 {
            engines.reverse();
        }
        for (engine, factory) in engines {
            let mut first = 0;
            while first < capture.len() {
                let mut end = first + 1;
                while end < capture.len() && capture[first].same_lp(&capture[end]) {
                    end += 1;
                }
                let model = capture[first].model();
                let nodes: Vec<_> = capture[first..end].iter().map(Capture::node).collect();
                for (i, step) in replay_nodes(&model, &nodes, &settings, &cancel, factory)?
                    .into_iter()
                    .enumerate()
                {
                    let preparation_seconds = step.preparation_seconds;
                    let step = step.lp;
                    let violation = if let Some(point) = &step.point {
                        let evaluation = evaluate(&model, point, &tolerances)?;
                        Some(
                            evaluation
                                .primal_violation
                                .max(step.bounds.checked_violation(point)?),
                        )
                    } else {
                        None
                    };
                    let opt = |v: Option<f64>| v.map_or_else(String::new, |v| v.to_string());
                    println!(
                        "{repeat},{engine},{},{:?},{},{preparation_seconds},{},{},{},{}",
                        first + i,
                        step.status,
                        step.pivots,
                        step.lp_seconds,
                        opt(step.safe_bound.or(step.farkas_margin)),
                        opt(step.objective),
                        opt(violation)
                    );
                }
                first = end;
            }
        }
    }
    Ok(())
}
