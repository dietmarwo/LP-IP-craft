"""WP6D: repeated LP solves, native sessions against persistent highspy.

    python benchmarks/decomposition/bench.py run --output /tmp/decomposition.jsonl
    python benchmarks/decomposition/bench.py summarize /tmp/decomposition.jsonl

Three workloads, two sizes each, generated from fixed seeds:

- ``sweep``: a scenario sweep. One retained recourse LP per scenario,
  re-solved at five first-stage points (row-bound edits), through
  :class:`lp_ip_craft.decomposition.ScenarioRecourse`.
- ``benders``: the L-shaped method of :func:`lp_ip_craft.decomposition.benders`,
  master and scenarios on the same backend, cuts appended as rows.
- ``follower``: 1,000 leader moves, each changing the upper bounds of five
  follower columns of one retained LP, then a re-solve.

Every (workload, size, arm, repeat) runs in a fresh child process pinned to
CPUs 0-1 with a 4 GB address-space cap, and the measured time is the child's
wall time including interpreter start and imports. The arms are ``native``
(LP-IP-craft sessions) and ``highspy`` (a persistent ``highspy.Highs`` with
presolve off). Arms run in rotated order; the median of three repeats is
reported.

Equal accuracy: within a workload and size, every arm's per-solve
objectives must agree with the native arm's to 1e-6 relative; the Benders
upper bound is a cold-checked value. Adoption rule of the WP2/4/6 plan: an
agent card recommends the native backend for a workload only if it is at
least 1.3x faster at equal accuracy on both sizes; otherwise it names
highspy with the same checked loop.
"""

from __future__ import annotations

import argparse
import json
import math
import os
import random
import resource
import statistics
import subprocess
import sys
import time
from pathlib import Path

HERE = Path(__file__).resolve()
SIZES = {
    "sweep": {"small": {"scenarios": 50, "rows": 100}, "large": {"scenarios": 300, "rows": 1000}},
    "benders": {"small": {"scenarios": 20, "rows": 40}, "large": {"scenarios": 100, "rows": 200}},
    "follower": {"small": {"rows": 100, "columns": 200}, "large": {"rows": 500, "columns": 1000}},
}
ARMS = ("native", "highspy")
REPEATS = 3
INF = math.inf


def two_stage(scenarios, rows, seed, *, first_cost=(0.5, 2.0), recourse_cost=(0.1, 1.0)):
    """Capacity x (first stage) and a covering recourse with expensive slack,
    so every scenario is feasible at every x."""
    import lp_ip_craft as lp
    from lp_ip_craft import decomposition as dec

    rng = random.Random(seed)
    n1 = max(4, rows // 10)
    n2 = rows + rows // 2
    first = lp.Model(sense="minimize", objective=[rng.uniform(*first_cost) for _ in range(n1)], lower=[0.0] * n1,
                     upper=[20.0] * n1, kinds=["continuous"] * n1, row_lower=[], row_upper=[], indptr=[0],
                     indices=[], values=[])
    indptr, indices, values = [0], [], []
    for r in range(rows):
        cols = sorted(rng.sample(range(n2 - rows), 3)) + [n2 - rows + r]
        indices += cols
        values += [rng.uniform(0.5, 2.0) for _ in range(3)] + [1.0]
        indptr.append(len(indices))
    costs = [rng.uniform(*recourse_cost) for _ in range(n2 - rows)] + [10.0] * rows
    recourse = lp.Model(sense="minimize", objective=costs, lower=[0.0] * n2, upper=[INF] * n2,
                        kinds=["continuous"] * n2, row_lower=[0.0] * rows, row_upper=[INF] * rows,
                        indptr=indptr, indices=indices, values=values)
    items = []
    for _ in range(scenarios):
        tptr, tidx, tval = [0], [], []
        for _ in range(rows):
            tidx.append(rng.randrange(n1))
            tval.append(rng.uniform(0.5, 1.5))
            tptr.append(len(tidx))
        items.append(dec.Scenario(1.0 / scenarios, technology=(tptr, tidx, tval),
                                  row_lower=[rng.uniform(1.0, 10.0) for _ in range(rows)], row_upper=[INF] * rows))
    return first, recourse, items, n1


def child_sweep(arm, size):
    from lp_ip_craft import decomposition as dec

    first, recourse, items, n1 = two_stage(size["scenarios"], size["rows"], seed=11)
    rng = random.Random(5)
    points = [[rng.uniform(0.0, 20.0) for _ in range(n1)] for _ in range(5)]
    model = dec.ScenarioRecourse(recourse, items, n1, backend=arm)
    values = []
    for x in points:
        out = model.evaluate(x)
        values += list(out.values)
    model.close()
    return {"values": values}


def child_benders(arm, size):
    from lp_ip_craft import decomposition as dec

    # Capacity is cheaper than recourse, so the master has to trade them off.
    first, recourse, items, n1 = two_stage(size["scenarios"], size["rows"], seed=23, first_cost=(0.05, 0.3),
                                           recourse_cost=(1.0, 4.0))
    model = dec.ScenarioRecourse(recourse, items, n1, backend=arm)
    result = dec.benders(first, model, theta_lower=0.0, backend=arm, deadline_seconds=600.0, max_iterations=200)
    model.close()
    return {"values": [result.upper_bound], "iterations": result.iterations, "stop": result.stop_reason,
            "cuts": result.optimality_cuts}


def child_follower(arm, size):
    import lp_ip_craft as lp
    from lp_ip_craft import decomposition as dec

    rng = random.Random(31)
    m, n = size["rows"], size["columns"]
    indptr, indices, values = [0], [], []
    for _ in range(m):
        cols = sorted(rng.sample(range(n), 8))
        indices += cols
        values += [rng.uniform(0.2, 2.0) for _ in cols]
        indptr.append(len(indices))
    upper = [rng.uniform(1.0, 5.0) for _ in range(n)]
    model = lp.Model(sense="maximize", objective=[rng.uniform(0.0, 3.0) for _ in range(n)], lower=[0.0] * n,
                     upper=upper, kinds=["continuous"] * n, row_lower=[-INF] * m,
                     row_upper=[rng.uniform(5.0, 20.0) for _ in range(m)], indptr=indptr, indices=indices,
                     values=values)
    moves = [[(j, rng.uniform(0.0, 5.0)) for j in rng.sample(range(n), 5)] for _ in range(1000)]
    out = []
    if arm == "native":
        with lp.LpSession(model) as session:
            for move in moves:
                session.apply([lp.VariableBounds(j, 0.0, u) for j, u in move], session.revision)
                result = session.solve().result
                out.append(result.evaluation.objective if result.status == "optimal" else None)
    else:
        backend = dec.HighsBackend(model)
        import numpy as np

        for move in moves:
            cols = np.array([j for j, _ in move], dtype=np.int32)
            backend.h.changeColsBounds(len(move), cols, np.zeros(len(move)), np.array([u for _, u in move]))
            solution = backend.solve()
            out.append(solution.objective if solution.status == "optimal" else None)
        backend.close()
    return {"values": out}


CHILDREN = {"sweep": child_sweep, "benders": child_benders, "follower": child_follower}


def child(args):
    started = time.perf_counter()
    payload = CHILDREN[args.workload](args.arm, SIZES[args.workload][args.size])
    payload["inner_seconds"] = time.perf_counter() - started
    print(json.dumps(payload))


def limit_memory():
    cap = 4 * 1024**3
    resource.setrlimit(resource.RLIMIT_AS, (cap, cap))


def launch(workload, size, arm):
    command = ["taskset", "-c", "0,1", sys.executable, str(HERE), "child", "--workload", workload,
               "--size", size, "--arm", arm]
    began = time.perf_counter()
    done = subprocess.run(command, capture_output=True, text=True, preexec_fn=limit_memory, timeout=3600,
                          env={**os.environ, "OMP_NUM_THREADS": "2"})
    wall = time.perf_counter() - began
    if done.returncode != 0:
        return {"error": done.stderr[-2000:], "wall_seconds": wall}
    payload = json.loads(done.stdout.strip().splitlines()[-1])
    payload["wall_seconds"] = wall
    return payload


def run(args):
    import highspy

    import lp_ip_craft as lp

    with args.output.open("x") as handle:
        handle.write(json.dumps({"kind": "header", "lp_ip_craft": lp.__version__,
                                 "highspy": getattr(highspy, "__version__", None) or _highspy_version(),
                                 "python": sys.version.split()[0], "cpus": os.cpu_count()}) + "\n")
        for workload, sizes in SIZES.items():
            for size in sizes:
                for repeat in range(REPEATS):
                    order = ARMS[repeat % 2:] + ARMS[:repeat % 2]
                    for arm in order:
                        record = launch(workload, size, arm)
                        record.update(kind="run", workload=workload, size=size, arm=arm, repeat=repeat)
                        handle.write(json.dumps(record) + "\n")
                        handle.flush()
                        print(workload, size, arm, repeat, round(record["wall_seconds"], 3), file=sys.stderr)


def _highspy_version():
    from importlib.metadata import version

    return version("highspy")


def agree(a, b):
    if len(a) != len(b):
        return False
    for x, y in zip(a, b):
        if x is None or y is None:
            if x is not y:
                return False
        elif abs(x - y) > 1e-6 * max(1.0, abs(x), abs(y)):
            return False
    return True


def summarize(path):
    rows = [json.loads(line) for line in Path(path).read_text().splitlines()]
    header = rows[0]
    runs = [r for r in rows if r.get("kind") == "run"]
    table = []
    for workload, sizes in SIZES.items():
        for size in sizes:
            cell = {"workload": workload, "size": size}
            reference = next((r["values"] for r in runs if r["workload"] == workload and r["size"] == size
                              and r["arm"] == "native" and "values" in r), None)
            for arm in ARMS:
                mine = [r for r in runs if r["workload"] == workload and r["size"] == size and r["arm"] == arm]
                ok = [r for r in mine if "values" in r]
                cell[f"{arm}_seconds"] = statistics.median(r["wall_seconds"] for r in ok) if ok else None
                cell[f"{arm}_inner_seconds"] = statistics.median(r["inner_seconds"] for r in ok) if ok else None
                cell[f"{arm}_agrees"] = bool(ok) and reference is not None and all(
                    agree(reference, r["values"]) for r in ok)
                if workload == "benders" and ok:
                    cell[f"{arm}_iterations"] = ok[0]["iterations"]
            if cell["native_seconds"] and cell["highspy_seconds"]:
                cell["speedup_native"] = cell["highspy_seconds"] / cell["native_seconds"]
            table.append(cell)
    verdict = {}
    for workload in SIZES:
        cells = [c for c in table if c["workload"] == workload]
        verdict[workload] = "native" if all(
            c.get("speedup_native", 0) >= 1.3 and c["native_agrees"] and c["highspy_agrees"] for c in cells
        ) else "highspy"
    return header, table, verdict


def main():
    parser = argparse.ArgumentParser()
    sub = parser.add_subparsers(dest="command", required=True)
    go = sub.add_parser("run")
    go.add_argument("--output", type=Path, required=True)
    one = sub.add_parser("child")
    one.add_argument("--workload", choices=SIZES, required=True)
    one.add_argument("--size", choices=("small", "large"), required=True)
    one.add_argument("--arm", choices=ARMS, required=True)
    show = sub.add_parser("summarize")
    show.add_argument("path", type=Path)
    args = parser.parse_args()
    if args.command == "run":
        run(args)
    elif args.command == "child":
        child(args)
    else:
        header, table, verdict = summarize(args.path)
        print(json.dumps(header))
        for cell in table:
            print(json.dumps(cell))
        print(json.dumps({"adoption": verdict}))


if __name__ == "__main__":
    main()
