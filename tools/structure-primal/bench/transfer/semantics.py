"""Model-independent route and production-calendar checks for the trial parent."""

from collections import defaultdict
import math


def require(condition, detail):
    if not condition:
        raise ValueError(detail)


def binary(value, tolerance):
    require(math.isfinite(value), "nonfinite binary decision")
    if abs(value) <= tolerance:
        return False
    require(abs(value - 1) <= tolerance, "nonintegral binary decision")
    return True


def check_routes(spec, routes):
    require(len(routes) == spec["vehicles"] and all(routes), "wrong number of nonempty tours")
    expected = set(spec["nodes"]) - {0}
    seen = set()
    for route in routes:
        load = 0
        for node in route:
            require(node in expected and node not in seen, "missing or repeated routing customer")
            seen.add(node)
            load += spec["demands"][node]
        require(load <= spec["capacity"], "vehicle capacity exceeded")
    require(seen == expected, "one or more routing customers were omitted")


def decode_routes(spec, point, tolerance=1e-6):
    require(len(point) == spec["point_length"], "wrong routing vector length")
    forward = defaultdict(list)
    backward = defaultdict(list)
    for tail, head, col in spec["arc_columns"]:
        if binary(point[col], tolerance):
            forward[tail].append(head)
            backward[head].append(tail)
    for node in spec["nodes"]:
        expected = 1 if node else spec["vehicles"]
        require(
            len(forward[node]) == len(backward[node]) == expected,
            f"incorrect selected degree at node {node}",
        )

    routes = []
    visited = set()
    for first in forward[0]:
        route = []
        current = first
        while current:
            require(current not in visited, "cycle or repeated customer in selected tours")
            route.append(current)
            visited.add(current)
            current = forward[current][0]
        routes.append(route)
    check_routes(spec, routes)
    return routes


def complete_route_point(spec, routes):
    """Expand customer tours into the original sparse-model column order."""
    check_routes(spec, routes)
    point = [0.0] * spec["point_length"]
    arcs = {(i, j): col for i, j, col in spec["arc_columns"]}
    load = dict(spec.get("load_columns", ()))
    flow = {(i, j): col for i, j, col in spec.get("flow_columns", ())}
    demands = spec["demands"]
    for route in routes:
        total = sum(demands[customer] for customer in route)
        served = 0
        for tail, head in zip([0, *route], [*route, 0]):
            point[arcs[tail, head]] = 1.0
            if (tail, head) in flow:
                point[flow[tail, head]] = float(total - served)
            served += demands[head]
            if head in load:
                point[load[head]] = float(served)
    return point


def _check_schedule(spec, point, tolerance):
    jobs = len(spec["windows"])
    require(len(point) == spec["point_length"], "wrong schedule vector length")
    slots = [None] * jobs
    if spec["kind"] == "time-indexed-schedule":
        for task, machine, start, duration, column in spec["placements"]:
            if binary(point[column], tolerance):
                require(slots[task] is None, f"task {task} selected twice")
                slots[task] = (machine, start, start + duration)
    else:
        for task, (machine, duration, column) in enumerate(zip(
            spec["job_machine"], spec["durations"], spec["start_columns"],
        )):
            start = point[column]
            require(math.isfinite(start), f"nonfinite start for task {task}")
            slots[task] = (machine, start, start + duration)

    machine_slots = [[] for _ in range(spec["machines"])]
    for task, placement in enumerate(slots):
        require(placement is not None, f"task {task} has no placement")
        machine, start, finish = placement
        earliest, latest = spec["windows"][task]
        require(start >= earliest - tolerance, f"task {task} precedes its release")
        require(finish <= latest + tolerance, f"task {task} exceeds its window")
        machine_slots[machine].append((start, finish, spec["classes"][task], task))

    for first, second in spec["precedence"]:
        require(slots[first][2] <= slots[second][1] + tolerance, "task precedence violation")

    forbidden = {tuple(pair) for pair in spec.get("forbidden_adjacent", ())}
    separation = spec.get("separation")
    for placements in machine_slots:
        placements.sort()
        for first, second in zip(placements, placements[1:]):
            _, end, before, _ = first
            start, _, after, _ = second
            require(end <= start + tolerance, "overlapping machine operations")
            require(
                (before, after) not in forbidden or end < start - tolerance,
                "forbidden adjacent machine transition",
            )
        if separation is not None:
            for index, (_, end, before, _) in enumerate(placements):
                for start, _, after, _ in placements[index + 1:]:
                    require(
                        end + separation[before][after] <= start + tolerance,
                        "machine class separation violation",
                    )


def check_semantic(spec, point, tolerance=1e-6):
    """Raise ValueError when a complete vector fails its domain check."""
    if spec["kind"] == "routing":
        decode_routes(spec, point, tolerance)
    elif spec["kind"] in {"time-indexed-schedule", "disjunctive-schedule"}:
        _check_schedule(spec, point, tolerance)
    else:
        raise ValueError(f"unknown semantic checker {spec['kind']!r}")


def remap_semantic(spec, new_index):
    """Translate a generated sidecar after anonymizing the matrix order."""
    spec["point_length"] = len(new_index)
    for name in ("placements", "arc_columns", "load_columns", "flow_columns"):
        if name in spec:
            spec[name] = [[*entry[:-1], new_index[entry[-1]]] for entry in spec[name]]
    if "start_columns" in spec:
        spec["start_columns"] = [new_index[col] for col in spec["start_columns"]]
    return spec
