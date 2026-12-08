//! Read the pinned factor tape and verify serial Rust factor operations.
use lp_ip_craft_native::highs_layers::{
    Factor, FactorClock, FactorHint, IndexedVector, Orientation, SparseMatrix,
};
use std::fs::{self, File};
use std::io::{BufReader, Read};

struct Tape<R>(R);

impl<R: Read> Tape<R> {
    fn bytes<const N: usize>(&mut self) -> [u8; N] {
        let mut bytes = [0; N];
        self.0.read_exact(&mut bytes).expect("valid factor fixture");
        bytes
    }
    fn u64(&mut self) -> u64 {
        u64::from_le_bytes(self.bytes())
    }
    fn i32(&mut self) -> i32 {
        i32::from_le_bytes(self.bytes())
    }
    fn f64(&mut self) -> f64 {
        f64::from_le_bytes(self.bytes())
    }

    fn vec<T>(&mut self, read: fn(&mut Self) -> T) -> Vec<T> {
        let size = self.u64();
        assert!(size <= 20_000_000);
        (0..size).map(|_| read(self)).collect()
    }

    fn indices(&mut self) -> Vec<usize> {
        self.vec(|r| r.i32() as u32 as usize)
    }

    fn factor(&mut self, entries: i64) -> Factor {
        Factor {
            l_pivot_index: self.vec(Self::i32),
            l_pivot_lookup: self.indices(),
            l_start: self.indices(),
            l_index: self.indices(),
            l_value: self.vec(Self::f64),
            lr_start: self.indices(),
            lr_index: self.indices(),
            lr_value: self.vec(Self::f64),
            u_pivot_lookup: self.indices(),
            u_pivot_index: self.vec(Self::i32),
            u_pivot_value: self.vec(Self::f64),
            u_start: self.indices(),
            u_end: self.indices(),
            u_index: self.indices(),
            u_value: self.vec(Self::f64),
            ur_start: self.indices(),
            ur_end: self.indices(),
            ur_space: self.indices(),
            ur_index: self.indices(),
            ur_value: self.vec(Self::f64),
            pf_start: self.indices(),
            pf_index: self.indices(),
            pf_value: self.vec(Self::f64),
            pf_pivot_index: self.indices(),
            pf_pivot_value: self.vec(Self::f64),
            u_entries: entries,
        }
    }
}

const OFFSET: u64 = 14695981039346656037;
fn mix(sum: &mut u64, v: u64) {
    *sum = (*sum ^ v).wrapping_mul(1099511628211);
}
fn nums<T>(sum: &mut u64, data: &[T], bits: impl Fn(&T) -> u64) {
    mix(sum, data.len() as u64);
    for v in data {
        mix(sum, bits(v));
    }
}

fn hash_factor(f: &Factor) -> u64 {
    let mut sum = OFFSET;
    macro_rules! fields {
        () => {};
        (i $field:ident, $($rest:tt)*) => {
            nums(&mut sum, &f.$field, |x| *x as u32 as u64);
            fields!($($rest)*);
        };
        (d $field:ident, $($rest:tt)*) => {
            nums(&mut sum, &f.$field, |x| x.to_bits());
            fields!($($rest)*);
        };
    }
    fields!(
        i l_pivot_index, i l_pivot_lookup, i l_start, i l_index, d l_value,
        i lr_start, i lr_index, d lr_value,
        i u_pivot_lookup, i u_pivot_index, d u_pivot_value,
        i u_start, i u_end, i u_index, d u_value,
        i ur_start, i ur_end, i ur_space,
    );
    let (index, values) = live_row_storage(f);
    nums(&mut sum, &index, |x| *x as u32 as u64);
    nums(&mut sum, &values, |x| x.to_bits());
    fields!(
        i pf_start, i pf_index, d pf_value, i pf_pivot_index, d pf_pivot_value,
    );
    sum
}

fn live_row_storage(f: &Factor) -> (Vec<usize>, Vec<f64>) {
    let mut index = vec![0; f.ur_index.len()];
    let mut values = vec![0.0; f.ur_value.len()];
    for (j, &pivot) in f.u_pivot_index.iter().enumerate() {
        if pivot >= 0 {
            let live = f.ur_start[j]..f.ur_end[j];
            index[live.clone()].copy_from_slice(&f.ur_index[live.clone()]);
            values[live.clone()].copy_from_slice(&f.ur_value[live]);
        }
    }
    (index, values)
}

fn compare_basis(native: &Factor, expected: &Factor, event: usize) {
    macro_rules! fields {
        ($($field:ident),+ $(,)?) => {
            $(assert_eq!(native.$field.len(), expected.$field.len(),
                         "{} length at {event}", stringify!($field));
              for (i, (got, want)) in native.$field.iter().zip(&expected.$field).enumerate() {
                  assert_eq!(got, want, "{}[{i}] at {event}", stringify!($field));
              })+
        };
    }
    fields!(
        l_pivot_index,
        l_pivot_lookup,
        l_start,
        l_index,
        lr_start,
        lr_index,
        u_pivot_lookup,
        u_pivot_index,
        u_start,
        u_end,
        u_index,
        ur_start,
        ur_end,
        ur_space,
        pf_start,
        pf_index,
        pf_pivot_index
    );
    assert_eq!(native.u_entries, expected.u_entries, "U entries at {event}");
    assert_eq!(
        hash_factor(native),
        hash_factor(expected),
        "basis values at {event}"
    );
}

fn hash_vector(result: &IndexedVector) -> (u64, u64) {
    let mut sum = OFFSET;
    nums(&mut sum, &result.values, |x| x.to_bits());
    for &i in &result.index {
        mix(&mut sum, i as u64);
    }
    let mut pack = 0;
    if !result.pack_requested && !result.pack_index.is_empty() {
        pack = OFFSET;
        for (&i, &v) in result.pack_index.iter().zip(&result.pack_value) {
            mix(&mut pack, i as u64);
            mix(&mut pack, v.to_bits());
        }
    }
    (sum, pack)
}

fn scaled_matrix(path: std::ffi::OsString) -> (Vec<usize>, Vec<usize>, Vec<f64>) {
    let data = fs::read_to_string(path).expect("stage 1 output");
    let mut lines = data.lines().skip(15);
    let header = lines.next().expect("first applied scaling");
    assert_eq!(header, "stage 1 1 3 1", "expected scaled scheduling parent");
    let mut integer_line = |label| {
        let mut tokens = lines.next().unwrap().split_whitespace();
        assert_eq!(tokens.next(), Some(label));
        tokens.map(|t| t.parse().unwrap()).collect()
    };
    let start = integer_line("start");
    let index = integer_line("index");
    let mut values = lines.next().unwrap().split_whitespace();
    assert_eq!(values.next(), Some("value"));
    let values = values
        .map(|t| f64::from_bits(u64::from_str_radix(t, 16).unwrap()))
        .collect();
    (start, index, values)
}

fn main() {
    let mut args = std::env::args_os().skip(1);
    let path = args.next().expect("factor tape");
    let input = args.next();
    let probes = input.as_deref() == Some(std::ffi::OsStr::new("--probes"));
    let composed = if probes {
        None
    } else {
        input.map(scaled_matrix)
    };
    assert!(
        args.next().is_none(),
        "expected a tape and optional Stage 1 output"
    );
    let mut tape = Tape(BufReader::new(File::open(path).unwrap()));
    let mut basis = None;
    let mut build = None;
    let mut clock = FactorClock::default();
    let mut hints = Vec::new();
    let mut clock_checks = 0;
    let mut events = 0;
    let mut inversions = 0;
    let mut ftrans = 0;
    let mut btrans = 0;
    let mut updates = 0;
    loop {
        let mut tag = [0];
        let size = tape.0.read(&mut tag).unwrap();
        if size == 0 {
            break;
        }
        events += 1;
        match tag[0] {
            b'A' => {
                let columns = tape.i32() as usize;
                let rows = tape.i32() as usize;
                let threshold = tape.f64();
                let tolerance = tape.f64();
                let hinted = tape.bytes::<1>()[0];
                assert_eq!(hinted, 0, "hinted refactor at {events}");
                let basics = tape.indices();
                let mut matrix = SparseMatrix {
                    rows,
                    columns,
                    start: tape.indices(),
                    index: tape.indices(),
                    value: tape.vec(Tape::f64),
                    orientation: Orientation::Columnwise,
                };
                if let Some((start, index, values)) = &composed {
                    assert_eq!(&matrix.start, start, "composed matrix starts at {events}");
                    assert_eq!(&matrix.index, index, "composed matrix indices at {events}");
                    assert_eq!(
                        matrix.value.len(),
                        values.len(),
                        "composed nonzeros at {events}"
                    );
                    for (i, (captured, native)) in matrix.value.iter().zip(values).enumerate() {
                        assert_eq!(
                            captured.to_bits(),
                            native.to_bits(),
                            "composed value {i} at {events}"
                        );
                    }
                    matrix.start.clone_from(start);
                    matrix.index.clone_from(index);
                    matrix.value.clone_from(values);
                }
                if !probes {
                    assert_eq!(
                        hints.len(),
                        inversions,
                        "unexpected factor build boundary at {events}"
                    );
                }
                build = Some(
                    Factor::build(&matrix, &basics, threshold, tolerance)
                        .unwrap_or_else(|| panic!("Rust basis build failed at {events}")),
                );
            }
            b'I' => {
                let mode = tape.i32();
                assert_eq!(mode, 1, "reference used a different update method");
                let rows = tape.i32() as usize;
                let entries = i64::from(tape.i32());
                let from_refactor = tape.bytes::<1>()[0];
                let ticks = tape.f64();
                assert_eq!(tape.i32(), 0, "rank deficiency at {events}");
                let ordered_basics = tape.indices();
                assert_eq!(ordered_basics.len(), rows);
                let expected = tape.factor(entries);
                let rust = build.take().expect("native basis assembled from matrix");
                compare_basis(&rust.factor, &expected, events);
                for (i, (&got, &want)) in rust.basics.iter().zip(&ordered_basics).enumerate() {
                    assert_eq!(got, want, "basic column at row {i}, event {events}");
                }
                assert_eq!(
                    rust.ticks.to_bits(),
                    ticks.to_bits(),
                    "build ticks at {events}"
                );
                clock = FactorClock {
                    build_ticks: rust.ticks,
                    ..FactorClock::default()
                };
                basis = Some(rust.factor);
                inversions += 1;
                println!(
                    "checkpoint={inversions} rows={rows} event={events} hinted={from_refactor} ticks={ticks}"
                );
            }
            b'F' | b'B' => {
                let f = basis.as_ref().expect("reference factor checkpoint");
                let density = tape.f64();
                let count = tape.i32();
                let pack_requested = tape.bytes::<1>()[0] != 0;
                let ticks = tape.f64();
                let index = if count < 0 { vec![] } else { tape.indices() };
                let positions = tape.indices();
                let nonzeros = tape.vec(Tape::f64);
                let pack_index = tape.indices();
                let pack_value = tape.vec(Tape::f64);
                let mut values = vec![0.; f.l_pivot_index.len()];
                for (i, x) in positions.into_iter().zip(nonzeros) {
                    values[i] = x;
                }
                let mut rhs = IndexedVector {
                    index,
                    values,
                    dense: count < 0,
                    pack_requested,
                    pack_index,
                    pack_value,
                    ticks,
                };
                if tag[0] == b'F' {
                    ftrans += 1;
                    f.ftran(&mut rhs, density);
                } else {
                    btrans += 1;
                    f.btran(&mut rhs, density);
                }
                let expected_count = tape.i32();
                let expected_ticks = tape.f64();
                let expected_hash = tape.u64();
                let expected_pack = tape.i32();
                let expected_pack_hash = tape.u64();
                assert_eq!(
                    rhs.index.len() as i32,
                    expected_count,
                    "index count at {events}"
                );
                assert_eq!(rhs.ticks, expected_ticks, "ticks at {events}");
                assert_eq!(
                    rhs.pack_index.len() as i32,
                    expected_pack,
                    "pack count at {events}"
                );
                let (value_hash, pack_hash) = hash_vector(&rhs);
                assert_eq!(
                    value_hash, expected_hash,
                    "value/index ordering at {events}"
                );
                assert_eq!(pack_hash, expected_pack_hash, "packed values at {events}");
            }
            b'U' => {
                let f = basis.as_mut().expect("reference factor checkpoint");
                let row = tape.i32() as usize;
                let alpha = tape.f64();
                let col_index = tape.indices();
                let col_value = tape.vec(Tape::f64);
                let row_index = tape.indices();
                let row_value = tape.vec(Tape::f64);
                f.update(row, alpha, &col_index, &col_value, &row_index, &row_value);
                assert_eq!(
                    f.u_entries,
                    i64::from(tape.i32()),
                    "update count at {events}"
                );
                assert_eq!(
                    hash_factor(f),
                    tape.u64(),
                    "factor state after update at {events}"
                );
                updates += 1;
            }
            b'W' => clock.charge(tape.f64(), tape.f64()),
            b'C' => {
                let iteration = tape.i32();
                let count = tape.i32();
                let limit = tape.i32() as usize;
                let build_ticks = tape.f64();
                let total_ticks = tape.f64();
                let hint = tape.i32();
                let predicted = clock.updated(limit);
                assert_eq!(clock.updates as i32, count, "cycle updates at {events}");
                assert_eq!(
                    clock.build_ticks.to_bits(),
                    build_ticks.to_bits(),
                    "clock build at {events}"
                );
                assert_eq!(
                    clock.total_ticks.to_bits(),
                    total_ticks.to_bits(),
                    "clock total at {events}"
                );
                assert_eq!(predicted as i32, hint, "reinversion hint at {events}");
                if predicted != FactorHint::None {
                    hints.push(iteration);
                    println!(
                        "reinversion iteration={iteration} hint={predicted:?} ticks={total_ticks}"
                    );
                }
                clock_checks += 1;
            }
            other => panic!("unknown factor tape event {other} at {events}"),
        }
    }
    assert!(inversions > 0 && ftrans > 0 && btrans > 0 && build.is_none());
    if !probes {
        assert!(updates > 0, "missing factor updates");
        assert_eq!(inversions - 1, hints.len(), "unconsumed reinversion hint");
    }
    assert_eq!(updates, clock_checks, "unverified update hints");
    println!(
        "events={events} checkpoints={inversions} ftran={ftrans} btran={btrans} updates={updates}"
    );
    println!(
        "clock_checks={clock_checks} reinversions={hints:?} composed={}",
        composed.is_some()
    );
}
