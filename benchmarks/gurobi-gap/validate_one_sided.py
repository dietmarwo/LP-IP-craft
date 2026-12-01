#!/usr/bin/env python3
"""Randomized check of `one_sided_mip` against HiGHS on open continuous domains.

Three generators: lot sizing with stock and backlog (balance chains for the
interval cuts), single-node fixed-charge flows with unbounded slack (flow
covers), and general rows with one-sided continuous and boxed integer
columns, whose objective may be unbounded. Each model is solved by HiGHS and
by the native solver under several profiles. A native claim is wrong if it
contradicts HiGHS: an optimal objective that differs, a lower bound above
the HiGHS optimum, `infeasible` for a model with a HiGHS point, or
`unbounded`/`optimal` against the other's verdict. Limits and numerical
failures are counted, not failed. The JSON summary goes to stdout, the
status table to stderr.

    python benchmarks/gurobi-gap/validate_one_sided.py --cases 300 --seed 7
"""
import argparse
import ctypes
import json
import math
import os
import random
import sys

import highspy
import numpy as np
from lp_ip_craft import Model, NativeOptions, solve

INF = math.inf
PROFILES = {
    "open": dict(one_sided_mip=True),
    "lot_mir": dict(one_sided_mip=True, lot_sizing_cut_rounds=8, mir_cuts=True, mip_cut_limit=20),
    "lot_gmi": dict(one_sided_mip=True, lot_sizing_cut_rounds=16, gmi_cuts=True, mip_cut_rounds=2),
    "flow": dict(one_sided_mip=True, flow_cover_cuts=True, gmi_cuts=True, mir_cuts=True,
                 root_cut_family_quota=True),
}


def lot_sizing(rng):
    """x_t + s_{t-1} + b_t - s_t - b_{t-1} = d_t, x_t <= C_t y_t."""
    T = rng.randint(2, 6)
    n = 4 * T  # y, x, s, b per period
    col = lambda kind, t: kind * T + t
    lower = [0.] * n
    upper = [1.] * T + [INF] * (3 * T)
    kinds = ["binary"] * T + ["continuous"] * (3 * T)
    backlog = rng.random() < 0.6
    if not backlog:
        for t in range(T):
            upper[col(3, t)] = 0.
    cost = [rng.randint(5, 60) for _ in range(T)] + [rng.randint(0, 4) for _ in range(T)] + \
        [rng.randint(0, 3) for _ in range(T)] + [rng.randint(1, 8) for _ in range(T)]
    rows, rl, ru = [], [], []
    scale = rng.choice([1., 2., 0.5, -1.])
    for t in range(T):
        cap = rng.randint(2, 12)
        rows.append({col(1, t): 1., col(0, t): -float(cap)})
        rl.append(-INF)
        ru.append(0.)
        terms = {col(1, t): 1., col(2, t): -1., col(3, t): 1.}
        if t > 0:
            terms[col(2, t - 1)] = 1.
            terms[col(3, t - 1)] = -1.
        d = float(rng.randint(0, 9))
        rows.append({j: scale * v for j, v in terms.items()})
        rl.append(scale * d)
        ru.append(scale * d)
    return cost, lower, upper, kinds, rows, rl, ru


def flow_node(rng):
    """sum x_j - s <= d, x_j <= U_j y_j, s >= 0 open, demand sum x_j >= D."""
    k = rng.randint(2, 6)
    n = 2 * k + 1
    lower = [0.] * n
    upper = [1.] * k + [INF] * k + [INF]
    kinds = ["binary"] * k + ["continuous"] * (k + 1)
    rows, rl, ru = [], [], []
    for j in range(k):
        rows.append({k + j: 1., j: -float(rng.randint(1, 9))})
        rl.append(-INF)
        ru.append(0.)
    rows.append({**{k + j: 1. for j in range(k)}, 2 * k: -1.})
    rl.append(-INF)
    ru.append(float(rng.randint(1, 15)))
    rows.append({k + j: 1. for j in range(k)})
    rl.append(float(rng.randint(0, 20)))
    ru.append(INF)
    cost = [rng.randint(1, 30) for _ in range(k)] + [rng.randint(-2, 5) for _ in range(k)] + \
        [rng.randint(0, 6)]
    return cost, lower, upper, kinds, rows, rl, ru


def general(rng):
    ni, nc = rng.randint(1, 4), rng.randint(1, 5)
    n = ni + nc
    lower, upper, kinds = [], [], []
    for _ in range(ni):
        lo = rng.randint(-2, 0)
        lower.append(float(lo))
        upper.append(float(lo + rng.randint(1, 3)))
        kinds.append(rng.choice(["integer", "binary"]) if lo == 0 and upper[-1] == 1 else "integer")
    for _ in range(nc):
        side = float(rng.randint(-3, 3))
        if rng.random() < 0.5:
            lower.append(side)
            upper.append(INF)
        else:
            lower.append(-INF)
            upper.append(side)
        kinds.append("continuous")
    rows, rl, ru = [], [], []
    for _ in range(rng.randint(1, 5)):
        terms = {j: float(rng.choice([-3, -2, -1, 1, 2, 3, 0.5]))
                 for j in rng.sample(range(n), rng.randint(1, min(n, 4)))}
        kind = rng.random()
        rhs = float(rng.randint(-6, 8))
        if kind < 0.4:
            rl.append(-INF)
            ru.append(rhs)
        elif kind < 0.8:
            rl.append(rhs)
            ru.append(INF)
        else:
            rl.append(rhs)
            ru.append(rhs)
        rows.append(terms)
    cost = [float(rng.randint(-4, 4)) for _ in range(n)]
    return cost, lower, upper, kinds, rows, rl, ru


def csr(rows, n):
    indptr, indices, values = [0], [], []
    for r in rows:
        for j in sorted(r):
            if r[j] != 0:
                indices.append(j)
                values.append(r[j])
        indptr.append(len(indices))
    return indptr, indices, values


def highs(cost, lower, upper, kinds, rows, rl, ru, sense):
    status, obj = highs_once(cost, lower, upper, kinds, rows, rl, ru, sense)
    if status == "primal infeasible or unbounded":
        # A zero objective separates the two cases.
        feasible, _ = highs_once([0.] * len(cost), lower, upper, kinds, rows, rl, ru, sense)
        status = "unbounded" if feasible == "optimal" else "infeasible"
    return status, obj


def highs_once(cost, lower, upper, kinds, rows, rl, ru, sense):
    h = highspy.Highs()
    h.setOptionValue("output_flag", False)
    h.setOptionValue("mip_rel_gap", 0.)
    h.setOptionValue("mip_abs_gap", 0.)
    h.setOptionValue("threads", 1)
    n = len(cost)
    inf = highspy.kHighsInf
    h.addVars(n, [max(v, -inf) for v in lower], [min(v, inf) for v in upper])
    sign = 1. if sense == "minimize" else -1.
    h.changeColsCost(n, np.arange(n, dtype=np.int32), np.array([sign * c for c in cost]))
    h.changeColsIntegrality(n, np.arange(n, dtype=np.int32),
                            np.array([1 if k != "continuous" else 0 for k in kinds], dtype=np.uint8))
    for r, lo, hi in zip(rows, rl, ru):
        idx = np.array(sorted(r), dtype=np.int32)
        h.addRow(max(lo, -inf), min(hi, inf), len(idx), idx, np.array([r[j] for j in sorted(r)]))
    h.run()
    status = h.modelStatusToString(h.getModelStatus()).lower()
    obj = sign * h.getInfo().objective_function_value if status == "optimal" else None
    return status, obj


def banner_to_stderr():
    """HiGHS prints its banner once per process on stdout; keep stdout JSON."""
    sys.stdout.flush()
    saved = os.dup(1)
    os.dup2(2, 1)
    try:
        highspy.Highs()
        ctypes.CDLL(None).fflush(None)
    finally:
        os.dup2(saved, 1)
        os.close(saved)


def main():
    parser = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
    parser.add_argument("--cases", type=int, default=300)
    parser.add_argument("--seed", type=int, default=7)
    parser.add_argument("--seconds", type=float, default=5.)
    args = parser.parse_args()
    banner_to_stderr()
    rng = random.Random(args.seed)
    generators = [lot_sizing, flow_node, general]
    tally, wrong, cuts = {}, [], {}
    for case in range(args.cases):
        gen = generators[case % 3]
        cost, lower, upper, kinds, rows, rl, ru = gen(rng)
        sense = "minimize" if gen is not general or rng.random() < 0.5 else "maximize"
        reference, optimum = highs(cost, lower, upper, kinds, rows, rl, ru, sense)
        ptr, ind, val = csr(rows, len(cost))
        model = Model(objective=cost, lower=lower, upper=upper, row_lower=rl, row_upper=ru,
                      indptr=ptr, indices=ind, values=val, kinds=kinds, sense=sense)
        for name, profile in PROFILES.items():
            try:
                r = solve(model, backend="native",
                          backend_options=NativeOptions(time_limit_seconds=args.seconds, **profile))
                status = r.status
                options = dict(r.backend.effective_options)
                for family in ("lot_sizing_cuts", "flow_cover_cuts"):
                    if int(options.get(f"diagnostics.{family}", 0) or 0) > 0:
                        cuts[family] = cuts.get(family, 0) + 1
            except ValueError as error:  # admission: a free continuous column
                status = "unsupported" if "one_sided_mip requires" in str(error) else f"error: {error}"
            key = (gen.__name__, name, reference, status)
            tally[key] = tally.get(key, 0) + 1
            problem = None
            if status.startswith("error"):
                problem = status
            elif status == "optimal":
                if reference != "optimal" or abs(r.evaluation.objective - optimum) > 1e-6 * (1 + abs(optimum)):
                    problem = f"optimal {r.evaluation.objective} vs {reference} {optimum}"
                elif not r.evaluation.feasible_candidate:
                    problem = "optimal point fails the check"
            elif status == "infeasible" and reference in ("optimal", "unbounded"):
                problem = f"infeasible vs {reference}"
            elif status == "unbounded" and reference in ("optimal", "infeasible"):
                problem = f"unbounded vs {reference}"
            if status not in ("unsupported",) and not status.startswith("error") and reference == "optimal" \
                    and r.best_bound is not None:
                sign = 1. if sense == "minimize" else -1.
                if sign * (r.best_bound - optimum) > 1e-6 * (1 + abs(optimum)):
                    problem = f"bound {r.best_bound} beyond optimum {optimum}"
            if problem:
                wrong.append(dict(case=case, generator=gen.__name__, profile=name, problem=problem))
    for key in sorted(tally):
        print(*key, tally[key], file=sys.stderr)
    statuses = [dict(generator=g, profile=n, highs=ref, native=st, count=tally[(g, n, ref, st)])
                for g, n, ref, st in sorted(tally)]
    print(json.dumps(dict(cases=args.cases, solves_with_cuts=cuts, wrong=len(wrong), examples=wrong[:10],
                          statuses=statuses)))
    return 1 if wrong else 0


if __name__ == "__main__":
    sys.exit(main())
