//! Recognize a path cover with guarded task start times and construct a schedule.
//!
//! The supported model has bounded continuous task times, binary arc choices,
//! unit incoming and outgoing task quotas, and two matching machine quotas.
//! Every internal arc has a lower difference guard. Unguarded differences
//! express precedence, and unguarded arc choices connect to machine quotas.

use crate::arithmetic::{exact_divide, exact_sum, upper_sum};
use crate::normalize::merge_duplicates;
use crate::{Budget, InputError, Kind, Model, PrimitiveResult, StopReason};
use std::cmp::Ordering;
use std::collections::BTreeMap;

const MAX_RELOCATIONS: usize = 96;
const MAX_RETRY_NODES: usize = 192;

#[derive(Clone, Copy)]
struct Window {
    column: usize,
    release: f64,
    latest: f64,
}

#[derive(Clone, Copy)]
struct Transition {
    from: usize,
    to: usize,
    increment: f64,
}

#[derive(Clone, Copy)]
enum Column {
    Arc(usize),
    Task(usize),
}

struct Arc {
    column: usize,
    usable: bool,
    cost: f64,
    guard: Option<Transition>,
    rows: [Option<usize>; 2],
}

struct Quota {
    count: usize,
    arcs: Vec<usize>,
}

struct Problem {
    tasks: Vec<Window>,
    arcs: Vec<Arc>,
    connections: BTreeMap<(usize, usize), usize>,
    precedence: Vec<Transition>,
    machines: usize,
    columns: usize,
}

#[derive(Debug)]
enum DecodeError {
    Unsupported(&'static str),
    Stopped(StopReason),
}

impl From<StopReason> for DecodeError {
    fn from(reason: StopReason) -> Self {
        Self::Stopped(reason)
    }
}

impl From<InputError> for DecodeError {
    fn from(error: InputError) -> Self {
        match error {
            InputError::Interrupted(reason) => Self::Stopped(reason),
            _ => Self::Unsupported("schedule row normalization failed"),
        }
    }
}

pub(crate) fn construct(
    model: &Model,
    budget: &mut Budget<'_>,
) -> Result<PrimitiveResult, StopReason> {
    let problem = match Problem::detect(model, budget) {
        Ok(problem) => problem,
        Err(DecodeError::Unsupported(reason)) => return Ok(PrimitiveResult::Unsupported(reason)),
        Err(DecodeError::Stopped(reason)) => return Err(reason),
    };
    problem.construct(budget)
}

impl Problem {
    fn detect(model: &Model, budget: &mut Budget<'_>) -> Result<Self, DecodeError> {
        let mut columns = Vec::new();
        let mut tasks = Vec::new();
        let mut arcs = Vec::new();
        for (column, &kind) in model.kinds.iter().enumerate() {
            budget.charge(1)?;
            let release = model.lower[column];
            let latest = model.upper[column];
            match kind {
                Kind::Continuous if release.is_finite() && latest.is_finite() => {
                    columns.push(Column::Task(tasks.len()));
                    tasks.push(Window {
                        column,
                        release,
                        latest,
                    });
                }
                Kind::Binary if release == 0.0 && (latest == 0.0 || latest == 1.0) => {
                    columns.push(Column::Arc(arcs.len()));
                    arcs.push(Arc {
                        column,
                        usable: latest == 1.0,
                        cost: if model.maximize {
                            -model.costs[column]
                        } else {
                            model.costs[column]
                        },
                        guard: None,
                        rows: [None; 2],
                    });
                }
                _ => {
                    return Err(DecodeError::Unsupported(
                        "unsupported schedule column bounds or kind",
                    ))
                }
            }
        }
        if tasks.is_empty() || arcs.is_empty() {
            return Err(DecodeError::Unsupported(
                "schedule requires task states and arc choices",
            ));
        }
        let mut quotas = Vec::new();
        let mut precedence = Vec::new();
        for row in &model.rows {
            budget.charge(1)?;
            let Some(terms) = merge_duplicates(&row.terms, budget)? else {
                return Err(DecodeError::Unsupported(
                    "schedule row coefficient sum is inexact",
                ));
            };
            if terms.is_empty() && row.lo <= 0.0 && row.hi >= 0.0 {
                continue;
            }
            if row.lo == row.hi && !terms.is_empty() {
                let scale = terms[0].1;
                let count = exact_divide(row.lo, scale)
                    .filter(|&value| {
                        value >= 1.0 && value <= tasks.len() as f64 && value.fract() == 0.0
                    })
                    .ok_or(DecodeError::Unsupported("unsupported schedule quota"))?
                    as usize;
                let mut members = Vec::new();
                for (column, coefficient) in terms {
                    budget.charge(1)?;
                    let Column::Arc(arc) = columns[column] else {
                        return Err(DecodeError::Unsupported(
                            "schedule quota contains a task state",
                        ));
                    };
                    if coefficient != scale {
                        return Err(DecodeError::Unsupported(
                            "schedule quota uses unequal coefficients",
                        ));
                    }
                    let Some(slot) = arcs[arc].rows.iter_mut().find(|row| row.is_none()) else {
                        return Err(DecodeError::Unsupported(
                            "arc belongs to more than two schedule quotas",
                        ));
                    };
                    *slot = Some(quotas.len());
                    members.push(arc);
                }
                quotas.push(Quota {
                    count,
                    arcs: members,
                });
                continue;
            }
            let (transition, guard) = difference(&terms, row.lo, row.hi, &columns).ok_or(
                DecodeError::Unsupported("unsupported schedule difference row"),
            )?;
            if let Some((arc, inactive)) = guard {
                if arcs[arc].guard.replace(transition).is_some() {
                    return Err(DecodeError::Unsupported(
                        "arc has more than one schedule guard",
                    ));
                }
                let minimum =
                    -upper_sum(-tasks[transition.to].release, tasks[transition.from].latest);
                // The inactive lower bound holds for either binary value.
                // Preserve it unless the state windows already imply it.
                if inactive > minimum {
                    precedence.push(Transition {
                        increment: inactive,
                        ..transition
                    });
                }
            } else {
                precedence.push(transition);
            }
        }
        if tasks
            .len()
            .checked_mul(2)
            .and_then(|count| count.checked_add(2))
            != Some(quotas.len())
        {
            return Err(DecodeError::Unsupported(
                "schedule requires two task quotas per state and two machine quotas",
            ));
        }
        let mut members = Vec::new();
        let mut boundaries = Vec::new();
        for arc in &arcs {
            budget.charge(1)?;
            let [Some(first), Some(second)] = arc.rows else {
                return Err(DecodeError::Unsupported(
                    "arc does not join two schedule quotas",
                ));
            };
            members.push([first, second]);
            if arc.guard.is_none() {
                boundaries.push([first, second]);
            }
        }
        let Some(&first_boundary) = boundaries.first() else {
            return Err(DecodeError::Unsupported("missing schedule boundary arcs"));
        };
        let Some((colors, components)) = color_quotas(&quotas, &members, budget)? else {
            return Err(DecodeError::Unsupported(
                "schedule quotas are not bipartite",
            ));
        };
        // Every unguarded arc has exactly one boundary row endpoint. One
        // boundary row meets the first arc and the other meets an uncovered arc.
        for start in first_boundary {
            let mut uncovered = None;
            for &boundary in &boundaries {
                budget.charge(1)?;
                if !boundary.contains(&start) {
                    uncovered = Some(boundary);
                    break;
                }
            }
            let Some(uncovered) = uncovered else { continue };
            for end in uncovered {
                if quotas[start].count != quotas[end].count {
                    continue;
                }
                let families = QuotaGraph {
                    quotas: &quotas,
                    arcs: &arcs,
                    colors: &colors,
                    components: &components,
                };
                for (source, sink) in [(start, end), (end, start)] {
                    let boundary = Boundary {
                        source,
                        sink,
                        tasks: tasks.len(),
                    };
                    let Some(labels) = families.label(boundary, budget)? else {
                        continue;
                    };
                    let Some(connections) =
                        build_connections(&arcs, &members, &labels, boundary, budget)?
                    else {
                        continue;
                    };
                    return Ok(Self {
                        tasks,
                        arcs,
                        connections,
                        precedence,
                        machines: quotas[source].count,
                        columns: columns.len(),
                    });
                }
            }
        }
        Err(DecodeError::Unsupported(
            "schedule quotas and guard endpoints do not agree",
        ))
    }
}

fn difference(
    terms: &[(usize, f64)],
    lower: f64,
    upper: f64,
    columns: &[Column],
) -> Option<(Transition, Option<(usize, f64)>)> {
    if !(2..=3).contains(&terms.len()) {
        return None;
    }
    let (rhs, sign) = if upper == f64::INFINITY && lower.is_finite() {
        (lower, 1.0)
    } else if lower == f64::NEG_INFINITY && upper.is_finite() {
        (-upper, -1.0)
    } else {
        return None;
    };
    let mut source = None;
    let mut target = None;
    let mut guard = None;
    for &(column, coefficient) in terms {
        let signed = coefficient * sign;
        match columns[column] {
            Column::Task(task) if signed < 0.0 => source = Some((task, -signed)),
            Column::Task(task) => target = Some((task, signed)),
            Column::Arc(arc) if signed < 0.0 => guard = Some((arc, -signed)),
            Column::Arc(_) => return None,
        }
    }
    if guard.is_some() != (terms.len() == 3) {
        return None;
    }
    let (from, source_scale) = source?;
    let (to, scale) = target?;
    if source_scale != scale {
        return None;
    }
    let inactive = exact_divide(rhs, scale)?;
    let (increment, guard) = match guard {
        Some((arc, signed)) => {
            let big_m = exact_divide(signed, scale)?;
            (exact_sum(inactive, big_m)?, Some((arc, inactive)))
        }
        None => (inactive, None),
    };
    (increment >= 0.0).then_some((
        Transition {
            from,
            to,
            increment,
        },
        guard,
    ))
}

type Components = (Vec<bool>, Vec<Vec<usize>>);

fn color_quotas(
    quotas: &[Quota],
    members: &[[usize; 2]],
    budget: &mut Budget<'_>,
) -> Result<Option<Components>, StopReason> {
    budget.charge(quotas.len() as u64)?;
    let mut colors = vec![None; quotas.len()];
    let mut components = Vec::new();
    for root in 0..quotas.len() {
        budget.charge(1)?;
        if colors[root].is_some() {
            continue;
        }
        let mut rows = vec![root];
        colors[root] = Some(false);
        let mut cursor = 0;
        while let Some(&row) = rows.get(cursor) {
            budget.charge(1)?;
            cursor += 1;
            let color = colors[row].expect("visited quota has a color");
            for &arc in &quotas[row].arcs {
                budget.charge(1)?;
                let [first, second] = members[arc];
                let neighbor = if row == first { second } else { first };
                match colors[neighbor] {
                    Some(existing) if existing == color => return Ok(None),
                    Some(_) => {}
                    None => {
                        colors[neighbor] = Some(!color);
                        rows.push(neighbor);
                    }
                }
            }
        }
        components.push(rows);
    }
    Ok(Some((
        colors
            .into_iter()
            .map(|color| color.expect("every quota was colored"))
            .collect(),
        components,
    )))
}

#[derive(Clone, Copy)]
struct Boundary {
    source: usize,
    sink: usize,
    tasks: usize,
}

impl Boundary {
    fn contains(self, row: usize) -> bool {
        row == self.source || row == self.sink
    }
}

#[derive(Clone, Copy, Default)]
struct Label {
    outgoing: bool,
    task: Option<usize>,
}

struct QuotaGraph<'a> {
    quotas: &'a [Quota],
    arcs: &'a [Arc],
    colors: &'a [bool],
    components: &'a [Vec<usize>],
}

impl QuotaGraph<'_> {
    fn label(
        &self,
        boundary: Boundary,
        budget: &mut Budget<'_>,
    ) -> Result<Option<Vec<Label>>, StopReason> {
        budget.charge((self.quotas.len() as u64).saturating_add(boundary.tasks as u64))?;
        let mut labels = vec![Label::default(); self.quotas.len()];
        let mut used = vec![[false; 2]; boundary.tasks];
        for rows in self.components {
            budget.charge(1)?;
            let mut accepted = false;
            // Every guard consumes the same (source, outgoing) and (target,
            // incoming) slots in either orientation, so a valid orientation
            // never removes a slot that another valid orientation leaves free.
            for flip in [false, true] {
                let mut assigned = 0;
                for &row in rows {
                    budget.charge(1)?;
                    let outgoing = self.colors[row] ^ flip;
                    let Some(label) = self.label_row(row, outgoing, boundary, budget)? else {
                        break;
                    };
                    if let Some(task) = label.task {
                        if used[task][outgoing as usize] {
                            break;
                        }
                        used[task][outgoing as usize] = true;
                    }
                    labels[row] = label;
                    assigned += 1;
                }
                if assigned == rows.len() {
                    accepted = true;
                    break;
                }
                for &row in &rows[..assigned] {
                    budget.charge(1)?;
                    if let Some(task) = labels[row].task {
                        used[task][labels[row].outgoing as usize] = false;
                    }
                }
            }
            if !accepted {
                return Ok(None);
            }
        }
        // A task with no guarded arc in one direction has no state-dependent
        // association in that direction. Pair its remaining quota by index.
        let mut next = [0; 2];
        for (row, label) in labels.iter_mut().enumerate() {
            budget.charge(1)?;
            if label.task.is_some() || boundary.contains(row) {
                continue;
            }
            let role = label.outgoing as usize;
            while next[role] < used.len() && used[next[role]][role] {
                budget.charge(1)?;
                next[role] += 1;
            }
            if next[role] == used.len() {
                return Ok(None);
            }
            label.task = Some(next[role]);
            used[next[role]][role] = true;
        }
        Ok(Some(labels))
    }

    fn label_row(
        &self,
        row: usize,
        outgoing: bool,
        boundary: Boundary,
        budget: &mut Budget<'_>,
    ) -> Result<Option<Label>, StopReason> {
        let machine = boundary.contains(row);
        if (row == boundary.source && !outgoing)
            || (row == boundary.sink && outgoing)
            || (!machine && self.quotas[row].count != 1)
        {
            return Ok(None);
        }
        let mut label = Label {
            outgoing,
            task: None,
        };
        for &arc in &self.quotas[row].arcs {
            budget.charge(1)?;
            let arc = &self.arcs[arc];
            if let Some(guard) = arc.guard {
                if machine {
                    return Ok(None);
                }
                let task = if outgoing { guard.from } else { guard.to };
                if label.task.is_some_and(|assigned| assigned != task) {
                    return Ok(None);
                }
                label.task = Some(task);
            } else if arc
                .rows
                .into_iter()
                .flatten()
                .filter(|&row| boundary.contains(row))
                .count()
                != 1
            {
                return Ok(None);
            }
        }
        Ok(Some(label))
    }
}

fn lookup_work(length: usize) -> u64 {
    u64::from(usize::BITS - length.leading_zeros()).max(1)
}

fn build_connections(
    arcs: &[Arc],
    members: &[[usize; 2]],
    labels: &[Label],
    boundary: Boundary,
    budget: &mut Budget<'_>,
) -> Result<Option<BTreeMap<(usize, usize), usize>>, StopReason> {
    let mut connections = BTreeMap::new();
    for (arc, &[first, second]) in members.iter().enumerate() {
        budget.charge(lookup_work(arcs.len()))?;
        let (from, to) = if labels[first].outgoing {
            (first, second)
        } else {
            (second, first)
        };
        let from = labels[from].task.unwrap_or(boundary.tasks);
        let to = labels[to].task.unwrap_or(boundary.tasks + 1);
        if connections.insert((from, to), arc).is_some() {
            return Ok(None);
        }
    }
    Ok(Some(connections))
}

#[derive(Clone, Copy)]
struct Score {
    open_ends: usize,
    empty_paths: usize,
    cost: f64,
    slack: f64,
}

impl Score {
    fn compare(self, other: Self) -> Ordering {
        self.open_ends
            .cmp(&other.open_ends)
            .then(self.empty_paths.cmp(&other.empty_paths))
            .then(self.cost.total_cmp(&other.cost))
            .then(other.slack.total_cmp(&self.slack))
    }
}

#[derive(Clone, Copy)]
struct Insertion {
    task: usize,
    path: usize,
    position: usize,
    score: Score,
}

struct Regret {
    best: Insertion,
    second: Option<Insertion>,
}

impl Regret {
    fn consider(&mut self, option: Insertion) {
        let alternative = if option.score.compare(self.best.score).is_lt() {
            std::mem::replace(&mut self.best, option)
        } else {
            option
        };
        if self
            .second
            .is_none_or(|second| alternative.score.compare(second.score).is_lt())
        {
            self.second = Some(alternative);
        }
    }

    fn outranks(&self, other: &Self) -> bool {
        let regret = |options: &Self, alternative: Insertion| {
            let first = options.best.score;
            let second = alternative.score;
            (
                second.open_ends as i128 - first.open_ends as i128,
                second.empty_paths as i128 - first.empty_paths as i128,
                second.cost - first.cost,
                first.slack - second.slack,
            )
        };
        match (self.second, other.second) {
            (None, Some(_)) => true,
            (Some(_), None) => false,
            (Some(second), Some(other_second)) => {
                let a = regret(self, second);
                let b = regret(other, other_second);
                a.0.cmp(&b.0)
                    .then(a.1.cmp(&b.1))
                    .then(a.2.total_cmp(&b.2))
                    .then(a.3.total_cmp(&b.3))
                    .is_gt()
            }
            (None, None) => false,
        }
    }
}

struct Draft {
    paths: Vec<Vec<usize>>,
    placed: Vec<bool>,
    scratch: Scratch,
}

impl Problem {
    fn arc(
        &self,
        from: usize,
        to: usize,
        budget: &mut Budget<'_>,
    ) -> Result<Option<&Arc>, StopReason> {
        budget.charge(lookup_work(self.connections.len()))?;
        Ok(self
            .connections
            .get(&(from, to))
            .map(|&id| &self.arcs[id])
            .filter(|arc| arc.usable))
    }

    fn construct(&self, budget: &mut Budget<'_>) -> Result<PrimitiveResult, StopReason> {
        let mut draft = Draft::new(self, budget)?;
        if !draft.fill(self, budget)? {
            draft = Draft::new(self, budget)?;
            if !draft.retry(self, budget)? {
                return Ok(PrimitiveResult::Miss(
                    "schedule insertion, relocation and bounded retry exhausted",
                ));
            }
        }
        if draft
            .scratch
            .assess(self, &draft.paths, 0, budget)?
            .is_none()
        {
            return Ok(PrimitiveResult::Miss("schedule final propagation failed"));
        }
        budget.charge(self.columns as u64)?;
        let mut values = vec![0.0; self.columns];
        for &column in &draft.scratch.selected {
            budget.charge(1)?;
            values[column] = 1.0;
        }
        for (window, &time) in self.tasks.iter().zip(&draft.scratch.earliest) {
            budget.charge(1)?;
            values[window.column] = time;
        }
        Ok(PrimitiveResult::Candidate(values))
    }
}

impl Draft {
    fn new(problem: &Problem, budget: &mut Budget<'_>) -> Result<Self, StopReason> {
        budget.charge(
            (problem.tasks.len() as u64)
                .saturating_mul(4)
                .saturating_add(problem.machines as u64),
        )?;
        Ok(Self {
            paths: vec![Vec::new(); problem.machines],
            placed: vec![false; problem.tasks.len()],
            scratch: Scratch::new(problem.tasks.len()),
        })
    }

    fn place(&mut self, insertion: Insertion, budget: &mut Budget<'_>) -> Result<(), StopReason> {
        let path = &mut self.paths[insertion.path];
        budget.charge((path.len() - insertion.position) as u64 + 1)?;
        path.insert(insertion.position, insertion.task);
        self.placed[insertion.task] = true;
        Ok(())
    }

    fn fill(&mut self, problem: &Problem, budget: &mut Budget<'_>) -> Result<bool, StopReason> {
        for remaining in (0..problem.tasks.len()).rev() {
            budget.charge(1)?;
            let insertion = match self.choose_insertion(problem, remaining, budget)? {
                Some(insertion) => insertion,
                None => match self.relocate(problem, remaining, budget)? {
                    Some(insertion) => insertion,
                    None => return Ok(false),
                },
            };
            self.place(insertion, budget)?;
        }
        Ok(true)
    }

    fn try_insert(
        &mut self,
        problem: &Problem,
        task: usize,
        path: usize,
        position: usize,
        remaining: usize,
        budget: &mut Budget<'_>,
    ) -> Result<Option<Insertion>, StopReason> {
        let shifted = self.paths[path].len() - position;
        budget.charge((shifted as u64).saturating_mul(2).saturating_add(1))?;
        self.paths[path].insert(position, task);
        let result = self.scratch.assess(problem, &self.paths, remaining, budget);
        self.paths[path].remove(position);
        Ok(result?.map(|score| Insertion {
            task,
            path,
            position,
            score,
        }))
    }

    fn choose_insertion(
        &mut self,
        problem: &Problem,
        remaining: usize,
        budget: &mut Budget<'_>,
    ) -> Result<Option<Insertion>, StopReason> {
        let mut choice: Option<Regret> = None;
        for task in 0..self.placed.len() {
            budget.charge(1)?;
            if self.placed[task] {
                continue;
            }
            let mut options: Option<Regret> = None;
            let mut tried_empty = false;
            for path in 0..self.paths.len() {
                budget.charge(1)?;
                let length = self.paths[path].len();
                if length == 0 && std::mem::replace(&mut tried_empty, true) {
                    continue;
                }
                for position in 0..=length {
                    let Some(insertion) =
                        self.try_insert(problem, task, path, position, remaining, budget)?
                    else {
                        continue;
                    };
                    match &mut options {
                        Some(options) => options.consider(insertion),
                        None => {
                            options = Some(Regret {
                                best: insertion,
                                second: None,
                            })
                        }
                    }
                }
            }
            if let Some(options) = options {
                if choice
                    .as_ref()
                    .is_none_or(|previous| options.outranks(previous))
                {
                    choice = Some(options);
                }
            }
        }
        Ok(choice.map(|choice| choice.best))
    }

    fn relocate(
        &mut self,
        problem: &Problem,
        remaining: usize,
        budget: &mut Budget<'_>,
    ) -> Result<Option<Insertion>, StopReason> {
        let mut moves = 0;
        for source in 0..self.paths.len() {
            budget.charge(1)?;
            for position in 0..self.paths[source].len() {
                budget.charge(1)?;
                for target in 0..self.paths.len() {
                    budget.charge(1)?;
                    if target == source {
                        continue;
                    }
                    for target_position in 0..=self.paths[target].len() {
                        if moves == MAX_RELOCATIONS {
                            return Ok(None);
                        }
                        moves += 1;
                        let shifted = self.paths[source].len() - position
                            + self.paths[target].len()
                            - target_position;
                        budget.charge((shifted as u64).saturating_mul(2).saturating_add(1))?;
                        let moved = self.paths[source].remove(position);
                        self.paths[target].insert(target_position, moved);
                        let result = self.choose_insertion(problem, remaining, budget);
                        if let Ok(Some(insertion)) = result {
                            return Ok(Some(insertion));
                        }
                        self.paths[target].remove(target_position);
                        self.paths[source].insert(position, moved);
                        result?;
                    }
                }
            }
        }
        Ok(None)
    }

    fn retry(&mut self, problem: &Problem, budget: &mut Budget<'_>) -> Result<bool, StopReason> {
        struct Frame {
            previous: Option<Insertion>,
            next: std::vec::IntoIter<Insertion>,
        }

        let tasks = problem.tasks.len();
        let root = self.prefix_options(problem, 0, tasks - 1, budget)?;
        let mut frames = vec![Frame {
            previous: None,
            next: root.into_iter(),
        }];
        let mut nodes = 0;
        // Extend one path at a time. This also reaches path prefixes that
        // greedy insertion abandoned in favor of a different path position.
        while let Some(frame) = frames.last_mut() {
            budget.charge(1)?;
            let Some(insertion) = frame.next.next() else {
                if let Some(previous) = frame.previous {
                    self.paths[previous.path].pop();
                    self.placed[previous.task] = false;
                }
                frames.pop();
                continue;
            };
            if nodes == MAX_RETRY_NODES {
                return Ok(false);
            }
            nodes += 1;
            self.place(insertion, budget)?;
            let remaining = tasks - frames.len();
            if remaining == 0 {
                return Ok(true);
            }
            let next = self.prefix_options(problem, insertion.path, remaining - 1, budget)?;
            frames.push(Frame {
                previous: Some(insertion),
                next: next.into_iter(),
            });
        }
        Ok(false)
    }

    fn prefix_options(
        &mut self,
        problem: &Problem,
        current: usize,
        remaining: usize,
        budget: &mut Budget<'_>,
    ) -> Result<Vec<Insertion>, StopReason> {
        let source = problem.tasks.len();
        let tail = self.paths[current].last().copied();
        let can_open = if let Some(task) = tail.filter(|_| current + 1 < self.paths.len()) {
            problem.arc(task, source + 1, budget)?.is_some()
        } else {
            false
        };
        let previous_head = current
            .checked_sub(1)
            .and_then(|path| self.paths[path].first().copied());
        let current_head = self.paths[current].first().copied();
        let ends = [
            (current, tail.unwrap_or(source), previous_head),
            (current + 1, source, current_head),
        ];
        let mut choices = Vec::new();
        for (path, from, earlier_head) in ends.into_iter().take(1 + usize::from(can_open)) {
            let position = self.paths[path].len();
            for task in 0..self.placed.len() {
                budget.charge(1)?;
                // Paths are interchangeable. Ascending heads avoid revisiting
                // the same cover with its machine paths permuted.
                if self.placed[task]
                    || (position == 0 && earlier_head.is_some_and(|head| task <= head))
                {
                    continue;
                }
                if problem.arc(from, task, budget)?.is_some() {
                    if let Some(insertion) =
                        self.try_insert(problem, task, path, position, remaining, budget)?
                    {
                        choices.push(insertion);
                    }
                }
            }
        }
        budget.charge_sort(choices.len())?;
        choices.sort_by(|left, right| left.score.compare(right.score));
        Ok(choices)
    }
}

struct Scratch {
    selected: Vec<usize>,
    transitions: Vec<Transition>,
    visited: Vec<bool>,
    earliest: Vec<f64>,
    latest: Vec<f64>,
}

impl Scratch {
    fn new(tasks: usize) -> Self {
        Self {
            selected: Vec::new(),
            transitions: Vec::new(),
            visited: vec![false; tasks],
            earliest: vec![0.0; tasks],
            latest: vec![0.0; tasks],
        }
    }

    fn assess(
        &mut self,
        problem: &Problem,
        paths: &[Vec<usize>],
        remaining: usize,
        budget: &mut Budget<'_>,
    ) -> Result<Option<Score>, StopReason> {
        budget.charge(problem.tasks.len() as u64)?;
        self.visited.fill(false);
        self.selected.clear();
        self.transitions.clear();
        let mut score = Score {
            open_ends: 0,
            empty_paths: 0,
            cost: 0.0,
            slack: 0.0,
        };
        for path in paths {
            budget.charge(1)?;
            if path.is_empty() {
                score.empty_paths += 1;
            }
            for &task in path {
                budget.charge(1)?;
                // Every selected transition must lie on exactly one open
                // path. Reusing any task could hide a zero-increment cycle.
                if std::mem::replace(&mut self.visited[task], true) {
                    return Ok(None);
                }
            }
        }
        if score.empty_paths > remaining {
            return Ok(None);
        }
        let source = problem.tasks.len();
        let sink = source + 1;
        for path in paths {
            budget.charge(1)?;
            let (Some(&head), Some(&tail)) = (path.first(), path.last()) else {
                continue;
            };
            for (from, to) in std::iter::once((source, head))
                .chain(path.windows(2).map(|pair| (pair[0], pair[1])))
                .chain(std::iter::once((tail, sink)))
            {
                if let Some(arc) = problem.arc(from, to, budget)? {
                    self.selected.push(arc.column);
                    score.cost = (score.cost + arc.cost).clamp(-f64::MAX, f64::MAX);
                    if let Some(guard) = arc.guard {
                        self.transitions.push(guard);
                    }
                    continue;
                }
                if from != source && to != sink {
                    return Ok(None);
                }
                score.open_ends += 1;
                if score.open_ends + score.empty_paths > remaining
                    || !self.can_extend(problem, from, to, budget)?
                {
                    return Ok(None);
                }
            }
        }
        if !self.propagate(problem, budget)? {
            return Ok(None);
        }
        for (&earliest, &latest) in self.earliest.iter().zip(&self.latest) {
            budget.charge(1)?;
            score.slack = (score.slack + (latest - earliest)).min(f64::MAX);
        }
        Ok(Some(score))
    }

    fn can_extend(
        &self,
        problem: &Problem,
        from: usize,
        to: usize,
        budget: &mut Budget<'_>,
    ) -> Result<bool, StopReason> {
        for (task, &visited) in self.visited.iter().enumerate() {
            budget.charge(1)?;
            if visited {
                continue;
            }
            let connection = if from == problem.tasks.len() {
                (task, to)
            } else {
                (from, task)
            };
            if problem.arc(connection.0, connection.1, budget)?.is_some() {
                return Ok(true);
            }
        }
        Ok(false)
    }

    fn propagate(
        &mut self,
        problem: &Problem,
        budget: &mut Budget<'_>,
    ) -> Result<bool, StopReason> {
        for (task, window) in problem.tasks.iter().enumerate() {
            budget.charge(1)?;
            self.earliest[task] = window.release;
            self.latest[task] = window.latest;
        }
        for _ in 0..problem.tasks.len() {
            budget.charge(1)?;
            let edges = || problem.precedence.iter().chain(&self.transitions);
            let mut changed = false;
            for edge in edges() {
                budget.charge(1)?;
                let arrival = upper_sum(self.earliest[edge.from], edge.increment);
                if arrival > self.latest[edge.to] {
                    return Ok(false);
                }
                if arrival > self.earliest[edge.to] {
                    self.earliest[edge.to] = arrival;
                    changed = true;
                }
            }
            for edge in edges().rev() {
                budget.charge(1)?;
                let departure = -upper_sum(-self.latest[edge.to], edge.increment);
                if departure < self.earliest[edge.from] {
                    return Ok(false);
                }
                if departure < self.latest[edge.from] {
                    self.latest[edge.from] = departure;
                    changed = true;
                }
            }
            if !changed {
                return Ok(true);
            }
        }
        // A further tightening beyond simple-path length indicates an
        // incompatible cycle, including rounding cases that cannot be certified.
        Ok(false)
    }
}
