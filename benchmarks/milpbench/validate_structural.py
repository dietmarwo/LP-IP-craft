#!/usr/bin/env python3
"""Randomized check of the two structural MILPBench proofs against HiGHS.

``subset`` builds multiple subset sum models (maximize the packed weight,
each item in at most one bin, bin capacities). The presolve that solves them
runs by default, so the models also include near misses that it must not
claim: an objective that differs from the bin weight, an item row that
admits two bins, a fractional weight, a general integer column, an item that
misses a bin, an extra cardinality row, the minimization form and negative
capacities (infeasible). Rows and columns are shuffled and row lower bounds
vary between -inf, 0 and negative values.

``slack`` builds common-slack models of the shape `integral_slack_reduction`
recognizes (a bounded common continuous sum, one local binary and one local
integer slack per row, shared integers with positive coefficients) and near
misses (a continuous coefficient of -2, a negative shared coefficient, a
shared price that breaks dominance or lies near its threshold). It solves each model with the option
off and on.

A native result is wrong if an optimal objective differs from HiGHS, if a
bound lies beyond the HiGHS optimum, if a feasible model is reported
infeasible, if an infeasible one is reported feasible, or if a returned
point fails the original-model check. The JSON summary goes to stdout and
also counts how often each structural algorithm closed a model.

    python benchmarks/milpbench/validate_structural.py subset --cases 400 --seed 1
    python benchmarks/milpbench/validate_structural.py slack --cases 300 --seed 1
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

SUBSET_MODES = ("exact", "exact", "exact", "scarce", "objective", "item_two", "fraction",
                "integer", "partial", "extra_row", "minimize", "negative")
STRUCTURAL = ("native_multiple_subset_sum", "native_nonnegative_row_bound",
              "native_integral_slack_reduction")
SLACK_MODES = ("exact", "exact", "exact", "continuous_two", "negative_shared", "dominance",
               "dominance_edge")


def shuffle(rng, objective, lower, upper, kinds, rows):
    n = len(objective)
    order = list(range(n))
    rng.shuffle(order)
    where = {old: new for new, old in enumerate(order)}
    objective = [objective[k] for k in order]
    lower = [lower[k] for k in order]
    upper = [upper[k] for k in order]
    kinds = [kinds[k] for k in order]
    rows = [(lo, hi, {where[k]: c for k, c in terms.items()}) for lo, hi, terms in rows]
    rng.shuffle(rows)
    return objective, lower, upper, kinds, rows


def subset_model(rng):
    mode = rng.choice(SUBSET_MODES)
    bins = rng.randint(1, 5)
    types = [rng.randint(1, 15) for _ in range(rng.randint(1, 5))]
    if mode == "scarce":  # a few heavy items and many light ones
        types = [rng.randint(8, 15), rng.randint(1, 3)]
    items = [rng.choice(types) for _ in range(rng.randint(1, 12))]
    capacity = [rng.randint(0, 40) for _ in range(bins)]
    column = {}
    objective, lower, upper, kinds = [], [], [], []
    for i, w in enumerate(items):
        for b in range(bins):
            column[i, b] = len(objective)
            objective.append(float(w))
            lower.append(0.0)
            upper.append(1.0)
            kinds.append("binary")
    weight = {key: float(items[key[0]]) for key in column}
    if mode == "fraction":
        i = rng.randrange(len(items))
        for b in range(bins):
            weight[i, b] = items[i] + 0.5
            objective[column[i, b]] = items[i] + 0.5
    if mode == "objective":
        key = rng.choice(list(column))
        objective[column[key]] += rng.choice((-1.0, 1.0))
    if mode == "integer":
        k = column[rng.choice(list(column))]
        kinds[k], upper[k] = "integer", 2.0

    def lower_side():
        return rng.choice((-np.inf, -np.inf, 0.0, -float(rng.randint(1, 5))))

    rows = []
    for i in range(len(items)):
        terms = {column[i, b]: 1.0 for b in range(bins)}
        if mode == "partial" and i == 0 and bins > 1:
            terms.pop(column[0, rng.randrange(bins)])
        rows.append((lower_side(), 2.0 if mode == "item_two" and i == 0 else 1.0, terms))
    for b in range(bins):
        cap = float(capacity[b])
        if mode == "negative" and b == 0:
            cap = -float(rng.randint(1, 3))
        low = lower_side() if cap >= 0 else -np.inf
        rows.append((low, cap, {column[i, b]: weight[i, b] for i in range(len(items))}))
    if mode == "extra_row":
        chosen = rng.sample(sorted(column.values()), k=min(3, len(column)))
        rows.append((-np.inf, 1.0, {k: 1.0 for k in chosen}))
    sense = "maximize"
    if mode == "minimize":
        sense = "minimize"
        objective = [-c for c in objective]
    if rng.random() < 0.6:
        objective, lower, upper, kinds, rows = shuffle(rng, objective, lower, upper, kinds, rows)
    return mode, sense, objective, lower, upper, kinds, rows


def slack_model(rng):
    mode = rng.choice(SLACK_MODES)
    m = rng.randint(1, 6)
    continuous = rng.randint(1, 3)
    shared = rng.randint(0, 3)
    if mode in ("negative_shared", "dominance", "dominance_edge"):
        m, shared = max(m, 2), max(shared, 1)
    objective, lower, upper, kinds = [], [], [], []

    def column(cost, cap, kind):
        objective.append(float(cost))
        lower.append(0.0)
        upper.append(float(cap))
        kinds.append(kind)
        return len(objective) - 1

    common = [column(rng.randint(0, 4), rng.randint(1, 6), "continuous") for _ in range(continuous)]
    shares = [column(rng.randint(-2, 8), rng.randint(1, 3), "integer") for _ in range(shared)]
    if mode == "dominance":  # pays for itself only with enough slack
        objective[shares[0]] = -float(rng.randint(30, 60))
    if mode == "dominance_edge":  # near the dominance threshold
        objective[shares[0]] = -float(rng.randint(1, 8))
    rows = []
    for i in range(m):
        unit = rng.choice((1, 1, 2, 3))
        binary = column(rng.randint(-8, 3), 1, "binary")
        slack = column(rng.randint(0, 3), rng.randint(2, 8), "integer")
        terms = {k: -1.0 for k in common}
        if mode == "continuous_two" and i == 0:
            terms[common[0]] = -2.0
        terms[binary] = float(unit * rng.randint(1, 4))
        terms[slack] = -float(unit)
        for j in shares:
            a = rng.randint(1, 6)
            if mode == "negative_shared" and i == 0 and j == shares[0]:
                a = -a
            terms[j] = float(a)
        rows.append((-np.inf, float(rng.randint(-6, 4)), terms))
    if rng.random() < 0.6:
        objective, lower, upper, kinds, rows = shuffle(rng, objective, lower, upper, kinds, rows)
    return mode, "minimize", objective, lower, upper, kinds, rows


def highs(sense, objective, lower, upper, kinds, rows):
    h = highspy.Highs()
    h.setOptionValue("output_flag", False)
    h.setOptionValue("mip_rel_gap", 0.0)
    h.setOptionValue("mip_abs_gap", 0.0)
    h.setOptionValue("threads", 1)
    inf = highspy.kHighsInf
    lp = highspy.HighsLp()
    n = len(objective)
    lp.num_col_, lp.num_row_ = n, len(rows)
    lp.sense_ = highspy.ObjSense.kMaximize if sense == "maximize" else highspy.ObjSense.kMinimize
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
    lp.integrality_ = [highspy.HighsVarType.kContinuous if k == "continuous" else highspy.HighsVarType.kInteger
                       for k in kinds]
    h.passModel(lp)
    h.run()
    status = h.getModelStatus()
    if status == highspy.HighsModelStatus.kInfeasible:
        return "infeasible", None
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


def problem(sense, reference, optimum, r):
    beyond = (lambda b: b > optimum + 1e-6 * (1 + abs(optimum))) if sense == "minimize" else \
        (lambda b: b < optimum - 1e-6 * (1 + abs(optimum)))
    if r.status == "optimal" and not r.evaluation.feasible_candidate:
        return "optimal point fails the check"
    if reference == "infeasible":
        return None if r.status == "infeasible" else f"{r.status} vs infeasible"
    if reference != "optimal":
        return None
    if r.status == "infeasible":
        return "infeasible vs optimal"
    if r.status == "optimal" and abs(r.evaluation.objective - optimum) > 1e-6 * (1 + abs(optimum)):
        return f"optimal {r.evaluation.objective} vs {optimum}"
    if r.best_bound is not None and beyond(r.best_bound):
        return f"bound {r.best_bound} beyond optimum {optimum}"
    return None


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("family", choices=("subset", "slack"))
    parser.add_argument("--cases", type=int, default=300)
    parser.add_argument("--seed", type=int, default=1)
    args = parser.parse_args()
    banner_to_stderr()
    rng = random.Random(args.seed)
    if args.family == "subset":
        generate, arms = subset_model, {"default": NativeOptions()}
    else:
        generate = slack_model
        arms = {"off": NativeOptions(), "on": NativeOptions(integral_slack_reduction=True)}
    wrong, tally, structural = [], {}, {}
    for case in range(args.cases):
        mode, sense, objective, lower, upper, kinds, rows = generate(rng)
        reference, optimum = highs(sense, objective, lower, upper, kinds, rows)
        indptr, indices, values = [0], [], []
        for _, _, terms in rows:
            for j in sorted(terms):
                indices.append(j)
                values.append(terms[j])
            indptr.append(len(indices))
        model = Model(objective=objective, lower=lower, upper=upper,
                      row_lower=[lo for lo, _, _ in rows], row_upper=[hi for _, hi, _ in rows],
                      indptr=indptr, indices=indices, values=values, kinds=kinds, sense=sense)
        for arm, options in arms.items():
            r = solve(model, backend="native", backend_options=options)
            algorithm = dict(r.backend.effective_options).get("algorithm", "")
            if algorithm in STRUCTURAL:
                structural[f"{mode}/{arm}/{algorithm}"] = structural.get(f"{mode}/{arm}/{algorithm}", 0) + 1
            key = (mode, arm, reference, r.status)
            tally[key] = tally.get(key, 0) + 1
            issue = problem(sense, reference, optimum, r)
            if issue:
                wrong.append(dict(case=case, mode=mode, arm=arm, algorithm=algorithm, problem=issue))
    statuses = [dict(mode=m, arm=a, highs=ref, native=st, count=tally[(m, a, ref, st)])
                for m, a, ref, st in sorted(tally, key=str)]
    print(json.dumps(dict(family=args.family, cases=args.cases, seed=args.seed, wrong=len(wrong),
                          structural=dict(sorted(structural.items())), examples=wrong[:10],
                          statuses=statuses)))
    return 1 if wrong else 0


if __name__ == "__main__":
    sys.exit(main())
