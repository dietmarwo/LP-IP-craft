//! Solve-local work limits for the Stage 0 serial comparison profile.
use crate::NativeSolver;
use lp_ip_craft::{
    CancellationToken, Error, LpIpSolver, Model, Options, Result, SolveResult, Status, WarmStart,
};
use std::cell::RefCell;
use std::time::Instant;

/// Independent work limits for a serial differential solve.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WorkLimits {
    /// Simplex pivots, including phase I and auxiliary solves.
    pub pivots: u64,
    /// Propagation row visits and explicitly metered term visits.
    pub propagation: u64,
    /// Individual tested sides of strong branches and binary propagation probes.
    pub probes: u64,
    /// Efficacy and parallelism score evaluations in certified cut separation.
    pub cut_scores: u64,
    /// Local-search entries and heuristic LP attempts.
    pub heuristic: u64,
}

impl Default for WorkLimits {
    fn default() -> Self {
        Self {
            pivots: u64::MAX,
            propagation: u64::MAX,
            probes: u64::MAX,
            cut_scores: u64::MAX,
            heuristic: u64::MAX,
        }
    }
}

/// The first work allowance that could not admit an operation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WorkKind {
    Pivot,
    Propagation,
    Probe,
    CutScore,
    Heuristic,
}

impl WorkKind {
    /// Key used in differential work reports.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Pivot => "pivots",
            Self::Propagation => "propagation",
            Self::Probe => "probes",
            Self::CutScore => "cut_scores",
            Self::Heuristic => "heuristic",
        }
    }

    fn counter(self, counts: &mut WorkLimits) -> &mut u64 {
        match self {
            Self::Pivot => &mut counts.pivots,
            Self::Propagation => &mut counts.propagation,
            Self::Probe => &mut counts.probes,
            Self::CutScore => &mut counts.cut_scores,
            Self::Heuristic => &mut counts.heuristic,
        }
    }
}

/// Work consumed by the instrumented serial profile.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WorkReport {
    pub consumed: WorkLimits,
    pub heuristic_lp_attempts: u64,
    pub heuristic_pivots: u64,
    pub exhausted: Option<WorkKind>,
    pub status: Status,
}

struct Run {
    limits: WorkLimits,
    counts: WorkLimits,
    started: Instant,
    seconds: Option<f64>,
    exhausted: Option<WorkKind>,
    heuristic_depth: u32,
    heuristic_lp_attempts: u64,
    heuristic_pivots: u64,
}

thread_local! {
    static RUN: RefCell<Option<Run>> = const { RefCell::new(None) };
}

pub(crate) struct Reset;
impl Drop for Reset {
    fn drop(&mut self) {
        RUN.with(|run| run.borrow_mut().take());
    }
}

pub(crate) fn begin(limits: WorkLimits, started: Instant, seconds: Option<f64>) -> Result<Reset> {
    let installed = RUN.with(|state| {
        let mut state = state.borrow_mut();
        if state.is_some() {
            return false;
        }
        *state = Some(Run {
            limits,
            counts: WorkLimits {
                pivots: 0,
                propagation: 0,
                probes: 0,
                cut_scores: 0,
                heuristic: 0,
            },
            started,
            seconds,
            exhausted: None,
            heuristic_depth: 0,
            heuristic_lp_attempts: 0,
            heuristic_pivots: 0,
        });
        true
    });
    if !installed {
        return Err(Error::Unsupported("work limits are already active".into()));
    }
    Ok(Reset)
}

impl NativeSolver {
    /// Run the serial native comparison profile with one overall wall limit.
    ///
    /// The profile disables component decomposition and component workers.
    /// Pivot and work allowances replace the foundation root and probe time
    /// shares. The limits are independent of capture settings.
    pub fn solve_with_work_limits(
        &mut self,
        model: &Model,
        options: &Options,
        start: Option<&WarmStart>,
        cancel: &CancellationToken,
        limits: WorkLimits,
    ) -> Result<(SolveResult, WorkReport)> {
        let started = Instant::now();
        options.validate()?;
        self.settings.validate()?;
        if options.threads != 1
            || self.settings.tree_threads != 1
            || self.settings.packing_root
            || self.settings.packing_neighborhoods > 0
            || self.settings.packing_cuts
            || self.settings.weighted_stock_search
        {
            return Err(Error::Unsupported(
                "work limits require serial general search".into(),
            ));
        }
        let seconds = self.settings.time_limit_seconds;
        let _reset = begin(limits, started, seconds)?;
        let mut settings = self.settings.clone();
        settings.decompose = false;
        settings.component_threads = 1;
        settings.root_cut_time_share = 0.;
        settings.mip_probe_time_share = 0.;
        let mut result = NativeSolver::new(settings).solve(model, options, start, cancel)?;
        result.backend.total_seconds = started.elapsed().as_secs_f64();
        result.backend.time_budget_exceeded =
            seconds.is_some_and(|t| result.backend.total_seconds > t);
        let report = RUN.with(|state| {
            let state = state.borrow();
            let run = state.as_ref().unwrap();
            WorkReport {
                consumed: run.counts,
                heuristic_lp_attempts: run.heuristic_lp_attempts,
                heuristic_pivots: run.heuristic_pivots,
                exhausted: run.exhausted,
                status: result.status,
            }
        });
        Ok((result, report))
    }
}

pub(crate) fn active() -> bool {
    RUN.with(|state| state.borrow().is_some())
}

pub(crate) fn stop() -> Option<Status> {
    RUN.with(|state| {
        let state = state.borrow();
        let run = state.as_ref()?;
        if run.expired() {
            Some(Status::TimeLimit)
        } else {
            run.exhausted.map(|_| Status::IterationLimit)
        }
    })
}

impl Run {
    fn expired(&self) -> bool {
        self.seconds
            .is_some_and(|seconds| self.started.elapsed().as_secs_f64() >= seconds)
    }

    fn charge(&mut self, kind: WorkKind, amount: u64) -> bool {
        if self.exhausted.is_some() || self.expired() {
            return false;
        }
        let used = kind.counter(&mut self.counts);
        if amount > *kind.counter(&mut self.limits) - *used {
            self.exhausted = Some(kind);
            return false;
        }
        *used += amount;
        true
    }
}

pub(crate) fn charge(kind: WorkKind, amount: u64) -> bool {
    RUN.with(|state| {
        state
            .borrow_mut()
            .as_mut()
            .is_none_or(|run| run.charge(kind, amount))
    })
}

pub(crate) fn pivot() -> bool {
    RUN.with(|state| {
        state.borrow_mut().as_mut().is_none_or(|run| {
            let admitted = run.charge(WorkKind::Pivot, 1);
            if admitted && run.heuristic_depth > 0 {
                run.heuristic_pivots += 1;
            }
            admitted
        })
    })
}

#[cfg(feature = "simplex-ab")]
pub(crate) fn reference_allowance() -> (u64, Option<f64>) {
    RUN.with(|state| {
        let state = state.borrow();
        let run = state
            .as_ref()
            .expect("comparison uses the shared work budget");
        (
            run.limits.pivots - run.counts.pivots,
            run.seconds
                .map(|seconds| (seconds - run.started.elapsed().as_secs_f64()).max(0.)),
        )
    })
}

#[cfg(feature = "simplex-ab")]
pub(crate) fn reference_pivots(pivots: u64) {
    RUN.with(|state| {
        let mut state = state.borrow_mut();
        let run = state
            .as_mut()
            .expect("comparison uses the shared work budget");
        assert!(pivots <= run.limits.pivots - run.counts.pivots);
        // The pivots happened before the result was returned. Charge them
        // even if the wall clock expired during this kernel call.
        run.counts.pivots += pivots;
        if run.heuristic_depth > 0 {
            run.heuristic_pivots += pivots;
        }
        if run.counts.pivots == run.limits.pivots {
            run.exhausted = Some(WorkKind::Pivot);
        }
    });
}

pub(crate) fn heuristic_lp() -> bool {
    RUN.with(|state| {
        state.borrow_mut().as_mut().is_none_or(|run| {
            if run.heuristic_depth == 0 {
                return true;
            }
            let admitted = run.charge(WorkKind::Heuristic, 1);
            run.heuristic_lp_attempts += u64::from(admitted);
            admitted
        })
    })
}

pub(crate) struct HeuristicScope(bool);

pub(crate) fn heuristic_scope() -> HeuristicScope {
    RUN.with(|state| {
        HeuristicScope(state.borrow_mut().as_mut().is_some_and(|run| {
            run.heuristic_depth += 1;
            true
        }))
    })
}

impl Drop for HeuristicScope {
    fn drop(&mut self) {
        if self.0 {
            RUN.with(|state| state.borrow_mut().as_mut().unwrap().heuristic_depth -= 1);
        }
    }
}
