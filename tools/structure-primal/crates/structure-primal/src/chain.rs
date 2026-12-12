//! Strict recognition and construction for complete, capacity-limited path covers.

use std::cmp::Ordering;
use std::collections::{BTreeMap, BinaryHeap};
use std::iter::once;

use crate::arithmetic::{exact_product, exact_sum};
use crate::budget::CHECK_INTERVAL;
use crate::{Budget, Kind, Mode, Model, Row, StopReason};

const UNSET: usize = usize::MAX;

#[derive(Clone, Copy)]
enum Column {
    Fixed,
    Boundary,
    State(usize),
    Link { tail: usize, head: usize },
    Start,
    End,
}

struct State {
    column: usize,
    increment: f64,
    start: usize,
    end: usize,
}

pub(crate) struct Chain<'a> {
    model: &'a Model,
    states: Vec<State>,
    links: Vec<usize>,
    paths: usize,
    capacity: f64,
}

// An increment equal to capacity fixes a state at its upper bound. Preserve
// these columns through row normalization when the column counts and common
// capacity identify them unambiguously.
pub(crate) fn fixed_state_capacity(
    model: &Model,
    budget: &mut Budget<'_>,
) -> Result<Option<f64>, StopReason> {
    let mut binaries = 0usize;
    let mut open = 0;
    let mut open_capacity = None;
    let mut fixed = BTreeMap::new();
    for (chunk, kinds) in model.kinds.chunks(CHECK_INTERVAL).enumerate() {
        budget.charge(kinds.len() as u64)?;
        for (index, kind) in kinds.iter().enumerate() {
            let column = chunk * CHECK_INTERVAL + index;
            let lo = model.lower[column];
            let hi = model.upper[column];
            match kind {
                Kind::Binary if lo == 0.0 && hi == 1.0 => binaries += 1,
                Kind::Continuous if lo > 0.0 && hi.is_finite() => {
                    if lo == hi {
                        budget.charge(1)?;
                        *fixed.entry(hi.to_bits()).or_insert(0) += 1;
                    } else {
                        if hi != *open_capacity.get_or_insert(hi) {
                            return Ok(None);
                        }
                        open += 1;
                    }
                }
                _ => {}
            }
        }
    }
    let states = binaries.isqrt();
    if fixed.is_empty()
        || states < 3
        || states <= open
        || states.checked_mul(states + 1) != Some(binaries)
    {
        return Ok(None);
    }
    if let Some(capacity) = open_capacity {
        return Ok((fixed.get(&capacity.to_bits()) == Some(&(states - open))).then_some(capacity));
    }
    let mut capacity = None;
    for (value, count) in fixed {
        budget.charge(1)?;
        if count == states && capacity.replace(f64::from_bits(value)).is_some() {
            return Ok(None);
        }
    }
    Ok(capacity)
}

pub(crate) fn detect<'a>(
    model: &'a Model,
    fixed_state_capacity: Option<f64>,
    budget: &mut Budget<'_>,
) -> Result<Option<Chain<'a>>, StopReason> {
    let mut states = Vec::new();
    let mut capacity = 0.0;
    let mut binaries = 0;
    budget.charge(model.kinds.len() as u64)?;
    let mut columns = Vec::with_capacity(model.kinds.len());
    for (column, kind) in model.kinds.iter().enumerate() {
        budget.charge(1)?;
        let lower = model.lower[column];
        let upper = model.upper[column];
        let is_fixed_state = *kind == Kind::Continuous && fixed_state_capacity == Some(lower);
        let role = if lower == upper && !is_fixed_state {
            Column::Fixed
        } else {
            match kind {
                Kind::Binary if lower == 0.0 && upper == 1.0 => {
                    binaries += 1;
                    Column::Boundary
                }
                Kind::Continuous if lower > 0.0 && upper.is_finite() => {
                    if states.is_empty() {
                        capacity = upper;
                    }
                    if upper != capacity || lower > capacity {
                        return Ok(None);
                    }
                    let state = states.len();
                    states.push(State {
                        column,
                        increment: lower,
                        start: UNSET,
                        end: UNSET,
                    });
                    Column::State(state)
                }
                _ => return Ok(None),
            }
        };
        columns.push(role);
    }

    let count = states.len();
    // With fewer states the link memberships cannot distinguish the unit quotas.
    if count < 3 {
        return Ok(None);
    }
    let Some(required_binaries) = count.checked_mul(count + 1) else {
        return Ok(None);
    };
    let Some(required_rows) = required_binaries.checked_add(2) else {
        return Ok(None);
    };
    if binaries != required_binaries || model.rows.len() < required_rows {
        return Ok(None);
    }
    let required_links = required_binaries - 2 * count;
    let required_quotas = 2 * count + 2;
    // There is one slot per required link column. A complete block must fill
    // every slot with exactly one witness taken from a row in the sparse input.
    budget.charge(required_rows as u64)?;
    let mut links = vec![UNSET; required_links];
    let mut quotas = Vec::with_capacity(required_quotas);
    let mut link_count = 0;
    for row in &model.rows {
        budget.charge(1)?;
        if row.terms.is_empty() {
            // Normalization keeps satisfied empty rows from fixed substitution.
            if row.lo > 0.0 || row.hi < 0.0 {
                return Ok(None);
            }
        } else if row.lo == row.hi {
            if quotas.len() == required_quotas {
                return Ok(None);
            }
            quotas.push(row);
        } else {
            budget.charge(3)?;
            let Some((bit, tail, head)) = guard(row, &columns, &states, capacity) else {
                return Ok(None);
            };
            let index = edge_index(count, tail, head);
            if links[index] != UNSET {
                return Ok(None);
            }
            links[index] = bit;
            columns[bit] = Column::Link { tail, head };
            link_count += 1;
        }
    }
    if link_count != required_links || quotas.len() != required_quotas {
        return Ok(None);
    }

    let mut wide = Vec::with_capacity(2);
    for row in quotas {
        budget.charge(1)?;
        let Some(quota) = uniform_quota(row, budget)? else {
            return Ok(None);
        };
        if quota == 1 {
            if row.terms.len() != count || !unit_quota(row, &mut columns, &mut states, budget)? {
                return Ok(None);
            }
        } else {
            if row.terms.len() != count || wide.len() == 2 {
                return Ok(None);
            }
            wide.push((quota, row));
        }
    }
    let [(paths, first), (other_paths, second)] = wide.as_slice() else {
        return Ok(None);
    };
    if paths != other_paths {
        return Ok(None);
    }
    let first = boundary_side(first, &columns, budget)?;
    let second = boundary_side(second, &columns, budget)?;
    if !matches!(
        (first, second),
        (Some(true), Some(false)) | (Some(false), Some(true))
    ) {
        return Ok(None);
    }
    // Each unit row covers one previously unused state side and boundary bit.
    // The row counts therefore exhaust both state sides for every state.
    Ok(Some(Chain {
        model,
        states,
        links,
        paths: *paths,
        capacity,
    }))
}

fn edge_index(count: usize, tail: usize, head: usize) -> usize {
    tail * (count - 1) + head - usize::from(head > tail)
}

fn guard(
    row: &Row,
    columns: &[Column],
    states: &[State],
    capacity: f64,
) -> Option<(usize, usize, usize)> {
    if row.terms.len() != 3 {
        return None;
    }
    let (direction, rhs) = match (row.lo, row.hi) {
        (lo, f64::INFINITY) if lo.is_finite() => (1.0, lo),
        (f64::NEG_INFINITY, hi) if hi.is_finite() => (-1.0, -hi),
        _ => return None,
    };
    let mut bit = None;
    let mut tail = None;
    let mut head = None;
    for &(column, coefficient) in &row.terms {
        let coefficient = direction * coefficient;
        let previous = match columns[column] {
            Column::Boundary if coefficient < 0.0 => bit.replace((column, coefficient)),
            Column::State(state) if coefficient < 0.0 => tail.replace((state, coefficient)),
            Column::State(state) if coefficient > 0.0 => head.replace((state, coefficient)),
            _ => return None,
        };
        if previous.is_some() {
            return None;
        }
    }
    let (bit, bit_coefficient) = bit?;
    let (tail, tail_coefficient) = tail?;
    let (head, scale) = head?;
    let increment = states[head].increment;
    let off_bound = exact_sum(-capacity, increment)?;
    // Both sides of the inactive lower bound are scale * (increment - capacity).
    if tail == head
        || tail_coefficient != -scale
        || exact_product(scale, -capacity) != Some(bit_coefficient)
        || exact_product(scale, off_bound) != Some(rhs)
    {
        return None;
    }
    Some((bit, tail, head))
}

fn uniform_quota(row: &Row, budget: &mut Budget<'_>) -> Result<Option<usize>, StopReason> {
    let scale = row.terms[0].1;
    let quota = row.lo / scale;
    if quota < 1.0
        || quota > row.terms.len() as f64
        || quota.fract() != 0.0
        || exact_product(scale, quota) != Some(row.lo)
    {
        return Ok(None);
    }
    for &(_, coefficient) in &row.terms {
        budget.charge(1)?;
        if coefficient != scale {
            return Ok(None);
        }
    }
    Ok(Some(quota as usize))
}

fn unit_quota(
    row: &Row,
    columns: &mut [Column],
    states: &mut [State],
    budget: &mut Budget<'_>,
) -> Result<bool, StopReason> {
    let mut boundary = None;
    let mut endpoints = None;
    let mut same_tail = true;
    let mut same_head = true;
    for &(column, _) in &row.terms {
        budget.charge(1)?;
        match columns[column] {
            Column::Boundary if boundary.is_none() => boundary = Some(column),
            Column::Link { tail, head } => {
                let (first_tail, first_head) = *endpoints.get_or_insert((tail, head));
                same_tail &= tail == first_tail;
                same_head &= head == first_head;
            }
            _ => return Ok(false),
        }
    }
    let (Some(boundary), Some((tail, head))) = (boundary, endpoints) else {
        return Ok(false);
    };
    match (same_tail, same_head) {
        (true, false) if states[tail].end == UNSET => {
            states[tail].end = boundary;
            columns[boundary] = Column::End;
        }
        (false, true) if states[head].start == UNSET => {
            states[head].start = boundary;
            columns[boundary] = Column::Start;
        }
        _ => return Ok(false),
    }
    Ok(true)
}

fn boundary_side(
    row: &Row,
    columns: &[Column],
    budget: &mut Budget<'_>,
) -> Result<Option<bool>, StopReason> {
    let is_start = matches!(columns[row.terms[0].0], Column::Start);
    for &(column, _) in &row.terms {
        budget.charge(1)?;
        if !matches!(
            (is_start, columns[column]),
            (true, Column::Start) | (false, Column::End)
        ) {
            return Ok(None);
        }
    }
    Ok(Some(is_start))
}

#[derive(Clone, Copy, PartialEq)]
struct Priority {
    increment: f64,
    state: usize,
}

impl Eq for Priority {}

impl Ord for Priority {
    fn cmp(&self, other: &Self) -> Ordering {
        self.increment
            .total_cmp(&other.increment)
            .then_with(|| other.state.cmp(&self.state))
    }
}

impl PartialOrd for Priority {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl Chain<'_> {
    pub(crate) fn groups(&self) -> usize {
        2 * self.states.len() + 2
    }

    pub(crate) fn links(&self) -> usize {
        self.links.len()
    }

    pub(crate) fn paths(&self) -> usize {
        self.paths
    }

    pub(crate) fn capacity(&self) -> f64 {
        self.capacity
    }

    pub(crate) fn construct(
        &self,
        mode: Mode,
        budget: &mut Budget<'_>,
    ) -> Result<Option<Vec<f64>>, StopReason> {
        if !matches!(mode, Mode::Basic | Mode::Ordered) {
            return Ok(None);
        }
        let count = self.states.len();
        budget.charge((count + self.paths) as u64)?;
        let mut priority = BinaryHeap::with_capacity(count);
        let heap_work = u64::from(count.ilog2()) + 1;
        for (state, data) in self.states.iter().enumerate() {
            budget.charge(heap_work)?;
            priority.push(Priority {
                increment: data.increment,
                state,
            });
        }
        let mut loads = vec![0.0; self.paths];
        let mut paths = vec![Vec::new(); self.paths];
        while let Some(&next) = priority.peek() {
            budget.charge(heap_work)?;
            priority.pop();
            let mut path = 0;
            for (index, &load) in loads.iter().enumerate() {
                budget.charge(1)?;
                if load < loads[path] {
                    path = index;
                }
            }
            loads[path] += next.increment;
            if loads[path] > self.capacity {
                return Ok(None);
            }
            paths[path].push(next.state);
        }
        if matches!(mode, Mode::Ordered) {
            let use_deltas = self.deltas_are_exact(budget)?;
            for path in &mut paths {
                budget.charge(1)?;
                self.reorder(path, use_deltas, budget)?;
            }
        }
        self.reconstruct(&paths, budget)
    }

    fn reconstruct(
        &self,
        paths: &[Vec<usize>],
        budget: &mut Budget<'_>,
    ) -> Result<Option<Vec<f64>>, StopReason> {
        budget.charge(self.model.kinds.len() as u64)?;
        let mut values = Vec::with_capacity(self.model.kinds.len());
        for (&lo, &hi) in self.model.lower.iter().zip(&self.model.upper) {
            budget.charge(1)?;
            values.push(if lo == hi { lo } else { 0.0 });
        }
        for path in paths {
            budget.charge(1)?;
            let Some((&first, remaining)) = path.split_first() else {
                return Ok(None);
            };
            values[self.states[first].start] = 1.0;
            let mut load = self.states[first].increment;
            values[self.states[first].column] = load;
            let mut tail = first;
            for &head in remaining {
                budget.charge(1)?;
                values[self.edge(tail, head)] = 1.0;
                load += self.states[head].increment;
                if load > self.capacity {
                    return Ok(None);
                }
                values[self.states[head].column] = load;
                tail = head;
            }
            values[self.states[tail].end] = 1.0;
        }
        Ok(Some(values))
    }

    fn edge(&self, tail: usize, head: usize) -> usize {
        self.links[edge_index(self.states.len(), tail, head)]
    }

    fn cost(&self, column: usize) -> f64 {
        let cost = self.model.costs[column];
        if self.model.maximize {
            -cost
        } else {
            cost
        }
    }

    fn deltas_are_exact(&self, budget: &mut Budget<'_>) -> Result<bool, StopReason> {
        // Bound every intermediate price and three-edge delta below 2^53.
        // This preserves the full-price order of ties for integral arc costs.
        let limit = (1_u64 << 52) as f64 / (self.states.len() + 2) as f64;
        let small_integer = |column| {
            let cost = self.cost(column);
            cost.abs() <= limit && cost.fract() == 0.0
        };
        for state in &self.states {
            budget.charge(3)?;
            if self.cost(state.column) != 0.0
                || !small_integer(state.start)
                || !small_integer(state.end)
            {
                return Ok(false);
            }
        }
        for &link in &self.links {
            budget.charge(1)?;
            if !small_integer(link) {
                return Ok(false);
            }
        }
        Ok(true)
    }

    fn between(&self, from: Option<usize>, to: Option<usize>) -> f64 {
        match (from, to) {
            (None, None) => 0.0,
            (None, Some(head)) => self.cost(self.states[head].start),
            (Some(tail), None) => self.cost(self.states[tail].end),
            (Some(tail), Some(head)) => self.cost(self.edge(tail, head)),
        }
    }

    fn price(
        &self,
        mut path: impl Iterator<Item = usize>,
        budget: &mut Budget<'_>,
    ) -> Result<Option<f64>, StopReason> {
        let first = path.next().expect("only nonempty paths are priced");
        let mut last = first;
        let mut arcs = 0.0;
        let mut cumulative = self.states[first].increment;
        let mut resource = cumulative * self.cost(self.states[first].column);
        for state in path {
            budget.charge(1)?;
            arcs += self.between(Some(last), Some(state));
            cumulative += self.states[state].increment;
            resource += cumulative * self.cost(self.states[state].column);
            last = state;
        }
        let price =
            self.between(None, Some(first)) + self.between(Some(last), None) + arcs + resource;
        Ok(price.is_finite().then_some(price))
    }

    fn reorder(
        &self,
        path: &mut Vec<usize>,
        use_deltas: bool,
        budget: &mut Budget<'_>,
    ) -> Result<(), StopReason> {
        if path.len() < 2 {
            return Ok(());
        }
        let Some(original) = self.price(path.iter().copied(), budget)? else {
            return Ok(());
        };
        budget.charge(path.len() as u64)?;
        let mut ordered = Vec::with_capacity(path.len());
        for &state in path.iter() {
            let mut best_gap = 0;
            let mut best_price = f64::INFINITY;
            for gap in 0..=ordered.len() {
                budget.charge(1)?;
                let price = if use_deltas {
                    let from = gap.checked_sub(1).map(|previous| ordered[previous]);
                    let to = ordered.get(gap).copied();
                    self.between(from, Some(state)) + self.between(Some(state), to)
                        - self.between(from, to)
                } else {
                    let trial = ordered[..gap]
                        .iter()
                        .copied()
                        .chain(once(state))
                        .chain(ordered[gap..].iter().copied());
                    let Some(price) = self.price(trial, budget)? else {
                        return Ok(());
                    };
                    price
                };
                if price < best_price {
                    best_gap = gap;
                    best_price = price;
                }
            }
            budget.charge((ordered.len() - best_gap + 1) as u64)?;
            ordered.insert(best_gap, state);
        }
        if self
            .price(ordered.iter().copied(), budget)?
            .is_some_and(|price| price < original)
        {
            *path = ordered;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, Instant};

    const ASYMMETRIC_COSTS: [f64; 15] = [
        3.0, 8.0, 4.0, 5.0, 5.0, 1.0, // links 0→1, 0→2, 1→0, 1→2, 2→0, 2→1
        4.0, 2.0, 1.0, // starts
        1.0, 0.0, 3.0, // ends
        0.0, 0.0, 0.0, // cumulative states
    ];

    fn pricing_model(costs: [f64; 15], maximize: bool) -> Model {
        let mut kinds = vec![Kind::Binary; 12];
        kinds.extend([Kind::Continuous; 3]);
        let mut lower = vec![0.0; 12];
        lower.extend([1.0, 2.0, 3.0]);
        let mut upper = vec![1.0; 12];
        upper.extend([6.0; 3]);
        Model {
            kinds,
            lower,
            upper,
            costs: costs.into(),
            rows: Vec::new(),
            maximize,
            offset: 0.0,
        }
    }

    fn pricing_chain(model: &Model) -> Chain<'_> {
        Chain {
            model,
            states: (0..3)
                .map(|state| State {
                    column: 12 + state,
                    increment: model.lower[12 + state],
                    start: 6 + state,
                    end: 9 + state,
                })
                .collect(),
            links: (0..6).collect(),
            paths: 2,
            capacity: 6.0,
        }
    }

    fn budget(work_limit: u64) -> Budget<'static> {
        Budget::new(Instant::now() + Duration::from_secs(2), work_limit)
    }

    #[test]
    fn edge_deltas_match_full_prices_with_asymmetric_costs_and_tied_gaps() {
        let model = pricing_model(ASYMMETRIC_COSTS, false);
        let chain = pricing_chain(&model);
        let mut budget = budget(1000);
        assert!(chain.deltas_are_exact(&mut budget).unwrap());
        let mut incremental = vec![0, 1, 2];
        let mut full = incremental.clone();
        chain.reorder(&mut incremental, true, &mut budget).unwrap();
        chain.reorder(&mut full, false, &mut budget).unwrap();
        // Inserting state 1 on either side of state 0 costs 7. The first
        // insertion position wins that tie and determines the final path.
        assert_eq!(incremental, vec![2, 1, 0]);
        assert_eq!(incremental, full);
    }

    #[test]
    fn full_pricing_handles_fractional_costs_and_both_senses() {
        let costs = ASYMMETRIC_COSTS.map(|cost| cost / 8.0);
        for (maximize, expected) in [(false, [2, 1, 0]), (true, [1, 0, 2])] {
            let model = pricing_model(costs, maximize);
            let chain = pricing_chain(&model);
            let mut budget = budget(1000);
            assert!(!chain.deltas_are_exact(&mut budget).unwrap());
            let mut path = vec![0, 1, 2];
            chain.reorder(&mut path, false, &mut budget).unwrap();
            assert_eq!(path, expected);
        }
    }

    #[test]
    fn keep_equal_price_and_single_state_paths() {
        let model = pricing_model([0.0; 15], false);
        let chain = pricing_chain(&model);
        let mut budget = budget(1000);
        for mut path in [vec![0, 1, 2], vec![1]] {
            let original = path.clone();
            chain.reorder(&mut path, true, &mut budget).unwrap();
            assert_eq!(path, original);
        }
        let model = pricing_model(ASYMMETRIC_COSTS, false);
        let chain = pricing_chain(&model);
        assert_eq!(chain.price(once(2), &mut budget).unwrap(), Some(4.0));
    }

    #[test]
    fn full_pricing_accounts_for_nonzero_state_costs() {
        let mut costs = [0.0; 15];
        costs[14] = 1.0;
        let model = pricing_model(costs, false);
        let chain = pricing_chain(&model);
        let mut budget = budget(1000);
        let mut path = vec![0, 1, 2];
        assert!(!chain.deltas_are_exact(&mut budget).unwrap());
        chain.reorder(&mut path, false, &mut budget).unwrap();
        assert_eq!(path[0], 2);
    }

    #[test]
    fn a_stopped_insertion_keeps_the_original_path() {
        let model = pricing_model(ASYMMETRIC_COSTS, false);
        let chain = pricing_chain(&model);
        let original = vec![0, 1, 2];
        let mut path = original.clone();
        let mut complete = budget(1000);
        chain.reorder(&mut path, true, &mut complete).unwrap();
        let mut limited = budget(complete.work() - 1);
        let mut path = original.clone();
        assert_eq!(
            chain.reorder(&mut path, true, &mut limited),
            Err(StopReason::WorkLimit)
        );
        assert_eq!(path, original);
    }

    #[test]
    fn identify_all_fixed_states_only_with_one_capacity_candidate() {
        let mut model = pricing_model([0.0; 15], false);
        model.lower[12..].copy_from_slice(&[6.0; 3]);
        let mut budget = budget(1000);
        assert_eq!(
            fixed_state_capacity(&model, &mut budget).unwrap(),
            Some(6.0)
        );

        model.kinds.extend([Kind::Continuous; 3]);
        model.lower.extend([5.0; 3]);
        model.upper.extend([5.0; 3]);
        model.costs.extend([0.0; 3]);
        assert_eq!(fixed_state_capacity(&model, &mut budget).unwrap(), None);
    }
}
