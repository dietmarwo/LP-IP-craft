"""Check `lp_singleton_columns` against an independent exact vertex oracle.

Each random LP has two free-standing columns x and y in a box and up to six
equality rows `a x + b y + p s_i = r` that each add one singleton column s_i
with its own bounds. Eliminating every s_i leaves a two-dimensional polygon
whose vertices are enumerated in exact rational arithmetic. The native
result must match the exact optimum (or infeasibility), and its candidate
and duals must pass `lp_residuals` on the original LP.

`--shared` adds rows in which some s_i also appear, so those columns are not
singletons. `--control` solves with the option off. The exit status is 1 if
any case is wrong, or if more than `--max-optimal-fallbacks` cases with an
exact optimum fell back to the original LP: on these small integer models a
rejected reconstruction indicates a postsolve error, which the solver's own
check would otherwise hide by re-solving.
"""

import argparse
from collections import Counter
from fractions import Fraction
from itertools import combinations
import json
from math import inf, isclose
from random import Random

import lp_ip_craft as lp


def fixture(rng, doubleton):
    count = rng.randint(1, 6)
    sign = rng.choice((1, -1))
    costs = [rng.randint(-6, 6) for _ in range(count + 2)]
    lower, upper = [-4, -4], [4, 4]
    inequalities = [(1, 0, 4), (-1, 0, 4), (0, 1, 4), (0, -1, 4)]
    pointer, indices, values = [0], [], []
    row_lower, row_upper = [], []
    equations = []
    for i in range(count):
        a, b = rng.choice((-2, -1, 1, 2)), rng.choice((-2, -1, 1, 2))
        if doubleton and i % 2 == 0:
            b = 0
        pivot, rhs = rng.choice((-2, -1, 1, 2)), rng.randint(-8, 8)
        lo, hi = rng.randint(-9, 2), rng.randint(3, 11)
        if rng.randrange(4) == 0:
            lo = -inf
        if rng.randrange(4) == 0:
            hi = inf
        lower.append(lo)
        upper.append(hi)
        if pivot < 0:
            lo, hi = hi, lo
        if hi not in (inf, -inf):
            inequalities.append((-a, -b, pivot * hi - rhs))
        if lo not in (inf, -inf):
            inequalities.append((a, b, rhs - pivot * lo))
        equations.append((a, b, pivot, rhs))
        for j, coefficient in ((0, a), (1, b), (i + 2, pivot)):
            if coefficient:
                indices.append(j)
                values.append(coefficient)
        pointer.append(len(indices))
        row_lower.append(rhs)
        row_upper.append(rhs)
    for a, b, rhs in [(1, 0, 4), (0, 1, 4),
                      (rng.choice((-2, -1, 1, 2)), rng.choice((-2, -1, 1, 2)), rng.randint(-9, 10))]:
        for j, coefficient in enumerate((a, b)):
            if coefficient:
                indices.append(j)
                values.append(coefficient)
        pointer.append(len(indices))
        row_lower.append(-inf)
        row_upper.append(rhs)
        inequalities.append((a, b, rhs))

    if doubleton:
        for i in range(0, count, 2):
            a, b, pivot, rhs = equations[i]
            # Each selected pivot also appears in a separate binding row. Scale
            # the inequality with an exact positive factor before enumeration.
            multiplier = rng.choice((-2, -1, 1, 2))
            limit = rng.randint(-10, 12)
            indices.extend((0, 1, i + 2))
            values.extend((1, 1, multiplier))
            pointer.append(len(indices))
            row_lower.append(-inf)
            row_upper.append(limit)
            orient = 1 if pivot > 0 else -1
            inequalities.append((orient*(pivot-multiplier*a), orient*(pivot-multiplier*b),
                                 orient*(pivot*limit-multiplier*rhs)))

    candidates = []
    for (a, b, c), (d, e, f) in combinations(inequalities, 2):
        determinant = a * e - b * d
        if determinant:
            candidates.append((Fraction(c * e - b * f, determinant), Fraction(a * f - c * d, determinant)))
    vertices = []
    for x, y in candidates:
        if all(a*x + b*y <= c for a, b, c in inequalities):
            tail = [(rhs - a*x - b*y) / pivot for a, b, pivot, rhs in equations]
            vertices.append(sum(v * cost for v, cost in zip((x, y, *tail), costs, strict=True)))
    kinds = ["continuous"] * (count + 2)
    model = lp.Model(sense="minimize" if sign == 1 else "maximize", objective=costs, lower=lower, upper=upper,
                     row_lower=row_lower, row_upper=row_upper, indptr=pointer, indices=indices, values=values, kinds=kinds)
    target = sign * min(sign * value for value in vertices) if vertices else None
    return model, target


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--seed", type=int, default=1)
    parser.add_argument("--cases", type=int, default=1000)
    parser.add_argument("--control", action="store_true")
    parser.add_argument("--max-optimal-fallbacks", type=int, default=0)
    parser.add_argument("--shared", action="store_true",
                        help="add rows that make some candidate columns appear twice")
    args = parser.parse_args()
    rng = Random(args.seed)
    totals = Counter()
    for index in range(args.cases):
        model, target = fixture(rng, args.shared)
        result = lp.solve(model, backend="native", backend_options=lp.NativeOptions(
            lp_singleton_columns=not args.control))
        diagnostics = result.backend.effective_options
        totals["substitutions"] += int(diagnostics.get("diagnostics.lp_singleton_columns", "0"))
        fallback = diagnostics.get("diagnostics.lp_singleton_fallback") == "true"
        totals["fallbacks"] += fallback
        totals["optimal_fallbacks"] += fallback and target is not None
        totals["infeasible_reference" if target is None else "optimal_reference"] += 1
        if target is None:
            valid = result.status == "infeasible"
        elif result.status != "optimal" or not result.evaluation.feasible_candidate:
            valid = False
        else:
            valid = isclose(result.evaluation.objective, float(target), abs_tol=1e-7, rel_tol=1e-9)
            if result.duals is None:
                valid = False
            else:
                audit = lp.lp_residuals(model, result.candidate, result.duals)
                valid &= max(audit.primal, audit.dual_sign, audit.stationarity, audit.duality_gap) <= 1e-7
        if not valid:
            totals["wrong"] += 1
            print(json.dumps({"index": index, "target": None if target is None else str(target),
                              "status": result.status, "candidate": result.candidate, "options": diagnostics}))
    print(json.dumps(dict(seed=args.seed, cases=args.cases, **totals)))
    raise SystemExit(bool(totals["wrong"]) or totals["optimal_fallbacks"] > args.max_optimal_fallbacks)


if __name__ == "__main__":
    main()
