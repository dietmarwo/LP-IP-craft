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

pub(crate) fn proofs_enabled() -> bool {
    enabled() || std::env::var_os("LPIP_STAGE0_FILE").is_some()
}

/// Replays the bound comparison used by the verified after-optimum cutoff.
/// Both inputs use the minimization orientation of the recorded search.
pub fn replay_verified_cutoff(bound: f64, cutoff: f64) -> bool {
    crate::verified_cutoff(bound, cutoff)
}

/// Determine the objective spacing admitted by the production lattice guard.
pub fn numerical_objective_spacing(model: &Model) -> Option<f64> {
    crate::cutoff_policy::objective_lattice(model)
}

/// Evaluate the Stage 1 improvement or requested-gap threshold in oriented
/// original objective units for a standalone differential replay.
pub fn numerical_upper_limit(
    objective: f64,
    offset: f64,
    margin: f64,
    spacing: Option<f64>,
    absolute_gap: f64,
    relative_gap: f64,
) -> f64 {
    crate::cutoff_policy::limit(
        objective,
        offset,
        margin,
        spacing,
        absolute_gap,
        relative_gap,
    )
}

/// Drops the proofs of the previous node.
pub(crate) fn begin_node() {
    PENDING.with(|p| p.borrow_mut().clear());
}

pub(crate) fn push(proof: Proof) {
    if proofs_enabled() {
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

pub(crate) fn root_lp_shape(columns: usize, rows: usize) {
    write_to("LPIP_LAYER_SEARCH_SHAPE", || {
        format!("{{\"columns\":{columns},\"rows\":{rows}}}")
    });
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

pub(crate) fn write_to(variable: &str, record: impl FnOnce() -> String) {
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
    write_to(variable, || model_json(kind, model));
}

fn model_json(kind: &str, model: &Model) -> String {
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

const STAGE4_FILE: &str = "LPIP_STAGE4_FILE";

pub(crate) fn stage4_point(
    round: usize,
    model: &Model,
    lp: &crate::lp::Lp,
    point: &[f64],
    duals: &lp_ip_craft::Duals,
    bound: Option<f64>,
    feasibility: f64,
) {
    write_to(STAGE4_FILE, || {
        let bound = bound.map_or_else(|| "null".into(), hex);
        format!(
            "{{\"schema\":1,\"kind\":\"lp\",\"round\":{round},\"state\":{},\"point\":{},\"bound\":{bound},\"feasibility\":{},\"row_duals\":{},\"reduced_costs\":{},\"basis\":{}}}",
            model_json("root", model),
            floats(point),
            hex(feasibility),
            floats(&duals.row_duals),
            floats(&duals.reduced_costs),
            lp.decision_basis_json(),
        )
    });
}

fn stage4_cut_json(cut: &crate::certified_cuts::Cut) -> String {
    let terms: Vec<_> = cut
        .terms
        .iter()
        .map(|(column, coefficient)| format!("[{column},{}]", hex(*coefficient)))
        .collect();
    format!(
        "{{\"family\":\"{}\",\"terms\":[{}],\"rhs\":{}}}",
        cut.family,
        terms.join(","),
        hex(cut.rhs),
    )
}

pub(crate) fn stage4_source(sources: &[(usize, f64, f64)], cut: &crate::certified_cuts::Cut) {
    write_to(STAGE4_FILE, || {
        let sources: Vec<_> = sources
            .iter()
            .map(|(row, sign, weight)| format!("[{row},{sign},{}]", hex(*weight)))
            .collect();
        format!(
            "{{\"schema\":1,\"kind\":\"source\",\"sources\":[{}],\"cut\":{}}}",
            sources.join(","),
            stage4_cut_json(cut),
        )
    });
}

pub(crate) fn stage4_cuts(kind: &str, cuts: &[crate::certified_cuts::Cut], point: &[f64]) {
    write_to(STAGE4_FILE, || {
        let rows: Vec<_> = cuts
            .iter()
            .map(|cut| {
                format!(
                    "{{\"efficacy\":{},\"cut\":{}}}",
                    hex(crate::certified_cuts::unmetered_efficacy(cut, point)),
                    stage4_cut_json(cut),
                )
            })
            .collect();
        format!(
            "{{\"schema\":1,\"kind\":\"{kind}\",\"cuts\":[{}]}}",
            rows.join(",")
        )
    });
}

fn option_hex(value: f64) -> String {
    if value.is_finite() {
        hex(value)
    } else {
        "null".into()
    }
}

fn stage0_model_json(kind: &str, model: &Model) -> String {
    let mut json = model_json(kind, model);
    json.pop();
    let kinds: Vec<_> = model.kinds().iter().map(|kind| kind.as_str()).collect();
    let _ = write!(json, ",\"kinds\":{kinds:?}}}");
    json
}

pub(crate) fn stage0_search(model: &Model, original: &Model, options: &lp_ip_craft::Options) {
    write_to("LPIP_STAGE0_FILE", || {
        let t = &options.tolerances;
        format!(
            "{{\"kind\":\"search\",\"model\":{},\"original_model\":{},\"tolerances\":{{\"feasibility\":{},\"integrality\":{}}}}}",
            stage0_model_json("working", model),
            stage0_model_json("original", original),
            hex(t.feasibility),
            hex(t.integrality),
        )
    });
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn candidate(
    model: &Model,
    point: &[f64],
    options: &lp_ip_craft::Options,
    pool: &crate::Incumbents<'_, '_>,
    node: u64,
    source: &str,
    decision: &str,
    previous: f64,
) {
    write_to("LPIP_STAGE0_FILE", || {
        let evaluation = evaluation_json(pool.original_model, point, options);
        let upper = |v| option_hex(crate::oriented(model, v));
        let witness = pool
            .certified
            .as_ref()
            .map_or_else(|| "null".into(), |(x, _)| floats(x));
        format!(
            "{{\"kind\":\"candidate\",\"node\":{node},\"source\":\"{source}\",\"decision\":\"{decision}\",\"pivots\":{},\"candidate\":{},\"original_evaluation\":{evaluation},\"original_admission_gate\":true,\"old_search_limit\":{},\"new_search_limit\":{},\"old_optimality_limit\":null,\"new_optimality_limit\":null,\"certified_point\":{witness}}}",
            pool.pivots,
            floats(point),
            upper(previous),
            upper(pool.upper),
        )
    });
}

fn evaluation_json(model: &Model, point: &[f64], options: &lp_ip_craft::Options) -> String {
    let checked = lp_ip_craft::check::evaluate(model, point, &options.tolerances).ok();
    checked.map_or_else(
        || "null".into(),
        |e| {
            let col_violation = model.variables().checked_violation(point).ok();
            let row_violation = model.rows().checked_violation(&e.row_activity).ok();
            format!(
                "{{\"objective\":{},\"row_activity\":{},\"primal_violation\":{},\"integrality_violation\":{},\"column_violation\":{},\"row_violation\":{},\"feasible\":{}}}",
                hex(e.objective),
                floats(&e.row_activity),
                hex(e.primal_violation),
                hex(e.integrality_violation),
                col_violation.map_or_else(|| "null".into(), hex),
                row_violation.map_or_else(|| "null".into(), hex),
                e.feasible_candidate
            )
        },
    )
}

pub(crate) fn rejected_start(model: &Model, point: &[f64], options: &lp_ip_craft::Options) {
    write_to("LPIP_STAGE0_FILE", || {
        let evaluation = evaluation_json(model, point, options);
        format!(
            "{{\"kind\":\"candidate\",\"node\":0,\"source\":\"start\",\"decision\":\"rejected\",\"checkpoint\":\"root_original_admission\",\"candidate\":{},\"original_evaluation\":{evaluation},\"original_admission_gate\":true,\"old_search_limit\":null,\"new_search_limit\":null,\"old_optimality_limit\":null,\"new_optimality_limit\":null}}",
            floats(point)
        )
    });
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn stage0_prune(
    node_index: u64,
    node: &crate::Node,
    model: &Model,
    bounds: &Bounds,
    lp: &crate::Lp,
    path: &str,
    bound: f64,
    pool: &crate::Incumbents<'_, '_>,
    pivots: u64,
) {
    write_to("LPIP_STAGE0_FILE", || {
        let mut ancestry = Vec::new();
        let mut branch = node.branch.as_deref();
        while let Some(change) = branch {
            ancestry.push(format!(
                "{{\"column\":{},\"lower\":{},\"upper\":{}}}",
                change.j,
                hex(change.lower),
                hex(change.upper)
            ));
            branch = change.parent.as_deref();
        }
        ancestry.reverse();
        let duals = lp.duals(model);
        let proof = pending_json(|p| p.source == path);
        format!(
            "{{\"kind\":\"prune\",\"decision\":\"pruned\",\"path\":\"{path}\",\"node\":{node_index},\"depth\":{},\"pivots\":{pivots},\"ancestry\":[{}],\"model\":{},\"node_domain\":{},\"bound\":{},\"cutoff\":{},\"lp_point\":{},\"row_duals\":{},\"reduced_costs\":{},\"basis_status\":{},\"proofs\":{proof}}}",
            node.depth,
            ancestry.join(","),
            stage0_model_json("active", model),
            boxed(bounds),
            hex(crate::oriented(model, bound)),
            hex(crate::oriented(model, pool.upper)),
            floats(&lp.point()),
            floats(&duals.row_duals),
            floats(&duals.reduced_costs),
            lp.decision_basis_json(),
        )
    });
}

/// Experimental replay of the serial HiGHS primal controller.
pub mod serial_primal;

/// Experimental replay of incumbent-conditioned root and tree proof steps.
pub mod serial_proof;
