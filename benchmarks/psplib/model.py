"""Original PSPLIB parsing, independent schedule replay, and shared MIP builders."""
from dataclasses import dataclass
from heapq import heapify, heappop, heappush
import re


@dataclass(frozen=True)
class Project:
    duration: tuple
    demand: tuple
    capacity: tuple
    arcs: tuple
    order: tuple

    def arguments(self):
        return self.duration, self.demand, self.capacity, self.arcs


def numeric_lines(text, section):
    part = text.split(section + ":", 1)[1].split("*" * 16, 1)[0]
    return [list(map(int, line.split())) for line in part.splitlines()
            if re.fullmatch(r"\s*\d+(?:\s+\d+)*\s*", line)]


def parse(data):
    """Read one single-mode member with zero-duration source and sink."""
    text = data.decode("ascii")
    jobs = numeric_lines(text, "REQUESTS/DURATIONS")
    priority = numeric_lines(text, "PRECEDENCE RELATIONS")
    capacity, = numeric_lines(text, "RESOURCEAVAILABILITIES")
    if len(jobs) != len(priority) or len(jobs) < 2 or not capacity:
        raise ValueError("inconsistent PSPLIB sections")
    n = len(jobs)
    if sorted(row[0] for row in jobs) != list(range(1, n + 1)) or sorted(
        row[0] for row in priority
    ) != list(range(1, n + 1)):
        raise ValueError("invalid activity IDs")
    jobs.sort()
    if any(row[1] != 1 or len(row) != 3 + len(capacity) for row in jobs):
        raise ValueError("single-mode renewable-resource instances only")
    if any(
        len(row) < 3 or row[1] != 1 or len(row) != 3 + row[2]
        or any(j < 1 or j > n for j in row[3:])
        for row in priority
    ):
        raise ValueError("invalid precedence section")
    durations = tuple(row[2] for row in jobs)
    demands = tuple(tuple(row[3:]) for row in jobs)
    if durations[0] or durations[-1] or any(demands[0]) or any(demands[-1]):
        raise ValueError("invalid dummy endpoints")
    if re.search(r"(nonrenewable|doubly constrained)\s*:\s*[1-9]", text):
        raise ValueError("unsupported resource type")
    if any(q > c for row in demands for q, c in zip(row, capacity)):
        raise ValueError("an activity exceeds resource capacity")
    arcs = tuple(sorted({(i - 1, j - 1) for i, _, _, *successors in priority for j in successors}))
    successors = [[] for _ in jobs]
    indegree = [0] * n
    for i, j in arcs:
        successors[i].append(j)
        indegree[j] += 1
    if any(not degree for degree in indegree[1:]) or any(not s for s in successors[:-1]):
        raise ValueError("expected a unique source and sink")
    ready = [i for i, degree in enumerate(indegree) if degree == 0]
    heapify(ready)
    order = []
    while ready:
        i = heappop(ready)
        order.append(i)
        for j in successors[i]:
            indegree[j] -= 1
            if not indegree[j]:
                heappush(ready, j)
    if len(order) != n or order[0] != 0 or order[-1] != n - 1:
        raise ValueError("invalid precedence DAG")
    return Project(durations, demands, tuple(capacity), arcs, tuple(order))


def checked_makespan(project, starts):
    if len(starts) != len(project.duration) or any(type(t) is not int or t < 0 for t in starts):
        raise ValueError("invalid integer starts")
    finish = [t + d for t, d in zip(starts, project.duration)]
    if starts[0] != 0 or max(finish) != starts[-1] or any(finish[i] > starts[j] for i, j in project.arcs):
        raise ValueError("precedence or dummy timing violation")
    for resource, capacity in enumerate(project.capacity):
        events = {}
        for i, t in enumerate(starts):
            demand = project.demand[i][resource]
            events[t] = events.get(t, 0) + demand
            events[finish[i]] = events.get(finish[i], 0) - demand
        load = 0
        for t in sorted(events):
            load += events[t]
            if load > capacity:
                raise ValueError("renewable resource overload")
    return starts[-1]


def verified_bound(project, result):
    cp = result["critical_path"]
    if not cp or any(not 0 <= i < len(project.duration) for i in cp) or len(set(cp)) != len(cp):
        raise ValueError("invalid critical path")
    arcs = set(project.arcs)
    if any(edge not in arcs for edge in zip(cp, cp[1:])):
        raise ValueError("critical path uses a missing arc")
    length = sum(project.duration[i] for i in cp)
    work = max(
        ((sum(d * row[r] for d, row in zip(project.duration, project.demand)) + cap - 1) // cap
         for r, cap in enumerate(project.capacity) if cap),
        default=0,
    )
    if (length, work) != (result["critical_path_length"], result["workload_bound"]):
        raise ValueError("invalid structural lower bound")
    return max(length, work)


def serial(project):
    """Independent reproduction of the pilot's serial horizon."""
    predecessors = [[] for _ in project.duration]
    for i, j in project.arcs:
        predecessors[j].append(i)
    starts = [0] * len(predecessors)
    horizon = sum(project.duration)
    usage = [[0] * horizon for _ in project.capacity]
    for i in project.order:
        d = project.duration[i]
        t = max((starts[j] + project.duration[j] for j in predecessors[i]), default=0)
        while any(
            usage[r][p] + q > project.capacity[r]
            for r, q in enumerate(project.demand[i]) if q
            for p in range(t, t + d)
        ):
            t += 1
        for r, q in enumerate(project.demand[i]):
            if q:
                for p in range(t, t + d):
                    usage[r][p] += q
        starts[i] = t
    return starts


@dataclass(frozen=True)
class Matrix:
    arrays: dict
    early: list
    late: list
    groups: list
    step: bool
    horizon: int

    def point(self, starts):
        vector = [0] * len(self.arrays["objective"])
        for i, t in enumerate(starts):
            if not self.early[i] <= t <= self.late[i]:
                raise ValueError("schedule outside model horizon")
            if self.step:
                for j in self.groups[i][t - self.early[i]:]:
                    vector[j] = 1
            else:
                vector[self.groups[i][t - self.early[i]]] = 1
        return vector

    def schedule(self, vector):
        if len(vector) != len(self.arrays["objective"]) or any(
            abs(x - round(x)) > 1e-7 or round(x) not in (0, 1) for x in vector
        ):
            raise ValueError("invalid binary point")
        starts = []
        for i, group in enumerate(self.groups):
            values = [round(vector[j]) for j in group]
            if self.step:
                t = self.early[i] + values.count(0)
                if values != sorted(values):
                    raise ValueError("nonmonotone step point")
            else:
                if sum(values) != 1:
                    raise ValueError("start group must sum to one")
                t = self.early[i] + values.index(1)
            starts.append(t)
        return starts


def build(project, horizon, formulation="pulse", lower=None):
    """Build the original pulse, cumulative pulse, or cumulative step matrix."""
    if formulation not in ("pulse", "strong", "step"):
        raise ValueError("unknown PSPLIB formulation")
    duration, demand, capacity, arcs = project.arguments()
    step = formulation == "step"
    strong = formulation != "pulse"
    n = len(duration)
    successors = [[] for _ in duration]
    for i, j in arcs:
        successors[i].append(j)
    early = [0] * n
    for i in project.order:
        for j in successors[i]:
            early[j] = max(early[j], early[i] + duration[i])
    if lower is not None:
        early[-1] = max(early[-1], lower)
    late = [horizon - d for d in duration]
    for i in reversed(project.order):
        for j in successors[i]:
            late[i] = min(late[i], late[j] - duration[i])
    if any(e > l for e, l in zip(early, late)):
        raise ValueError("infeasible precedence windows")
    groups = []
    objective = []
    for i, (e, l) in enumerate(zip(early, late)):
        times = range(e, l + (not step))
        groups.append(list(range(len(objective), len(objective) + len(times))))
        objective.extend((-1 if step else t) if i == n - 1 else 0 for t in times)

    indptr, indices, values = [0], [], []
    row_lower, row_upper = [], []

    def add(terms, lo, hi):
        for column, coefficient in sorted(terms):
            if coefficient:
                indices.append(column)
                values.append(float(coefficient))
        indptr.append(len(indices))
        row_lower.append(lo)
        row_upper.append(hi)

    def cumulative(i, t):
        if t < early[i]:
            return [], 0
        if step:
            return ([(groups[i][t - early[i]], 1)], 0) if t < late[i] else ([], 1)
        if t >= late[i]:
            return [], 1
        return [(j, 1) for j in groups[i][:t - early[i] + 1]], 0

    if step:
        for group in groups:
            for x, y in zip(group, group[1:]):
                add([(x, 1), (y, -1)], None, 0.)
    else:
        for group in groups:
            add([(j, 1) for j in group], 1., 1.)
    for i, j in arcs:
        if strong:
            for t in range(early[j], late[i] + duration[i]):
                plus, p = cumulative(j, t)
                minus, m = cumulative(i, t - duration[i])
                if plus or minus or p > m:
                    add(plus + [(k, -v) for k, v in minus], None, float(m - p))
        else:
            add([(k, t + duration[i]) for k, t in zip(groups[i], range(early[i], late[i] + 1))]
                + [(k, -t) for k, t in zip(groups[j], range(early[j], late[j] + 1))], None, 0.)
    resource_rows = [[[] for _ in capacity] for _ in range(horizon)]
    offsets = [[0 for _ in capacity] for _ in range(horizon)] if step else None
    for i, d in enumerate(duration):
        if not d:
            continue
        for r, q in enumerate(demand[i]):
            if not q:
                continue
            if step:
                for t in range(early[i], late[i] + d):
                    plus, p = cumulative(i, t)
                    minus, m = cumulative(i, t - d)
                    offsets[t][r] += (p - m) * q
                    resource_rows[t][r].extend((k, q * v) for k, v in plus)
                    resource_rows[t][r].extend((k, -q * v) for k, v in minus)
            else:
                for k, s in zip(groups[i], range(early[i], late[i] + 1)):
                    for t in range(s, s + d):
                        resource_rows[t][r].append((k, q))
    for t, period in enumerate(resource_rows):
        for r, terms in enumerate(period):
            rhs = capacity[r] - (offsets[t][r] if step else 0)
            if terms or rhs < 0:
                add(terms, None, float(rhs))
    count = len(objective)
    arrays = dict(
        objective=list(map(float, objective)), lower=[0.] * count, upper=[1.] * count,
        row_lower=row_lower, row_upper=row_upper, kinds=["binary"] * count,
        indptr=indptr, indices=indices, values=values, sense="minimize",
        objective_offset=float(late[-1]) if step else 0.,
    )
    return Matrix(arrays, early, late, groups, step, horizon)
