//! Run the same scalar comparison used by the live verified cutoff path.
use lp_ip_craft_native::decision_capture::replay_verified_cutoff;

fn main() {
    let args: Vec<_> = std::env::args().skip(1).collect();
    let [bound, cutoff] = args.as_slice() else {
        eprintln!("usage: stage0_cutoff ORIENTED_BOUND_BITS ORIENTED_CUTOFF_BITS");
        std::process::exit(2);
    };
    let decode = |bits| f64::from_bits(u64::from_str_radix(bits, 16).expect("binary64 hex"));
    let decision = if replay_verified_cutoff(decode(bound), decode(cutoff)) {
        "pruned"
    } else {
        "kept"
    };
    println!("{decision}");
}
