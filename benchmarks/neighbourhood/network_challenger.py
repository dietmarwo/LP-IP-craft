"""Generated directed fixed-charge network design with shared capacities."""

import heapq
import math
import time

VARIANTS = ("N1", "N1_RANDOM", "N2", "N3", "N3_COST")
CONTRACT = "directed fixed-charge arcs with shared multicommodity capacities"


def validate(case, point):
    data = case.metadata
    if len(point) != case.model.n or not all(map(math.isfinite, point)):
        return None
    demand = data["demands"]
    balance = [[0.0] * data["nodes"] for _ in demand]
    terms = []
    for (tail, head), opening, capacity, cols, opening_cost, flow_costs in zip(
            data["arcs"], data["opening"], data["capacity"], data["flow"],
            data["opening_costs"], data["flow_costs"]):
        opened = point[opening]
        if abs(opened - round(opened)) > 1e-6 or round(opened) not in (0, 1):
            return None
        terms.append(opened * opening_cost)
        load = 0.0
        for commodity, col in enumerate(cols):
            value = point[col]
            if not math.isfinite(value) or not -1e-6 <= value <= demand[commodity][2] + 1e-6:
                return None
            load += value
            balance[commodity][tail] += value
            balance[commodity][head] -= value
            terms.append(value * flow_costs[commodity])
        if load > capacity * opened + 1e-6:
            return None
    for row, (source, sink, quantity) in zip(balance, demand):
        row[source] -= quantity
        row[sink] += quantity
        if any(abs(value) > 1e-6 for value in row):
            return None
    return math.fsum(terms)


def _path(graph, origin, destination, score, excluded):
    queue = [(0., origin, ())]
    visited = set()
    while queue:
        cost, node, path = heapq.heappop(queue)
        if node in visited:
            continue
        if node == destination:
            return path
        visited.add(node)
        for target, index in graph[node]:
            if target not in visited and index != excluded:
                heapq.heappush(queue, (cost + score[index], target, (*path, index)))
    return ()


def prepare(case, variant, deadline, backend):
    if variant != "N3":
        return None
    # Use fractional openings and reduced costs from the full LP.
    solver = backend(case.model, mip=False)
    try:
        result = solver.solve(max(0, min(.5, (deadline - time.monotonic()) * .3)))
        if result.x is None:
            return None
        reduced = solver.h.getSolution().col_dual
        return [(result.x[col], reduced[col]) for col in case.metadata["opening"]]
    finally:
        solver.close()


def neighborhoods(case, point, variant, rng, sweep, deadline, *, prepared=None):
    data = case.metadata
    arcs, opening, capacity, flow = (data[key] for key in ("arcs", "opening", "capacity", "flow"))
    costs = case.model.objective
    load = [sum(point[col] for col in row) for row in flow]
    graph = [[] for _ in range(data["nodes"])]
    for index, (tail, head) in enumerate(arcs):
        graph[tail].append((head, index))
    active = [i for i, col in enumerate(opening) if point[col] > .5]
    rank = sorted(active, key=lambda i: (-costs[opening[i]] / max(1, load[i]), i))
    if variant == "N2":
        rank = sorted(active, key=lambda i: (-load[i] / capacity[i], -costs[opening[i]], i))
    for anchor in rank[:8]:
        if time.monotonic() >= deadline:
            return
        source, sink = arcs[anchor]
        affected = [k for k, col in enumerate(flow[anchor]) if point[col] > 1e-6]
        score = [(1 if point[col] > .5 else 1 + costs[col] / 30)
                 + (sum(costs[flow[i][k]] for k in affected) / max(1, len(affected)))
                 for i, col in enumerate(opening)]
        members = {anchor, *_path(graph, source, sink, score, anchor)}
        if variant == "N2":
            # A reachable residual region identifies cut substitutes.
            region, todo = {source}, [source]
            while todo:
                tail = todo.pop()
                for head, i in graph[tail]:
                    if i != anchor and head not in region and head != sink and point[opening[i]] > .5 and capacity[i] - load[i] > 1e-6:
                        region.add(head)
                        todo.append(head)
            crossing = (i for i, (tail, head) in enumerate(arcs) if tail in region and head not in region)
            members.update(sorted(crossing, key=lambda i: (score[i], i))[:6])
        if variant in ("N3", "N3_COST"):
            order = sorted(range(len(arcs)), key=lambda i: (
                (-prepared[i][0], max(0, prepared[i][1]), score[i], i)
                if prepared is not None else (score[i], i)))
            members.update([i for i in order if i not in members][:min(16, 4 * (sweep + 1))])
        if variant == "N1_RANDOM":
            members = {anchor, *rng.sample([i for i in range(len(arcs)) if i != anchor], len(members) - 1)}
        yield variant, {opening[i] for i in members}
