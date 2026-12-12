use crate::arithmetic::{exact_divide, exact_product, exact_sum};
use crate::budget::CHECK_INTERVAL;
use crate::model::allocate;
use crate::normalize::{merge_duplicates, normalized_model};
use crate::{
    assignment_fast, chain, evaluate_candidate, flow, residual, schedule, Budget, InputError, Kind,
    Mode, Model, PrimitiveResult, Report, StopReason, Tolerances, VerifiedPoint, VerifyError,
};
use std::cmp::{Ordering, Reverse};
use std::time::{Duration, Instant};

const SCAN_WORK: u64 = 320_000;
const CONSTRUCTION_WORK: u64 = 1_000_000;
const REPAIR_WORK: u64 = 300_000;

/// Independent controls for the opt-in portfolio. The supplied Budget can
/// impose an earlier deadline, cancellation, or a smaller work allowance.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct PortfolioConfig {
    pub chain: bool,
    pub ordered_chain: bool,
    pub assignment: bool,
    pub flow: bool,
    pub schedule: bool,
    pub repair: bool,
    pub scan_only: bool,
    pub first_only: bool,
    /// Maximum constructor attempts. The optional residual pass is separate.
    pub max_attempts: usize,
    pub time_limit: Duration,
}

impl Default for PortfolioConfig {
    fn default() -> Self {
        Self {
            chain: true,
            ordered_chain: true,
            assignment: true,
            flow: true,
            schedule: true,
            repair: true,
            scan_only: false,
            first_only: false,
            max_attempts: 3,
            time_limit: Duration::from_millis(20),
        }
    }
}

#[derive(Clone, Copy)]
pub(crate) struct Run {
    config: PortfolioConfig,
    indexing_work: u64,
    scan_deadline: Instant,
    construction_deadline: Instant,
    repair_deadline: Instant,
}

pub(crate) fn with_budget<'a, T>(
    mode: Mode,
    budget: &mut Budget<'a>,
    run: impl FnOnce(Option<Run>, &mut Budget<'a>) -> T,
) -> T {
    let config = match mode {
        Mode::Portfolio => PortfolioConfig::default(),
        Mode::PortfolioScan => PortfolioConfig {
            scan_only: true,
            ..PortfolioConfig::default()
        },
        Mode::PortfolioConfigured(config) => config,
        _ => return run(None, budget),
    };
    let start = budget.now();
    let time = config
        .time_limit
        .min(budget.deadline().saturating_duration_since(start));
    let limits = Run {
        config,
        indexing_work: budget.work(),
        scan_deadline: start + time.mul_f64(0.15),
        construction_deadline: start + time.mul_f64(0.55),
        repair_deadline: start + time.mul_f64(0.80),
    };
    budget.scoped(start + time, u64::MAX, |budget| run(Some(limits), budget))
}

pub(crate) fn index<'a, T>(
    run: Option<Run>,
    budget: &mut Budget<'a>,
    index: impl FnOnce(&mut Budget<'a>) -> T,
) -> T {
    match run {
        Some(run) => budget.scoped(run.scan_deadline, SCAN_WORK, index),
        None => index(budget),
    }
}

#[derive(Clone, Copy, Debug)]
enum Family {
    Chain,
    Assignment,
    Flow,
    Schedule,
}

impl Family {
    fn name(self) -> &'static str {
        match self {
            Self::Chain => "chain",
            Self::Assignment => "assignment",
            Self::Flow => "flow",
            Self::Schedule => "schedule",
        }
    }
}

struct Rank {
    family: Family,
    full: bool,
    covered_rows: usize,
}

#[derive(Clone, Copy)]
struct Choice {
    row: usize,
    quota: usize,
}

struct Scan {
    ranked: Vec<Rank>,
    choices: Vec<Choice>,
    verification_work: u64,
}

struct Column {
    row: usize,
    coefficient: f64,
    balance: u8,
    quotas: u8,
    choice: bool,
}

impl Default for Column {
    fn default() -> Self {
        Self {
            row: usize::MAX,
            coefficient: 0.0,
            balance: 0,
            quotas: 0,
            choice: false,
        }
    }
}

#[derive(Default)]
struct Uniform {
    count: usize,
    first: f64,
    negative: usize,
    different_magnitude: bool,
    mixed_sign: bool,
    nonbinary: bool,
}

impl Uniform {
    fn add(&mut self, coefficient: f64, kind: Kind) {
        if self.count == 0 {
            self.first = coefficient;
        }
        self.count += 1;
        self.negative += usize::from(coefficient < 0.0);
        self.different_magnitude |= coefficient.abs() != self.first.abs();
        self.mixed_sign |= coefficient.is_sign_negative() != self.first.is_sign_negative();
        self.nonbinary |= kind != Kind::Binary;
    }

    fn rhs(&self, rhs: f64) -> Option<f64> {
        (self.count != 0 && !self.different_magnitude)
            .then(|| exact_divide(rhs, self.first.abs()))
            .flatten()
            .filter(|value| value.fract() == 0.0)
    }
}

fn assignment_fixed(model: &Model, column: usize) -> Option<f64> {
    let lo = model.lower[column];
    let hi = model.upper[column];
    if model.kinds[column] != Kind::Binary {
        return (lo == hi).then_some(lo);
    }
    match (lo <= 0.0 && hi >= 0.0, lo <= 1.0 && hi >= 1.0) {
        (true, false) => Some(0.0),
        (false, true) => Some(1.0),
        _ => None,
    }
}

fn subtract_fixed(rhs: Option<f64>, coefficient: f64, fixed: f64) -> Option<f64> {
    rhs.and_then(|rhs| exact_product(coefficient, fixed).and_then(|shift| exact_sum(rhs, -shift)))
}

#[derive(Default)]
struct Counts {
    rows: usize,
    choices: usize,
    choice_overlap: bool,
    balances: usize,
    nonbalance_equalities: usize,
    schedule_quotas: usize,
    guards: usize,
    precedence: usize,
}

impl Scan {
    fn build(
        model: &Model,
        config: PortfolioConfig,
        budget: &mut Budget<'_>,
    ) -> Result<Self, InputError> {
        let n = model.kinds.len();
        let mut columns = allocate(n, budget)?;
        let mut touched = allocate(n, budget)?;
        let mut choices = Vec::new();
        let mut schedule_columns = true;
        let mut strict_columns = true;
        let mut assignment_columns = true;
        let mut free_binaries = 0usize;
        let mut states = 0usize;
        let mut capacity = None;
        for start in (0..n).step_by(CHECK_INTERVAL) {
            let end = start.saturating_add(CHECK_INTERVAL).min(n);
            budget.charge((end - start) as u64)?;
            for column in start..end {
                let kind = model.kinds[column];
                let lo = model.lower[column];
                let hi = model.upper[column];
                columns.push(Column::default());
                schedule_columns &= match kind {
                    Kind::Binary => lo == 0.0 && (hi == 0.0 || hi == 1.0),
                    Kind::Continuous => lo.is_finite() && hi.is_finite(),
                    Kind::Integer => false,
                };
                states += usize::from(kind == Kind::Continuous);
                assignment_columns &= kind == Kind::Binary || lo == hi;
                if lo != hi {
                    match kind {
                        Kind::Binary if lo == 0.0 && hi == 1.0 => free_binaries += 1,
                        Kind::Continuous if lo > 0.0 && hi.is_finite() => {
                            strict_columns &= hi == *capacity.get_or_insert(hi);
                        }
                        _ => strict_columns = false,
                    }
                }
            }
        }

        let mut counts = Counts::default();
        let mut verification_work = (n as u64)
            .saturating_mul(2)
            .saturating_add(model.rows.len() as u64);
        for (row_id, row) in model.rows.iter().enumerate() {
            budget.charge(1)?;
            verification_work = verification_work.saturating_add(row.terms.len() as u64);
            if row.lo == f64::NEG_INFINITY && row.hi == f64::INFINITY {
                continue;
            }
            touched.clear();
            let mut exact = true;
            for chunk in row.terms.chunks(CHECK_INTERVAL) {
                budget.charge(chunk.len() as u64)?;
                for &(column, coefficient) in chunk {
                    if coefficient == 0.0 {
                        continue;
                    }
                    let data = &mut columns[column];
                    if data.row != row_id {
                        data.row = row_id;
                        data.coefficient = coefficient;
                        touched.push(column);
                    } else if let Some(sum) = exact_sum(data.coefficient, coefficient) {
                        data.coefficient = sum;
                    } else {
                        exact = false;
                    }
                }
            }
            if touched.is_empty() && row.lo <= 0.0 && row.hi >= 0.0 {
                continue;
            }
            counts.rows += 1;
            if !exact {
                counts.nonbalance_equalities += usize::from(row.lo == row.hi);
                continue;
            }
            if row.lo == row.hi {
                counts.equality(
                    model,
                    row_id,
                    row.lo,
                    &touched,
                    &mut columns,
                    states,
                    config,
                    &mut choices,
                    budget,
                )?;
            } else {
                counts.difference(model, row, &touched, &columns, budget)?;
            }
        }

        let mut joined = 0usize;
        let mut unmatched = 0usize;
        let mut nonarc = 0usize;
        let mut schedule_unmatched = 0usize;
        for (start, chunk) in columns.chunks(CHECK_INTERVAL).enumerate() {
            budget.charge(chunk.len() as u64)?;
            for (local, data) in chunk.iter().enumerate() {
                let column = start * CHECK_INTERVAL + local;
                let kind = model.kinds[column];
                joined += usize::from(data.balance == 2);
                unmatched += usize::from(data.balance != 0 && data.balance != 2);
                nonarc += usize::from(
                    data.balance == 0
                        && kind != Kind::Binary
                        && model.lower[column] != model.upper[column],
                );
                schedule_unmatched += usize::from(kind == Kind::Binary && data.quotas != 2);
            }
        }

        let mut ranked = Vec::with_capacity(4);
        let strict_states = free_binaries.isqrt();
        if config.chain
            && strict_columns
            && strict_states >= 3
            && strict_states.checked_mul(strict_states + 1) == Some(free_binaries)
            && counts.guards >= strict_states * (strict_states - 1)
            && counts.schedule_quotas >= 2 * strict_states + 2
        {
            let covered_rows = counts.guards + counts.schedule_quotas;
            ranked.push(Rank {
                family: Family::Chain,
                full: covered_rows == counts.rows,
                covered_rows,
            });
        }
        if config.assignment && assignment_columns && counts.choices != 0 && !counts.choice_overlap
        {
            ranked.push(Rank {
                family: Family::Assignment,
                full: true,
                covered_rows: counts.rows,
            });
        }
        if config.flow && counts.balances >= 2 && joined != 0 {
            ranked.push(Rank {
                family: Family::Flow,
                full: unmatched == 0 && nonarc == 0 && counts.nonbalance_equalities == 0,
                covered_rows: counts.balances,
            });
        }
        if config.schedule
            && schedule_columns
            && states != 0
            && counts.schedule_quotas >= 2
            && (counts.guards + counts.precedence != 0
                || states.checked_mul(2).and_then(|n| n.checked_add(2))
                    == Some(counts.schedule_quotas))
        {
            let covered_rows = counts.guards + counts.precedence + counts.schedule_quotas;
            ranked.push(Rank {
                family: Family::Schedule,
                full: covered_rows == counts.rows
                    && schedule_unmatched == 0
                    && states.checked_mul(2).and_then(|n| n.checked_add(2))
                        == Some(counts.schedule_quotas),
                covered_rows,
            });
        }
        ranked.sort_by_key(|rank| (Reverse(rank.full), Reverse(rank.covered_rows)));
        Ok(Self {
            ranked,
            choices,
            verification_work,
        })
    }

    fn partial(
        &self,
        model: &Model,
        budget: &mut Budget<'_>,
    ) -> Result<Option<Vec<f64>>, InputError> {
        if self.choices.is_empty() {
            return Ok(None);
        }
        let n = model.kinds.len();
        let mut values = allocate(n, budget)?;
        for start in (0..n).step_by(CHECK_INTERVAL) {
            let end = start.saturating_add(CHECK_INTERVAL).min(n);
            budget.charge((end - start) as u64)?;
            values.resize(end, f64::NAN);
        }
        let sense = if model.maximize { -1.0 } else { 1.0 };
        let mut seeded = false;
        for &Choice { row, quota } in &self.choices {
            budget.charge(1)?;
            let Some(members) = merge_duplicates(&model.rows[row].terms, budget)? else {
                continue;
            };
            let mut best = None;
            let mut count = 0;
            let mut overlap = false;
            for chunk in members.chunks(CHECK_INTERVAL) {
                budget.charge(chunk.len() as u64)?;
                for &(column, coefficient) in chunk {
                    if assignment_fixed(model, column).is_some() {
                        continue;
                    }
                    count += 1;
                    overlap |= values[column].is_finite();
                    let cost = sense * model.costs[column] * coefficient.signum();
                    if best.is_none_or(|(best_cost, best_column): (f64, usize)| {
                        cost.partial_cmp(&best_cost)
                            .unwrap_or(Ordering::Equal)
                            .then(column.cmp(&best_column))
                            == Ordering::Less
                    }) {
                        best = Some((cost, column));
                    }
                }
            }
            if overlap || (quota > 1 && quota != count) {
                continue;
            }
            for chunk in members.chunks(CHECK_INTERVAL) {
                budget.charge(chunk.len() as u64)?;
                for &(column, coefficient) in chunk {
                    if assignment_fixed(model, column).is_some() {
                        continue;
                    }
                    let selected = quota == count
                        || (quota == 1 && best.is_some_and(|(_, best)| column == best));
                    values[column] = f64::from(selected == (coefficient > 0.0));
                    seeded = true;
                }
            }
        }
        Ok(seeded.then_some(values))
    }
}

impl Counts {
    #[allow(clippy::too_many_arguments)]
    fn equality(
        &mut self,
        model: &Model,
        row: usize,
        rhs: f64,
        touched: &[usize],
        columns: &mut [Column],
        states: usize,
        config: PortfolioConfig,
        choices: &mut Vec<Choice>,
        budget: &mut Budget<'_>,
    ) -> Result<(), InputError> {
        let mut schedule = Uniform::default();
        let mut assignment = Uniform::default();
        let mut balance = Uniform::default();
        let mut assignment_rhs = Some(rhs);
        let mut balance_rhs = Some(rhs);
        for chunk in touched.chunks(CHECK_INTERVAL) {
            budget.charge(chunk.len() as u64)?;
            for &column in chunk {
                let coefficient = columns[column].coefficient;
                if coefficient == 0.0 {
                    continue;
                }
                let kind = model.kinds[column];
                schedule.add(coefficient, kind);
                if let Some(fixed) = assignment_fixed(model, column) {
                    assignment_rhs = subtract_fixed(assignment_rhs, coefficient, fixed);
                } else {
                    assignment.add(coefficient, kind);
                }
                let lo = model.lower[column];
                if lo == model.upper[column] {
                    balance_rhs = subtract_fixed(balance_rhs, coefficient, lo);
                } else {
                    balance.add(coefficient, kind);
                }
            }
        }
        if schedule.count == 0 && rhs == 0.0 {
            self.rows -= 1;
            return Ok(());
        }
        let schedule_quota = !schedule.nonbinary
            && !schedule.mixed_sign
            && schedule.rhs(rhs).is_some_and(|rhs| {
                let count = rhs * schedule.first.signum();
                (1.0..=states.max(1) as f64).contains(&count)
            });
        self.schedule_quotas += usize::from(schedule_quota);
        let quota = assignment_rhs
            .and_then(|rhs| assignment.rhs(rhs))
            .map(|scaled| scaled + assignment.negative as f64)
            .filter(|quota| {
                !assignment.nonbinary && (0.0..=assignment.count as f64).contains(quota)
            });
        if let Some(quota) = quota {
            self.choices += 1;
            if config.repair && (quota <= 1.0 || quota == assignment.count as f64) {
                if choices.len() == choices.capacity() {
                    budget.check()?;
                    choices.try_reserve(1).map_err(|_| InputError::Allocation)?;
                }
                choices.push(Choice {
                    row,
                    quota: quota as usize,
                });
            }
        }

        let flow_balance = balance_rhs
            .and_then(|rhs| balance.rhs(rhs))
            .is_some_and(|rhs| rhs.abs() <= (1_u64 << 53) as f64);
        self.balances += usize::from(flow_balance);
        self.nonbalance_equalities +=
            usize::from(!flow_balance && (balance.count != 0 || balance_rhs != Some(0.0)));
        for chunk in touched.chunks(CHECK_INTERVAL) {
            budget.charge(chunk.len() as u64)?;
            for &column in chunk {
                let data = &mut columns[column];
                if data.coefficient == 0.0 {
                    continue;
                }
                if schedule_quota {
                    data.quotas = data.quotas.saturating_add(1);
                }
                if flow_balance && model.lower[column] != model.upper[column] {
                    data.balance = data.balance.saturating_add(1);
                }
                if quota.is_some() && assignment_fixed(model, column).is_none() {
                    self.choice_overlap |= data.choice;
                    data.choice = true;
                }
            }
        }
        Ok(())
    }

    fn difference(
        &mut self,
        model: &Model,
        row: &crate::Row,
        touched: &[usize],
        columns: &[Column],
        budget: &mut Budget<'_>,
    ) -> Result<(), StopReason> {
        let sign = match (row.lo.is_finite(), row.hi.is_finite()) {
            (true, false) => 1.0,
            (false, true) => -1.0,
            _ => return Ok(()),
        };
        let mut source = None;
        let mut target = None;
        let mut guard = None;
        for chunk in touched.chunks(CHECK_INTERVAL) {
            budget.charge(chunk.len() as u64)?;
            for &column in chunk {
                let coefficient = sign * columns[column].coefficient;
                if coefficient == 0.0 {
                    continue;
                }
                let slot = match model.kinds[column] {
                    Kind::Continuous if coefficient < 0.0 => &mut source,
                    Kind::Continuous => &mut target,
                    Kind::Binary if coefficient < 0.0 => &mut guard,
                    _ => return Ok(()),
                };
                if slot.replace(coefficient).is_some() {
                    return Ok(());
                }
            }
        }
        if target.is_some() && target == source.map(|coefficient| -coefficient) {
            self.guards += usize::from(guard.is_some());
            self.precedence += usize::from(guard.is_none());
        }
        Ok(())
    }
}

impl Run {
    pub(crate) fn run(
        self,
        model: &Model,
        prior: Option<&[f64]>,
        tolerances: Tolerances,
        mut report: Report,
        budget: &mut Budget<'_>,
        observer: &mut dyn FnMut(&VerifiedPoint),
    ) -> Report {
        let start = budget.now();
        let allowance = SCAN_WORK.saturating_sub(budget.work() - self.indexing_work);
        let scan = budget.scoped(self.scan_deadline, allowance, |budget| {
            budget.check()?;
            Scan::build(model, self.config, budget)
        });
        report.scan_elapsed = budget.now().saturating_duration_since(start);
        let scan = match scan {
            Ok(scan) => scan,
            Err(InputError::Interrupted(reason)) => {
                report.phase_stops.push(("scan", reason));
                return report.interrupt(reason, budget);
            }
            Err(_) => return report.finish("portfolio scan allocation failed", budget),
        };
        report.recognized = !scan.ranked.is_empty() || !scan.choices.is_empty();
        report.portfolio_selected = scan.ranked.iter().map(|rank| rank.family.name()).collect();
        if self.config.scan_only {
            return if report.recognized {
                report.finish("portfolio features recognized", budget)
            } else {
                report.finish("unsupported portfolio structure", budget)
            };
        }

        let mut runner = Runner {
            run: self,
            model,
            tolerances,
            report,
            verification_work: scan.verification_work,
            construction_work: 0,
            observer,
            found: false,
            rejected: None,
        };
        for rank in &scan.ranked {
            if runner.found || runner.report.attempted >= self.config.max_attempts {
                break;
            }
            if let Err(reason) = runner.attempt(rank.family, budget) {
                return runner.report.interrupt(reason, budget);
            }
            if !runner.report.phase_stops.is_empty() {
                break;
            }
        }

        let damaged = prior.filter(|prior| {
            runner.report.prior_rejection.is_some() && prior.len() == model.kinds.len()
        });
        if self.config.repair && !runner.found && (runner.report.recognized || damaged.is_some()) {
            if let Err(reason) = runner.repair(&scan, damaged, budget) {
                return runner.report.interrupt(reason, budget);
            }
        }
        if runner.found {
            runner.report.finish("verified", budget)
        } else if let Some(&(_, reason)) = runner.report.phase_stops.last() {
            runner.report.interrupt(reason, budget)
        } else if !runner.report.candidate_rejections.is_empty() {
            runner
                .report
                .finish("verification rejected candidates", budget)
        } else if runner.report.recognized || runner.report.repair_attempted {
            runner.report.finish("portfolio construction miss", budget)
        } else {
            runner
                .report
                .finish("unsupported portfolio structure", budget)
        }
    }
}

struct Runner<'model, 'observer> {
    run: Run,
    model: &'model Model,
    tolerances: Tolerances,
    report: Report,
    verification_work: u64,
    construction_work: u64,
    observer: &'observer mut dyn FnMut(&VerifiedPoint),
    found: bool,
    rejected: Option<Vec<f64>>,
}

impl Runner<'_, '_> {
    fn attempt(&mut self, family: Family, budget: &mut Budget<'_>) -> Result<(), StopReason> {
        self.report.attempted += 1;
        let constructor = match family {
            Family::Assignment => assignment_fast::construct,
            Family::Flow => flow::construct,
            Family::Schedule => schedule::construct,
            Family::Chain => return self.attempt_chain(budget),
        };
        let model = self.model;
        let result = self.construct(budget, |budget| constructor(model, budget));
        self.record(family.name(), "construction", result, budget)
    }

    fn attempt_chain(&mut self, budget: &mut Budget<'_>) -> Result<(), StopReason> {
        let model = self.model;
        let prior_construction = self.report.construction_elapsed;
        let normalized = self.construct(budget, |budget| {
            let capacity = chain::fixed_state_capacity(model, budget)?;
            Ok((normalized_model(model, capacity, budget), capacity))
        });
        self.report.normalization_elapsed += self.report.construction_elapsed - prior_construction;
        self.report.construction_elapsed = prior_construction;
        let (normalized, capacity) = match normalized {
            Ok((Ok(Some(normalized)), capacity)) => (normalized, capacity),
            Err(reason) | Ok((Err(InputError::Interrupted(reason)), _)) => {
                return self.record("matrix_only", "construction", Err(reason), budget);
            }
            _ => {
                return self.record(
                    "matrix_only",
                    "construction",
                    Ok(PrimitiveResult::Unsupported(
                        "unsupported chain normalization",
                    )),
                    budget,
                );
            }
        };
        let chain = match self.construct(budget, |budget| {
            chain::detect(&normalized, capacity, budget)
        }) {
            Ok(Some(chain)) => chain,
            Ok(None) => {
                return self.record(
                    "matrix_only",
                    "construction",
                    Ok(PrimitiveResult::Unsupported("unsupported strict chain")),
                    budget,
                );
            }
            Err(reason) => return self.record("matrix_only", "construction", Err(reason), budget),
        };
        self.report.groups = chain.groups();
        self.report.links = chain.links();
        self.report.paths = chain.paths();
        self.report.capacity = chain.capacity();
        let basic = self
            .construct(budget, |budget| chain.construct(Mode::Basic, budget))
            .map(chain_candidate);
        self.record("matrix_only", "construction", basic, budget)?;

        if self.found
            && self.run.config.ordered_chain
            && !self.run.config.first_only
            && self.report.attempted < self.run.config.max_attempts
        {
            self.report.attempted += 1;
            let ordered = self
                .construct(budget, |budget| chain.construct(Mode::Ordered, budget))
                .map(chain_candidate);
            self.record("objective_guided", "construction", ordered, budget)?;
        }
        Ok(())
    }

    fn construct<T>(
        &mut self,
        budget: &mut Budget<'_>,
        construct: impl FnOnce(&mut Budget<'_>) -> Result<T, StopReason>,
    ) -> Result<T, StopReason> {
        let start = budget.now();
        let work = budget.work();
        let allowance = CONSTRUCTION_WORK
            .saturating_sub(self.construction_work)
            .min(
                budget
                    .remaining_work()
                    .saturating_sub(self.verification_work),
            );
        let result = budget.scoped(self.run.construction_deadline, allowance, |budget| {
            budget.charge(1)?;
            construct(budget)
        });
        self.construction_work += budget.work() - work;
        self.report.construction_elapsed += budget.now().saturating_duration_since(start);
        result
    }

    fn repair(
        &mut self,
        scan: &Scan,
        damaged: Option<&[f64]>,
        budget: &mut Budget<'_>,
    ) -> Result<(), StopReason> {
        let start = budget.now();
        let allowance = REPAIR_WORK.min(
            budget
                .remaining_work()
                .saturating_sub(self.verification_work),
        );
        let result = budget.scoped(self.run.repair_deadline, allowance, |budget| {
            budget.charge(1)?;
            self.report.repair_attempted = true;
            if let Some(hint) = self.rejected.as_deref().or(damaged) {
                return residual::complete(self.model, Some(hint), budget);
            }
            let partial = match scan.partial(self.model, budget) {
                Ok(partial) => partial,
                Err(InputError::Interrupted(reason)) => return Err(reason),
                Err(_) => {
                    return Ok(PrimitiveResult::Unsupported(
                        "partial assignment allocation failed",
                    ))
                }
            };
            residual::complete(self.model, partial.as_deref(), budget)
        });
        self.report.repair_elapsed = budget.now().saturating_duration_since(start);
        self.record("residual", "repair", result, budget)
    }

    fn record(
        &mut self,
        origin: &'static str,
        phase: &'static str,
        result: Result<PrimitiveResult, StopReason>,
        budget: &mut Budget<'_>,
    ) -> Result<(), StopReason> {
        let values = match result {
            Ok(PrimitiveResult::Candidate(values)) => values,
            Ok(PrimitiveResult::Unsupported(reason) | PrimitiveResult::Miss(reason)) => {
                self.report.portfolio_attempts.push((origin, reason));
                return Ok(());
            }
            Err(reason) => {
                self.report.portfolio_attempts.push((origin, "interrupted"));
                self.report.phase_stops.push((phase, reason));
                return budget.check();
            }
        };
        self.report.constructed += 1;
        let verified = self.report.verified;
        let published = self.report.published;
        let result = evaluate_candidate(
            self.model,
            &values,
            origin,
            self.tolerances,
            &mut self.report,
            budget,
            self.observer,
        );
        let outcome = match result {
            Ok(()) => {
                self.found = true;
                "verified"
            }
            Err(VerifyError::Interrupted(reason)) => {
                self.report
                    .verification_stopped(verified, published, reason);
                self.report
                    .portfolio_attempts
                    .push((origin, "verification or publication interrupted"));
                return Err(reason);
            }
            Err(error) => {
                self.report.candidate_rejections.push(error.to_string());
                // Results arrive in descending confidence order. Keep the
                // first rejected point as a hint for original-model repair.
                if self.rejected.is_none() {
                    self.rejected = Some(values);
                }
                "rejected"
            }
        };
        self.report.portfolio_attempts.push((origin, outcome));
        Ok(())
    }
}

fn chain_candidate(values: Option<Vec<f64>>) -> PrimitiveResult {
    values.map_or(
        PrimitiveResult::Miss("strict chain construction miss"),
        PrimitiveResult::Candidate,
    )
}
