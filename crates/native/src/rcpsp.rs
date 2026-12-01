//! Single-mode, nonpreemptive project scheduling with integer time and
//! constant renewable resource capacities.
use lp_ip_craft::{CancellationToken, Error, Result, Status};
use std::cmp::Reverse;
use std::collections::BinaryHeap;
use std::time::Instant;

#[derive(Clone, Copy, Debug, Default)]
pub enum ScheduleHeuristic {
    /// Serial schedule with activity-index tie breaking.
    Index,
    /// Deterministic priorities, then randomized serial schedules.
    Portfolio,
    /// Also schedule in reverse and justify the best schedule in both directions.
    #[default]
    Justify,
    /// Also perturb priority lists constructed from the best schedule.
    Local,
}

#[derive(Clone, Copy, Debug, Default)]
pub enum Propagation {
    Precedence,
    Timetable,
    #[default]
    Energetic,
    /// Tighten root start windows using mandatory overlap energy.
    EnergyFilter,
}

#[derive(Clone, Copy, Debug, Default)]
pub enum Branching {
    Bisect,
    Earliest,
    /// Resolve an overloaded time period with an exhaustive cover split.
    #[default]
    Conflict,
}

#[derive(Clone, Debug)]
pub struct Options {
    pub heuristic: ScheduleHeuristic,
    /// Number of priority lists after the initial index schedule.
    pub trials: usize,
    pub propagation: Propagation,
    pub branching: Branching,
    /// Test the best incumbent's preceding deadline first.
    pub descending: bool,
    pub node_limit: u64,
    pub time_limit_seconds: Option<f64>,
    pub seed: u64,
    /// Branch on both orders of two overlapping activities that cannot run
    /// together on some resource, and keep the chosen order in descendants.
    pub disjunctive_pairs: bool,
    /// Edge finding in both time directions on sets of activities that must
    /// run one at a time on a resource.
    pub unary_edges: bool,
}

impl Default for Options {
    fn default() -> Self {
        // The PSPLIB race profile in one call, with pair branching: on
        // instances 7 and 8 of all 96 J30/J60 groups it proves 167 of 192
        // within 3 s, against 153 without pairs and 145 with 32 trials,
        // bisection and descending deadlines.
        Self {
            heuristic: ScheduleHeuristic::Justify,
            trials: 256,
            propagation: Propagation::Energetic,
            branching: Branching::Conflict,
            descending: false,
            node_limit: 100_000,
            time_limit_seconds: None,
            seed: 0,
            disjunctive_pairs: true,
            unary_edges: false,
        }
    }
}

#[derive(Clone, Debug)]
pub struct Outcome {
    pub status: Status,
    pub starts: Option<Vec<usize>>,
    pub makespan: Option<usize>,
    pub lower_bound: usize,
    pub critical_path: Vec<usize>,
    pub critical_path_length: usize,
    pub workload_bound: usize,
    pub trials: usize,
    pub nodes: u64,
    pub infeasible_deadlines: Vec<usize>,
    pub timetable_failures: u64,
    pub energetic_failures: u64,
}

/// Validated input for minimum makespan. Activity numbers are zero-based.
/// All activities, including any zero-duration milestones, must be scheduled.
pub struct Project {
    durations: Vec<usize>,
    demands: Vec<Vec<u32>>,
    capacities: Vec<u32>,
    graph: Graph,
    horizon: usize,
}

#[derive(Clone)]
struct Graph {
    predecessors: Vec<Vec<usize>>,
    successors: Vec<Vec<usize>>,
    order: Vec<usize>,
}

impl Graph {
    fn reversed(&self) -> Self {
        Self {
            predecessors: self.successors.clone(),
            successors: self.predecessors.clone(),
            order: self.order.iter().rev().copied().collect(),
        }
    }

    fn longest(&self, durations: &[usize]) -> (Vec<usize>, Vec<Option<usize>>) {
        let mut early = vec![0; durations.len()];
        let mut parent = vec![None; durations.len()];
        for &i in &self.order {
            for &j in &self.predecessors[i] {
                let finish = early[j] + durations[j];
                if finish > early[i] {
                    early[i] = finish;
                    parent[i] = Some(j);
                }
            }
        }
        (early, parent)
    }
}

impl Project {
    /// The dense timetable supports up to 256 activities, 32 resources, and
    /// a serial horizon (sum of durations) of up to 20,000 time units.
    pub fn new(
        durations: Vec<usize>,
        demands: Vec<Vec<u32>>,
        capacities: Vec<u32>,
        arcs: &[(usize, usize)],
    ) -> Result<Self> {
        let n = durations.len();
        let r = capacities.len();
        if n == 0 || demands.len() != n || demands.iter().any(|row| row.len() != r) {
            return Err(Error::InvalidInput("invalid RCPSP dimensions".into()));
        }
        if n > 256
            || r > 32
            || durations
                .iter()
                .try_fold(0usize, |h, &d| h.checked_add(d))
                .is_none_or(|h| h > 20_000)
        {
            return Err(Error::Unsupported("RCPSP timetable size limit".into()));
        }
        if demands
            .iter()
            .zip(&durations)
            .any(|(row, &d)| d > 0 && row.iter().zip(&capacities).any(|(&need, &cap)| need > cap))
        {
            return Err(Error::InvalidInput(
                "an activity exceeds resource capacity".into(),
            ));
        }
        let mut graph = Graph {
            predecessors: vec![Vec::new(); n],
            successors: vec![Vec::new(); n],
            order: Vec::with_capacity(n),
        };
        for &(i, j) in arcs {
            if i >= n || j >= n || i == j {
                return Err(Error::InvalidInput("invalid RCPSP arc".into()));
            }
            graph.successors[i].push(j);
        }
        let mut count = vec![0; n];
        for (i, successors) in graph.successors.iter_mut().enumerate() {
            successors.sort_unstable();
            successors.dedup();
            for &j in successors.iter() {
                graph.predecessors[j].push(i);
                count[j] += 1;
            }
        }
        let mut ready: BinaryHeap<_> = (0..n).filter(|&i| count[i] == 0).map(Reverse).collect();
        while let Some(Reverse(i)) = ready.pop() {
            graph.order.push(i);
            for &j in &graph.successors[i] {
                count[j] -= 1;
                if count[j] == 0 {
                    ready.push(Reverse(j));
                }
            }
        }
        if graph.order.len() != n {
            return Err(Error::InvalidInput("RCPSP precedence cycle".into()));
        }
        let horizon = durations.iter().sum();
        Ok(Self {
            durations,
            demands,
            capacities,
            graph,
            horizon,
        })
    }

    fn makespan(&self, starts: &[usize]) -> usize {
        starts
            .iter()
            .zip(&self.durations)
            .map(|(&s, &d)| s + d)
            .max()
            .unwrap_or(0)
    }

    /// Check a complete schedule in original coordinates using resource events.
    pub fn check(&self, starts: &[usize]) -> Option<usize> {
        if starts.len() != self.durations.len()
            || starts
                .iter()
                .zip(&self.durations)
                .any(|(&t, &d)| t.checked_add(d).is_none())
            || self.graph.successors.iter().enumerate().any(|(i, succ)| {
                succ.iter()
                    .any(|&j| starts[i] + self.durations[i] > starts[j])
            })
        {
            return None;
        }
        for (r, &capacity) in self.capacities.iter().enumerate() {
            let mut events = Vec::with_capacity(2 * starts.len());
            for (i, &t) in starts.iter().enumerate() {
                let d = self.durations[i];
                let q = i64::from(self.demands[i][r]);
                if d > 0 && q > 0 {
                    events.push((t, q));
                    events.push((t + d, -q));
                }
            }
            events.sort_unstable();
            let mut load = 0;
            for (_, delta) in events {
                load += delta;
                if load > i64::from(capacity) {
                    return None;
                }
            }
        }
        Some(self.makespan(starts))
    }

    /// Solve by list scheduling and bounded exhaustive deadline search.
    /// A limit retains the last verified schedule and the proved lower bound.
    pub fn solve(
        &self,
        options: &Options,
        start: Option<&[usize]>,
        cancel: &CancellationToken,
    ) -> Result<Outcome> {
        if options
            .time_limit_seconds
            .is_some_and(|v| !v.is_finite() || v < 0.)
        {
            return Err(Error::InvalidInput(
                "RCPSP time limit must be finite and nonnegative".into(),
            ));
        }
        let began = Instant::now();
        let (early, parent) = self.graph.longest(&self.durations);
        let last = (0..early.len())
            .max_by_key(|&i| early[i] + self.durations[i])
            .unwrap();
        let cp = early[last] + self.durations[last];
        let mut path = vec![last];
        while let Some(i) = parent[*path.last().unwrap()] {
            path.push(i);
        }
        path.reverse();
        let workload = self
            .capacities
            .iter()
            .enumerate()
            .filter(|&(_, &c)| c > 0)
            .map(|(r, &c)| {
                self.durations
                    .iter()
                    .zip(&self.demands)
                    .map(|(&d, needs)| d as u64 * u64::from(needs[r]))
                    .sum::<u64>()
                    .div_ceil(u64::from(c)) as usize
            })
            .max()
            .unwrap_or(0);
        let makespan = start
            .map(|s| {
                self.check(s)
                    .ok_or_else(|| Error::InvalidInput("infeasible RCPSP start".into()))
            })
            .transpose()?;
        let mut outcome = Outcome {
            status: Status::Optimal,
            starts: start.map(<[usize]>::to_vec),
            makespan,
            lower_bound: cp.max(workload),
            critical_path: path,
            critical_path_length: cp,
            workload_bound: workload,
            trials: 0,
            nodes: 0,
            infeasible_deadlines: Vec::new(),
            timetable_failures: 0,
            energetic_failures: 0,
        };
        let mut search = Search {
            problem: self,
            options,
            cancel,
            began,
            conflicts: Vec::new(),
            cliques: Vec::new(),
            outcome: &mut outcome,
        };
        search.heuristics(&early);
        if let Some(upper) = search
            .outcome
            .makespan
            .filter(|&u| search.outcome.lower_bound < u)
        {
            if let Some(status) = search.stop() {
                search.outcome.status = status;
            } else {
                search.prove(upper);
            }
        } else if search.outcome.makespan.is_none() {
            search.outcome.status = search.stop().unwrap_or(Status::NumericalFailure);
        }
        Ok(outcome)
    }

    fn early_overload(&self, starts: &[usize], profile: &mut [Vec<i64>]) -> Option<(usize, usize)> {
        for (r, period) in profile.iter_mut().enumerate() {
            period.fill(0);
            for (i, &s) in starts.iter().enumerate() {
                let amount = i64::from(self.demands[i][r]);
                period[s] += amount;
                period[s + self.durations[i]] -= amount;
            }
            let mut load = 0;
            for (t, &delta) in period.iter().enumerate() {
                load += delta;
                if load > i64::from(self.capacities[r]) {
                    return Some((r, t));
                }
            }
        }
        None
    }

    /// Assign each eligible activity to its first resource-feasible slot.
    fn serial(&self, graph: &Graph, rank: &[i64]) -> Vec<usize> {
        let n = self.durations.len();
        let mut count: Vec<_> = graph.predecessors.iter().map(Vec::len).collect();
        let mut starts = vec![0; n];
        let mut ready: BinaryHeap<_> = (0..n)
            .filter(|&i| count[i] == 0)
            .map(|i| Reverse((rank[i], i)))
            .collect();
        let mut load = vec![vec![0u32; self.horizon]; self.capacities.len()];
        while let Some(Reverse((_, i))) = ready.pop() {
            let mut t = graph.predecessors[i]
                .iter()
                .map(|&j| starts[j] + self.durations[j])
                .max()
                .unwrap_or(0);
            let d = self.durations[i];
            'slot: loop {
                for (r, (&need, &cap)) in self.demands[i].iter().zip(&self.capacities).enumerate() {
                    if need > 0 {
                        let remaining = cap.saturating_sub(need);
                        if let Some(p) = (t..t + d).rev().find(|&p| load[r][p] > remaining) {
                            t = p + 1;
                            continue 'slot;
                        }
                    }
                }
                break;
            }
            for (r, &need) in self.demands[i].iter().enumerate() {
                if need > 0 {
                    for amount in &mut load[r][t..t + d] {
                        *amount += need;
                    }
                }
            }
            starts[i] = t;
            for &j in &graph.successors[i] {
                count[j] -= 1;
                if count[j] == 0 {
                    ready.push(Reverse((rank[j], j)));
                }
            }
        }
        starts
    }
}

// Earliest starts, latest starts, root marker, and inherited pair orders.
type DeadlineNode = (Vec<usize>, Vec<usize>, bool, Vec<(usize, usize)>);

struct Search<'a> {
    problem: &'a Project,
    options: &'a Options,
    cancel: &'a CancellationToken,
    began: Instant,
    conflicts: Vec<(usize, usize)>,
    cliques: Vec<Vec<usize>>,
    outcome: &'a mut Outcome,
}

enum Decision {
    Feasible(Vec<usize>, usize),
    Infeasible,
    Stopped(Status),
}

impl Search<'_> {
    fn stop(&self) -> Option<Status> {
        if self.cancel.is_cancelled() {
            Some(Status::Cancelled)
        } else if self
            .options
            .time_limit_seconds
            .is_some_and(|s| self.began.elapsed().as_secs_f64() >= s)
        {
            Some(Status::TimeLimit)
        } else {
            None
        }
    }

    fn accept(&mut self, starts: Vec<usize>) {
        let makespan = self.problem.makespan(&starts);
        if self.outcome.makespan.is_none_or(|u| makespan < u)
            && self.problem.check(&starts) == Some(makespan)
        {
            self.outcome.starts = Some(starts);
            self.outcome.makespan = Some(makespan);
        }
    }

    fn heuristic_closed(&self) -> bool {
        self.outcome.makespan == Some(self.outcome.lower_bound) || self.stop().is_some()
    }

    fn heuristics(&mut self, early: &[usize]) {
        if self.heuristic_closed() {
            return;
        }
        let project = self.problem;
        let graph = &project.graph;
        let n = early.len();
        if !matches!(self.options.heuristic, ScheduleHeuristic::Index) {
            self.accept(early.to_vec());
            if self.heuristic_closed() {
                return;
            }
        }
        self.accept(project.serial(graph, &(0..n as i64).collect::<Vec<_>>()));
        self.outcome.trials += 1;
        if self.heuristic_closed() || matches!(self.options.heuristic, ScheduleHeuristic::Index) {
            return;
        }
        let reverse = graph.reversed();
        let (tail, _) = reverse.longest(&project.durations);
        let local = matches!(self.options.heuristic, ScheduleHeuristic::Local);
        let justify = local || matches!(self.options.heuristic, ScheduleHeuristic::Justify);
        let mut random = self.options.seed ^ 0x9e3779b97f4a7c15;
        let mut pressure = vec![0; n];
        for (i, score) in pressure.iter_mut().enumerate() {
            for (&d, &cap) in project.demands[i].iter().zip(&project.capacities) {
                if cap > 0 {
                    *score += 1024 * i64::from(d) / i64::from(cap);
                }
            }
        }
        for k in 0..self.options.trials {
            if self.heuristic_closed() {
                break;
            }
            let backwards = justify && k % 4 == 2;
            let incumbent = self.outcome.starts.as_deref();
            let (direction, remaining, released) = if backwards {
                (&reverse, early, tail.as_slice())
            } else {
                (graph, tail.as_slice(), early)
            };
            let mut rank = Vec::with_capacity(n);
            for i in 0..n {
                let d = project.durations[i] as i64;
                let tail = remaining[i] as i64;
                let head = released[i] as i64;
                let score = match k {
                    0 | 2 => -(tail + d),
                    1 | 6 => -(head + tail + d),
                    3 | 7 => -pressure[i],
                    4 => -d,
                    5 => d,
                    8 => -(direction.successors[i].len() as i64),
                    9 => head,
                    _ if local && k % 2 == 0 && incumbent.is_some() => {
                        let start = incumbent.expect("current schedule")[i] as i64;
                        let neighbor = if backwards { -(start + d) } else { start };
                        let spread = [8, 24, 48, 96][(k / 2) % 4];
                        8 * neighbor + (next_random(&mut random) % spread) as i64
                    }
                    _ => {
                        let window = [32, 128, 512, 2048][k % 4];
                        -(tail + d) * 16 - pressure[i] / 4
                            + (next_random(&mut random) % window) as i64
                    }
                };
                rank.push(score);
            }
            let mut starts = project.serial(direction, &rank);
            if backwards {
                reflect(project, &mut starts);
            }
            let improved = self
                .outcome
                .makespan
                .is_none_or(|u| project.makespan(&starts) <= u);
            self.accept(starts.clone());
            self.outcome.trials += 1;
            if justify && improved && !self.heuristic_closed() {
                for i in 0..n {
                    rank[i] = -((starts[i] + project.durations[i]) as i64);
                }
                starts = project.serial(&reverse, &rank);
                reflect(project, &mut starts);
                for i in 0..n {
                    rank[i] = starts[i] as i64;
                }
                self.accept(project.serial(graph, &rank));
                self.outcome.trials += 2;
            }
        }
    }

    fn prove(&mut self, mut upper: usize) {
        let project = self.problem;
        if self.options.disjunctive_pairs
            || matches!(
                self.options.propagation,
                Propagation::Energetic | Propagation::EnergyFilter
            )
        {
            for (i, left) in project
                .demands
                .iter()
                .enumerate()
                .filter(|(i, _)| project.durations[*i] > 0)
            {
                for (j, right) in project
                    .demands
                    .iter()
                    .enumerate()
                    .skip(i + 1)
                    .filter(|(j, _)| project.durations[*j] > 0)
                {
                    if left
                        .iter()
                        .zip(right)
                        .zip(&project.capacities)
                        .any(|((&a, &b), &c)| a > c - b)
                    {
                        self.conflicts.push((i, j));
                    }
                }
            }
        }
        if self.options.unary_edges {
            // On each original resource, every threshold clique includes tasks with
            // height > C/2 and at most one lower task conflicting with every chosen high task.
            for (r, &capacity) in project.capacities.iter().enumerate() {
                let heavy: Vec<_> = (0..project.durations.len())
                    .filter(|&i| project.durations[i] > 0 && project.demands[i][r] > capacity / 2)
                    .collect();
                if heavy.len() >= 3 {
                    self.cliques.push(heavy.clone());
                }
                for (i, row) in project.demands.iter().enumerate() {
                    let h = row[r];
                    if h == 0 || h > capacity / 2 || project.durations[i] == 0 {
                        continue;
                    }
                    let mut clique: Vec<_> = heavy
                        .iter()
                        .copied()
                        .filter(|&j| project.demands[j][r] > capacity - h)
                        .collect();
                    if clique.len() < 2 {
                        continue;
                    }
                    clique.push(i);
                    clique.sort_unstable();
                    self.cliques.push(clique);
                }
            }
            self.cliques.sort();
            self.cliques.dedup();
        }
        let (early, _) = project.graph.longest(&project.durations);
        let (tail, _) = project.graph.reversed().longest(&project.durations);
        while self.outcome.lower_bound < upper {
            let deadline = if self.options.descending {
                upper - 1
            } else {
                self.outcome.lower_bound + (upper - 1 - self.outcome.lower_bound) / 2
            };
            let remaining = tail.iter().zip(&project.durations).map(|(&t, &d)| t + d);
            let Some(late) = remaining
                .map(|v| deadline.checked_sub(v))
                .collect::<Option<Vec<_>>>()
            else {
                self.outcome.lower_bound = deadline + 1;
                self.outcome.infeasible_deadlines.push(deadline);
                continue;
            };
            match self.decide(deadline, early.clone(), late) {
                // The search returns propagated earliest starts; the event
                // check is cheap, so every schedule is checked in release
                // builds as well before it lowers the incumbent.
                Decision::Feasible(starts, objective)
                    if objective <= deadline && project.check(&starts) == Some(objective) =>
                {
                    self.outcome.starts = Some(starts);
                    self.outcome.makespan = Some(objective);
                    upper = objective;
                }
                Decision::Feasible(..) => {
                    self.outcome.status = Status::NumericalFailure;
                    break;
                }
                Decision::Infeasible => {
                    self.outcome.lower_bound = deadline + 1;
                    self.outcome.infeasible_deadlines.push(deadline);
                }
                Decision::Stopped(status) => {
                    self.outcome.status = status;
                    break;
                }
            }
        }
    }

    fn decide(&mut self, deadline: usize, early: Vec<usize>, late: Vec<usize>) -> Decision {
        let mut stack = vec![(early, late, true, Vec::new())];
        let project = self.problem;
        let mut profile = vec![vec![0i64; deadline + 1]; project.capacities.len()];
        while let Some((mut early, mut late, root, extra)) = stack.pop() {
            if let Some(status) = self.stop() {
                return Decision::Stopped(status);
            }
            if self.outcome.nodes >= self.options.node_limit {
                return Decision::Stopped(Status::NodeLimit);
            }
            self.outcome.nodes += 1;
            match self.propagate(&mut early, &mut late, &mut profile, root, &extra) {
                Ok(false) => continue,
                Ok(true) => (),
                Err(status) => return Decision::Stopped(status),
            }
            // Earliest times already satisfy precedence. A checked resource
            // profile can finish the decision without fixing the other starts.
            let Some((resource, time)) = project.early_overload(&early, &mut profile) else {
                let makespan = project.makespan(&early);
                return Decision::Feasible(early, makespan);
            };
            if self.options.disjunctive_pairs {
                // Select a genuinely overlapping pair in the earliest schedule.
                let pair = self
                    .conflicts
                    .iter()
                    .copied()
                    .filter(|&(i, j)| {
                        early[i] < early[j] + project.durations[j]
                            && early[j] < early[i] + project.durations[i]
                    })
                    .min_by_key(|&(i, j)| {
                        let a = late[j].saturating_sub(early[i] + project.durations[i]);
                        let b = late[i].saturating_sub(early[j] + project.durations[j]);
                        (a.min(b), a.max(b), i, j)
                    });
                if let Some((i, j)) = pair {
                    let (i, j) = if early[i] <= early[j] { (i, j) } else { (j, i) };
                    let mut opposite = extra.clone();
                    opposite.push((j, i));
                    stack.push((early.clone(), late.clone(), false, opposite));
                    let mut preferred = extra;
                    preferred.push((i, j));
                    stack.push((early, late, false, preferred));
                    continue;
                }
            }
            if matches!(self.options.branching, Branching::Conflict) {
                self.branch_conflict(resource, time, &early, late, &extra, &mut stack);
                continue;
            }
            let Some(i) = (0..early.len())
                .filter(|&i| early[i] < late[i] && project.durations[i] > 0)
                .min_by_key(|&i| {
                    (
                        late[i] - early[i],
                        Reverse(project.durations[i]),
                        early[i],
                        i,
                    )
                })
            else {
                continue;
            };
            let split = match self.options.branching {
                Branching::Bisect => early[i] + (late[i] - early[i]) / 2,
                Branching::Earliest => early[i],
                Branching::Conflict => unreachable!("conflict branching handled above"),
            };
            let mut later = early.clone();
            later[i] = split + 1;
            stack.push((later, late.clone(), false, extra.to_vec()));
            late[i] = split;
            stack.push((early, late, false, extra));
        }
        Decision::Infeasible
    }

    fn branch_conflict(
        &self,
        resource: usize,
        time: usize,
        early: &[usize],
        mut late: Vec<usize>,
        extra: &[(usize, usize)],
        stack: &mut Vec<DeadlineNode>,
    ) {
        let p = self.problem;
        let mut cover = Vec::new();
        let mut mandatory = 0u64;
        for (i, &e) in early.iter().enumerate() {
            let demand = p.demands[i][resource];
            if demand == 0 || e > time || time >= e + p.durations[i] {
                continue;
            }
            if late[i] <= time {
                mandatory += u64::from(demand);
            } else {
                cover.push((Reverse(demand), Reverse(late[i] - time), i));
            }
        }
        cover.sort_unstable();
        let capacity = u64::from(p.capacities[resource]);
        let first = stack.len();
        // Every activity in this cover would occupy 'time' if its start
        // were at most 'time'. The children partition which one moves first.
        for (Reverse(demand), _, i) in cover {
            if mandatory > capacity {
                break;
            }
            let mut later = early.to_vec();
            later[i] = time + 1;
            stack.push((later, late.clone(), false, extra.to_vec()));
            late[i] = time;
            mandatory += u64::from(demand);
        }
        stack[first..].reverse();
    }

    fn propagate(
        &mut self,
        early: &mut [usize],
        late: &mut [usize],
        profile: &mut [Vec<i64>],
        root: bool,
        extra: &[(usize, usize)],
    ) -> std::result::Result<bool, Status> {
        let p = self.problem;
        loop {
            if let Some(status) = self.stop() {
                return Err(status);
            }
            for &i in &p.graph.order {
                for &j in &p.graph.successors[i] {
                    early[j] = early[j].max(early[i] + p.durations[i]);
                }
            }
            for &i in p.graph.order.iter().rev() {
                for &j in &p.graph.successors[i] {
                    let Some(latest) = late[j].checked_sub(p.durations[i]) else {
                        return Ok(false);
                    };
                    late[i] = late[i].min(latest);
                }
            }
            if early.iter().zip(late.iter()).any(|(e, l)| e > l) {
                return Ok(false);
            }
            let mut changed = false;
            for &(i, j) in extra {
                let Some(latest) = late[j].checked_sub(p.durations[i]) else {
                    return Ok(false);
                };
                changed |= tighten(i, j, early, late, p.durations[i], latest);
            }
            for &(i, j) in &self.conflicts {
                if early[i] + p.durations[i] > late[j] {
                    let Some(t) = late[i].checked_sub(p.durations[j]) else {
                        return Ok(false);
                    };
                    changed |= tighten(j, i, early, late, p.durations[j], t);
                }
                if early[j] + p.durations[j] > late[i] {
                    let Some(t) = late[j].checked_sub(p.durations[i]) else {
                        return Ok(false);
                    };
                    changed |= tighten(i, j, early, late, p.durations[i], t);
                }
            }
            if early.iter().zip(late.iter()).any(|(e, l)| e > l) {
                return Ok(false);
            }
            if !matches!(self.options.propagation, Propagation::Precedence) {
                for (r, row) in profile.iter_mut().enumerate() {
                    row.fill(0);
                    for (i, &d) in p.durations.iter().enumerate() {
                        let end = early[i] + d;
                        if late[i] < end {
                            let load = i64::from(p.demands[i][r]);
                            row[late[i]] += load;
                            row[end] -= load;
                        }
                    }
                    let mut total = 0;
                    for load in row {
                        total += *load;
                        if total > i64::from(p.capacities[r]) {
                            self.outcome.timetable_failures += 1;
                            return Ok(false);
                        }
                        *load = total;
                    }
                }
                for (i, &d) in p.durations.iter().enumerate().filter(|&(_, &d)| d > 0) {
                    if early[i] == late[i] {
                        continue;
                    }
                    let mandatory = late[i]..early[i] + d;
                    let mut e = early[i];
                    let mut l = late[i];
                    let blocked = |t: usize| {
                        profile.iter().enumerate().any(|(r, row)| {
                            !mandatory.contains(&t)
                                && row[t] + i64::from(p.demands[i][r]) > i64::from(p.capacities[r])
                        })
                    };
                    while let Some(t) = (e..e + d).rev().find(|&t| blocked(t)) {
                        e = t + 1;
                        if e > l {
                            self.outcome.timetable_failures += 1;
                            return Ok(false);
                        }
                    }
                    while let Some(t) = (l..l + d).find(|&t| blocked(t)) {
                        let Some(prev) = (t + 1).checked_sub(d + 1) else {
                            self.outcome.timetable_failures += 1;
                            return Ok(false);
                        };
                        l = prev;
                        if e > l {
                            self.outcome.timetable_failures += 1;
                            return Ok(false);
                        }
                    }
                    changed |= e != early[i] || l != late[i];
                    early[i] = e;
                    late[i] = l;
                }
            }
            if !changed && self.options.unary_edges {
                for clique in &self.cliques {
                    if let Some(status) = self.stop() {
                        return Err(status);
                    }
                    for reverse in [false, true] {
                        match unary_filter(
                            clique,
                            early,
                            late,
                            &p.durations,
                            profile[0].len() - 1,
                            reverse,
                        ) {
                            None => return Ok(false),
                            Some(c) => changed |= c,
                        }
                    }
                }
            }
            if !changed {
                if !root
                    || !matches!(
                        self.options.propagation,
                        Propagation::Energetic | Propagation::EnergyFilter
                    )
                {
                    return Ok(true);
                }
                match self.energy(early, late)? {
                    Some(false) => return Ok(true),
                    Some(true) => (), // propagate tightened windows along the arcs
                    None => {
                        self.outcome.energetic_failures += 1;
                        return Ok(false);
                    }
                }
            }
        }
    }

    /// None means overload. A returned true means at least one window tightened.
    fn energy(
        &self,
        early: &mut [usize],
        late: &mut [usize],
    ) -> std::result::Result<Option<bool>, Status> {
        let p = self.problem;
        let mut endpoints: Vec<_> = (0..early.len())
            .flat_map(|i| [early[i], late[i] + p.durations[i]])
            .collect();
        endpoints.sort_unstable();
        endpoints.dedup();
        let filter = matches!(self.options.propagation, Propagation::EnergyFilter);
        let mut energy = vec![0u64; p.capacities.len()];
        let mut overlap = vec![0; early.len()];
        let mut changed = false;
        for (k, &a) in endpoints.iter().enumerate() {
            if let Some(status) = self.stop() {
                return Err(status);
            }
            for &b in &endpoints[k + 1..] {
                energy.fill(0);
                for (i, &d) in p.durations.iter().enumerate() {
                    let inside = d
                        .min(b - a)
                        .min((early[i] + d).saturating_sub(a))
                        .min(b.saturating_sub(late[i]));
                    overlap[i] = inside as u64;
                    if inside > 0 {
                        for (value, &demand) in energy.iter_mut().zip(&p.demands[i]) {
                            *value += inside as u64 * u64::from(demand);
                        }
                    }
                }
                for (r, &load) in energy.iter().enumerate() {
                    let available = (b - a) as u64 * u64::from(p.capacities[r]);
                    if load > available {
                        return Ok(None);
                    }
                    if !filter {
                        continue;
                    }
                    let slack = available - load;
                    for (i, &d) in p.durations.iter().enumerate() {
                        let demand = u64::from(p.demands[i][r]);
                        if early[i] == late[i] || demand == 0 {
                            continue;
                        }
                        let allowed = overlap[i] + slack / demand;
                        if allowed >= d.min(b - a) as u64 {
                            continue;
                        }
                        let allowed = allowed as usize;
                        // Starts in this interval would overlap [a,b) by
                        // more than the residual resource energy permits.
                        let first = (a + allowed + 1).saturating_sub(d);
                        let last = b - allowed - 1;
                        if (first..=last).contains(&early[i]) {
                            early[i] = last + 1;
                            changed = true;
                        }
                        if (first..=last).contains(&late[i]) {
                            let Some(prev) = first.checked_sub(1) else {
                                return Ok(None);
                            };
                            late[i] = prev;
                            changed = true;
                        }
                        if early[i] > late[i] {
                            return Ok(None);
                        }
                    }
                }
            }
        }
        Ok(Some(changed))
    }
}

fn tighten(
    before: usize,
    after: usize,
    early: &mut [usize],
    late: &mut [usize],
    duration: usize,
    latest: usize,
) -> bool {
    let earliest = early[before] + duration;
    let changed = earliest > early[after] || latest < late[before];
    early[after] = early[after].max(earliest);
    late[before] = late[before].min(latest);
    changed
}

fn reflect(project: &Project, starts: &mut [usize]) {
    let end = project.makespan(starts);
    for (s, &d) in starts.iter_mut().zip(&project.durations) {
        *s = end - *s - d;
    }
}

fn next_random(state: &mut u64) -> u64 {
    *state = state.wrapping_add(0x9e3779b97f4a7c15);
    let mut value = *state;
    value = (value ^ (value >> 30)).wrapping_mul(0xbf58476d1ce4e5b9);
    value = (value ^ (value >> 27)).wrapping_mul(0x94d049bb133111eb);
    value ^ (value >> 31)
}

// Earliest completion of mutually disjoint jobs with release dates is at least the
// finish time of a non-idling release-order schedule. Inserting one further job
// in that order yields a lower bound for the union.
fn unary_filter(
    clique: &[usize],
    early: &mut [usize],
    late: &mut [usize],
    dur: &[usize],
    h: usize,
    reverse: bool,
) -> Option<bool> {
    let mut jobs: Vec<_> = clique
        .iter()
        .map(|&i| {
            let (r, e) = if reverse {
                (h - late[i] - dur[i], h - early[i])
            } else {
                (early[i], late[i] + dur[i])
            };
            (r, e, dur[i], i)
        })
        .collect();
    jobs.sort_unstable();
    let mut ends: Vec<_> = jobs.iter().map(|j| j.1).collect();
    ends.sort_unstable();
    ends.dedup();
    let mut changed = false;
    for deadline in ends {
        let mut finish = 0;
        for &(release, end, length, _) in &jobs {
            if end <= deadline {
                finish = finish.max(release) + length;
            }
        }
        if finish > deadline {
            return None;
        }
        for &(release, end, length, i) in &jobs {
            if end <= deadline || release >= finish {
                continue;
            }
            let mut all = 0;
            for &(r, e, d, j) in &jobs {
                if e <= deadline || i == j {
                    all = all.max(r) + d;
                }
            }
            if all <= deadline {
                continue;
            }
            if reverse {
                let l = h.checked_sub(finish + length)?;
                if late[i] > l {
                    late[i] = l;
                    changed = true;
                }
            } else if early[i] < finish {
                early[i] = finish;
                changed = true;
            }
            if early[i] > late[i] {
                return None;
            }
        }
    }
    Some(changed)
}
