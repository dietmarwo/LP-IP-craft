//! Differential driver for the HiGHS representation layer.
use lp_ip_craft::Sense;
use lp_ip_craft_native::highs_layers::{HiGhsLp, Orientation, ScaleStrategy, SparseMatrix};
use std::io::{self, Read};
use std::str::SplitWhitespace;

fn read<T: std::str::FromStr>(it: &mut SplitWhitespace<'_>) -> T {
    it.next().and_then(|v| v.parse().ok()).expect("valid token")
}

fn floats(it: &mut SplitWhitespace<'_>) -> Vec<f64> {
    let count: usize = read(it);
    (0..count)
        .map(|_| f64::from_bits(u64::from_str_radix(it.next().unwrap(), 16).unwrap()))
        .collect()
}

fn integers(it: &mut SplitWhitespace<'_>) -> Vec<usize> {
    let count: usize = read(it);
    (0..count).map(|_| read(it)).collect()
}

fn line(key: &str, values: &[f64]) {
    print!("{key}");
    for v in values {
        print!(" {:x}", v.to_bits());
    }
    println!();
}

fn main() {
    let mut data = String::new();
    io::stdin().read_to_string(&mut data).expect("fixture");
    let mut tokens = data.split_whitespace();
    let columns = read(&mut tokens);
    let rows = read(&mut tokens);
    let orientation = match read::<i32>(&mut tokens) {
        1 => Orientation::Columnwise,
        2 => Orientation::Rowwise,
        _ => panic!("unsupported matrix orientation"),
    };
    let sense_sign = read::<i32>(&mut tokens);
    let sense = match sense_sign {
        1 => Sense::Minimize,
        -1 => Sense::Maximize,
        _ => panic!("unsupported sense"),
    };
    let offset = f64::from_bits(u64::from_str_radix(tokens.next().unwrap(), 16).unwrap());
    let matrix = SparseMatrix {
        rows,
        columns,
        start: integers(&mut tokens),
        index: integers(&mut tokens),
        value: floats(&mut tokens),
        orientation,
    };
    let mut lp = HiGhsLp::new(
        matrix,
        sense,
        offset,
        floats(&mut tokens),
        [floats(&mut tokens), floats(&mut tokens)],
        [floats(&mut tokens), floats(&mut tokens)],
    );
    lp.matrix.set_orientation(Orientation::Columnwise);
    let count: usize = read(&mut tokens);
    for _ in 0..count {
        let key = read::<i32>(&mut tokens);
        let limit = read(&mut tokens);
        let changed = match key {
            -1 => {
                lp.unscale();
                false
            }
            n => lp.consider_scaling(
                match n {
                    0 => ScaleStrategy::Off,
                    1 => ScaleStrategy::Choose,
                    2 => ScaleStrategy::Equilibration,
                    3 => ScaleStrategy::ForcedEquilibration,
                    4 => ScaleStrategy::MaxValue,
                    _ => panic!("unsupported scale strategy"),
                },
                limit,
            ),
        };
        println!(
            "stage {} {} {} {sense_sign}",
            u8::from(changed),
            u8::from(lp.is_scaled()),
            lp.strategy() as u8
        );
        for (key, a) in [("start", &lp.matrix.start), ("index", &lp.matrix.index)] {
            print!("{key}");
            for value in a {
                print!(" {value}");
            }
            println!();
        }
        let (columns, rows) = lp.scaling();
        let (cost, lower, upper) = lp.working_vectors();
        for (key, a) in [
            ("value", lp.matrix.value.as_slice()),
            ("col-scale", columns),
            ("row-scale", rows),
            ("col-lower", &lp.column_lower),
            ("col-upper", &lp.column_upper),
            ("row-lower", &lp.row_lower),
            ("row-upper", &lp.row_upper),
            ("cost", &lp.cost),
            ("offset", &[lp.offset]),
            ("work-lower", &lower),
            ("work-upper", &upper),
            ("work-cost", &cost),
        ] {
            line(key, a);
        }
    }
    assert!(tokens.next().is_none());
}
