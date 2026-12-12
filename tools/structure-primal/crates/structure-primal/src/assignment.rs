use crate::arithmetic::{exact_divide, exact_product, exact_sum};
use crate::normalize::merge_duplicates;
use crate::{Budget, InputError, Kind, Model, PrimitiveResult, Row, StopReason};
use std::cmp::Ordering;

const MAX_REPAIR_TRIALS: usize = 8_192;

pub(crate) fn construct(
    model: &Model,
    budget: &mut Budget<'_>,
) -> Result<PrimitiveResult, StopReason> {
    let assignment = match Assignment::detect(model, budget) {
        Ok(assignment) => assignment,
        Err(DetectionError::Unsupported(reason)) => {
            return Ok(PrimitiveResult::Unsupported(reason))
        }
        Err(DetectionError::Miss(reason)) => return Ok(PrimitiveResult::Miss(reason)),
        Err(DetectionError::Interrupted(reason)) => return Err(reason),
    };
    assignment.construct(budget)
}

enum DetectionError {
    Unsupported(&'static str),
    Miss(&'static str),
    Interrupted(StopReason),
}

impl From<StopReason> for DetectionError {
    fn from(reason: StopReason) -> Self {
        Self::Interrupted(reason)
    }
}

impl From<InputError> for DetectionError {
    fn from(error: InputError) -> Self {
        match error {
            InputError::Interrupted(reason) => Self::Interrupted(reason),
            _ => Self::Unsupported("assignment normalization failed"),
        }
    }
}

struct Group {
    quota: usize,
    alternatives: Vec<usize>,
}

struct Alternative {
    column: usize,
    selected_value: bool,
    group: usize,
    resources: Vec<Impact>,
}

struct Impact {
    resource: usize,
    weight: f64,
    first_on_gate: bool,
}

struct Capacity {
    gate: usize,
    bounds: [(f64, f64); 2],
    alternatives: Vec<usize>,
}

struct Gate {
    column: Option<usize>,
    cost: f64,
}

struct Assignment<'a> {
    model: &'a Model,
    values: Vec<f64>,
    groups: Vec<Group>,
    alternatives: Vec<Alternative>,
    capacities: Vec<Capacity>,
    gates: Vec<Gate>,
}

impl<'a> Assignment<'a> {
    fn detect(model: &'a Model, budget: &mut Budget<'_>) -> Result<Self, DetectionError> {
        let n = model.kinds.len();
        budget.charge(n as u64)?;
        let mut fixed = Vec::with_capacity(n);
        let mut values = Vec::with_capacity(n);
        let sign = if model.maximize { -1.0 } else { 1.0 };
        for column in 0..n {
            budget.charge(1)?;
            let lo = model.lower[column];
            let hi = model.upper[column];
            let domain = if model.kinds[column] == Kind::Binary {
                match (lo <= 0.0 && hi >= 0.0, lo <= 1.0 && hi >= 1.0) {
                    (true, true) => None,
                    (true, false) => Some(0.0),
                    (false, true) => Some(1.0),
                    (false, false) => {
                        return Err(DetectionError::Miss("assignment binary domain is empty"))
                    }
                }
            } else if lo == hi {
                if model.kinds[column] == Kind::Integer && lo != lo.trunc() {
                    return Err(DetectionError::Miss(
                        "assignment fixed integer is fractional",
                    ));
                }
                Some(lo)
            } else {
                return Err(DetectionError::Unsupported(
                    "assignment requires binary decisions",
                ));
            };
            fixed.push(domain);
            values.push(domain.unwrap_or(f64::from(sign * model.costs[column] < 0.0)));
        }

        let mut assignment = Self {
            model,
            values,
            groups: Vec::new(),
            alternatives: Vec::new(),
            capacities: Vec::new(),
            gates: Vec::new(),
        };
        let mut by_column = vec![None; n];
        let mut capacity_rows = Vec::new();
        for row in &model.rows {
            budget.charge(1)?;
            let row = remove_fixed(row, &fixed, budget)?;
            if row.terms.is_empty() {
                if row.lo > 0.0 || row.hi < 0.0 {
                    return Err(DetectionError::Miss(
                        "assignment constant row is infeasible",
                    ));
                }
                continue;
            }
            if row.lo.is_infinite() && row.hi.is_infinite() {
                continue;
            }
            if let Some(quota) = choice_quota(&row, budget)? {
                let group = assignment.groups.len();
                let mut alternatives = Vec::with_capacity(row.terms.len());
                for (column, coefficient) in row.terms {
                    budget.charge(1)?;
                    if by_column[column].is_some() {
                        return Err(DetectionError::Unsupported(
                            "overlapping assignment choices",
                        ));
                    }
                    let alternative = assignment.alternatives.len();
                    by_column[column] = Some(alternative);
                    alternatives.push(alternative);
                    assignment.alternatives.push(Alternative {
                        column,
                        selected_value: coefficient > 0.0,
                        group,
                        resources: Vec::new(),
                    });
                }
                assignment.groups.push(Group {
                    quota,
                    alternatives,
                });
            } else {
                capacity_rows.push(row);
            }
        }
        if assignment.groups.is_empty() {
            return Err(DetectionError::Unsupported("no assignment quota rows"));
        }
        assignment.add_capacities(capacity_rows, &by_column, budget)?;
        Ok(assignment)
    }

    fn add_capacities(
        &mut self,
        rows: Vec<Row>,
        by_column: &[Option<usize>],
        budget: &mut Budget<'_>,
    ) -> Result<(), DetectionError> {
        let groups = self.groups.len();
        let nodes = groups + rows.len();
        budget.charge(nodes as u64)?;
        let mut parity = vec![Vec::new(); nodes];
        let mut guard_columns = Vec::with_capacity(rows.len());
        for (resource, row) in rows.iter().enumerate() {
            budget.charge(1)?;
            let mut guard = None;
            let node = groups + resource;
            for &(column, coefficient) in &row.terms {
                budget.charge(1)?;
                if let Some(alternative) = by_column[column] {
                    let alternative = &self.alternatives[alternative];
                    let opposite = (coefficient > 0.0) != alternative.selected_value;
                    parity[alternative.group].push((node, opposite));
                    parity[node].push((alternative.group, opposite));
                } else if guard.replace((column, coefficient)).is_some() {
                    return Err(DetectionError::Unsupported(
                        "assignment capacity has multiple guards",
                    ));
                }
            }
            guard_columns.push(guard);
        }
        let orientations = self.orient(&rows, &parity, budget)?;

        let sign = if self.model.maximize { -1.0 } else { 1.0 };
        budget.charge(by_column.len() as u64)?;
        let mut gates_by_column = vec![None; by_column.len()];
        for (resource, row) in rows.into_iter().enumerate() {
            budget.charge(1)?;
            let reversed = orientations[groups + resource].unwrap_or(false);
            let guard = guard_columns[resource];
            let gate = if let Some((column, _)) = guard {
                *gates_by_column[column].get_or_insert_with(|| {
                    let gate = self.gates.len();
                    self.gates.push(Gate {
                        column: Some(column),
                        cost: sign * self.model.costs[column],
                    });
                    gate
                })
            } else {
                let gate = self.gates.len();
                self.gates.push(Gate {
                    column: None,
                    cost: 0.0,
                });
                gate
            };

            let mut shift = 0.0;
            let mut alternatives = Vec::new();
            for (column, coefficient) in row.terms {
                budget.charge(1)?;
                let Some(alternative) = by_column[column] else {
                    continue;
                };
                if !self.alternatives[alternative].selected_value {
                    shift = exact_sum(shift, coefficient).ok_or(NORMALIZATION)?;
                }
                alternatives.push(alternative);
                self.alternatives[alternative].resources.push(Impact {
                    resource,
                    weight: coefficient.abs(),
                    first_on_gate: false,
                });
            }
            let (lo, hi) = if reversed {
                (-row.hi, -row.lo)
            } else {
                (row.lo, row.hi)
            };
            let shift = if reversed { -shift } else { shift };
            let active_shift =
                guard.map_or(0.0, |(_, value)| if reversed { -value } else { value });
            let low = shift_bound(lo, shift)?;
            let high = shift_bound(hi, shift)?;
            let bounds = [
                (low, high),
                (
                    shift_bound(low, active_shift)?,
                    shift_bound(high, active_shift)?,
                ),
            ];
            self.capacities.push(Capacity {
                gate,
                bounds,
                alternatives,
            });
        }
        budget.charge(self.gates.len() as u64)?;
        let mut last_seen = vec![None; self.gates.len()];
        for (option, alternative) in self.alternatives.iter_mut().enumerate() {
            budget.charge(1)?;
            for impact in &mut alternative.resources {
                budget.charge(1)?;
                let gate = self.capacities[impact.resource].gate;
                impact.first_on_gate = last_seen[gate] != Some(option);
                last_seen[gate] = Some(option);
            }
        }
        Ok(())
    }

    fn orient(
        &mut self,
        rows: &[Row],
        parity: &[Vec<(usize, bool)>],
        budget: &mut Budget<'_>,
    ) -> Result<Vec<Option<bool>>, DetectionError> {
        let groups = self.groups.len();
        budget.charge(parity.len() as u64)?;
        let mut orientation = vec![None; parity.len()];
        let mut component = Vec::new();
        for root in 0..groups {
            budget.charge(1)?;
            if orientation[root].is_some() {
                continue;
            }
            component.clear();
            orientation[root] = Some(false);
            component.push(root);
            let mut selected = [0usize; 2];
            let mut upper_rows = [0usize; 2];
            let mut scan = 0;
            while scan < component.len() {
                budget.charge(1)?;
                let node = component[scan];
                scan += 1;
                let reversed = orientation[node].unwrap();
                if node < groups {
                    let group = &self.groups[node];
                    selected[usize::from(reversed)] += group.quota;
                    selected[usize::from(!reversed)] += group.alternatives.len() - group.quota;
                } else {
                    let row = &rows[node - groups];
                    if row.lo.is_finite() != row.hi.is_finite() {
                        upper_rows[usize::from(row.hi.is_finite() == reversed)] += 1;
                    }
                }
                for &(neighbor, opposite) in &parity[node] {
                    budget.charge(1)?;
                    let required = reversed ^ opposite;
                    match orientation[neighbor] {
                        Some(prior) if prior != required => {
                            return Err(DetectionError::Unsupported(
                                "incompatible assignment literal polarities",
                            ));
                        }
                        Some(_) => {}
                        None => {
                            orientation[neighbor] = Some(required);
                            component.push(neighbor);
                        }
                    }
                }
            }
            // Both orientations are equivalent. The smaller quota needs fewer
            // insertions. In a tie, prefer upper capacity on one-sided rows.
            let flip = (selected[1], upper_rows[0]) < (selected[0], upper_rows[1]);
            for &node in &component {
                budget.charge(1)?;
                let reversed = orientation[node].unwrap() ^ flip;
                orientation[node] = Some(reversed);
                if node >= groups || !reversed {
                    continue;
                }
                let group = &mut self.groups[node];
                group.quota = group.alternatives.len() - group.quota;
                for &option in &group.alternatives {
                    budget.charge(1)?;
                    self.alternatives[option].selected_value ^= true;
                }
            }
        }
        Ok(orientation)
    }
}

const NORMALIZATION: DetectionError =
    DetectionError::Unsupported("inexact assignment row normalization");

fn remove_fixed(
    row: &Row,
    fixed: &[Option<f64>],
    budget: &mut Budget<'_>,
) -> Result<Row, DetectionError> {
    let mut terms = merge_duplicates(&row.terms, budget)?.ok_or(NORMALIZATION)?;
    let mut shift = 0.0;
    let mut retained = 0;
    for index in 0..terms.len() {
        budget.charge(1)?;
        let (column, coefficient) = terms[index];
        if let Some(value) = fixed[column] {
            let contribution = exact_product(coefficient, value).ok_or(NORMALIZATION)?;
            shift = exact_sum(shift, contribution).ok_or(NORMALIZATION)?;
        } else {
            terms[retained] = terms[index];
            retained += 1;
        }
    }
    terms.truncate(retained);
    Ok(Row {
        lo: shift_bound(row.lo, shift)?,
        hi: shift_bound(row.hi, shift)?,
        terms,
    })
}

fn shift_bound(bound: f64, shift: f64) -> Result<f64, DetectionError> {
    if bound.is_infinite() {
        Ok(bound)
    } else {
        exact_sum(bound, -shift).ok_or(NORMALIZATION)
    }
}

fn choice_quota(row: &Row, budget: &mut Budget<'_>) -> Result<Option<usize>, DetectionError> {
    if row.lo != row.hi {
        return Ok(None);
    }
    let scale = row.terms[0].1.abs();
    let mut negative = 0;
    for &(_, coefficient) in &row.terms {
        budget.charge(1)?;
        if coefficient.abs() != scale {
            return Ok(None);
        }
        negative += usize::from(coefficient < 0.0);
    }
    let Some(scaled) = exact_divide(row.lo, scale) else {
        return Ok(None);
    };
    if scaled.trunc() != scaled {
        return Ok(None);
    }
    let quota = scaled + negative as f64;
    if !(0.0..=row.terms.len() as f64).contains(&quota) {
        return Err(DetectionError::Miss(
            "assignment literal quota is out of range",
        ));
    }
    Ok(Some(quota as usize))
}

#[derive(Clone, Copy, Default)]
struct Measure {
    upper: usize,
    lower: usize,
    deficit: f64,
}

impl Measure {
    fn replace(&mut self, old: Self, new: Self) {
        self.upper = self.upper - old.upper + new.upper;
        self.lower = self.lower - old.lower + new.lower;
        self.deficit = if self.lower == 0 {
            0.0
        } else {
            (self.deficit - old.deficit + new.deficit).max(0.0)
        };
    }

    fn compare(self, other: Self) -> Ordering {
        self.upper
            .cmp(&other.upper)
            .then_with(|| self.lower.cmp(&other.lower))
            .then_with(|| self.deficit.total_cmp(&other.deficit))
    }
}

#[derive(Clone, Copy, Default)]
struct GateState {
    measure: [Measure; 2],
    open: usize,
}

impl GateState {
    fn choose(&mut self, gate: &Gate) {
        self.open = match self.measure[1].compare(self.measure[0]) {
            Ordering::Less => 1,
            Ordering::Equal => usize::from(gate.cost < 0.0),
            Ordering::Greater => 0,
        };
    }

    fn measure(self) -> Measure {
        self.measure[self.open]
    }
}

#[derive(Clone, Copy, Default)]
struct Load {
    weight: f64,
    count: usize,
}

impl Capacity {
    fn measure(&self, load: f64, open: usize) -> Measure {
        let (lo, hi) = self.bounds[open];
        if !load.is_finite() {
            return Measure {
                upper: 1,
                ..Measure::default()
            };
        }
        let short = bound_exceeded(lo, load);
        Measure {
            upper: usize::from(bound_exceeded(load, hi)),
            lower: usize::from(short),
            deficit: if short {
                (lo - load) / lo.abs().max(1.0)
            } else {
                0.0
            },
        }
    }
}

fn bound_exceeded(left: f64, right: f64) -> bool {
    left > right && (left - right) > 16.0 * f64::EPSILON * left.abs().max(right.abs())
}

#[derive(Clone, Copy)]
struct Checkpoint {
    undo: usize,
    measure: Measure,
}

enum Undo {
    Selection(usize),
    Load {
        resource: usize,
        load: Load,
        gate: GateState,
    },
}

struct State<'a> {
    assignment: &'a Assignment<'a>,
    selected: Vec<bool>,
    counts: Vec<usize>,
    loads: Vec<Load>,
    gates: Vec<GateState>,
    undo: Vec<Undo>,
    measure: Measure,
}

impl<'a> State<'a> {
    fn new(assignment: &'a Assignment<'a>, budget: &mut Budget<'_>) -> Result<Self, StopReason> {
        budget.charge(
            (assignment.alternatives.len()
                + assignment.groups.len()
                + assignment.capacities.len()
                + assignment.gates.len()) as u64,
        )?;
        let mut state = Self {
            assignment,
            selected: vec![false; assignment.alternatives.len()],
            counts: vec![0; assignment.groups.len()],
            loads: vec![Load::default(); assignment.capacities.len()],
            gates: vec![GateState::default(); assignment.gates.len()],
            undo: Vec::new(),
            measure: Measure::default(),
        };
        for capacity in &assignment.capacities {
            budget.charge(1)?;
            for open in 0..2 {
                state.gates[capacity.gate].measure[open]
                    .replace(Measure::default(), capacity.measure(0.0, open));
            }
        }
        for (gate, data) in state.gates.iter_mut().zip(&assignment.gates) {
            budget.charge(1)?;
            gate.choose(data);
            state.measure.replace(Measure::default(), gate.measure());
        }
        Ok(state)
    }

    fn checkpoint(&self) -> Checkpoint {
        Checkpoint {
            undo: self.undo.len(),
            measure: self.measure,
        }
    }

    fn rollback(
        &mut self,
        checkpoint: Checkpoint,
        budget: &mut Budget<'_>,
    ) -> Result<(), StopReason> {
        while self.undo.len() > checkpoint.undo {
            budget.charge(1)?;
            match self.undo.pop().unwrap() {
                Undo::Selection(alternative) => self.toggle_selection(alternative),
                Undo::Load {
                    resource,
                    load,
                    gate,
                } => {
                    self.loads[resource] = load;
                    self.gates[self.assignment.capacities[resource].gate] = gate;
                }
            }
        }
        self.measure = checkpoint.measure;
        Ok(())
    }

    fn toggle_selection(&mut self, option: usize) {
        let group = self.assignment.alternatives[option].group;
        if self.selected[option] {
            self.counts[group] -= 1;
        } else {
            self.counts[group] += 1;
        }
        self.selected[option] ^= true;
    }

    fn toggle(&mut self, option: usize, budget: &mut Budget<'_>) -> Result<(), StopReason> {
        budget.charge(1)?;
        self.undo.push(Undo::Selection(option));
        self.toggle_selection(option);
        for &Impact {
            resource, weight, ..
        } in &self.assignment.alternatives[option].resources
        {
            budget.charge(1)?;
            let capacity = &self.assignment.capacities[resource];
            let gate_id = capacity.gate;
            let before = self.loads[resource];
            let old_gate = self.gates[gate_id];
            self.undo.push(Undo::Load {
                resource,
                load: before,
                gate: old_gate,
            });
            let load = &mut self.loads[resource];
            if self.selected[option] {
                load.count += 1;
                load.weight += weight;
            } else {
                load.count -= 1;
                load.weight = if load.count == 0 {
                    0.0
                } else {
                    load.weight - weight
                };
            }
            let gate = &mut self.gates[gate_id];
            for open in 0..2 {
                gate.measure[open].replace(
                    capacity.measure(before.weight, open),
                    capacity.measure(load.weight, open),
                );
            }
            gate.choose(&self.assignment.gates[gate_id]);
            self.measure.replace(old_gate.measure(), gate.measure());
        }
        Ok(())
    }

    fn move_choice(
        &mut self,
        from: usize,
        to: usize,
        budget: &mut Budget<'_>,
    ) -> Result<(), StopReason> {
        self.toggle(from, budget)?;
        self.toggle(to, budget)?;
        Ok(())
    }

    fn price(
        &self,
        option: usize,
        before: Checkpoint,
        budget: &mut Budget<'_>,
    ) -> Result<f64, StopReason> {
        let alternative = &self.assignment.alternatives[option];
        let model = self.assignment.model;
        let delta = if alternative.selected_value != model.maximize {
            1.0
        } else {
            -1.0
        };
        let mut price = delta * model.costs[alternative.column];
        // The first touched row of a gate records the state before this choice.
        // Subsequent rows contribute capacity pressure but share the same charge.
        for (
            index,
            &Impact {
                resource,
                weight,
                first_on_gate,
            },
        ) in alternative.resources.iter().enumerate()
        {
            budget.charge(1)?;
            let capacity = &self.assignment.capacities[resource];
            let open = self.gates[capacity.gate].open;
            if first_on_gate {
                let Undo::Load { gate: prior, .. } = self.undo[before.undo + 1 + index] else {
                    unreachable!("choice capacity must record its prior gate state");
                };
                price +=
                    (open as f64 - prior.open as f64) * self.assignment.gates[capacity.gate].cost;
            }
            let (_, upper) = capacity.bounds[open];
            if upper.is_finite() {
                let slack = (upper - self.loads[resource].weight).max(0.0);
                price += weight / (weight + slack);
            }
        }
        Ok(if price.is_nan() { f64::INFINITY } else { price })
    }

    fn blockers(
        &self,
        locked: &[usize],
        budget: &mut Budget<'_>,
    ) -> Result<Vec<usize>, StopReason> {
        let mut candidates = Vec::new();
        for (id, capacity) in self.assignment.capacities.iter().enumerate() {
            budget.charge(1)?;
            let gate = self.gates[capacity.gate];
            let load = self.loads[id].weight;
            let obstructs = if self.measure.upper > 0 {
                gate.measure().upper > 0
                    && (0..2).any(|open| capacity.measure(load, open).upper > 0)
            } else {
                capacity.measure(load, gate.open).lower > 0
            };
            if !obstructs {
                continue;
            }
            for &option in &capacity.alternatives {
                budget.charge(1)?;
                if self.selected[option] && !locked.contains(&option) {
                    candidates.push(option);
                }
            }
        }
        budget.charge_sort(candidates.len())?;
        candidates.sort_unstable();
        budget.check()?;
        candidates.dedup();
        Ok(candidates)
    }
}

struct Choice {
    group: usize,
    legal: usize,
    best: Option<(f64, usize)>,
    second: f64,
}

impl Choice {
    fn regret(&self) -> f64 {
        match (self.legal, self.best) {
            (1, _) => f64::INFINITY,
            (_, Some((first, _))) if self.second != first => self.second - first,
            _ => 0.0,
        }
    }

    fn precedes(&self, other: &Self) -> bool {
        self.legal
            .cmp(&other.legal)
            .then_with(|| other.regret().total_cmp(&self.regret()))
            .then_with(|| self.group.cmp(&other.group))
            == Ordering::Less
    }
}

impl Assignment<'_> {
    fn construct(mut self, budget: &mut Budget<'_>) -> Result<PrimitiveResult, StopReason> {
        let mut state = State::new(&self, budget)?;
        if state.measure.upper != 0 {
            return Ok(PrimitiveResult::Miss(
                "assignment has no feasible empty capacity state",
            ));
        }
        let mut search = Search {
            remaining: MAX_REPAIR_TRIALS,
        };
        while let Some(choice) = self.choose(&mut state, budget)? {
            if let Some((_, option)) = choice.best {
                state.toggle(option, budget)?;
            } else if !search.insert(&mut state, choice.group, budget)? {
                return Ok(PrimitiveResult::Miss(
                    "assignment capacity repair exhausted",
                ));
            }
            state.undo.clear();
        }

        while state.measure.lower != 0 {
            if !search.utilization(&mut state, budget)? {
                return Ok(PrimitiveResult::Miss(
                    "assignment lower utilization repair exhausted",
                ));
            }
            state.undo.clear();
        }

        let State {
            selected, gates, ..
        } = state;
        for (option, data) in self.alternatives.iter().enumerate() {
            budget.charge(1)?;
            let value = selected[option] == data.selected_value;
            self.values[data.column] = if value { 1.0 } else { 0.0 };
        }
        for (gate, data) in self.gates.iter().enumerate() {
            budget.charge(1)?;
            if let Some(column) = data.column {
                self.values[column] = gates[gate].open as f64;
            }
        }
        budget.check()?;
        Ok(PrimitiveResult::Candidate(self.values))
    }

    fn choose(
        &self,
        state: &mut State<'_>,
        budget: &mut Budget<'_>,
    ) -> Result<Option<Choice>, StopReason> {
        let mut next = None;
        for (group, data) in self.groups.iter().enumerate() {
            budget.charge(1)?;
            if state.counts[group] == data.quota {
                continue;
            }
            let mut choice = Choice {
                group,
                legal: 0,
                best: None,
                second: f64::INFINITY,
            };
            for &option in &data.alternatives {
                budget.charge(1)?;
                if state.selected[option] {
                    continue;
                }
                let checkpoint = state.checkpoint();
                state.toggle(option, budget)?;
                if state.measure.upper == 0 {
                    choice.legal += 1;
                    let price = state.price(option, checkpoint, budget)?;
                    if choice
                        .best
                        .is_none_or(|(best, _)| price.total_cmp(&best).is_lt())
                    {
                        choice.second = choice.best.map_or(f64::INFINITY, |(price, _)| price);
                        choice.best = Some((price, option));
                    } else if price.total_cmp(&choice.second).is_lt() {
                        choice.second = price;
                    }
                }
                state.rollback(checkpoint, budget)?;
            }
            if next.as_ref().is_none_or(|prior| choice.precedes(prior)) {
                if choice.legal == 0 {
                    return Ok(Some(choice));
                }
                next = Some(choice);
            }
        }
        Ok(next)
    }
}

#[derive(Clone, Copy)]
enum Goal {
    Place,
    Utilization(Measure),
}

impl Goal {
    fn met(self, state: &State<'_>) -> bool {
        if state.measure.upper != 0 {
            return false;
        }
        match self {
            Self::Place => true,
            Self::Utilization(prior) => state.measure.compare(prior).is_lt(),
        }
    }
}

struct Search {
    remaining: usize,
}

impl Search {
    fn trial(&mut self, budget: &mut Budget<'_>) -> Result<bool, StopReason> {
        budget.charge(1)?;
        if self.remaining == 0 {
            return Ok(false);
        }
        self.remaining -= 1;
        Ok(true)
    }

    fn insert(
        &mut self,
        state: &mut State<'_>,
        group: usize,
        budget: &mut Budget<'_>,
    ) -> Result<bool, StopReason> {
        let choices = &state.assignment.groups[group].alternatives;
        for neighborhood in [
            Neighborhood::Relocate,
            Neighborhood::Exchange,
            Neighborhood::Eject,
        ] {
            for &option in choices {
                budget.charge(1)?;
                if state.selected[option] {
                    continue;
                }
                if !self.trial(budget)? {
                    return Ok(false);
                }
                let checkpoint = state.checkpoint();
                state.toggle(option, budget)?;
                if self.repair(state, Goal::Place, &[option], neighborhood, budget)? {
                    return Ok(true);
                }
                state.rollback(checkpoint, budget)?;
            }
        }
        Ok(false)
    }

    fn utilization(
        &mut self,
        state: &mut State<'_>,
        budget: &mut Budget<'_>,
    ) -> Result<bool, StopReason> {
        let goal = Goal::Utilization(state.measure);
        for neighborhood in [
            Neighborhood::Direct,
            Neighborhood::Relocate,
            Neighborhood::Exchange,
            Neighborhood::Eject,
        ] {
            for (from, alternative) in state.assignment.alternatives.iter().enumerate() {
                budget.charge(1)?;
                if !state.selected[from] {
                    continue;
                }
                for &to in &state.assignment.groups[alternative.group].alternatives {
                    budget.charge(1)?;
                    if state.selected[to] {
                        continue;
                    }
                    if !self.trial(budget)? {
                        return Ok(false);
                    }
                    let checkpoint = state.checkpoint();
                    state.move_choice(from, to, budget)?;
                    if goal.met(state) || self.repair(state, goal, &[to], neighborhood, budget)? {
                        return Ok(true);
                    }
                    state.rollback(checkpoint, budget)?;
                }
            }
        }
        Ok(false)
    }

    fn repair(
        &mut self,
        state: &mut State<'_>,
        goal: Goal,
        locked: &[usize],
        neighborhood: Neighborhood,
        budget: &mut Budget<'_>,
    ) -> Result<bool, StopReason> {
        if matches!(neighborhood, Neighborhood::Direct) || self.remaining == 0 {
            return Ok(false);
        }
        for from in state.blockers(locked, budget)? {
            budget.charge(1)?;
            let group = state.assignment.alternatives[from].group;
            for &to in &state.assignment.groups[group].alternatives {
                budget.charge(1)?;
                if state.selected[to] {
                    continue;
                }
                if !self.trial(budget)? {
                    return Ok(false);
                }
                let checkpoint = state.checkpoint();
                state.move_choice(from, to, budget)?;
                let success = match neighborhood {
                    Neighborhood::Direct => unreachable!(),
                    Neighborhood::Relocate => goal.met(state),
                    Neighborhood::Exchange => {
                        self.exchange(state, goal, locked, from, to, budget)?
                    }
                    Neighborhood::Eject => {
                        // The first replacement may overload another resource.
                        // Preserve it while relocating a second incumbent.
                        state.measure.upper > 0
                            && self.repair(
                                state,
                                goal,
                                &[locked[0], to],
                                Neighborhood::Relocate,
                                budget,
                            )?
                    }
                };
                if success {
                    return Ok(true);
                }
                state.rollback(checkpoint, budget)?;
            }
        }
        Ok(false)
    }

    fn exchange(
        &mut self,
        state: &mut State<'_>,
        goal: Goal,
        locked: &[usize],
        first_from: usize,
        first_to: usize,
        budget: &mut Budget<'_>,
    ) -> Result<bool, StopReason> {
        let alternatives = &state.assignment.alternatives;
        for (from, data) in alternatives.iter().enumerate() {
            budget.charge(1)?;
            if !state.selected[from]
                || from == first_to
                || locked.contains(&from)
                || !share_capacity(&alternatives[first_to], data, budget)?
            {
                continue;
            }
            for &to in &state.assignment.groups[data.group].alternatives {
                budget.charge(1)?;
                if state.selected[to]
                    || to == first_from
                    || !share_capacity(&alternatives[first_from], &alternatives[to], budget)?
                {
                    continue;
                }
                if !self.trial(budget)? {
                    return Ok(false);
                }
                let checkpoint = state.checkpoint();
                state.move_choice(from, to, budget)?;
                if goal.met(state) {
                    return Ok(true);
                }
                state.rollback(checkpoint, budget)?;
            }
        }
        Ok(false)
    }
}

#[derive(Clone, Copy)]
enum Neighborhood {
    Direct,
    Relocate,
    Exchange,
    Eject,
}

fn share_capacity(
    left: &Alternative,
    right: &Alternative,
    budget: &mut Budget<'_>,
) -> Result<bool, StopReason> {
    let (mut i, mut j) = (0, 0);
    while i < left.resources.len() && j < right.resources.len() {
        budget.charge(1)?;
        match left.resources[i].resource.cmp(&right.resources[j].resource) {
            Ordering::Less => i += 1,
            Ordering::Greater => j += 1,
            Ordering::Equal => return Ok(true),
        }
    }
    Ok(false)
}
