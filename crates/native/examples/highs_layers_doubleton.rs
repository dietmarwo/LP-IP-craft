//! Compare the doubleton equation branch and bound transfers to pinned HiGHS.
use lp_ip_craft_native::highs_layers::{DoubletonColumn, doubleton_decision};

fn input(tokens: &[&str], at: usize) -> DoubletonColumn {
    let i = if at == 0 { 7 } else { 9 };
    DoubletonColumn {
        index: tokens[at + 1].parse().unwrap(),
        count: tokens[at + 3].parse().unwrap(),
        coefficient: tokens[at + 5].parse().unwrap(),
        lower: tokens[i + 1].parse().unwrap(),
        upper: tokens[i + 2].parse().unwrap(),
    }
}

fn main() {
    let path = std::env::args_os().nth(1).expect("doubleton decisions");
    let data = std::fs::read_to_string(path).unwrap();
    let mut current = None;
    let mut cases = 0;
    for line in data.lines() {
        let mut tokens = line.split_whitespace();
        match tokens.next() {
            Some("doubleton-input") => {
                let tokens: Vec<_> = tokens.collect();
                let row = tokens[0].parse::<usize>().unwrap();
                let rhs = tokens[7].parse().unwrap();
                current = Some((
                    row,
                    doubleton_decision(input(&tokens, 0), input(&tokens, 1), rhs, 1e-7),
                ));
            }
            Some("doubleton") => {
                let (row, decision) = current.take().expect("recorded doubleton input");
                let integer = |v: Option<&str>| v.unwrap().parse::<usize>().unwrap();
                let number = |v: Option<&str>| v.unwrap().parse::<f64>().unwrap();
                assert_eq!(integer(tokens.next()), row);
                assert_eq!(
                    integer(tokens.next()),
                    decision.eliminated.index,
                    "eliminated column at row {row}"
                );
                assert_eq!(
                    integer(tokens.next()),
                    decision.retained.index,
                    "retained column at row {row}"
                );
                assert_eq!(
                    number(tokens.next()).to_bits(),
                    decision.eliminated.coefficient.to_bits()
                );
                assert_eq!(
                    number(tokens.next()).to_bits(),
                    decision.retained.coefficient.to_bits()
                );
                let rhs = number(tokens.next());
                assert_eq!(
                    (rhs / decision.eliminated.coefficient).to_bits(),
                    decision.constant.to_bits()
                );
                assert_eq!(
                    integer(tokens.next()) != 0,
                    decision.lower_tightened,
                    "lower bound changed at row {row}"
                );
                assert_eq!(
                    integer(tokens.next()) != 0,
                    decision.upper_tightened,
                    "upper bound changed at row {row}"
                );
                assert_eq!(
                    number(tokens.next()).to_bits(),
                    decision.lower.to_bits(),
                    "tightened lower bound at row {row}"
                );
                assert_eq!(
                    number(tokens.next()).to_bits(),
                    decision.upper.to_bits(),
                    "tightened upper bound at row {row}"
                );
                cases += 1;
            }
            Some(
                "row" | "col" | "zero-singleton" | "fixed-lower" | "fixed-upper" | "free-singleton"
                | "main-singleton" | "main-redundant" | "implied-equation" | "parallel-row",
            ) => {}
            other => panic!("unexpected row reduction {other:?}"),
        }
    }
    assert!(cases > 0 && current.is_none());
    println!("doubleton_decisions={cases}");
}
