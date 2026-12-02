#!/usr/bin/env python3
"""Randomized check of the HiGHS-derived search options against HiGHS.

Each model is a small MIP with binary, general integer and continuous
columns. Rows mix signs, include equalities and near ties: a capacity just
below the sum of two coefficients, so that the clique extraction's margin
decides whether two literals conflict. Every model is solved by HiGHS and by
the native solver with each arm below; a native result is wrong if an
``optimal`` objective differs from HiGHS's, a bound lies beyond the HiGHS
optimum, a feasible model is called infeasible (or the reverse), or a
returned point fails the model check.

    python benchmarks/generic/validate_search.py --cases 300 --seed 1

HiGHS solves every model with and without presolve. An optimum is the
reference only if its point passes ``lp_ip_craft.evaluate``; of two such
optima the better one wins. Cases where the two HiGHS answers differ are
listed under ``highs_presolve_conflicts``, and cases whose HiGHS points both
fail the check are counted as ``unverified_references`` (only the native
point check applies to them).

Arms: ``stock`` (no options, for comparison), ``clique`` (``clique_cuts``), ``hybrid`` (``node_selection=hybrid``),
``plunge`` (``plunge_limit``), ``highs_score`` (``branching_score=highs``,
``reliability_branching``), ``rins`` (``rins_interval=2``, with root
heuristics for an early incumbent), ``path`` (``path_cuts``), ``restart``
(``restart_fixing_rate`` with root fixing) and ``all``.

Equalities and the other row sides are set from a random point, so most
models are feasible. Near ties sit clearly inside (1e-9) or outside (5e-6
and more) the 1e-7 feasibility tolerance; a tie at the tolerance itself would
test the two solvers' rounding of the data, not the options.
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
from lp_ip_craft import Model, NativeOptions, Options, evaluate, solve

ARMS = {
    "stock": dict(),
    "clique": dict(clique_cuts=True),
    "hybrid": dict(node_selection="hybrid"),
    "plunge": dict(plunge_limit=20, dive_node_limit=4),
    "highs_score": dict(branching_score="highs", reliability_branching=True),
    "rins": dict(rins_interval=2, root_heuristics=True),
    "path": dict(path_cuts=True, mir_cuts=True),
    "restart": dict(restart_fixing_rate=0.01, root_heuristics=True, mixed_root_rounds=2, mir_cuts=True),
    "all": dict(clique_cuts=True, path_cuts=True, mir_cuts=True, gmi_cuts=True, node_selection="hybrid",
                plunge_limit=20, branching_score="highs", rins_interval=2, root_heuristics=True,
                mixed_root_rounds=2, restart_fixing_rate=0.01),
}


def generate(rng):
    n_bin = rng.randint(3, 14)
    n_int = rng.randint(0, 3)
    n_cont = rng.randint(0, 3)
    n = n_bin + n_int + n_cont
    kinds = ["binary"] * n_bin + ["integer"] * n_int + ["continuous"] * n_cont
    lower = [0.0] * n
    upper = [1.0] * n_bin + [float(rng.randint(1, 4)) for _ in range(n_int)] \
        + [float(rng.randint(1, 5)) for _ in range(n_cont)]
    point = [float(rng.randint(0, int(upper[j]))) if kinds[j] != "continuous"
             else rng.randint(0, 4 * int(upper[j])) / 4 for j in range(n)]
    objective = [float(rng.randint(-9, 9)) for _ in range(n)]
    rows = []
    for _ in range(rng.randint(2, 9)):
        size = rng.randint(2, min(7, n))
        cols = rng.sample(range(n), size)
        terms = {j: float(rng.choice((-1, 1)) * rng.randint(1, 9)) for j in cols}
        activity = sum(c * point[j] for j, c in terms.items())
        pos = sorted((v for v in terms.values() if v > 0), reverse=True)
        shape = rng.random()
        if shape < 0.3 and len(pos) >= 2:
            # Near tie: the two largest positive coefficients just exceed it.
            rhs = pos[0] + pos[1] - rng.choice((1e-9, 5e-6, 1e-4, 1.0))
            rows.append((-math.inf, rhs, terms))
        elif shape < 0.45:
            rows.append((activity, activity, terms))
        elif shape < 0.6:
            rows.append((activity - rng.randint(0, 3), math.inf, terms))
        else:
            rows.append((-math.inf, activity + rng.randint(0, 3), terms))
    sense = rng.choice(("minimize", "maximize"))
    return sense, objective, lower, upper, kinds, rows


def highs(sense, objective, lower, upper, kinds, rows, presolve=True):
    h = highspy.Highs()
    h.setOptionValue("output_flag", False)
    if not presolve:
        h.setOptionValue("presolve", "off")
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
        return "infeasible", None, None
    if status != highspy.HighsModelStatus.kOptimal:
        return h.modelStatusToString(status), None, None
    return "optimal", h.getInfo().objective_function_value, list(h.getSolution().col_value)


def reference_answer(model, sense, data):
    """HiGHS's answer with and without presolve, refereed by the native check.

    HiGHS's presolve can misjudge a near tie (seed 2, case 663: it reports 3
    where a point of value 7 - 3e-6 satisfies every row exactly), and without
    presolve it can return an integer column at 0.999999. An optimum counts
    only if its point passes ``evaluate``; of two such points the better
    one is the reference, since both are feasible.
    """
    answers = [highs(*data, presolve=p) for p in (True, False)]
    checked = [value for status, value, x in answers
               if status == "optimal" and evaluate(model, x).feasible_candidate]
    conflict = len({a[0] for a in answers}) > 1 or (
        answers[0][0] == answers[1][0] == "optimal"
        and abs(answers[0][1] - answers[1][1]) > 1e-6 * (1 + abs(answers[0][1])))
    if checked:
        result = ("optimal", min(checked) if sense == "minimize" else max(checked))
    elif all(a[0] == "infeasible" for a in answers):
        result = ("infeasible", None)
    elif answers[0][0] == "optimal":
        result = ("unverified", None)
    else:
        result = (answers[0][0], None)
    return result, conflict and [a[:2] for a in answers]


def banner_to_stderr():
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
    tol = 1e-6 * (1 + abs(optimum or 0))
    if r.status == "optimal" and not r.evaluation.feasible_candidate:
        return "optimal point fails the check"
    if reference == "infeasible":
        return None if r.status == "infeasible" else f"{r.status} vs infeasible"
    if reference != "optimal":
        return None
    if r.status == "infeasible":
        return "infeasible vs optimal"
    if r.status == "optimal" and abs(r.evaluation.objective - optimum) > tol:
        return f"optimal {r.evaluation.objective} vs {optimum}"
    if r.best_bound is not None:
        beyond = r.best_bound > optimum + tol if sense == "minimize" else r.best_bound < optimum - tol
        if beyond:
            return f"bound {r.best_bound} beyond optimum {optimum}"
    return None


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--cases", type=int, default=300)
    parser.add_argument("--seed", type=int, default=1)
    parser.add_argument("--arms", nargs="*", default=list(ARMS))
    args = parser.parse_args()
    banner_to_stderr()
    rng = random.Random(args.seed)
    wrong, statuses, diagnostics, conflicts, unverified = [], {}, {}, [], 0
    for case in range(args.cases):
        sense, objective, lower, upper, kinds, rows = generate(rng)
        indptr, indices, values = [0], [], []
        for _, _, terms in rows:
            for j in sorted(terms):
                indices.append(j)
                values.append(terms[j])
            indptr.append(len(indices))
        model = Model(objective=objective, lower=lower, upper=upper,
                      row_lower=[lo for lo, _, _ in rows], row_upper=[hi for _, hi, _ in rows],
                      indptr=indptr, indices=indices, values=values, kinds=kinds, sense=sense)
        (reference, optimum), conflict = reference_answer(
            model, sense, (sense, objective, lower, upper, kinds, rows))
        if conflict:
            conflicts.append(dict(case=case, highs=conflict, reference=[reference, optimum]))
        unverified += reference == "unverified"
        for arm in args.arms:
            settings = dict(ARMS[arm], component_threads=1, node_limit=20_000)
            r = solve(model, backend="native", options=Options(threads=1),
                      backend_options=NativeOptions(**settings))
            key = f"{arm}:{reference}->{r.status}"
            statuses[key] = statuses.get(key, 0) + 1
            for k, v in dict(r.backend.effective_options).items():
                if k in ("diagnostics.clique_cuts", "diagnostics.rins_found", "diagnostics.path_cuts",
                         "diagnostics.restarts",
                         "diagnostics.node_selections_plunge", "diagnostics.node_selections_hybrid"):
                    diagnostics[f"{arm}:{k[12:]}"] = diagnostics.get(f"{arm}:{k[12:]}", 0) + int(v)
            issue = problem(sense, reference, optimum, r)
            if issue:
                wrong.append(dict(case=case, arm=arm, problem=issue))
    print(json.dumps(dict(cases=args.cases, seed=args.seed, wrong=len(wrong), examples=wrong[:10],
                          highs_presolve_conflicts=conflicts, unverified_references=unverified,
                          activity=dict(sorted(diagnostics.items())), statuses=dict(sorted(statuses.items())))))
    return 1 if wrong else 0


if __name__ == "__main__":
    sys.exit(main())
