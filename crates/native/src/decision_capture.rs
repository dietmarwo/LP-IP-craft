//! Optional capture of search decisions for exact external checks.
//!
//! Enable the `decision-capture` feature and set `LPIP_DECISION_FILE`; normal
//! builds contain no capture code. Each JSON line records one decision:
//!
//! - `fixings`: the fixings applied at a node (reduced-cost and probe proofs),
//!   with the box each proof covered;
//! - `probe_prune`: a child discarded by its probe bound;
//! - `cutoff`: a node discarded by its safe bound (in the simplex or after the
//!   optimum).
//!
//! Every double is written as its IEEE-754 bit pattern in hexadecimal, so a
//! reader can convert it to the exact rational it stands for. Objective
//! values are oriented (minimized). Capture is meant for small models.
use lp_ip_craft::{Bounds, Model, Sense};
use std::cell::RefCell;
use std::fmt::Write as _;
use std::io::Write as _;
use std::sync::Mutex;

/// The proof behind one decision, captured where the bound is computed.
pub(crate) struct Proof {
    /// `reduced_cost`, `probe`, `in_simplex` or `after_optimum`.
    pub source: &'static str,
    pub j: Option<usize>,
    /// `down` or `up` for probes; `lower` or `upper` (the fixed value's end)
    /// for reduced-cost fixings.
    pub side: Option<&'static str>,
    pub value: Option<f64>,
    /// Index among the fixings accepted earlier in the same call.
    pub sequence: Option<usize>,
    /// The box handed to the bound routine.
    pub lower: Vec<f64>,
    pub upper: Vec<f64>,
    /// The value compared with the incumbent; `+inf` for a verified
    /// infeasible LP.
    pub bound: f64,
    /// The safe bound before lattice rounding, when it differs.
    pub raw: Option<f64>,
    pub row_duals: Vec<f64>,
}

thread_local! {
    static PENDING: RefCell<Vec<Proof>> = const { RefCell::new(Vec::new()) };
}
static FILE: Mutex<Option<(std::ffi::OsString, std::fs::File)>> = Mutex::new(None);

pub(crate) fn enabled() -> bool {
    std::env::var_os("LPIP_DECISION_FILE").is_some()
}

/// Drops the proofs of the previous node.
pub(crate) fn begin_node() {
    PENDING.with(|p| p.borrow_mut().clear());
}

pub(crate) fn push(proof: Proof) {
    if enabled() {
        PENDING.with(|p| p.borrow_mut().push(proof));
    }
}

/// The JSON of the pending proofs that satisfy `keep`.
pub(crate) fn pending_json(keep: impl Fn(&Proof) -> bool) -> String {
    PENDING.with(|p| {
        let items: Vec<String> = p
            .borrow()
            .iter()
            .filter(|q| keep(q))
            .map(proof_json)
            .collect();
        format!("[{}]", items.join(","))
    })
}

pub(crate) fn hex(v: f64) -> String {
    format!("\"{:016x}\"", v.to_bits())
}

pub(crate) fn floats(values: &[f64]) -> String {
    let mut out = String::from("[");
    for (k, v) in values.iter().enumerate() {
        if k > 0 {
            out.push(',');
        }
        out.push_str(&hex(*v));
    }
    out.push(']');
    out
}

pub(crate) fn boxed(bounds: &Bounds) -> String {
    format!(
        "{{\"lower\":{},\"upper\":{}}}",
        floats(&bounds.lower),
        floats(&bounds.upper)
    )
}

fn proof_json(p: &Proof) -> String {
    let mut s = format!("{{\"source\":\"{}\"", p.source);
    if let Some(j) = p.j {
        let _ = write!(s, ",\"j\":{j}");
    }
    if let Some(side) = p.side {
        let _ = write!(s, ",\"side\":\"{side}\"");
    }
    if let Some(v) = p.value {
        let _ = write!(s, ",\"value\":{}", hex(v));
    }
    if let Some(k) = p.sequence {
        let _ = write!(s, ",\"sequence\":{k}");
    }
    let _ = write!(
        s,
        ",\"box\":{{\"lower\":{},\"upper\":{}}},\"bound\":{}",
        floats(&p.lower),
        floats(&p.upper),
        hex(p.bound)
    );
    if let Some(r) = p.raw {
        let _ = write!(s, ",\"raw_bound\":{}", hex(r));
    }
    let _ = write!(s, ",\"row_duals\":{}}}", floats(&p.row_duals));
    s
}

/// Common fields of a decision: where it was taken and against what.
pub(crate) fn context(
    node: u64,
    depth: usize,
    node_box: &Bounds,
    upper: f64,
    incumbent: Option<&[f64]>,
    model: &Model,
) -> String {
    format!(
        "\"node\":{node},\"depth\":{depth},\"rows\":{},\"node_box\":{},\"incumbent_upper\":{},\"incumbent\":{}",
        model.m(),
        boxed(node_box),
        hex(upper),
        incumbent.map_or_else(|| "null".into(), floats)
    )
}

/// Appends one JSON line to `LPIP_DECISION_FILE`.
pub(crate) fn write(kind: &str, body: String) {
    let Some(path) = std::env::var_os("LPIP_DECISION_FILE") else {
        return;
    };
    let mut file = FILE.lock().unwrap_or_else(|e| e.into_inner());
    if file.as_ref().is_none_or(|(open, _)| *open != path) {
        *file = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&path)
            .ok()
            .map(|f| (path, f));
    }
    if let Some((_, f)) = file.as_mut() {
        let _ = writeln!(f, "{{\"kind\":\"{kind}\",{body}}}");
        let _ = f.flush();
    }
}

/// One line per search: the column space and orientation of the records.
pub(crate) fn search_header(model: &Model, original: &Model, lattice: bool, tree_lattice: bool) {
    write(
        "search",
        format!(
            "\"n\":{},\"m\":{},\"original_n\":{},\"original_m\":{},\"sense\":\"{}\",\"objective_lattice\":{lattice},\"tree_lattice\":{tree_lattice}",
            model.n(),
            model.m(),
            original.n(),
            original.m(),
            if model.sense() == Sense::Minimize {
                "minimize"
            } else {
                "maximize"
            }
        ),
    );
}

/// Capture improved feasible candidates on diagnostic builds for witness replay.
pub(crate) fn incumbent(node: u64, source: &str, objective: f64, cutoff: f64, point: &[f64]) {
    write_to("LPIP_INCUMBENT_FILE", || {
        format!(
            "{{\"node\":{node},\"source\":\"{source}\",\"objective\":{},\"cutoff\":{},\"point\":{}}}",
            hex(objective),
            hex(cutoff),
            floats(point)
        )
    });
}

pub(crate) fn rational_witness(
    model: &Model,
    point: &[crate::rational::Rat],
    upper: f64,
    method: &str,
) {
    write_to("LPIP_RATIONAL_WITNESS_FILE", || {
        let mut record = format!(
            "{{\"rows\":{},\"columns\":{},\"nonzeros\":{},\"method\":\"{method}\",\"oriented_upper\":{},\"ratios\":[",
            model.m(),
            model.n(),
            model.nnz(),
            hex(upper),
        );
        for (j, value) in point.iter().enumerate() {
            if j != 0 {
                record.push(',');
            }
            let (negative, numerator, denominator) = value.witness_words();
            let _ = write!(record, "[{negative},{numerator:?},{denominator:?}]");
        }
        record.push_str("]}");
        record
    });
}

/// Original-coordinate node box and vectors used by the independent LP checker.
pub(crate) fn node_residual_record(
    variable: &str,
    node: u64,
    depth: usize,
    bounds: &Bounds,
    point: &[f64],
    duals: &lp_ip_craft::Duals,
) {
    write_to(variable, || {
        format!(
            "{{\"node\":{node},\"depth\":{depth},\"box\":{},\"point\":{},\"row_duals\":{},\"reduced_costs\":{}}}",
            boxed(bounds),
            floats(point),
            floats(&duals.row_duals),
            floats(&duals.reduced_costs)
        )
    });
}

fn write_to(variable: &str, record: impl FnOnce() -> String) {
    if let Some(path) = std::env::var_os(variable) {
        if let Ok(mut file) = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(path)
        {
            let _ = writeln!(file, "{}", record());
        }
    }
}

/// A frozen CSR snapshot in solver coordinates for exact diagnostic replay.
pub(crate) fn model_record(variable: &str, kind: &str, model: &Model) {
    write_to(variable, || {
        let a = model.matrix();
        let sense = if model.sense() == Sense::Minimize {
            "minimize"
        } else {
            "maximize"
        };
        format!(
            "{{\"kind\":\"{kind}\",\"sense\":\"{sense}\",\"objective\":{},\"offset\":{},\"box\":{},\"rows\":{},\"indptr\":{:?},\"indices\":{:?},\"values\":{}}}",
            floats(model.objective()),
            hex(model.objective_offset()),
            boxed(model.variables()),
            boxed(model.rows()),
            a.pattern.indptr,
            a.pattern.indices,
            floats(&a.values)
        )
    });
}

pub(crate) fn window_batch(round: usize, pivots: u64, cuts: &[crate::certified_cuts::Cut]) {
    write_to("LPIP_WINDOW_FILE", || {
        let rows: Vec<_> = cuts
            .iter()
            .map(|cut| {
                let terms: Vec<_> = cut
                    .terms
                    .iter()
                    .map(|(j, c)| format!("[{j},{c}]"))
                    .collect();
                format!("[[{}],{}]", terms.join(","), cut.rhs)
            })
            .collect();
        format!(
            "{{\"kind\":\"batch\",\"round\":{round},\"pivots\":{pivots},\"cuts\":[{}]}}",
            rows.join(",")
        )
    });
}
