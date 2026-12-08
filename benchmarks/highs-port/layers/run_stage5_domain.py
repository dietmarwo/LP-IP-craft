#!/usr/bin/env python3
"""Compare standalone HiGHS and Rust model-row bound candidates."""

import argparse
from hashlib import sha256
from itertools import product, zip_longest
import json
import math
from pathlib import Path
import random
from struct import pack
import subprocess
import sys


def cases():
    inf = math.inf
    # Both rows and variables exercise negative coefficients and one-sided boxes.
    yield [(0, 4, True), (0, 4, True)], [(0, -2), (1, 3)], 2, 3
    yield [(0, 10, False), (2, inf, False)], [(0, 1), (1, 2)], -inf, 10.999999999
    yield [(-inf, 5, False), (0, 7, True)], [(0, 1), (1, 2)], -4, 14
    yield [(-inf, inf, False), (-inf, inf, False)], [(0, 1), (1, -1)], 1, 4
    for rhs in (math.nextafter(7, 0), 7, math.nextafter(7, inf), 7 - 1e-6, 7 + 1e-6):
        yield [(0, 10, True)], [(0, 1)], rhs, rhs
        yield [(0, 10, False)], [(0, 1)], rhs, rhs
    rng = random.Random(137)
    for _ in range(1024):
        columns = []
        coefficients = []
        for j in range(rng.randrange(1, 12)):
            lo = rng.choice((-inf, -10, -5, -2, 0, 0, 1, 3))
            hi = rng.choice((4, 4, 5, 15, 20, inf))
            columns.append((lo, hi, bool(rng.getrandbits(1))))
            coefficients.append((j, rng.choice((-25.1, -8, -3.2, -.2, .3, 1, 2.3, 17))))
        lower = rng.choice((-inf, -17.3, -2, 0, .3, 8))
        upper = rng.choice((9, 11.7, 16, 48.1, inf))
        yield columns, coefficients, lower, upper


def networks():
    inf = math.inf
    yield (
        [(0, 8, True), (0, 8, True), (0, 8, True), (0, 8, True)],
        [(-inf, 10, [(0, 1), (1, 1)]), (0, 0, [(1, 1), (2, -1)]),
         (0, inf, [(2, 1), (3, -1)])],
        [(0, False, 5), (0, False, 7), (0, False, 7), (3, False, 4)],
    )
    yield (
        [(0, 10, False), (0, 10, False), (-inf, inf, False)],
        [(0, inf, [(0, 1), (1, -1)]), (-inf, 17, [(0, 2), (1, 2)]),
         (1, 1, [(1, -1), (2, 0.5)])],
        [(0, True, 3), (1, False, 1)],
    )
    yield ([(0, 1, True)], [], [(0, True, 0), (0, False, 1)])
    rng = random.Random(137)
    for _ in range(64):
        n = rng.randrange(3, 9)
        boxes = [(0, 10, bool(rng.getrandbits(1))) for _ in range(n)]
        point = [rng.randrange(0, 11) for _ in boxes]
        rows = []
        for _ in range(rng.randrange(2, 12)):
            terms = [(j, rng.choice((-5, -1.2, -.5, 1, 2.3, 5)))
                     for j in sorted(rng.sample(range(n), rng.randrange(1, n + 1)))]
            center = sum(point[j] * value for j, value in terms)
            width = rng.choice((1, 3, 8, inf))
            rows.append((center - width, center + width, terms))
        branches = [(rng.randrange(n), bool(rng.getrandbits(1)), rng.randrange(0, 11))
                    for _ in range(5)]
        yield boxes, rows, branches


def network_tape(panel):
    tape = bytearray(pack("<ddI", 1e-6, 1e-9, len(panel)))
    for columns, rows, branches, *optional in panel:
        conflicts = optional[0] if optional else []
        tape.extend(pack("<IIII", len(columns), len(rows), len(branches), len(conflicts)))
        for lo, hi, integral in columns:
            tape.extend(pack("<ddB", lo, hi, integral))
        for lower, upper, terms in rows:
            tape.extend(pack("<ddI", lower, upper, len(terms)))
            for col, value in terms:
                tape.extend(pack("<Id", col, value))
        for entries in conflicts:
            tape.extend(pack("<I", len(entries)))
            for col, upper, value in entries:
                tape.extend(pack("<IBd", col, upper, value))
        for col, upper, value in branches:
            tape.extend(pack("<IBd", col, upper, value))
    return tape


def conflict_networks():
    binary = [(0, 1, True)] * 5
    a, b, c, d, e = [(j, False, 1) for j in range(5)]
    not_d = (3, True, 0)
    not_e = (4, True, 0)
    yield binary, [], [a, b, c], [[a, b, c]]
    yield binary, [], [a, b], [[a, b, c], [a, b, d]]
    yield binary, [], [a], [[a, d], [not_d, e], [not_e, b]]
    yield binary, [], [a, b, c], [[a, b, c, d], [b, c, e]]
    yield binary, [], [a], [[a, d], [not_d]]
    yield [(0, 5, False), (0, 1, True)], [], [(1, False, 1)], [
        [(1, False, 1), (0, False, 3.5)],
    ]


def scheduling_network(path):
    scripts = Path(__file__).resolve().parents[3] / "scripts"
    sys.path.insert(0, str(scripts))
    from mps_to_model import parse_mps, read_text

    model, _ = parse_mps(read_text(path))
    lower = [v if v is not None else -math.inf for v in model["variable_lower"]]
    upper = [v if v is not None else math.inf for v in model["variable_upper"]]
    columns = list(zip(lower, upper, [kind != "continuous" for kind in model["kinds"]]))
    csr = model["matrix"]
    lower = [v if v is not None else -math.inf for v in model["row_lower"]]
    upper = [v if v is not None else math.inf for v in model["row_upper"]]
    indices = csr["indices"]
    values = csr["values"]
    ranges = list(zip(csr["indptr"], csr["indptr"][1:]))
    rows = [(lo, hi, list(zip(indices[a:b], values[a:b])))
            for lo, hi, (a, b) in zip(lower, upper, ranges)]
    binary = {j for j, box in enumerate(columns) if box == (0, 1, True)}
    count = [0] * len(columns)
    for j in indices:
        count[j] += 1
    choices = sorted(binary, key=lambda j: (-count[j], j))[:8]
    branches = [(j, i % 3 != 1, float(i % 3 == 1)) for i, j in enumerate(choices)]
    return columns, rows, branches


def cut_panels():
    columns = [(0, 1, True)] * 9
    yield columns, 3, 10, [
        ("I", 1., [(2, 1.), (0, 1.), (1, 1.)]),
        ("I", 2., [(1, 2.), (2, 2.), (0, 2.)]),
        ("S", [.5] * 9),
        ("R", 0),
        ("S", [.5] * 9),
        ("R", 0),
        ("A",), ("A",), ("A",),
        ("I", 1., [(0, 1.), (1, 1.)]),
        ("S", [.6] * 9),
    ]
    for limit in (2, 8, 100):
        panel = []
        for first in (0, 3, 6):
            panel.extend([
                ("I", 1., [(first + 2, 1.), (first, 1.), (first + 1, 1.)]),
                ("I", 1., [(first, 1.), (first + 2, 1.)]),
                ("I", 2., [(first, 2.), (first + 1, 2.), (first + 2, 2.)]),
                ("I", -1., [(first, -1.), (first + 1, -1.), (first + 2, -1.)]),
            ])
        panel.extend([("S", [.5] * 9), ("S", [0.] * 9)] + [("A",)] * 8)
        panel.extend([
            ("I", 1., [(3, 1.), (4, 1.)]),
            ("I", 1., [(1, 1.), (2, 1.)]),
            ("S", [.6] * 9),
        ])
        yield columns, 8, limit, panel


def cut_tape(panel):
    tape = bytearray(pack("<ddI", 1e-6, 1e-9, len(panel)))
    # Exhaust the common integer feasible set of three exactly-one groups.
    feasible = [set(assignment) for assignment in product(range(3), range(3, 6), range(6, 9))]
    for columns, age, soft, operations in panel:
        tape.extend(pack("<IIII", len(columns), age, soft, len(operations)))
        for lo, hi, integral in columns:
            tape.extend(pack("<ddB", lo, hi, integral))
        for kind, *args in operations:
            tape.extend(kind.encode())
            if kind == "I":
                rhs, entries = args
                assert all(sum(value for j, value in entries if j in point) <= rhs
                           for point in feasible)
                tape.extend(pack("<Id", len(entries), rhs))
                for col, value in entries:
                    tape.extend(pack("<Id", col, value))
            elif kind == "S":
                for value in args[0]:
                    tape.extend(pack("<d", value))
            elif kind == "R":
                tape.extend(pack("<I", args[0]))
    return tape


def redcost_tape():
    rng = random.Random(481)
    panel = [
        ([(0, 1, True), (-4, 4, True), (0, 1, True), (0, 8, False)],
         [1., 2., -3., 7.], 0., 0.5),
        ([(0, 1, True), (0, 10, True), (-math.inf, 10, True), (2, math.inf, True)],
         [2., 3., -1., 5.], -10., -7.),
    ]
    for _ in range(96):
        cols = []
        costs = []
        for _ in range(rng.randrange(2, 14)):
            box = rng.choice(((0, 1), (0, 1), (-1, 2), (0, 5), (4, 4), (-3, 20)))
            cols.append((*box, bool(rng.getrandbits(1))))
            costs.append(rng.choice((-15.3, -3., -1e-6, 0., 1e-6, .3, 2.2, 21.)))
        value = rng.randrange(-30, 30)
        gap = rng.choice((0., 0.3, 1., 2., 3., 9.1, 100.))
        panel.append((cols, costs, value, value + gap))
    tape = bytearray(pack("<ddI", 1e-6, 1e-9, len(panel)))
    for cols, costs, objective, cutoff in panel:
        tape.extend(pack("<Idd", len(cols), objective, cutoff))
        for lo, hi, integral in cols:
            tape.extend(pack("<ddB", lo, hi, integral))
        for cost in costs:
            tape.extend(pack("<d", cost))
    return tape


def compare(args, name, tape, flags):
    (args.out / f"{name}-input.bin").write_bytes(tape)
    traces = []
    for engine, executable in [("reference", args.oracle), ("rust", args.rust)]:
        trace = subprocess.check_output([executable, *flags], input=tape, timeout=30)
        (args.out / f"{name}-{engine}.trace").write_bytes(trace)
        traces.append(trace.decode().splitlines())
    for number, (reference, rust) in enumerate(zip_longest(*traces)):
        if reference != rust:
            raise AssertionError(f"{name} line {number}: HiGHS {reference!r}, Rust {rust!r}")
    return traces[0]


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    for arg in ("oracle", "rust", "out"):
        parser.add_argument("--" + arg, type=lambda arg: Path(arg).resolve(), required=True)
    parser.add_argument("--mip", type=lambda arg: Path(arg).resolve())
    args = parser.parse_args()
    args.out.mkdir(parents=True)
    panel = list(cases())
    tape = bytearray(pack("<ddI", 1e-6, 1e-9, len(panel)))
    for columns, coefficients, lower, upper in panel:
        tape.extend(pack("<IIdd", len(columns), len(coefficients), lower, upper))
        for lo, hi, integral in columns:
            tape.extend(pack("<ddB", lo, hi, integral))
        for col, value in coefficients:
            tape.extend(pack("<Id", col, value))
    isolated = compare(args, "row", tape, [])
    panel2 = list(networks())
    models = compare(args, "network", network_tape(panel2), ["--network"])
    conflicts = list(conflict_networks())
    conflicts_trace = compare(args, "conflicts", network_tape(conflicts), ["--network"])
    panel3 = list(cut_panels())
    pool = compare(args, "cuts", cut_tape(panel3), ["--cuts"])
    rc = compare(args, "redcost", redcost_tape(), ["--redcost"])
    compose_panel = ([1., 1., 1.], [2., 2., 3.], [1., 1., 1., 1., 1., 1.])
    compose_tape = bytearray(pack("<ddI", 1e-6, 1e-9, len(compose_panel)))
    for costs in compose_panel:
        compose_tape.extend(pack("<I", len(costs) // 3))
        for cost in costs:
            compose_tape.extend(pack("<d", cost))
    composed = compare(args, "compose", compose_tape, ["--compose"])
    record = {
        "bound_boxes": len(panel),
        "finite_row_sides": len(isolated),
        "ordered_bound_candidates": sum(int(line.split()[4]) for line in isolated),
        "input_sha256": sha256(tape).hexdigest(),
        "trace_sha256": sha256((args.out / "row-rust.trace").read_bytes()).hexdigest(),
        "models": len(panel2),
        "model_domain_records": len(models) - len(panel2),
        "model_infeasible": sum(" infeasible 1 " in line for line in models),
        "model_trace_sha256": sha256((args.out / "network-rust.trace").read_bytes()).hexdigest(),
        "conflict_scenarios": len(conflicts),
        "conflict_domain_records": len(conflicts_trace) - len(conflicts),
        "conflict_trace_sha256": sha256((args.out / "conflicts-rust.trace").read_bytes()).hexdigest(),
        "cut_pool_scenarios": len(panel3),
        "cut_pool_operations": len(pool),
        "cut_pool_trace_sha256": sha256((args.out / "cuts-rust.trace").read_bytes()).hexdigest(),
        "reduced_cost_responses": len(rc),
        "reduced_cost_changes": sum((len(line.split()) - 3) // 3 for line in rc),
        "reduced_cost_trace_sha256": sha256((args.out / "redcost-rust.trace").read_bytes()).hexdigest(),
        "clique_reoptimizations": len(compose_panel),
        "clique_rows": sum(line.startswith("row ") for line in composed),
        "clique_trace_sha256": sha256((args.out / "compose-rust.trace").read_bytes()).hexdigest(),
    }
    if args.mip:
        model = scheduling_network(args.mip)
        scheduled = compare(args, "scheduling", network_tape([model]), ["--network"])
        record["scheduling_domain"] = {
            "model_sha256": sha256(args.mip.read_bytes()).hexdigest(),
            "columns": len(model[0]),
            "rows": len(model[1]),
            "planned_branch_changes": len(model[2]),
            "domain_records": len(scheduled) - 1,
            "trace_sha256": sha256((args.out / "scheduling-rust.trace").read_bytes()).hexdigest(),
        }
    (args.out / "summary.json").write_text(json.dumps(record, indent=2) + "\n")
    print(record)


if __name__ == "__main__":
    main()
