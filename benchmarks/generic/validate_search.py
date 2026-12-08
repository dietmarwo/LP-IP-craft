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
(``restart_fixing_rate`` with root fixing), ``node_cuts`` and ``all``.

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
    "cold_perturbation": dict(cold_start_perturbation=True),
    "clique": dict(clique_cuts=True),
    "hybrid": dict(node_selection="hybrid"),
    "plunge": dict(plunge_limit=20, dive_node_limit=4),
    "highs_score": dict(branching_score="highs", reliability_branching=True),
    "rins": dict(rins_interval=2, root_heuristics=True),
    "path": dict(path_cuts=True, mir_cuts=True),
    "path_cmir": dict(path_cuts=True, path_cut_strategy="transformed", mir_cuts=True),
    "restart": dict(restart_fixing_rate=0.01, root_heuristics=True, mixed_root_rounds=2, mir_cuts=True),
    "node_cuts": dict(node_separation=True, node_cut_rounds=2, decompose=False, dive_node_limit=1),
    "cut_lifecycle": dict(node_separation=True, node_cut_aging=True, node_cut_propagation=True,
                          node_cut_rounds=2, decompose=False, dive_node_limit=1),
    "implications": dict(mip_implications=True, implied_bound_cuts=True, dive_node_limit=1),
    "prop_conflicts": dict(propagation_conflict_limit=32, dive_node_limit=1),
    "parallel_rows": dict(parallel_row_presolve=True),
    "parallel_columns": dict(parallel_column_presolve=True),
    "scaled_columns": dict(scaled_parallel_columns=True),
    "dominated_columns": dict(dual_presolve=True, dominated_column_presolve=True),
    "column_postsolve": dict(parallel_column_presolve=True, doubleton_presolve=True,
                             equality_aggregation=True),
    "dual_fix": dict(monotone_dual_fixing=True),
    "implied_integer": dict(implied_integer_presolve=True),
    "enumeration": dict(small_binary_enumeration=True),
    "postsolve": dict(doubleton_presolve=True, equality_aggregation=True),
    "continued": dict(node_separation=True, node_cut_source="root_pool", node_cut_aging=True,
                     node_cut_propagation=True, mip_implications=True, implied_bound_cuts=True,
                     propagation_conflict_limit=32, parallel_row_presolve=True,
                     monotone_dual_fixing=True, doubleton_presolve=True, equality_aggregation=True,
                     dive_node_limit=1, mir_cuts=True),
    "adaptive_branch": dict(adaptive_branching=True, reliability_branching=True, reliability_threshold=8,
                            root_solution_diving=True, branching_score="highs", propagation_conflict_limit=32),
    "adaptive_submip": dict(heuristic_effort=0.05, rins_interval=2, dive_node_limit=1),
    "budgeted_root": dict(root_heuristics=True, root_heuristic_pivot_limit=16, mir_cuts=True),
    "tree_restart": dict(tree_restart_fixing_rate=0.05, tree_restart_min_nodes=1, root_refit_sweeps=5),
    "restart_progress": dict(tree_restart_progress=True, tree_restart_min_nodes=1),
    "retained_root": dict(retained_root_fixing=True, root_heuristics=True),
    "retained_refit": dict(retained_root_fixing=True, root_heuristics=True,
                           root_refit_sweeps=2),
    "all": dict(node_separation=True, clique_cuts=True, path_cuts=True, mir_cuts=True, gmi_cuts=True, node_selection="hybrid",
                plunge_limit=20, branching_score="highs", rins_interval=2, root_heuristics=True,
                mixed_root_rounds=2, restart_fixing_rate=0.01),
}


FOUNDATION_ROOT = {
    'one_sided_mip': True,
    'gmi_cuts': True,
    'mir_cuts': True,
    'flow_cover_cuts': True,
    'clique_cuts': True,
    'mixed_integer_cover_cuts': True,
    'implied_bound_cuts': True,
    'path_cuts': True,
    'path_cut_strategy': 'transformed',
    'probing_affine_bounds': True,
    'root_cut_time_share': 0.15,
    'mip_cut_rounds': 32,
    'mip_cut_limit': 48,
    'root_cut_smooth_progress': True,
    'root_cut_propagation': True,
    'root_cut_progress': 1e-05,
    'root_cut_family_quota': True,
    'single_row_cover_cuts': True,
    'gmi_support_recovery': True,
}

FOUNDATION_PRIMAL = {
    'one_sided_mip': True,
    'feasibility_jump': True,
    'feasibility_jump_sweep': True,
    'feasibility_jump_steps': 20000,
    'preroot_trivial_points': True,
    'root_random_rounds': 8,
    'root_heuristics': True,
    'heuristic_lp_calls': 4,
    'root_heuristic_pivot_limit': 4096,
    'heuristic_effort': 0.05,
    'submip_backoff': True,
    'full_heuristic_submip': True,
    'heuristic_shared_work': True,
    'sweep_neighborhood_repair': True,
    'root_incumbent_improvement': True,
}

ARMS.update(
    foundation_profile={"profile": "foundation", "mip_diagnostics": True},
    foundation_root=FOUNDATION_ROOT | {"mip_diagnostics": True},
    foundation_primal=FOUNDATION_PRIMAL | {"mip_diagnostics": True},
    foundation_combined=FOUNDATION_ROOT | FOUNDATION_PRIMAL
    | {"mip_diagnostics": True, "mip_plateau_tolerance": 1e-7},
    foundation_experimental=FOUNDATION_ROOT | FOUNDATION_PRIMAL
    | {"mip_diagnostics": True, "mip_plateau_tolerance": 1e-7,
       "path_cover_cuts": True, "path_cut_range_recovery": True,
       "propagated_row_enumeration": True, "fixed_column_row_folding": True,
       "root_binary_pump": True},
)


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


def model_of(data):
    sense, objective, lower, upper, kinds, rows = data
    indptr, indices, values = [0], [], []
    for _, _, terms in rows:
        for j in sorted(terms):
            indices.append(j)
            values.append(terms[j])
        indptr.append(len(indices))
    return Model(objective=objective, lower=lower, upper=upper,
                 row_lower=[lo for lo, _, _ in rows], row_upper=[hi for _, hi, _ in rows],
                 indptr=indptr, indices=indices, values=values, kinds=kinds, sense=sense)


def add_parallel_columns(data, rng, scaled=False):
    """Plant exact pairs and a cost near miss while retaining the old points."""
    sense, objective, lower, upper, kinds, rows = data
    columns = sorted({j for _, _, terms in rows for j, coefficient in terms.items() if coefficient})
    for copy, column in enumerate(rng.sample(columns, min(3, len(columns)))):
        scales = (-3., -2., -0.5, 0.5, 2., 3.) if scaled else (-1., 1.)
        direction = rng.choice(scales)
        new = len(objective)
        cost = objective[column] * direction
        if copy == 2:
            cost += 2. ** -20
        objective.append(cost)
        lower.append(0. if kinds[column] == "binary" else -2.)
        upper.append(1. if kinds[column] == "binary" else 2.)
        kinds.append(kinds[column])
        for _, _, terms in rows:
            if column in terms:
                terms[new] = direction * terms[column]
    return sense, objective, lower, upper, kinds, rows


def add_dominated_columns(data, rng):
    """Duplicate binary choices with a higher cost and a certified conflict."""
    sense, objective, lower, upper, kinds, rows = data
    binaries = [j for j, kind in enumerate(kinds) if kind == "binary"]
    for copy, column in enumerate(rng.sample(binaries, min(2, len(binaries)))):
        new = len(objective)
        sign = 1. if sense == "minimize" else -1.
        for _, _, terms in rows:
            if column in terms:
                terms[new] = terms[column]
        objective.append(objective[column] + sign * 0.5)
        lower.append(0.)
        upper.append(1.)
        kinds.append("binary")
        rows.append((-math.inf, 1., {column: 1., new: 1.}))
        if copy == 1:
            # Moving to the cheaper column can hit an additional row side.
            extra = next(j for j in binaries if j != column)
            rows.append((-math.inf, 1., {column: 1., extra: 1.}))
    return sense, objective, lower, upper, kinds, rows


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--cases", type=int, default=300)
    parser.add_argument("--seed", type=int, default=1)
    parser.add_argument("--arms", nargs="*", default=list(ARMS))
    parser.add_argument("--parallel-columns", action="store_true", help="plant matching and opposite columns")
    parser.add_argument("--scaled-columns", action="store_true", help="plant proportional columns")
    parser.add_argument("--dominated-columns", action="store_true", help="plant dominated binary choices")
    args = parser.parse_args()
    banner_to_stderr()
    rng = random.Random(args.seed)
    wrong, statuses, diagnostics, conflicts, unverified = [], {}, {}, [], 0
    for case in range(args.cases):
        data = generate(rng)
        if args.parallel_columns or args.scaled_columns:
            data = add_parallel_columns(data, rng, args.scaled_columns)
        if args.dominated_columns:
            data = add_dominated_columns(data, rng)
        sense = data[0]
        model = model_of(data)
        (reference, optimum), conflict = reference_answer(model, sense, data)
        if conflict:
            conflicts.append(dict(case=case, highs=conflict, reference=[reference, optimum]))
        unverified += reference == "unverified"
        for arm in args.arms:
            settings = dict(ARMS[arm], component_threads=1, node_limit=20_000)
            r = solve(model, backend="native", options=Options(threads=1),
                      backend_options=settings if "profile" in settings else NativeOptions(**settings))
            key = f"{arm}:{reference}->{r.status}"
            statuses[key] = statuses.get(key, 0) + 1
            for k, v in dict(r.backend.effective_options).items():
                if k in ("diagnostics.clique_cuts", "diagnostics.rins_found", "diagnostics.path_cuts",
                         "diagnostics.path_aggregates", "diagnostics.path_affine_slacks",
                         "diagnostics.path_complements", "diagnostics.path_exact_work",
                         "diagnostics.restarts", "diagnostics.node_cuts_added",
                         "diagnostics.node_cuts_retired", "diagnostics.node_cut_propagated",
                         "diagnostics.implications_stored", "diagnostics.implication_bounds",
                         "diagnostics.clique_propagation_bounds", "diagnostics.propagation_conflicts_learned",
                         "diagnostics.parallel_rows_merged", "diagnostics.parallel_columns_merged",
                         "diagnostics.parallel_columns_scaled",
                         "diagnostics.dominated_columns_fixed",
                         "diagnostics.dominated_column_tests",
                         "diagnostics.retained_root_tests", "diagnostics.retained_root_certificates",
                         "diagnostics.retained_root_fixings", "diagnostics.retained_root_sweeps",
                         "diagnostics.monotone_columns_fixed",
                         "diagnostics.doubletons", "diagnostics.aggregations",
                         "diagnostics.implied_integers", "diagnostics.small_binary_rows_enumerated",
                         "diagnostics.adaptive_probe_degenerate_nodes",
                         "diagnostics.root_heuristic_pivots",
                         "diagnostics.adaptive_submip_calls", "diagnostics.adaptive_rens_calls",
                         "diagnostics.tree_restarts", "diagnostics.tree_restart_fixed_integers",
                         "diagnostics.tree_restart_progress_checks",
                         "diagnostics.tree_restart_progress_votes",
                         "diagnostics.tree_restart_progress_restarts",
                         "diagnostics.node_selections_plunge", "diagnostics.node_selections_hybrid"):
                    diagnostics[f"{arm}:{k[12:]}"] = diagnostics.get(f"{arm}:{k[12:]}", 0) + int(v)
            issue = problem(sense, reference, optimum, r)
            if issue:
                wrong.append(dict(case=case, arm=arm, problem=issue))
    print(json.dumps(dict(cases=args.cases, seed=args.seed, parallel_columns=args.parallel_columns,
                          scaled_columns=args.scaled_columns,
                          dominated_columns=args.dominated_columns,
                          wrong=len(wrong), examples=wrong[:10],
                          highs_presolve_conflicts=conflicts, unverified_references=unverified,
                          activity=dict(sorted(diagnostics.items())), statuses=dict(sorted(statuses.items())))))
    return 1 if wrong else 0


if __name__ == "__main__":
    sys.exit(main())
