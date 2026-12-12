mod clock;
mod lpip;
mod output;

pub(crate) use clock::monotonic_ns;
use clock::{install_stop_handlers, instant, STOP};
use output::{point_digest, sha256, Candidate, CandidateInfo, Output};
use serde::Deserialize;
use serde_json::{json, Value};
use std::cell::RefCell;
use std::ffi::OsString;
use std::fs;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};
use structure_primal::{
    propose, verify, Budget, Mode, Model, PortfolioConfig, Report, VerifiedPoint,
};

pub(crate) trait Hooks {
    fn phase(&self, name: &str, fields: Value);
    fn observed_start(&self, accepted: bool);
    fn point(&self, origin: &str, point: &[f64]);
}

pub(crate) struct SolveResult {
    pub(crate) status: String,
    pub(crate) point: Option<Vec<f64>>,
    pub(crate) bound: Option<f64>,
    pub(crate) nodes: Option<u64>,
}

const DEFAULT_WORK: u64 = 20_000_000;
const RETURN_RESERVE_NS: u64 = 35_000_000;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Backend {
    Lpip,
}

impl Backend {
    fn parse(value: &str) -> Result<Self, String> {
        match value {
            "lpip" => Ok(Self::Lpip),
            _ => Err("expected lpip for this build".into()),
        }
    }

    fn name(self) -> &'static str {
        match self {
            Self::Lpip => "lpip",
        }
    }

    fn control_unavailable(self) -> &'static str {
        match self {
            Self::Lpip => "LP-IP-craft exposes effort limits and shared root/search limits without a comparable independent heuristic time limit",
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Arm {
    A,
    B,
    C,
    D,
    E,
    F,
    G,
}

impl Arm {
    fn parse(value: &str) -> Result<Self, String> {
        match value {
            "A" => Ok(Self::A),
            "B" => Ok(Self::B),
            "C" => Ok(Self::C),
            "D" => Ok(Self::D),
            "E" => Ok(Self::E),
            "F" => Ok(Self::F),
            "G" => Ok(Self::G),
            _ => Err("expected experiment arm A through G".into()),
        }
    }

    fn mode(self, cap: Duration) -> Mode {
        if matches!(self, Self::A | Self::G) {
            return Mode::Off;
        }
        Mode::PortfolioConfigured(PortfolioConfig {
            time_limit: cap,
            scan_only: self == Self::B,
            first_only: self == Self::C,
            ..PortfolioConfig::default()
        })
    }
}

struct Args {
    backend: Backend,
    arm: Arm,
    model: PathBuf,
    deadline_ns: u64,
    seed: u64,
    cap: Duration,
    work: u64,
    prior: Option<PathBuf>,
    proposal_only: bool,
}

impl Args {
    fn parse(args: impl IntoIterator<Item = OsString>) -> Result<Self, String> {
        let mut args = args.into_iter().peekable();
        let proposal_only = args.peek().is_some_and(|arg| arg == "--proposal-only");
        if proposal_only {
            args.next();
        }
        let mut next = |name| args.next().ok_or_else(|| format!("missing {name}"));
        let backend = Backend::parse(&next("backend")?.to_string_lossy())?;
        let arm = Arm::parse(&next("arm")?.to_string_lossy())?;
        let model = PathBuf::from(next("model")?);
        let (deadline_ns, seed, cap, work) = if proposal_only {
            let work = parse_number(&next("work limit")?, "work limit")?;
            let cap = Duration::from_secs(3_600);
            let deadline_ns = monotonic_ns().saturating_add(nanos(cap));
            (deadline_ns, 0, cap, work)
        } else {
            let deadline_ns = parse_number(&next("absolute monotonic deadline")?, "deadline")?;
            let seed = parse_number(&next("seed")?, "seed")?;
            let cap_ms: f64 = parse_number(&next("cap in milliseconds")?, "cap")?;
            let cap = Duration::try_from_secs_f64(cap_ms / 1_000.0)
                .map_err(|_| "cap must be a nonnegative finite duration")?;
            (deadline_ns, seed, cap, DEFAULT_WORK)
        };
        let prior = args.next().map(PathBuf::from);
        if args.next().is_some() {
            return Err("unexpected arguments".into());
        }
        Ok(Self {
            backend,
            arm,
            model,
            deadline_ns,
            seed,
            cap,
            work,
            prior,
            proposal_only,
        })
    }
}

fn parse_number<T: std::str::FromStr>(field: &OsString, name: &str) -> Result<T, String> {
    field
        .to_str()
        .and_then(|value| value.parse().ok())
        .ok_or_else(|| format!("invalid {name}"))
}

fn nanos(value: Duration) -> u64 {
    u64::try_from(value.as_nanos()).unwrap_or(u64::MAX)
}

#[derive(Deserialize)]
struct Prior {
    model_fingerprint: String,
    point: Vec<f64>,
}

fn verified_prior(
    prior: &Prior,
    fingerprint: &str,
    model: &Model,
    budget: &mut Budget<'_>,
) -> Result<VerifiedPoint, String> {
    if prior.model_fingerprint != fingerprint {
        return Err("prior model fingerprint differs from the original CSR order".into());
    }
    verify(model, &prior.point, budget).map_err(|error| error.to_string())
}

struct State {
    next_id: u64,
    best: Option<Rc<Candidate>>,
    submitted: Option<CandidateInfo>,
    start_accepted: Option<bool>,
    improved: bool,
}

struct Trial {
    output: Rc<RefCell<Output>>,
    model: Model,
    deadline: Instant,
    deadline_ns: u64,
    state: RefCell<State>,
}

impl Trial {
    fn new(model: Model, args: &Args, output: Rc<RefCell<Output>>) -> Result<Self, String> {
        Ok(Self {
            output,
            model,
            deadline: instant(args.deadline_ns)?,
            deadline_ns: args.deadline_ns,
            state: RefCell::new(State {
                next_id: 0,
                best: None,
                submitted: None,
                start_accepted: None,
                improved: false,
            }),
        })
    }

    fn expired(&self) -> bool {
        STOP.load(Ordering::Relaxed) || monotonic_ns() >= self.deadline_ns
    }

    fn best(&self) -> Option<Rc<Candidate>> {
        self.state.borrow().best.clone()
    }

    fn add_candidate(
        &self,
        verified: VerifiedPoint,
        source: &'static str,
        origin: &str,
        delivery: Option<(&'static str, u64)>,
    ) {
        let mut state = self.state.borrow_mut();
        if let Some(best) = state.best.as_ref().filter(|best| {
            source == best.info.source && verified.values() == best.verified.values()
        }) {
            if let Some((checkpoint, deadline)) = delivery {
                self.output.borrow_mut().point(best, checkpoint, deadline);
            }
            return;
        }
        state.next_id += 1;
        let info = CandidateInfo {
            candidate_id: state.next_id,
            vector_digest: point_digest(verified.values()),
            source,
            origin: origin.to_owned(),
            objective: verified.objective(),
        };
        let mut fields = json!(info);
        let residual = verified.violations();
        fields["violations"] = json!({
            "bounds": residual.bounds,
            "integrality": residual.integrality,
            "rows": residual.rows,
        });
        self.phase("original_verified", fields);
        let candidate = Rc::new(Candidate { info, verified });
        let better = state.best.as_ref().is_none_or(|best| {
            candidate
                .verified
                .better_than(&best.verified, self.model.maximize)
        });
        if better {
            state.best = Some(candidate.clone());
            if source == "solver" && state.submitted.is_some() && !state.improved {
                state.improved = true;
                let mut fields = json!(candidate.info);
                fields["start_candidate_id"] =
                    json!(state.submitted.as_ref().unwrap().candidate_id);
                self.phase("first_backend_improvement", fields);
            }
        }
        if let Some((checkpoint, deadline)) = delivery {
            self.output
                .borrow_mut()
                .point(&candidate, checkpoint, deadline);
        }
    }

    fn read_prior(&self, path: &PathBuf, fingerprint: &str) {
        let started = Instant::now();
        let result = fs::read(path)
            .map_err(|error| error.to_string())
            .and_then(|contents| {
                serde_json::from_slice::<Prior>(&contents).map_err(|error| error.to_string())
            })
            .and_then(|prior| {
                let cancelled = || STOP.load(Ordering::Relaxed);
                let mut budget = Budget::new(self.deadline, u64::MAX).with_cancellation(&cancelled);
                verified_prior(&prior, fingerprint, &self.model, &mut budget)
            });
        match result {
            Ok(prior) => {
                self.phase(
                    "prior_verified",
                    json!({"duration_ns": nanos(started.elapsed())}),
                );
                self.add_candidate(
                    prior,
                    "prior",
                    "prior",
                    Some(("publication", self.deadline_ns)),
                );
            }
            Err(reason) => self.phase(
                "prior_rejected",
                json!({
                    "reason": reason,
                    "duration_ns": nanos(started.elapsed()),
                }),
            ),
        }
    }

    fn run_feature(&self, args: &Args) -> Result<(), String> {
        let mode = args.arm.mode(args.cap);
        if mode == Mode::Off || self.expired() {
            return Ok(());
        }
        let started_ns = monotonic_ns();
        let limit_ns = started_ns
            .saturating_add(nanos(args.cap))
            .min(self.deadline_ns);
        let cancelled = || STOP.load(Ordering::Relaxed);
        let mut budget = Budget::new(instant(limit_ns)?, args.work).with_cancellation(&cancelled);
        self.phase(
            "scan_start",
            json!({"cap_ns": nanos(args.cap), "work_limit": args.work}),
        );
        let delivery =
            (args.arm != Arm::E || args.proposal_only).then_some(("publication", limit_ns));
        let mut observer = |point: &VerifiedPoint| {
            self.phase(
                "candidate_built",
                json!({"origin": point.origin(), "verified": true}),
            );
            self.add_candidate(point.clone(), "portfolio", point.origin(), delivery);
        };
        let proposal = propose(&self.model, None, mode, &mut budget, &mut observer);
        match proposal {
            Ok(report) => self.feature_report(report, started_ns, limit_ns),
            Err(reason) => self.phase("feature_error", json!({"reason": reason})),
        }
        Ok(())
    }

    fn feature_report(&self, report: Report, started_ns: u64, limit_ns: u64) {
        self.phase(
            "scan_end",
            json!({
                "started_ns": started_ns,
                "duration_ns": nanos(report.scan_elapsed),
                "normalization_ns": nanos(report.normalization_elapsed),
                "validation_ns": nanos(report.validation_elapsed),
                "groups": report.groups,
                "links": report.links,
                "paths": report.paths,
                "reason": report.reason,
                "work": report.work,
            }),
        );
        if report.recognized {
            self.phase(
                "block_detected",
                json!({
                    "groups": report.groups,
                    "links": report.links,
                    "paths": report.paths,
                }),
            );
        }
        self.phase(
            "feature_end",
            json!({
                "reason": report.reason,
                "work": report.work,
                "attempted": report.attempted,
                "recognized": report.recognized,
                "constructed": report.constructed,
                "verified": report.verified,
                "published_callbacks": report.published,
                "stop": report.stop.map(|stop| stop.to_string()),
                "rejections": report.candidate_rejections,
                "construction_ns": nanos(report.construction_elapsed),
                "repair_ns": nanos(report.repair_elapsed),
                "portfolio_selected": report.portfolio_selected,
                "portfolio_attempts": report.portfolio_attempts,
                "repair_attempted": report.repair_attempted,
                "phase_stops": report.phase_stops.iter().map(|(phase, stop)| {
                    json!({"phase": phase, "reason": stop.to_string()})
                }).collect::<Vec<_>>(),
                "verification_ns": nanos(report.verification_elapsed),
                "publication_ns": nanos(report.publication_elapsed),
                "duration_ns": monotonic_ns().saturating_sub(started_ns),
                "deadline_overrun": monotonic_ns() >= limit_ns,
            }),
        );
    }

    fn set_submit_candidate(&self, candidate: &Candidate) {
        self.state.borrow_mut().submitted = Some(candidate.info.clone());
    }

    fn emit_return(&self) {
        if let Some(best) = self.best() {
            self.output
                .borrow_mut()
                .point(&best, "return", self.deadline_ns);
        }
    }

    fn verify_solver(&self, origin: &str, point: &[f64], returning: bool) {
        if self.expired() {
            return;
        }
        let delivery = returning.then_some(("return", self.deadline_ns));
        if let Some(best) = self.best().filter(|best| best.verified.values() == point) {
            if returning {
                self.add_candidate(best.verified.clone(), "solver", origin, delivery);
            }
            return;
        }
        let cancelled = || STOP.load(Ordering::Relaxed);
        let mut budget = Budget::new(self.deadline, u64::MAX).with_cancellation(&cancelled);
        match verify(&self.model, point, &mut budget) {
            Ok(verified) => self.add_candidate(verified, "solver", origin, delivery),
            Err(reason) => self.phase(
                "solver_point_rejected",
                json!({
                    "origin": origin,
                    "reason": reason.to_string(),
                }),
            ),
        }
    }
}

impl Hooks for Trial {
    fn phase(&self, name: &str, fields: Value) {
        let mut fields = if fields.is_object() {
            fields
        } else {
            json!({"detail": fields})
        };
        if matches!(
            name,
            "start_submitted" | "start_api_status" | "start_evaluated"
        ) {
            if let Some(start) = self.state.borrow().submitted.as_ref() {
                fields["candidate_id"] = json!(start.candidate_id);
                fields["source"] = json!(start.source);
                fields["vector_digest"] = json!(start.vector_digest);
                fields["objective"] = json!(start.objective);
            }
        }
        self.output.borrow_mut().phase(name, fields);
    }

    fn observed_start(&self, accepted: bool) {
        let mut state = self.state.borrow_mut();
        if state.start_accepted == Some(true) || state.start_accepted == Some(accepted) {
            return;
        }
        let Some(start) = state.submitted.as_ref() else {
            return;
        };
        let mut fields = json!(start);
        fields["accepted"] = json!(accepted);
        state.start_accepted = Some(accepted);
        let phase = if accepted {
            "start_accepted"
        } else {
            "start_rejected"
        };
        self.output.borrow_mut().phase(phase, fields);
    }

    fn point(&self, origin: &str, point: &[f64]) {
        self.verify_solver(origin, point, false);
    }
}

fn run(args: Args, output: Rc<RefCell<Output>>, final_fields: &mut Value) -> Result<(), String> {
    final_fields["backend"] = json!(args.backend.name());
    final_fields["deadline_ns"] = json!(args.deadline_ns);
    final_fields["seed"] = json!(args.seed);
    final_fields["cap_ns"] = json!(nanos(args.cap));
    if STOP.load(Ordering::Relaxed) || monotonic_ns() >= args.deadline_ns {
        final_fields["status"] = json!("deadline");
        return Ok(());
    }
    let load_start = Instant::now();
    let input = fs::read(&args.model).map_err(|error| format!("model read: {error}"))?;
    let fingerprint = sha256(&input);
    final_fields["model_fingerprint"] = json!(fingerprint);
    let model = structure_fixtures::decode(&input)?;
    drop(input);
    let trial = Rc::new(Trial::new(model, &args, output)?);
    trial.phase(
        "model_ready",
        json!({
            "model_fingerprint": fingerprint,
            "columns": trial.model.kinds.len(),
            "rows": trial.model.rows.len(),
            "nonzeros": trial.model.rows.iter().map(|row| row.terms.len()).sum::<usize>(),
            "maximize": trial.model.maximize,
            "duration_ns": nanos(load_start.elapsed()),
        }),
    );
    if let Some(prior) = &args.prior {
        trial.read_prior(prior, &fingerprint);
    }
    if args.arm == Arm::G {
        final_fields["status"] = json!("unavailable");
        final_fields["unavailable_reason"] = json!(args.backend.control_unavailable());
    } else {
        trial.run_feature(&args)?;
        if args.proposal_only {
            trial.emit_return();
            final_fields["status"] = json!("proposal_only");
        } else if args.arm == Arm::D {
            final_fields["status"] = json!("constructor_only");
        } else if trial.expired()
            || monotonic_ns() >= args.deadline_ns.saturating_sub(RETURN_RESERVE_NS)
        {
            final_fields["status"] = if STOP.load(Ordering::Relaxed) {
                json!("cancelled")
            } else {
                json!("deadline")
            };
        } else {
            let best = trial.best();
            if let Some(candidate) = &best {
                trial.set_submit_candidate(candidate);
            }
            let start = best.as_ref().map(|candidate| candidate.verified.values());
            let hooks: Rc<dyn Hooks> = trial.clone();
            let native_deadline_ns = args.deadline_ns - RETURN_RESERVE_NS;
            trial.phase(
                "solve_start",
                json!({
                    "native_deadline_ns": native_deadline_ns,
                    "return_reserve_ns": RETURN_RESERVE_NS,
                }),
            );
            let solve_started = Instant::now();
            let solve = match args.backend {
                Backend::Lpip => lpip::solve(
                    &trial.model,
                    start,
                    args.seed,
                    native_deadline_ns,
                    &STOP,
                    hooks,
                ),
            };
            match solve {
                Ok(result) => {
                    final_fields["status"] = json!(result.status);
                    final_fields["bound"] = json!(result.bound);
                    final_fields["nodes"] = json!(result.nodes);
                    trial.phase(
                        "solve_end",
                        json!({
                            "duration_ns": nanos(solve_started.elapsed()),
                            "status": result.status,
                            "bound": result.bound,
                            "nodes": result.nodes,
                        }),
                    );
                    if let Some(point) = result.point {
                        trial.verify_solver("native_return", &point, true);
                    }
                }
                Err(reason) => {
                    final_fields["status"] = json!("error");
                    final_fields["reason"] = json!(reason);
                    trial.phase(
                        "solve_end",
                        json!({
                            "status": "error",
                            "reason": reason,
                            "duration_ns": nanos(solve_started.elapsed()),
                        }),
                    );
                }
            }
        }
    }
    let state = trial.state.borrow();
    final_fields["start_accepted"] = json!(state.start_accepted);
    final_fields["best"] = json!(state.best.as_ref().map(|best| &best.info));
    final_fields["solver_improved"] = json!(state.improved);
    Ok(())
}

fn main() {
    let entered_ns = monotonic_ns();
    install_stop_handlers();
    let output = Rc::new(RefCell::new(Output::new(entered_ns)));
    let mut final_fields = json!({"status": "error", "model_fingerprint": null});
    let result = Args::parse(std::env::args_os().skip(1))
        .and_then(|args| run(args, output.clone(), &mut final_fields));
    if let Err(reason) = result {
        final_fields["reason"] = json!(reason);
        eprintln!("transfer-driver: {reason}");
    }
    let error = final_fields["status"] == "error";
    output.borrow_mut().event("final", final_fields);
    if error {
        std::process::exit(1);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;
    use structure_primal::{Kind, Row, StopReason, VerifyError};

    fn maximization_model() -> Model {
        Model {
            kinds: vec![Kind::Binary, Kind::Continuous],
            lower: vec![0.0, f64::NEG_INFINITY],
            upper: vec![1.0, 3.0],
            costs: vec![8.0, 1.0],
            rows: vec![Row {
                lo: 2.0,
                hi: 2.0,
                terms: vec![(1, 1.0)],
            }],
            maximize: true,
            offset: 7.0,
        }
    }

    #[test]
    fn original_prior_requires_both_identity_and_feasibility() {
        let model = maximization_model();
        let deadline = Instant::now() + Duration::from_secs(5);
        let mut budget = Budget::new(deadline, u64::MAX);
        let correct = Prior {
            model_fingerprint: "original".into(),
            point: vec![1.0, 2.0],
        };
        let current = verified_prior(&correct, "original", &model, &mut budget).unwrap();
        assert_eq!(current.objective(), 17.0);
        assert!(verified_prior(&correct, "permuted", &model, &mut budget)
            .unwrap_err()
            .contains("fingerprint"));
        for point in [vec![2.0, 1.0], vec![1.0], vec![f64::NAN, 2.0]] {
            let damaged = Prior {
                model_fingerprint: "original".into(),
                point,
            };
            assert!(verified_prior(&damaged, "original", &model, &mut budget).is_err());
        }
        let weaker = verify(&model, &[0.0, 2.0], &mut budget).unwrap();
        assert!(current.better_than(&weaker, model.maximize));
        assert!(!weaker.better_than(&current, model.maximize));
    }

    #[test]
    fn cancellation_before_and_inside_point_verification_discards_it() {
        let columns = 512;
        let model = Model {
            kinds: vec![Kind::Binary; columns],
            lower: vec![0.0; columns],
            upper: vec![1.0; columns],
            costs: vec![0.0; columns],
            rows: Vec::new(),
            maximize: false,
            offset: 0.0,
        };
        let deadline = Instant::now() + Duration::from_secs(5);
        let point = vec![0.0; columns];
        for cancel_on_poll in [1, 6] {
            let polls = Cell::new(0);
            let cancelled = || {
                polls.set(polls.get() + 1);
                polls.get() >= cancel_on_poll
            };
            let mut budget = Budget::new(deadline, u64::MAX).with_cancellation(&cancelled);
            assert!(matches!(
                verify(&model, &point, &mut budget),
                Err(VerifyError::Interrupted(StopReason::Cancelled))
            ));
            assert_eq!(polls.get(), cancel_on_poll);
        }
        assert!(verify(&model, &point, &mut Budget::new(deadline, u64::MAX)).is_ok());
    }

    #[test]
    fn digests_use_raw_model_bytes_and_little_endian_float_bits() {
        assert_eq!(
            sha256(b"abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        let point = [1.0_f64, -0.0, 3.25];
        let bytes = point
            .iter()
            .flat_map(|x| x.to_le_bytes())
            .collect::<Vec<_>>();
        assert_eq!(point_digest(&point), sha256(&bytes));
        assert_ne!(point_digest(&[-0.0]), point_digest(&[0.0]));
    }
}
