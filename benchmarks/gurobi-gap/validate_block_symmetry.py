#!/usr/bin/env python3
"""Randomized check of `block_symmetry_bits` against HiGHS.

Each model has several copies of one block template: binaries, continuous
columns with setup links, a local row, and a demand plus a second linking
row over all columns (at least 16 entries, so they count as linking). Some
models perturb one copy (an objective coefficient, a local or a linking
coefficient), shuffle the columns, or scale a copy's local rows by a power
of two. A random point is feasible by construction. Every model is solved
by HiGHS and by the native solver with the option off and at 1, 2, 4 and
8 bits. A native result is wrong if an optimal objective differs from
HiGHS, if a bound lies beyond the HiGHS optimum, or if a feasible model is
reported infeasible. The JSON summary goes to stdout, the HiGHS banner to
stderr.

    python benchmarks/gurobi-gap/validate_block_symmetry.py --cases 200 --seed 3
"""
import argparse
import ctypes
import json
import os
import random
import sys

import highspy
import numpy as np
from lp_ip_craft import Model, NativeOptions, solve

BITS = (0, 1, 2, 4, 8)


def generate(rng):
    blocks = rng.randint(2, 7)
    p, q = rng.randint(1, 4), rng.randint(1, 3)
    width = p + q
    while blocks * width < 16:
        blocks += 1
    cap = [rng.choice((2.0, 3.0, 5.0)) for _ in range(q)]
    # Mostly positive setup costs, so that the demand turns on only some copies.
    setup = (1, 6) if rng.random() < 0.7 else (-6, 6)
    cost = [float(rng.randint(*setup)) for _ in range(p)] + [float(rng.randint(-2, 4)) for _ in range(q)]
    local = [float(rng.randint(-3, 3)) for _ in range(width)]
    link = [float(rng.randint(0, 3)) for _ in range(width)]
    mode = rng.choice(("same", "same", "objective", "local", "linking"))
    odd = rng.randrange(blocks)
    columns, objective, lower, upper, kinds = [], [], [], [], []
    rows = []  # (lower, upper, {column: coefficient})
    point = []
    for b in range(blocks):
        base = len(columns)
        ys = [rng.randint(0, 1) for _ in range(p)]
        xs = [rng.uniform(0, cap[i]) * ys[i % p] for i in range(q)]
        point += [float(v) for v in ys] + xs
        for j in range(width):
            columns.append((b, j))
            c = cost[j] + (1.0 if mode == "objective" and b == odd and j == 0 else 0.0)
            objective.append(c)
            lower.append(0.0)
            upper.append(1.0 if j < p else cap[j - p])
            kinds.append("binary" if j < p else "continuous")
        scale = 2.0 ** rng.randint(-2, 2) if rng.random() < 0.3 else 1.0
        for i in range(q):  # x_i <= cap_i y_(i mod p)
            rows.append((-np.inf, 0.0, {base + p + i: scale, base + i % p: -cap[i] * scale}))
        coefficients = list(local)
        if mode == "local" and b == odd:
            coefficients[rng.randrange(width)] += 1.0
        activity = sum(c * v for c, v in zip(coefficients, point[base:]))
        rows.append((-np.inf, scale * (activity + rng.choice((0.0, 0.5, 1.0))),
                     {base + j: scale * c for j, c in enumerate(coefficients) if c}))
    n = len(columns)
    # Demand over every column, so the row has at least 16 entries.
    weight = [rng.choice((0.5, 1.0)) for _ in range(p)] + [1.0] * q
    demand = {k: weight[columns[k][1]] for k in range(n)}
    supplied = sum(c * point[k] for k, c in demand.items())
    rows.append((supplied * rng.uniform(0.2, 1.0), np.inf, demand))
    second = {}
    for k, (b, j) in enumerate(columns):
        c = link[j] + (1.0 if mode == "linking" and b == odd and j == 0 else 0.0)
        if c:
            second[k] = c
    if len(second) >= 16:
        activity = sum(c * point[k] for k, c in second.items())
        rows.append((-np.inf, activity + rng.choice((0.0, 1.0)), second))
    if rng.random() < 0.4:  # shuffle columns
        order = list(range(n))
        rng.shuffle(order)
        where = {old: new for new, old in enumerate(order)}
        objective = [objective[k] for k in order]
        lower = [lower[k] for k in order]
        upper = [upper[k] for k in order]
        kinds = [kinds[k] for k in order]
        rows = [(lo, hi, {where[k]: c for k, c in terms.items()}) for lo, hi, terms in rows]
    rng.shuffle(rows)
    return objective, lower, upper, kinds, rows, mode


def highs(objective, lower, upper, kinds, rows):
    h = highspy.Highs()
    h.setOptionValue("output_flag", False)
    h.setOptionValue("mip_rel_gap", 0.0)
    h.setOptionValue("mip_abs_gap", 0.0)
    h.setOptionValue("threads", 1)
    inf = highspy.kHighsInf
    lp = highspy.HighsLp()
    n = len(objective)
    lp.num_col_, lp.num_row_ = n, len(rows)
    lp.col_cost_ = np.array(objective)
    lp.col_lower_, lp.col_upper_ = np.array(lower), np.array(upper)
    lp.row_lower_ = np.array([lo if np.isfinite(lo) else -inf for lo, _, _ in rows])
    lp.row_upper_ = np.array([hi if np.isfinite(hi) else inf for _, hi, _ in rows])
    starts, index, value = [0], [], []
    by_column = [[] for _ in range(n)]
    for i, (_, _, terms) in enumerate(rows):
        for j, c in terms.items():
            by_column[j].append((i, c))
    for entries in by_column:
        for i, c in sorted(entries):
            index.append(i)
            value.append(c)
        starts.append(len(index))
    lp.a_matrix_.format_ = highspy.MatrixFormat.kColwise
    lp.a_matrix_.start_, lp.a_matrix_.index_, lp.a_matrix_.value_ = starts, index, value
    lp.integrality_ = [highspy.HighsVarType.kInteger if k == "binary" else highspy.HighsVarType.kContinuous
                       for k in kinds]
    h.passModel(lp)
    h.run()
    status = h.getModelStatus()
    if status != highspy.HighsModelStatus.kOptimal:
        return h.modelStatusToString(status), None
    return "optimal", h.getInfo().objective_function_value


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
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--cases", type=int, default=200)
    parser.add_argument("--seed", type=int, default=3)
    args = parser.parse_args()
    banner_to_stderr()
    rng = random.Random(args.seed)
    wrong, tally, ordered = [], {}, {}
    for case in range(args.cases):
        objective, lower, upper, kinds, rows, mode = generate(rng)
        reference, optimum = highs(objective, lower, upper, kinds, rows)
        indptr, indices, values = [0], [], []
        for _, _, terms in rows:
            for j in sorted(terms):
                indices.append(j)
                values.append(terms[j])
            indptr.append(len(indices))
        model = Model(objective=objective, lower=lower, upper=upper,
                      row_lower=[lo for lo, _, _ in rows], row_upper=[hi for _, hi, _ in rows],
                      indptr=indptr, indices=indices, values=values, kinds=kinds)
        for bits in BITS:
            r = solve(model, backend="native",
                      backend_options=NativeOptions(block_symmetry_bits=bits, decompose=False))
            added = int(dict(r.backend.effective_options).get("diagnostics.block_symmetry_rows", 0) or 0)
            if added:
                ordered[mode] = ordered.get(mode, 0) + 1
            key = (mode, bits, reference, r.status)
            tally[key] = tally.get(key, 0) + 1
            problem = None
            if reference == "optimal":
                if r.status == "optimal" and abs(r.evaluation.objective - optimum) > 1e-6 * (1 + abs(optimum)):
                    problem = f"optimal {r.evaluation.objective} vs {optimum}"
                elif r.status == "infeasible":
                    problem = "infeasible vs optimal"
                elif r.best_bound is not None and r.best_bound - optimum > 1e-6 * (1 + abs(optimum)):
                    problem = f"bound {r.best_bound} beyond optimum {optimum}"
                elif r.status == "optimal" and not r.evaluation.feasible_candidate:
                    problem = "optimal point fails the check"
            if problem:
                wrong.append(dict(case=case, mode=mode, bits=bits, symmetry_rows=added, problem=problem))
    for key in sorted(tally, key=str):
        print(*key, tally[key], file=sys.stderr)
    statuses = [dict(mode=m, bits=b, highs=ref, native=st, count=tally[(m, b, ref, st)])
                for m, b, ref, st in sorted(tally, key=str)]
    print(json.dumps(dict(cases=args.cases, solves_with_symmetry_rows=ordered, wrong=len(wrong),
                          examples=wrong[:10], statuses=statuses)))
    return 1 if wrong else 0


if __name__ == "__main__":
    sys.exit(main())
