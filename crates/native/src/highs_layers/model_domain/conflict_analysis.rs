//! Serial conflict and reconvergence analysis from HiGHS 1.16.0. See LICENSE-HiGHS.
use super::{BoundChange, BoundSide, Compensated, DomainReason, ModelDomain, row_activity};
use std::collections::{BTreeMap, BTreeSet};

type Frontier = BTreeMap<usize, BoundChange>;

pub struct LearnedConflict {
    pub reconvergence: bool,
    pub literals: Vec<BoundChange>,
}

struct Analysis<'a> {
    local: &'a ModelDomain,
    global: &'a ModelDomain,
    branches: Vec<usize>,
    start: usize,
}

struct Candidate {
    position: usize,
    coefficient: f64,
    base: f64,
    delta: f64,
    priority: f64,
}

impl ModelDomain {
    /// Resolve the failed local trail against the global domain that seeded it.
    pub fn analyze_conflict(&self, global: &ModelDomain) -> Vec<LearnedConflict> {
        let start = global.changes.len();
        let Some(trail) = self.changes.get(start..) else {
            return Vec::new();
        };
        let branches = trail
            .iter()
            .enumerate()
            .filter(|(_, record)| record.reason == DomainReason::Branch)
            .map(|(position, _)| start + position)
            .collect();
        let analysis = Analysis {
            local: self,
            global,
            branches,
            start,
        };
        analysis.run()
    }
}

impl Analysis<'_> {
    fn run(&self) -> Vec<LearnedConflict> {
        let Some(mut frontier) = self.explain_initial() else {
            return Vec::new();
        };
        let integers = self.global.columns.iter().filter(|c| c.integral).count();
        if self.global.conflict.is_some()
            || frontier.is_empty()
            || 10 * frontier.len() > 1000 + 3 * integers
        {
            return Vec::new();
        }
        let mut conflicts = Vec::new();
        let mut last_depth = self.branches.len();
        for depth in (0..=last_depth).rev() {
            if depth > 0 {
                let branch = self.local.changes[self.branches[depth - 1]];
                if branch.change.value == branch.previous {
                    last_depth -= 1;
                    continue;
                }
            }
            let before = conflicts.len();
            let Some((resolved, queue)) = self.resolve_depth(&mut frontier, depth, 1) else {
                last_depth = last_depth.saturating_sub(1);
                continue;
            };
            if resolved > 0 {
                self.record(&mut conflicts, &frontier, None);
            }
            if queue.len() == 1 {
                let pos = *queue.first().unwrap();
                let bound = frontier[&pos];
                let mut reconvergence = Frontier::from([(pos, bound)]);
                if let Some((resolved, _)) = self.resolve_depth(&mut reconvergence, depth, 0)
                    && resolved > 0
                    && !reconvergence.contains_key(&pos)
                {
                    self.record(&mut conflicts, &reconvergence, Some(bound));
                }
            }
            if conflicts.is_empty() {
                if depth == last_depth {
                    self.record(&mut conflicts, &frontier, None);
                }
                break;
            }
            if last_depth >= depth + 4 && conflicts.len() == before {
                break;
            }
        }
        conflicts
    }

    fn explain_initial(&self) -> Option<Frontier> {
        let pos = self.local.changes.len();
        match self.local.conflict? {
            DomainReason::ConflictingBounds(pos) => {
                let bound = self.local.changes[pos].change;
                let mut reasons = Frontier::from([(pos, bound)]);
                if let Some(opposite) = self.position(bound.column, flip_side(bound.side), pos) {
                    reasons.insert(opposite, self.local.changes[opposite].change);
                }
                Some(reasons)
            }
            DomainReason::Row(row, side) => {
                self.explain_row(row, side, pos, None, &Frontier::new())
            }
            DomainReason::Cut(id) => self.explain_cut(id, pos, None, &Frontier::new()),
            DomainReason::Conflict(id) => self.explain_clause(id, pos, None),
            _ => None,
        }
    }

    fn explain(&self, frontier: &Frontier, pos: usize) -> Option<Frontier> {
        let target = frontier[&pos];
        match self.local.changes[pos].reason {
            DomainReason::Row(row, side) => {
                self.explain_row(row, side, pos, Some(target), frontier)
            }
            DomainReason::Cut(id) => self.explain_cut(id, pos, Some(target), frontier),
            DomainReason::Clique(j, value) => {
                let mut reason = Frontier::new();
                let side = if value {
                    BoundSide::Lower
                } else {
                    BoundSide::Upper
                };
                if let Some(p) = self.position(j, side, pos) {
                    reason.insert(p, self.local.changes[p].change);
                }
                Some(reason)
            }
            DomainReason::Conflict(id) => {
                self.explain_clause(id, pos.checked_sub(1)?, Some(target))
            }
            _ => None,
        }
    }

    fn explain_clause(
        &self,
        id: usize,
        pos: usize,
        target: Option<BoundChange>,
    ) -> Option<Frontier> {
        let mut skip = target.map(|bound| self.flip(bound));
        let mut reasons = Frontier::new();
        for &literal in &self.local.conflicts[id].literals {
            if skip.is_some_and(|flipped| {
                flipped.column == literal.column
                    && flipped.side == literal.side
                    && implies(flipped, literal.value)
            }) {
                skip = None;
                continue;
            }
            if self.global.active(literal) {
                continue;
            }
            let position = self.position(literal.column, literal.side, pos)?;
            if !implies(self.local.changes[position].change, literal.value) {
                return None;
            }
            let position = self.relax_position(position, literal.value)?;
            let bound = if target.is_some() {
                self.local.changes[position].change
            } else {
                literal
            };
            insert(&mut reasons, position, bound);
        }
        skip.is_none().then_some(reasons)
    }

    fn explain_row(
        &self,
        row: usize,
        side: BoundSide,
        pos: usize,
        target: Option<BoundChange>,
        frontier: &Frontier,
    ) -> Option<Frontier> {
        let row = &self.local.rows[row];
        let minimum = side == BoundSide::Upper;
        let rhs = if minimum { row.upper } else { -row.lower };
        self.explain_linear(&row.entries, rhs, minimum, pos, target, frontier)
    }

    fn explain_cut(
        &self,
        id: usize,
        pos: usize,
        target: Option<BoundChange>,
        frontier: &Frontier,
    ) -> Option<Frontier> {
        let cut = &self.local.cuts[id].as_ref()?.cut;
        self.explain_linear(&cut.entries, cut.rhs, true, pos, target, frontier)
    }

    fn explain_linear(
        &self,
        entries: &[(usize, f64)],
        rhs: f64,
        minimum: bool,
        pos: usize,
        target: Option<BoundChange>,
        frontier: &Frontier,
    ) -> Option<Frontier> {
        let sign = if minimum { 1. } else { -1. };
        let (activity, infinite) = row_activity(&self.global.columns, entries, minimum);
        if infinite != 0 || activity.value().abs() > 1. / f64::EPSILON {
            return None;
        }
        let mut total = Compensated::new(sign * activity.value());
        let feasibility = self.local.options.feasibility;
        let epsilon = self.local.options.epsilon;
        let mut target_coefficient = 0.;
        let mut candidates = Vec::new();
        for &(j, coefficient) in entries {
            let a = sign * coefficient;
            let side = if a > 0. {
                BoundSide::Lower
            } else {
                BoundSide::Upper
            };
            let baseline = bound_value(self.global, j, side);
            if target.is_some_and(|bound| bound.column == j) {
                target_coefficient = a;
                total.add_product(-a, baseline);
                continue;
            }
            let Some(p) = self.position(j, side, pos) else {
                continue;
            };
            let bound = self.local.changes[p].change.value;
            let priority = a * (bound - baseline);
            if priority <= 0. {
                continue;
            }
            let base = frontier.get(&p).map_or(baseline, |bound| bound.value);
            total.add_product(a, base - baseline);
            let delta = a * (bound - base);
            if delta > 0. {
                candidates.push(Candidate {
                    position: p,
                    coefficient: a,
                    base,
                    delta,
                    priority,
                });
            }
        }
        let limit = if let Some(bound) = target {
            if target_coefficient == 0. {
                return None;
            }
            let relax = if self.local.columns[bound.column].integral {
                1. - 10. * feasibility
            } else {
                epsilon
            };
            let relaxed_bound = bound.value - direction(bound.side) * relax;
            rhs - target_coefficient * relaxed_bound
        } else {
            rhs + 10_f64.max(rhs.abs()) * feasibility
        };
        candidates.sort_unstable_by(|a, b| {
            b.priority
                .total_cmp(&a.priority)
                .then(a.position.cmp(&b.position))
        });
        let mut selected = Vec::new();
        for candidate in &candidates {
            if total.value() >= limit {
                break;
            }
            total.add(candidate.delta);
            selected.push((
                candidate.position,
                self.local.changes[candidate.position].change,
            ));
        }
        if total.value() < limit {
            return None;
        }
        for i in (0..selected.len()).rev() {
            if total.value() - limit <= feasibility {
                break;
            }
            let candidate = &candidates[i];
            let (position, mut bound) = selected[i];
            let mut without = total;
            without.add(-candidate.delta);
            let mut remaining = Compensated::new(limit);
            remaining.add(-without.hi);
            remaining.lo -= without.lo;
            let mut relaxed = remaining.divide(candidate.coefficient);
            relaxed.add(candidate.base);
            let relaxed = if self.local.columns[bound.column].integral {
                if bound.side == BoundSide::Lower {
                    relaxed.value().ceil()
                } else {
                    relaxed.value().floor()
                }
            } else {
                relaxed.value()
            };
            let dir = direction(bound.side);
            if dir * (bound.value - relaxed) <= feasibility {
                continue;
            }
            if dir * (relaxed - candidate.base) <= epsilon && without.value() >= limit - feasibility
            {
                selected.swap_remove(i);
                total = without;
            } else {
                total.add_product(candidate.coefficient, relaxed - bound.value);
                bound.value = relaxed;
                selected[i] = (self.relax_position(position, relaxed)?, bound);
            }
        }
        let mut reasons = Frontier::new();
        for (pos, bound) in selected {
            insert(&mut reasons, pos, bound);
        }
        Some(reasons)
    }

    fn resolve_depth(
        &self,
        frontier: &mut Frontier,
        mut depth: usize,
        stop: usize,
    ) -> Option<(usize, BTreeSet<usize>)> {
        let start = if depth == 0 {
            self.start
        } else {
            self.branches[depth - 1] + 1
        };
        while self
            .branches
            .get(depth)
            .is_some_and(|&p| self.local.changes[p].change.value == self.local.changes[p].previous)
        {
            depth += 1;
        }
        let end = self
            .branches
            .get(depth)
            .copied()
            .unwrap_or(self.local.changes.len());
        let mut scope = frontier.range(start..=end).peekable();
        scope.peek()?;
        let mut queue: BTreeSet<_> = scope
            .map(|(&p, _)| p)
            .filter(|&p| self.resolvable(p))
            .collect();
        let mut resolved = 0;
        while queue.len() > stop
            || (!queue.is_empty() && resolved == 0 && depth == self.branches.len())
        {
            let pos = queue.pop_last().unwrap();
            if let Some(reasons) = self.explain(frontier, pos) {
                resolved += 1;
                frontier.remove(&pos);
                for (p, bound) in reasons {
                    let is_new = !frontier.contains_key(&p);
                    insert(frontier, p, bound);
                    if is_new && p >= start && self.resolvable(p) {
                        queue.insert(p);
                    }
                }
            }
        }
        Some((resolved, queue))
    }

    fn position(&self, j: usize, side: BoundSide, pos: usize) -> Option<usize> {
        let mut chain = self.local.last[j][usize::from(side == BoundSide::Upper)];
        while let Some(p) = chain {
            let record = self.local.changes[p];
            if p <= pos && record.change.value != record.previous {
                return Some(p);
            }
            chain = record.previous_record;
        }
        None
    }

    fn relax_position(&self, mut pos: usize, value: f64) -> Option<usize> {
        let dir = direction(self.local.changes[pos].change.side);
        while dir * (self.local.changes[pos].previous - value) >= 0. {
            pos = self.local.changes[pos].previous_record?;
        }
        Some(pos)
    }

    fn resolvable(&self, pos: usize) -> bool {
        !matches!(
            self.local.changes[pos].reason,
            DomainReason::Branch | DomainReason::Unspecified
        )
    }

    fn flip(&self, mut bound: BoundChange) -> BoundChange {
        let step = if self.local.columns[bound.column].integral {
            1.
        } else {
            self.local.options.feasibility
        };
        bound.value -= direction(bound.side) * step;
        bound.side = flip_side(bound.side);
        bound
    }

    fn record(
        &self,
        conflicts: &mut Vec<LearnedConflict>,
        frontier: &Frontier,
        uip: Option<BoundChange>,
    ) {
        let literals = uip
            .map(|bound| self.flip(bound))
            .into_iter()
            .chain(frontier.values().map(|&bound| {
                let mut bound = bound;
                if !self.local.columns[bound.column].integral {
                    bound.value += direction(bound.side) * self.local.options.feasibility;
                }
                bound
            }))
            .collect();
        conflicts.push(LearnedConflict {
            reconvergence: uip.is_some(),
            literals,
        });
    }
}

fn insert(frontier: &mut Frontier, pos: usize, bound: BoundChange) {
    frontier
        .entry(pos)
        .and_modify(|old| {
            if implies(bound, old.value) {
                *old = bound;
            }
        })
        .or_insert(bound);
}

fn implies(bound: BoundChange, target: f64) -> bool {
    direction(bound.side) * (bound.value - target) >= 0.
}

fn direction(side: BoundSide) -> f64 {
    if side == BoundSide::Lower { 1. } else { -1. }
}

fn flip_side(side: BoundSide) -> BoundSide {
    match side {
        BoundSide::Lower => BoundSide::Upper,
        BoundSide::Upper => BoundSide::Lower,
    }
}

fn bound_value(domain: &ModelDomain, j: usize, side: BoundSide) -> f64 {
    let bound = domain.columns[j];
    match side {
        BoundSide::Lower => bound.lower,
        BoundSide::Upper => bound.upper,
    }
}
