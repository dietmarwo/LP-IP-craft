use std::collections::HashSet;

use crate::heuristic_program::{
    DestroyOrder, ExecutionEngine, Feature, Operation, Program, RepairMethod, Score, ScoreScratch,
};

use super::residual::{self, Trial};
use super::view::{self, CheckedCover, Component, Ids, View};
use super::{
    Budget, PartitionDiagnostics, PartitionFeatures, PartitionImprovement, PartitionOperation,
    PartitionResult, PartitionScoring, PartitionSnapshot, PartitionStatus, Run, Stop,
};

// SplitMix64. Use rejection sampling to avoid modulo bias. Choices with a
// single possibility consume no draws; draws are local to one solve.
struct Random(u64);

impl Random {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9e3779b97f4a7c15);
        let mut value = self.0;
        value = (value ^ (value >> 30)).wrapping_mul(0xbf58476d1ce4e5b9);
        value = (value ^ (value >> 27)).wrapping_mul(0x94d049bb133111eb);
        value ^ (value >> 31)
    }

    fn index(&mut self, length: usize) -> usize {
        if length == 1 {
            return 0;
        }
        let length = length as u64;
        let threshold = length.wrapping_neg() % length;
        loop {
            let value = self.next();
            if value >= threshold {
                return (value % length) as usize;
            }
        }
    }
}

struct Host<'a> {
    budget: Budget<'a>,
    diagnostics: PartitionDiagnostics,
    incumbent: Option<CheckedCover>,
    first: Option<f64>,
    trace: Vec<PartitionImprovement>,
    random: Random,
    stall: usize,
    exchange_cursor: usize,
}

impl Host<'_> {
    fn event(&mut self, event: u64) {
        self.diagnostics.trace_hash ^= event;
        self.diagnostics.trace_hash = self.diagnostics.trace_hash.wrapping_mul(0x100000001b3);
    }

    fn operation(&mut self, opcode: u64) -> Run<()> {
        self.budget.tick(1)?;
        self.diagnostics.operations += 1;
        self.event(opcode);
        Ok(())
    }

    fn admit(&mut self, cover: CheckedCover, operation: &'static str) -> bool {
        if self
            .incumbent
            .as_ref()
            .is_some_and(|incumbent| incumbent.objective <= cover.objective)
        {
            return false;
        }
        let elapsed = self.budget.elapsed();
        if self.first.is_none() {
            self.first = Some(elapsed);
        } else {
            self.diagnostics.accepted_improvements += 1;
            self.diagnostics.start_improved |=
                self.diagnostics.start_accepted && operation != "start";
        }
        if self.trace.len() < self.budget.limits.trace_limit {
            self.trace.push(PartitionImprovement {
                operation,
                objective: cover.objective,
                work: self.budget.work,
                elapsed_seconds: elapsed,
            });
        }
        self.event(0x101);
        self.event(cover.objective.to_bits());
        self.incumbent = Some(cover);
        true
    }

    fn check(
        &mut self,
        snapshot: &PartitionSnapshot,
        columns: Vec<usize>,
        operation: &'static str,
    ) -> Run<bool> {
        let cover = view::check_cover(snapshot, columns, |work| self.budget.tick(work))?;
        self.budget.poll()?;
        self.diagnostics.checked_candidates += 1;
        Ok(cover.is_some_and(|cover| self.admit(cover, operation)))
    }

    fn start(&mut self, snapshot: &PartitionSnapshot, ids: &Ids, start: &[u64]) -> Run<()> {
        self.diagnostics.start_evaluated = true;
        self.diagnostics.checked_candidates += 1;
        // Admission is performed once even when the search allowance is zero.
        // A valid supplied incumbent survives an already expired or cancelled
        // search. The size checks in validation bound the admission work.
        if start.len() <= snapshot.row_ids.len() {
            let columns = start
                .iter()
                .map(|id| ids.get(id).copied())
                .collect::<Option<Vec<_>>>();
            if let Some(columns) = columns {
                if let Some(cover) = view::check_cover(snapshot, columns, |_| Ok(()))? {
                    self.diagnostics.start_accepted |= self.admit(cover, "start");
                }
            }
        }
        Ok(())
    }

    fn rollback(&mut self) {
        self.diagnostics.rollbacks += 1;
        self.event(0x102);
    }
}

pub(super) enum Execution<'a> {
    Default,
    Compiled(&'a Program, ExecutionEngine),
    Explicit(&'a [PartitionOperation]),
}

pub(super) fn solve(
    snapshot: &PartitionSnapshot,
    ids: Ids,
    start: Option<&[u64]>,
    features: Option<&PartitionFeatures>,
    budget: Budget<'_>,
    seed: u64,
    execution: Execution<'_>,
) -> PartitionResult {
    let mut host = Host {
        budget,
        diagnostics: PartitionDiagnostics {
            trace_hash: 0xcbf29ce484222325,
            ..PartitionDiagnostics::default()
        },
        incumbent: None,
        first: None,
        trace: Vec::new(),
        random: Random(seed),
        stall: 0,
        exchange_cursor: 0,
    };
    let outcome = (|| {
        if let Some(start) = snapshot.incumbent_ids.as_deref() {
            host.start(snapshot, &ids, start)?;
        }
        if let Some(start) = start {
            host.start(snapshot, &ids, start)?;
        }
        drop(ids);
        // Validation and incumbent admission remain bounded even for zero-work
        // calls. Account for preprocessing separately from those checks.
        host.budget.tick(1)?;
        let view = View::prepare(snapshot, features, &mut host.budget, &mut host.diagnostics)?;
        if view.uncovered {
            return Ok(());
        }
        match execution {
            Execution::Default => direct(&view, &mut host)?,
            Execution::Compiled(program, engine) => execute(&view, &mut host, program, engine)?,
            Execution::Explicit(operations) => {
                let mut trial = None;
                for &operation in operations {
                    execute_operation(&view, &mut host, &mut trial, operation.into())?;
                }
            }
        }
        host.budget.poll()
    })();
    host.diagnostics.work = host.budget.work;
    let objective = host.incumbent.as_ref().map(|cover| cover.objective);
    let status = if objective.is_some() {
        PartitionStatus::Feasible
    } else {
        PartitionStatus::NoIncumbent
    };
    PartitionResult {
        model_id: snapshot.model_id.clone(),
        revision: snapshot.revision,
        status,
        selected_ids: host.incumbent.map(|cover| {
            cover
                .columns
                .iter()
                .map(|&column| snapshot.column_ids[column])
                .collect()
        }),
        objective,
        first_solution_seconds: host.first,
        elapsed_seconds: host.budget.elapsed(),
        stop_reason: outcome.err().unwrap_or(Stop::Completed),
        trace: host.trace,
        diagnostics: host.diagnostics,
    }
}

#[derive(Clone, Copy)]
enum Ranking<'a> {
    Cost,
    Savings,
    Dual,
    Scarcity,
    Program(&'a Score, ExecutionEngine),
}

fn rank(
    ranking: Ranking<'_>,
    column: usize,
    row: usize,
    state: &Construction,
    view: &View<'_>,
    host: &mut Host<'_>,
    scratch: &mut ScoreScratch,
) -> Run<f64> {
    host.budget.tick(match ranking {
        Ranking::Program(score, _) => score.work_bound(),
        Ranking::Cost | Ranking::Savings => 2,
        Ranking::Dual => 5,
        Ranking::Scarcity => 8,
    })?;
    let mut read = |feature| -> Run<Option<f64>> {
        Ok(match feature {
            Feature::Cost => Some(view.cost(column)),
            Feature::CoverageSize => Some(view.rows(column).len() as f64),
            Feature::RowSupport => Some(state.counts[row] as f64),
            Feature::SingletonSavings => {
                host.budget.tick(view.rows(column).len() as u64)?;
                view.savings(column)
            }
            Feature::ReducedCost => {
                let duals = view
                    .features
                    .and_then(|features| features.row_duals.as_deref());
                if let Some(duals) = duals {
                    host.budget.tick(view.rows(column).len() as u64)?;
                    Some(
                        view.cost(column)
                            - view.rows(column).iter().map(|&row| duals[row]).sum::<f64>(),
                    )
                } else {
                    None
                }
            }
            Feature::LpValue => view
                .features
                .and_then(|features| features.lp_primal.as_ref().map(|values| values[column])),
            Feature::ConflictCount => {
                let mut conflicts = HashSet::new();
                for &row in view.rows(column) {
                    host.budget.tick(view.adjacency[row].len() as u64)?;
                    for &other in &view.adjacency[row] {
                        if other != column && state.available(view, other) {
                            conflicts.insert(other);
                        }
                    }
                }
                Some(conflicts.len() as f64)
            }
        })
    };
    let value = match ranking {
        Ranking::Cost => read(Feature::Cost)?.unwrap_or_default(),
        Ranking::Savings => -read(Feature::SingletonSavings)?.unwrap_or_default(),
        Ranking::Dual => {
            let cost = read(Feature::ReducedCost)?.unwrap_or(view.cost(column));
            cost - read(Feature::LpValue)?.unwrap_or_default()
        }
        Ranking::Scarcity => {
            let conflicts = read(Feature::ConflictCount)?.unwrap_or_default();
            host.budget.tick(view.rows(column).len() as u64)?;
            let support: f64 = view
                .rows(column)
                .iter()
                .map(|&row| 1.0 / state.counts[row] as f64)
                .sum();
            view.cost(column) / view.rows(column).len() as f64 + conflicts * 0.01 - support
        }
        Ranking::Program(score, engine) => {
            let mut stopped = None;
            let value = score.evaluate(
                engine,
                |feature| match read(feature) {
                    Ok(value) => value,
                    Err(reason) => {
                        stopped = Some(reason);
                        None
                    }
                },
                scratch,
            );
            if let Some(reason) = stopped {
                return Err(reason);
            }
            value.map_err(|_| Stop::NumericalFailure)?
        }
    };
    if value.is_finite() {
        Ok(value)
    } else {
        Err(Stop::NumericalFailure)
    }
}

struct Construction {
    covered: Vec<bool>,
    counts: Vec<usize>,
    blocked: Vec<usize>,
    chosen: Vec<usize>,
}

impl Construction {
    fn new(view: &View<'_>, budget: &mut Budget<'_>) -> Run<Self> {
        let mut counts = Vec::with_capacity(view.adjacency.len());
        for columns in &view.adjacency {
            budget.tick(1 + columns.len() as u64)?;
            counts.push(
                columns
                    .iter()
                    .filter(|&&column| view.active[column])
                    .count(),
            );
        }
        budget.tick(view.active.len() as u64)?;
        Ok(Self {
            covered: vec![false; view.adjacency.len()],
            counts,
            blocked: vec![0; view.active.len()],
            chosen: view.forced.clone(),
        })
    }

    fn available(&self, view: &View<'_>, column: usize) -> bool {
        view.active[column] && self.blocked[column] == 0
    }

    fn select(&mut self, view: &View<'_>, column: usize, host: &mut Host<'_>) -> Run<()> {
        host.event(0x201);
        host.event(view.id(column));
        self.chosen.push(column);
        for &row in view.rows(column) {
            self.covered[row] = true;
            host.budget.tick(view.adjacency[row].len() as u64)?;
            for &other in &view.adjacency[row] {
                if !view.active[other] {
                    continue;
                }
                let blocked = &mut self.blocked[other];
                let was_available = *blocked == 0;
                *blocked += 1;
                if was_available {
                    let rows = view.rows(other);
                    host.budget.tick(rows.len() as u64)?;
                    for &affected in rows {
                        self.counts[affected] -= 1;
                    }
                }
            }
        }
        Ok(())
    }

    fn undo(&mut self, view: &View<'_>, host: &mut Host<'_>) -> Run<()> {
        let column = self.chosen.pop().expect("a branch selected a column");
        host.event(0x202);
        host.event(view.id(column));
        for &row in view.rows(column) {
            self.covered[row] = false;
            host.budget.tick(view.adjacency[row].len() as u64)?;
            for &other in &view.adjacency[row] {
                if !view.active[other] {
                    continue;
                }
                self.blocked[other] -= 1;
                if self.blocked[other] == 0 {
                    let rows = view.rows(other);
                    host.budget.tick(rows.len() as u64)?;
                    for &affected in rows {
                        self.counts[affected] += 1;
                    }
                }
            }
        }
        Ok(())
    }
}

struct Branch {
    candidates: Vec<usize>,
    next: usize,
}

enum Decision {
    Complete,
    DeadEnd,
    Branch(Branch),
}

fn decision(
    view: &View<'_>,
    component: &Component,
    state: &Construction,
    ranking: Ranking<'_>,
    top_k: usize,
    host: &mut Host<'_>,
    scratch: &mut ScoreScratch,
) -> Run<Decision> {
    host.budget.tick(component.rows.len() as u64)?;
    let available_rows = component
        .rows
        .iter()
        .copied()
        .filter(|&row| !state.covered[row]);
    let Some(mut row) = available_rows
        .clone()
        .min_by_key(|&row| (state.counts[row], view.snapshot.row_ids[row]))
    else {
        return Ok(Decision::Complete);
    };
    let count = state.counts[row];
    if count == 0 {
        return Ok(Decision::DeadEnd);
    }
    if count > 1 && matches!(ranking, Ranking::Scarcity) {
        // Among equally constrained rows, prefer the choice that would lose
        // the most under its next-best compatible alternative.
        let mut largest_regret = -1.0;
        for candidate in available_rows.filter(|&candidate| state.counts[candidate] == count) {
            let incident = &view.adjacency[candidate];
            host.budget.tick(incident.len() as u64)?;
            let mut best = f64::INFINITY;
            let mut second = f64::INFINITY;
            for &column in incident {
                if state.available(view, column) {
                    let cost = view.cost(column) / view.rows(column).len() as f64;
                    if cost < best {
                        second = best;
                        best = cost;
                    } else if cost < second {
                        second = cost;
                    }
                }
            }
            let regret = second - best;
            if regret > largest_regret
                || (regret == largest_regret
                    && view.snapshot.row_ids[candidate] < view.snapshot.row_ids[row])
            {
                largest_regret = regret;
                row = candidate;
            }
        }
    }
    host.budget.tick(view.adjacency[row].len() as u64)?;
    let mut ranked = Vec::new();
    for &column in &view.adjacency[row] {
        if state.available(view, column) {
            ranked.push((
                rank(ranking, column, row, state, view, host, scratch)?,
                column,
            ));
        }
    }
    ranked.sort_unstable_by(|&(a, column_a), &(b, column_b)| {
        a.total_cmp(&b)
            .then_with(|| view.id(column_a).cmp(&view.id(column_b)))
    });
    // Keep only alternatives that fit the remaining backtrack horizon.
    let maximum = host
        .budget
        .limits
        .backtrack_limit
        .saturating_add(1)
        .min(usize::MAX as u64) as usize;
    let random_choice = host.random.index(top_k.min(ranked.len()));
    let selected = ranked.remove(random_choice);
    let candidates = std::iter::once(selected.1)
        .chain(ranked.into_iter().map(|(_, column)| column))
        .take(maximum)
        .collect();
    Ok(Decision::Branch(Branch {
        candidates,
        next: 0,
    }))
}

fn build_component(
    view: &View<'_>,
    component: &Component,
    state: &mut Construction,
    ranking: Ranking<'_>,
    top_k: usize,
    host: &mut Host<'_>,
) -> Run<bool> {
    let mut branches: Vec<Branch> = Vec::new();
    let mut backtracks = 0;
    let mut scratch = ScoreScratch::default();
    loop {
        match decision(view, component, state, ranking, top_k, host, &mut scratch)? {
            Decision::Complete => return Ok(true),
            Decision::Branch(branch) => branches.push(branch),
            Decision::DeadEnd => loop {
                let Some(branch) = branches.last() else {
                    return Ok(false);
                };
                if backtracks >= host.budget.limits.backtrack_limit {
                    return Ok(false);
                }
                state.undo(view, host)?;
                backtracks += 1;
                host.diagnostics.backtracks += 1;
                if branch.next < branch.candidates.len() {
                    break;
                }
                branches.pop();
            },
        }
        let branch = branches.last_mut().expect("a live branch exists");
        let column = branch.candidates[branch.next];
        branch.next += 1;
        state.select(view, column, host)?;
    }
}

fn savings_order(view: &View<'_>, restart: usize, host: &mut Host<'_>) -> Run<Vec<usize>> {
    let mut covered = vec![false; view.adjacency.len()];
    let mut chosen = view.forced.clone();
    host.budget.tick(covered.len() as u64)?;
    let exponent = (restart % 8) as f64 * 0.14;
    for component in &view.components {
        let mut ranked = Vec::new();
        for &column in &component.columns {
            let width = view.rows(column).len();
            host.budget.tick(width as u64)?;
            let Some(savings) = view.savings(column) else {
                continue;
            };
            if width == 1 || savings <= 0.0 {
                continue;
            }
            let factor = if restart < 8 {
                1.0
            } else {
                0.88 + (host.random.next() >> 11) as f64 * (0.24 / ((1_u64 << 53) as f64))
            };
            ranked.push((savings / (width as f64).powf(exponent) * factor, column));
        }
        ranked.sort_unstable_by(|&(a, column_a), &(b, column_b)| {
            b.total_cmp(&a)
                .then_with(|| view.id(column_a).cmp(&view.id(column_b)))
        });
        for &(_, column) in &ranked {
            let rows = view.rows(column);
            host.budget.tick(rows.len() as u64)?;
            if rows.iter().all(|&row| !covered[row]) {
                for &row in rows {
                    covered[row] = true;
                }
                chosen.push(column);
                host.event(0x201);
                host.event(view.id(column));
            }
        }
        for &row in &component.rows {
            host.budget.tick(1)?;
            if !covered[row] {
                let column = view.singleton[row].expect("the savings pass has every singleton");
                chosen.push(column);
                host.event(0x201);
                host.event(view.id(column));
            }
        }
    }
    Ok(chosen)
}

fn construct(
    view: &View<'_>,
    host: &mut Host<'_>,
    restarts: usize,
    top_k: usize,
    score: Option<Ranking<'_>>,
) -> Run<()> {
    let singleton = view.singleton.iter().all(Option::is_some);
    let priced = view
        .features
        .is_some_and(|features| features.row_duals.is_some());
    let offset = host.budget.limits.restart_offset;
    for restart in (0..restarts).map(|r| r + offset) {
        host.budget.tick(1)?;
        host.diagnostics.construction_attempts += 1;
        let result = (|| {
            let chosen = if score.is_none() && singleton && (!priced || restart % 2 == 0) {
                savings_order(view, restart, host)?
            } else {
                let mut state = Construction::new(view, &mut host.budget)?;
                let ranking = score.unwrap_or({
                    if priced {
                        Ranking::Dual
                    } else if restart == 0 {
                        Ranking::Cost
                    } else if singleton {
                        Ranking::Savings
                    } else {
                        Ranking::Scarcity
                    }
                });
                for component in &view.components {
                    if !build_component(
                        view,
                        component,
                        &mut state,
                        ranking,
                        if restart == 0 { 1 } else { top_k },
                        host,
                    )? {
                        return Ok(false);
                    }
                }
                state.chosen
            };
            host.check(view.snapshot, chosen, "construct")
        })();
        match result {
            Ok(true) => host.stall = 0,
            Ok(false) => host.stall += 1,
            Err(stop) => {
                host.rollback();
                return Err(stop);
            }
        }
    }
    Ok(())
}

fn cover_owners(
    view: &View<'_>,
    incumbent: &CheckedCover,
    budget: &mut Budget<'_>,
) -> Run<Vec<usize>> {
    let mut owners = vec![0; view.snapshot.row_ids.len()];
    budget.tick(owners.len() as u64)?;
    for &column in &incumbent.columns {
        budget.tick(view.rows(column).len() as u64)?;
        for &row in view.rows(column) {
            owners[row] = column;
        }
    }
    Ok(owners)
}

/// Rank selected columns by the best overlapping alternative. In the
/// absence of prices, compare the alternative with its conflicting incumbent
/// columns. LP disagreement is 1 - x on the selected columns.
fn order_overlap(
    view: &View<'_>,
    incumbent: &CheckedCover,
    removed: &mut [usize],
    disagreement: bool,
    budget: &mut Budget<'_>,
) -> Run<()> {
    let owners = cover_owners(view, incumbent, budget)?;
    budget.tick(view.snapshot.column_ids.len() as u64)?;
    let mut priority = vec![f64::INFINITY; view.snapshot.column_ids.len()];
    let duals = view
        .features
        .and_then(|features| features.row_duals.as_deref());
    let primal = view
        .features
        .and_then(|features| features.lp_primal.as_deref());
    let selected: HashSet<_> = incumbent.columns.iter().copied().collect();
    let mut conflicts = Vec::new();
    for (column, &representative) in view.representative.iter().enumerate() {
        if column != representative || selected.contains(&column) {
            continue;
        }
        let rows = view.rows(column);
        budget.tick(rows.len() as u64)?;
        conflicts.clear();
        conflicts.extend(rows.iter().map(|&row| owners[row]));
        conflicts.sort_unstable();
        conflicts.dedup();
        let reference = if let Some(duals) = duals {
            rows.iter().map(|&row| duals[row]).sum::<f64>()
        } else {
            conflicts.iter().map(|&other| view.cost(other)).sum()
        };
        let cost = (view.cost(column) - reference) / rows.len() as f64;
        if cost.is_finite() {
            for &other in &conflicts {
                priority[other] = priority[other].min(cost);
            }
        }
    }
    removed.sort_unstable_by(|&a, &b| {
        let lp_order = if disagreement {
            let primal = primal.expect("LP disagreement was validated before search");
            primal[a].total_cmp(&primal[b])
        } else {
            std::cmp::Ordering::Equal
        };
        lp_order
            .then(priority[a].total_cmp(&priority[b]))
            .then_with(|| view.id(a).cmp(&view.id(b)))
    });
    budget.poll()
}

fn destroy(
    view: &View<'_>,
    host: &mut Host<'_>,
    order: DestroyOrder,
    columns: usize,
) -> Run<Option<Trial>> {
    let Some(incumbent) = &host.incumbent else {
        return Ok(None);
    };
    let mut removed = incumbent.columns.clone();
    host.budget.tick(removed.len() as u64)?;
    let count = columns.min(removed.len());
    if count == 0 {
        return Ok(None);
    }
    match order {
        DestroyOrder::HighestCost => removed.sort_unstable_by(|&a, &b| {
            view.cost(b)
                .total_cmp(&view.cost(a))
                .then_with(|| view.id(a).cmp(&view.id(b)))
        }),
        DestroyOrder::Random => {
            for index in 0..count {
                let next = index + host.random.index(removed.len() - index);
                removed.swap(index, next);
            }
        }
        DestroyOrder::Overlap | DestroyOrder::LpDisagreement => {
            order_overlap(
                view,
                incumbent,
                &mut removed,
                order == DestroyOrder::LpDisagreement,
                &mut host.budget,
            )?;
        }
    }
    removed.truncate(count);
    let trial = Trial::new(view, incumbent, removed, None, "repair", &mut host.budget)?;
    for &column in &trial.removed {
        host.event(view.id(column));
    }
    Ok(Some(trial))
}

fn exchange(view: &View<'_>, host: &mut Host<'_>, max_columns: usize) -> Run<Option<Trial>> {
    let Some(incumbent) = &host.incumbent else {
        return Ok(None);
    };
    if incumbent.columns.is_empty() {
        return Ok(None);
    }
    let owner = cover_owners(view, incumbent, &mut host.budget)?;
    host.budget.tick(view.snapshot.column_ids.len() as u64)?;
    let selected: HashSet<_> = incumbent.columns.iter().copied().collect();
    let mut promising = Vec::new();
    for (column, &representative) in view.representative.iter().enumerate() {
        if column != representative || selected.contains(&column) {
            continue;
        }
        let rows = view.rows(column);
        host.budget.tick(rows.len() as u64)?;
        let mut conflicts: Vec<_> = rows.iter().map(|&row| owner[row]).collect();
        conflicts.sort_unstable();
        conflicts.dedup();
        if conflicts.len() + 1 > max_columns || conflicts.len() > 12 {
            continue;
        }
        let width: usize = conflicts.iter().map(|&other| view.rows(other).len()).sum();
        let cost: f64 = conflicts.iter().map(|&other| view.cost(other)).sum();
        let savings = cost - view.cost(column);
        if savings.is_finite() && (width > rows.len() || savings > 0.0) {
            promising.push((column, savings, width == rows.len()));
        }
    }
    if promising.is_empty() {
        return Ok(None);
    }
    promising.sort_unstable_by(|&(a, savings_a, exact_a), &(b, savings_b, exact_b)| {
        exact_b
            .cmp(&exact_a)
            .then(savings_b.total_cmp(&savings_a))
            .then_with(|| view.id(a).cmp(&view.id(b)))
    });
    let (column, _, exact) = promising[host.exchange_cursor % promising.len()];
    host.exchange_cursor += 1;
    let mut removed: Vec<_> = view.rows(column).iter().map(|&row| owner[row]).collect();
    removed.sort_unstable();
    removed.dedup();
    let mut trial = Trial::new(
        view,
        incumbent,
        removed,
        Some(column),
        if exact { "exchange" } else { "ejection" },
        &mut host.budget,
    )?;
    host.event(view.id(column));
    if exact {
        trial.candidate = Some(trial.fixed.iter().copied().chain([column]).collect());
        return Ok(Some(trial));
    }
    let method = residual_method(&trial);
    repair_trial(view, host, trial, method, max_columns)
}

fn residual_method(trial: &Trial) -> RepairMethod {
    if trial.free.len() <= 64 {
        RepairMethod::ExactCover
    } else {
        RepairMethod::ResidualMip
    }
}

fn repair_trial(
    view: &View<'_>,
    host: &mut Host<'_>,
    mut trial: Trial,
    method: RepairMethod,
    max_columns: usize,
) -> Run<Option<Trial>> {
    let candidate = residual::repair(
        view,
        &trial,
        method,
        max_columns,
        &mut host.budget,
        &mut host.diagnostics,
    )?;
    if let Some(candidate) = candidate {
        trial.candidate = Some(candidate);
        Ok(Some(trial))
    } else {
        host.rollback();
        host.stall += 1;
        Ok(None)
    }
}

fn accept(view: &View<'_>, host: &mut Host<'_>, mut trial: Trial) -> Run<()> {
    if let Some(candidate) = trial.candidate.take() {
        if host.check(view.snapshot, candidate, trial.operation)? {
            host.stall = 0;
        } else {
            host.rollback();
            host.stall += 1;
        }
    }
    Ok(())
}

enum KernelOperation<'a> {
    Construct(Option<Ranking<'a>>, usize, usize),
    Destroy(DestroyOrder, usize),
    Repair(RepairMethod, usize),
    Accept,
    Exchange(usize),
}

impl From<PartitionOperation> for KernelOperation<'_> {
    fn from(operation: PartitionOperation) -> Self {
        match operation {
            PartitionOperation::Construct {
                scoring,
                restarts,
                top_k,
            } => {
                let ranking = match scoring {
                    PartitionScoring::Automatic => None,
                    PartitionScoring::Cheapest => Some(Ranking::Cost),
                    PartitionScoring::Savings => Some(Ranking::Savings),
                    PartitionScoring::DualGuided => Some(Ranking::Dual),
                    PartitionScoring::Scarcity => Some(Ranking::Scarcity),
                };
                Self::Construct(ranking, restarts, top_k)
            }
            PartitionOperation::Destroy { order, columns } => Self::Destroy(order, columns),
            PartitionOperation::Repair {
                method,
                max_columns,
            } => Self::Repair(method, max_columns),
            PartitionOperation::Accept => Self::Accept,
            PartitionOperation::Exchange { max_columns } => Self::Exchange(max_columns),
        }
    }
}

fn execute(
    view: &View<'_>,
    host: &mut Host<'_>,
    program: &Program,
    engine: ExecutionEngine,
) -> Run<()> {
    let mut operations = program.operations(engine);
    let mut trial = None;
    while let Some(operation) =
        operations.next_with(host.stall, host.budget.limits.max_work - host.budget.work)
    {
        let operation = match operation {
            Operation::Construct {
                score,
                restarts,
                top_k,
                ..
            } => {
                KernelOperation::Construct(Some(Ranking::Program(score, engine)), *restarts, *top_k)
            }
            Operation::Destroy { order, columns } => KernelOperation::Destroy(*order, *columns),
            Operation::Repair {
                method,
                max_columns,
            } => KernelOperation::Repair(*method, *max_columns),
            Operation::Accept => KernelOperation::Accept,
            Operation::Exchange { max_columns } => KernelOperation::Exchange(*max_columns),
        };
        execute_operation(view, host, &mut trial, operation)?;
    }
    Ok(())
}

fn execute_operation(
    view: &View<'_>,
    host: &mut Host<'_>,
    trial: &mut Option<Trial>,
    operation: KernelOperation<'_>,
) -> Run<()> {
    let open_before = trial.is_some();
    let result = (|| {
        match operation {
            KernelOperation::Construct(score, restarts, top_k) => {
                host.operation(1)?;
                construct(view, host, restarts, top_k, score)?;
            }
            KernelOperation::Destroy(order, columns) => {
                host.operation(2)?;
                *trial = destroy(view, host, order, columns)?;
            }
            KernelOperation::Repair(method, max_columns) => {
                host.operation(3)?;
                if let Some(open) = trial.take() {
                    *trial = repair_trial(view, host, open, method, max_columns)?;
                }
            }
            KernelOperation::Accept => {
                host.operation(4)?;
                if let Some(open) = trial.take() {
                    accept(view, host, open)?;
                }
            }
            KernelOperation::Exchange(max_columns) => {
                host.operation(5)?;
                *trial = exchange(view, host, max_columns)?;
            }
        }
        Ok(())
    })();
    if result.is_err()
        && (open_before
            || matches!(
                operation,
                KernelOperation::Destroy(..) | KernelOperation::Exchange(..)
            ))
    {
        *trial = None;
        host.rollback();
    }
    result
}

fn direct(view: &View<'_>, host: &mut Host<'_>) -> Run<()> {
    if host.budget.limits.construction_restarts > 0 {
        host.operation(1)?;
        construct(
            view,
            host,
            host.budget.limits.construction_restarts,
            3,
            None,
        )?;
    }
    if host.incumbent.is_none() {
        return Ok(());
    }
    let max_columns = host.budget.limits.max_residual_columns;
    let mut size = 0_usize;
    let mut limited = 0;
    let mut stalled = 0;
    for iteration in 0..host.budget.limits.improvement_iterations {
        let truncated = host.diagnostics.truncated_repairs;
        let improved = host.diagnostics.accepted_improvements;
        let result = (|| {
            let trial = if iteration % 3 == 0 {
                host.operation(5)?;
                exchange(view, host, max_columns)?
            } else {
                host.operation(2)?;
                let order = if iteration % 3 == 1 {
                    DestroyOrder::HighestCost
                } else {
                    DestroyOrder::Random
                };
                let Some(trial) = destroy(view, host, order, [3, 5, 8, 12][size])? else {
                    return Ok(());
                };
                host.operation(3)?;
                let method = residual_method(&trial);
                repair_trial(view, host, trial, method, max_columns)?
            };
            if let Some(trial) = trial {
                host.operation(4)?;
                accept(view, host, trial)?;
            }
            Ok(())
        })();
        if let Err(stop) = result {
            host.rollback();
            return Err(stop);
        }
        if host.diagnostics.truncated_repairs > truncated {
            limited += 1;
            if limited == 2 {
                size = size.saturating_sub(1);
                limited = 0;
                stalled = 0;
            }
        } else if host.diagnostics.accepted_improvements > improved {
            limited = 0;
            stalled = 0;
        } else {
            stalled += 1;
            if stalled == 2 {
                size = (size + 1).min(3);
                stalled = 0;
            }
        }
    }
    Ok(())
}
