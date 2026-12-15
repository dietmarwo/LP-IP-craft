"""Synthetic check of the selection and assignment kernels against CP-SAT and highspy.

    python benchmarks/frontieror_kernels/compare.py run --budget 10 --output /tmp/kernels.jsonl
    python benchmarks/frontieror_kernels/compare.py summarize /tmp/kernels.jsonl

Five generated problem classes shaped like FrontierOR tasks (see
docs/frontieror/wp2-wp4-task-notes.md): knapsack with conflicts
(bettinelli2017), maximum clique (furini2019), bin packing with conflicts
(sadykov2013), p-median (garcia2011) and the quadratic knapsack (WP4). The
controls solve one integer model per instance: CP-SAT with 2 workers and
highspy's MIP solver. Every arm's answer goes through the same independent
checker; an invalid answer scores 0. Each (instance, arm) runs in a fresh
child process pinned to CPUs 0-1 with a 4 GB address-space cap; the wall time
includes interpreter start, model building and the check.

This is a sanity check of the kernels on synthetic data. It is not adoption
evidence: the WP2/4/6 plan adopts a kernel into an agent card only on
benchmark tasks with competition scoring.
"""

from __future__ import annotations

import argparse
import json
import math
import random
import resource
import statistics
import subprocess
import sys
import time
from pathlib import Path

HERE = Path(__file__).resolve()
PROBLEMS = ("kp_conflict", "clique", "bpp_conflict", "pmedian", "qkp")
ARMS = ("kernel", "cpsat", "highs")
SEEDS = (1, 2)


# ---------------------------------------------------------------- instances


def instance(problem, seed):
    rng = random.Random(1000 * PROBLEMS.index(problem) + seed)
    if problem == "kp_conflict":
        n = 500
        w = [rng.randint(10, 100) for _ in range(n)]
        p = [max(1, wi + rng.randint(-10, 10)) for wi in w]
        edges = sorted({tuple(sorted(rng.sample(range(n), 2))) for _ in range(int(0.02 * n * (n - 1) / 2))})
        return {"n": n, "w": w, "p": p, "capacity": sum(w) // 10, "edges": edges, "sense": "maximize"}
    if problem == "clique":
        n = 200
        edges = [(i, j) for i in range(n) for j in range(i + 1, n) if rng.random() < 0.6]
        return {"n": n, "edges": edges, "sense": "maximize"}
    if problem == "bpp_conflict":
        n = 120
        w = [rng.randint(20, 100) for _ in range(n)]
        edges = sorted({(i, j) for i in range(n) for j in range(i + 1, n) if rng.random() < 0.05})
        return {"n": n, "w": w, "capacity": 150, "edges": edges, "sense": "minimize"}
    if problem == "pmedian":
        n, p = 200, 10
        pts = [(rng.uniform(0, 100), rng.uniform(0, 100)) for _ in range(n)]
        cost = [[round(math.dist(a, b)) for b in pts] for a in pts]
        return {"n": n, "p": p, "cost": cost, "sense": "minimize"}
    if problem == "qkp":
        n = 200
        w = [rng.randint(1, 50) for _ in range(n)]
        lin = [rng.randint(0, 100) for _ in range(n)]
        pairs = [(i, j, rng.randint(1, 100)) for i in range(n) for j in range(i + 1, n) if rng.random() < 0.25]
        return {"n": n, "w": w, "p": lin, "pairs": pairs, "capacity": rng.randint(50, sum(w) // 2),
                "sense": "maximize"}
    raise ValueError(problem)


def first_fit_bins(inst):
    """A conflict-aware first-fit bin count, the bin budget of the MIP controls."""
    bins = []
    conflicts = {frozenset(e) for e in inst["edges"]}
    for i in sorted(range(inst["n"]), key=lambda i: -inst["w"][i]):
        for b in bins:
            if b["load"] + inst["w"][i] <= inst["capacity"] and all(frozenset((i, j)) not in conflicts
                                                                       for j in b["items"]):
                b["items"].append(i)
                b["load"] += inst["w"][i]
                break
        else:
            bins.append({"items": [i], "load": inst["w"][i]})
    return len(bins)


# ---------------------------------------------------------------- checker


def check(problem, inst, answer):
    """Recompute the objective; ``None`` for an invalid answer."""
    if answer is None:
        return None
    n = inst["n"]
    if problem in ("kp_conflict", "qkp", "clique"):
        chosen = sorted(set(answer))
        if len(chosen) != len(answer) or any(not 0 <= i < n for i in chosen):
            return None
        member = set(chosen)
        if problem == "clique":
            adjacent = {frozenset(e) for e in inst["edges"]}
            if any(frozenset((a, b)) not in adjacent for k, a in enumerate(chosen) for b in chosen[k + 1:]):
                return None
            return len(chosen)
        if sum(inst["w"][i] for i in chosen) > inst["capacity"]:
            return None
        if problem == "kp_conflict":
            if any(a in member and b in member for a, b in inst["edges"]):
                return None
            return sum(inst["p"][i] for i in chosen)
        return sum(inst["p"][i] for i in chosen) + sum(q for i, j, q in inst["pairs"] if i in member and j in member)
    if problem == "bpp_conflict":
        if len(answer) != n or any(b is None for b in answer):
            return None
        load = {}
        for i, b in enumerate(answer):
            load[b] = load.get(b, 0) + inst["w"][i]
        if any(v > inst["capacity"] for v in load.values()):
            return None
        if any(answer[a] == answer[b] for a, b in inst["edges"]):
            return None
        return len(load)
    if problem == "pmedian":
        open_set = set(answer)
        if len(open_set) != inst["p"] or any(not 0 <= j < n for j in open_set):
            return None
        return sum(min(inst["cost"][i][j] for j in open_set) for i in range(n))
    raise ValueError(problem)


# ---------------------------------------------------------------- kernel arm


def solve_kernel(problem, inst, budget, seed):
    import lp_ip_craft as lp

    limits_s = lp.SelectionLimits(time_limit_seconds=budget)
    limits_a = lp.AssignmentLimits(time_limit_seconds=budget)
    n = inst["n"]
    if problem == "kp_conflict":
        model = lp.SelectionModel(inst["p"], sense="maximize", rows=[lp.Row(range(n), inst["w"], upper=inst["capacity"])],
                                  conflicts=inst["edges"])
        result = lp.solve_selection(model, seed=seed, limits=limits_s)
        return list(result.selected_ids), result.stop_reason == "proved"
    if problem == "clique":
        model = lp.SelectionModel([1] * n, sense="maximize", clique_edges=inst["edges"])
        result = lp.solve_selection(model, seed=seed, limits=limits_s)
        return list(result.selected_ids), result.stop_reason == "proved"
    if problem == "qkp":
        model = lp.SelectionModel(inst["p"], sense="maximize", rows=[lp.Row(range(n), inst["w"], upper=inst["capacity"])],
                                  quadratic=inst["pairs"])
        result = lp.solve_selection(model, seed=seed, limits=limits_s)
        return list(result.selected_ids), result.stop_reason == "proved"
    if problem == "bpp_conflict":
        model = lp.AssignmentModel(n, n, weights=[[w] for w in inst["w"]], capacities=[[inst["capacity"]]] * n,
                                   open_costs=[1] * n, conflicts=inst["edges"])
        result = lp.solve_assignment(model, seed=seed, limits=limits_a)
        return (None if result.assignment is None else list(result.assignment)), result.stop_reason == "proved"
    if problem == "pmedian":
        model = lp.AssignmentModel(n, n, costs=inst["cost"], open_bins=(inst["p"], inst["p"]))
        result = lp.solve_assignment(model, seed=seed, limits=limits_a)
        if result.assignment is None:
            return None, False
        return sorted(set(result.assignment)), result.stop_reason == "proved"
    raise ValueError(problem)


# ---------------------------------------------------------------- shared MIP


def mip(problem, inst):
    """(sense, columns [(cost, lb, ub)], rows [(lo, up, idx, val)], decode)."""
    n = inst["n"]
    cols, rows = [], []
    if problem in ("kp_conflict", "clique", "qkp"):
        if problem == "clique":
            cols = [(1, 0, 1)] * n
            adjacent = {frozenset(e) for e in inst["edges"]}
            rows = [(-math.inf, 1, [i, j], [1, 1]) for i in range(n) for j in range(i + 1, n)
                    if frozenset((i, j)) not in adjacent]
        else:
            cols = [(p, 0, 1) for p in inst["p"]]
            rows = [(-math.inf, inst["capacity"], list(range(n)), list(inst["w"]))]
            if problem == "kp_conflict":
                rows += [(-math.inf, 1, [i, j], [1, 1]) for i, j in inst["edges"]]
            else:
                for i, j, q in inst["pairs"]:
                    z = len(cols)
                    cols.append((q, 0, 1))
                    rows.append((-math.inf, 0, [z, i], [1, -1]))
                    rows.append((-math.inf, 0, [z, j], [1, -1]))
        return "maximize", cols, rows, lambda x: [i for i in range(n) if x[i] > 0.5]
    if problem == "bpp_conflict":
        m = first_fit_bins(inst)
        cols = [(1, 0, 1)] * m + [(0, 0, 1)] * (n * m)
        x = lambda i, b: m + i * m + b  # noqa: E731
        rows = [(1, 1, [x(i, b) for b in range(m)], [1] * m) for i in range(n)]
        rows += [(-math.inf, 0, [x(i, b) for i in range(n)] + [b], inst["w"] + [-inst["capacity"]]) for b in range(m)]
        rows += [(-math.inf, 1, [x(i, b), x(j, b)], [1, 1]) for i, j in inst["edges"] for b in range(m)]
        rows += [(0, math.inf, [b, b + 1], [1, -1]) for b in range(m - 1)]
        return "minimize", cols, rows, lambda v: [next((b for b in range(m) if v[x(i, b)] > 0.5), None)
                                                  for i in range(n)]
    if problem == "pmedian":
        cols = [(0, 0, 1)] * n + [(inst["cost"][i][j], 0, 1) for i in range(n) for j in range(n)]
        x = lambda i, j: n + i * n + j  # noqa: E731
        rows = [(inst["p"], inst["p"], list(range(n)), [1] * n)]
        rows += [(1, 1, [x(i, j) for j in range(n)], [1] * n) for i in range(n)]
        rows += [(-math.inf, 0, [x(i, j), j], [1, -1]) for i in range(n) for j in range(n)]
        return "minimize", cols, rows, lambda v: [j for j in range(n) if v[j] > 0.5]
    raise ValueError(problem)


def solve_cpsat(problem, inst, budget, seed):
    from ortools.sat.python import cp_model

    sense, cols, rows, decode = mip(problem, inst)
    model = cp_model.CpModel()
    v = [model.NewIntVar(lb, ub, f"v{k}") for k, (_, lb, ub) in enumerate(cols)]
    for lo, up, idx, val in rows:
        expr = sum(int(a) * v[k] for k, a in zip(idx, val))
        if lo == up:
            model.Add(expr == int(lo))
        else:
            if lo != -math.inf:
                model.Add(expr >= int(lo))
            if up != math.inf:
                model.Add(expr <= int(up))
    objective = sum(int(c) * v[k] for k, (c, _, _) in enumerate(cols) if c)
    model.Maximize(objective) if sense == "maximize" else model.Minimize(objective)
    solver = cp_model.CpSolver()
    solver.parameters.max_time_in_seconds = budget
    solver.parameters.num_workers = 2
    solver.parameters.random_seed = seed
    status = solver.Solve(model)
    if status not in (cp_model.OPTIMAL, cp_model.FEASIBLE):
        return None, False
    return decode([solver.Value(x) for x in v]), status == cp_model.OPTIMAL


def solve_highs(problem, inst, budget, seed):
    import highspy
    import numpy as np

    sense, cols, rows, decode = mip(problem, inst)
    inf = highspy.kHighsInf
    h = highspy.Highs()
    h.setOptionValue("output_flag", False)
    h.setOptionValue("time_limit", float(budget))
    h.setOptionValue("random_seed", seed)
    h.setOptionValue("threads", 2)
    lp = highspy.HighsLp()
    lp.num_col_, lp.num_row_ = len(cols), len(rows)
    lp.col_cost_ = np.array([c for c, _, _ in cols], dtype=float)
    lp.col_lower_ = np.array([lb for _, lb, _ in cols], dtype=float)
    lp.col_upper_ = np.array([ub for _, _, ub in cols], dtype=float)
    lp.row_lower_ = np.array([-inf if lo == -math.inf else lo for lo, _, _, _ in rows], dtype=float)
    lp.row_upper_ = np.array([inf if up == math.inf else up for _, up, _, _ in rows], dtype=float)
    if sense == "maximize":
        lp.sense_ = highspy.ObjSense.kMaximize
    starts, index, value = [], [], []
    for _, _, idx, val in rows:
        starts.append(len(index))
        index += idx
        value += val
    starts.append(len(index))
    lp.a_matrix_.format_ = highspy.MatrixFormat.kRowwise
    lp.a_matrix_.start_ = np.array(starts, dtype=np.int32)
    lp.a_matrix_.index_ = np.array(index, dtype=np.int32)
    lp.a_matrix_.value_ = np.array(value, dtype=float)
    lp.integrality_ = [highspy.HighsVarType.kInteger] * len(cols)
    h.passModel(lp)
    h.run()
    status = h.getModelStatus()
    solution = h.getSolution()
    if not solution.value_valid:
        return None, False
    return decode(list(solution.col_value)), status == highspy.HighsModelStatus.kOptimal


SOLVERS = {"kernel": solve_kernel, "cpsat": solve_cpsat, "highs": solve_highs}


# ---------------------------------------------------------------- harness


def child(args):
    began = time.perf_counter()
    inst = instance(args.problem, args.seed)
    try:
        answer, proved = SOLVERS[args.arm](args.problem, inst, args.budget, args.seed)
        error = None
    except Exception as exc:  # noqa: BLE001 - a crash scores 0
        answer, proved, error = None, False, f"{type(exc).__name__}: {exc}"[:300]
    objective = check(args.problem, inst, answer)
    print(json.dumps({"objective": objective, "proved": proved, "error": error,
                      "inner_seconds": time.perf_counter() - began}))


def limit_memory():
    cap = 4 * 1024**3
    resource.setrlimit(resource.RLIMIT_AS, (cap, cap))


def run(args):
    import highspy  # noqa: F401
    from importlib.metadata import version

    import lp_ip_craft as lp

    with args.output.open("x") as handle:
        handle.write(json.dumps({"kind": "header", "lp_ip_craft": lp.__version__, "highspy": version("highspy"),
                                 "ortools": version("ortools"), "budget": args.budget}) + "\n")
        for problem in PROBLEMS:
            for seed in SEEDS:
                for k in range(len(ARMS)):
                    arm = ARMS[(k + seed) % len(ARMS)]
                    command = ["taskset", "-c", "0,1", sys.executable, str(HERE), "child", "--problem", problem,
                               "--seed", str(seed), "--arm", arm, "--budget", str(args.budget)]
                    began = time.perf_counter()
                    try:
                        done = subprocess.run(command, capture_output=True, text=True, preexec_fn=limit_memory,
                                              timeout=args.budget * 3 + 60)
                        payload = json.loads(done.stdout.strip().splitlines()[-1]) if done.returncode == 0 else {
                            "objective": None, "proved": False, "error": done.stderr[-300:]}
                    except subprocess.TimeoutExpired:
                        payload = {"objective": None, "proved": False, "error": "timeout"}
                    payload.update(kind="run", problem=problem, seed=seed, arm=arm,
                                   wall_seconds=time.perf_counter() - began)
                    handle.write(json.dumps(payload) + "\n")
                    handle.flush()
                    print(problem, seed, arm, payload["objective"], round(payload["wall_seconds"], 2), file=sys.stderr)


def summarize(path):
    rows = [json.loads(line) for line in Path(path).read_text().splitlines()]
    header, runs = rows[0], [r for r in rows if r.get("kind") == "run"]
    table = []
    for problem in PROBLEMS:
        sense = instance(problem, 1)["sense"]
        scores = {arm: [] for arm in ARMS}
        cell = {"problem": problem}
        for seed in SEEDS:
            got = {r["arm"]: r for r in runs if r["problem"] == problem and r["seed"] == seed}
            values = [r["objective"] for r in got.values() if r["objective"] is not None]
            if not values:
                continue
            best = max(values) if sense == "maximize" else min(values)
            for arm in ARMS:
                value = got[arm]["objective"] if arm in got else None
                if value is None:
                    scores[arm].append(0.0)
                elif sense == "maximize":
                    scores[arm].append(value / best if best else 1.0)
                else:
                    scores[arm].append(best / value if value else 1.0)
            cell[f"seed{seed}"] = {arm: (got[arm]["objective"], got[arm]["proved"], round(got[arm]["wall_seconds"], 1))
                                   for arm in ARMS if arm in got}
        for arm in ARMS:
            cell[f"{arm}_score"] = round(statistics.fmean(scores[arm]), 4) if scores[arm] else None
        table.append(cell)
    return header, table


def main():
    parser = argparse.ArgumentParser()
    sub = parser.add_subparsers(dest="command", required=True)
    go = sub.add_parser("run")
    go.add_argument("--output", type=Path, required=True)
    go.add_argument("--budget", type=float, default=10.0)
    one = sub.add_parser("child")
    one.add_argument("--problem", choices=PROBLEMS, required=True)
    one.add_argument("--seed", type=int, required=True)
    one.add_argument("--arm", choices=ARMS, required=True)
    one.add_argument("--budget", type=float, required=True)
    show = sub.add_parser("summarize")
    show.add_argument("path", type=Path)
    args = parser.parse_args()
    if args.command == "run":
        run(args)
    elif args.command == "child":
        child(args)
    else:
        header, table = summarize(args.path)
        print(json.dumps(header))
        for cell in table:
            print(json.dumps(cell))


if __name__ == "__main__":
    main()
