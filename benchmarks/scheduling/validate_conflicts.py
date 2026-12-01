"""Random oracle for `group_conflict_cuts`: native solves against enumeration.

Each model has a few exactly-one groups of binaries and random rows that
link two groups, directly or through a continuous date column defined by a
group equality; some rows touch three groups and are not linking rows. The
data are small dyadic numbers, and the sides are set at or beyond the
activity of a planted assignment, so every model is feasible and many rows
are tight (ties). Every continuous column is a date, so the exact optimum is
found by enumerating the group choices in rational arithmetic. LP-IP-craft
solves each model with `group_conflict_cuts` from a cold start and from the
exact optimum, and once with its defaults (cuts off); every optimum must
equal the exact one. (SciPy's MILP was the first reference; it misjudged a
few of these models, for example calling seed 990078 infeasible.)

    python validate_conflicts.py --cases 300 > conflicts-oracle.json
"""
import argparse
import json
import sys

import numpy as np

TOL = 1e-6


def instance(seed):
    rng = np.random.default_rng(seed)
    groups, n = [], 0
    for _ in range(int(rng.integers(3, 6))):
        size = int(rng.integers(2, 6))
        groups.append(list(range(n, n + size)))
        n += size
    kinds = ["binary"] * n
    lower, upper = [0.0] * n, [1.0] * n
    rows = []  # (terms, lo, hi)
    for g in groups:
        rows.append(([(j, 1.0) for j in g], 1.0, 1.0))
    # Dates: y_g = sum v_j x_j for some groups.
    dates = {}
    for k, g in enumerate(groups):
        if rng.random() < 0.5:
            y = n
            n += 1
            kinds.append("continuous")
            values = [float(v) for v in rng.integers(0, 9, len(g))]
            lower.append(min(values))
            upper.append(max(values))
            rows.append(([(y, 1.0)] + [(j, -v) for j, v in zip(g, values)], 0.0, 0.0))
            dates[k] = y
    # A planted assignment keeps every model feasible; sides are set at or
    # beyond its activity, often exactly at it (ties).
    planted = np.zeros(n)
    for k, g in enumerate(groups):
        planted[int(rng.choice(g))] = 1.0
    for terms, _, _ in rows[len(groups):]:
        y = terms[0][0]
        planted[y] = -sum(c * planted[j] for j, c in terms[1:])
    step = 0.25 if rng.random() < 0.5 else 1.0
    for _ in range(int(rng.integers(2, 7))):
        g, h = rng.choice(len(groups), size=2, replace=False)
        terms = []
        for k in (g, h):
            if k in dates and rng.random() < 0.5:
                terms.append((dates[k], float(rng.choice([-2, -1, 1, 2]))))
            else:
                terms += [(j, step * float(rng.integers(-6, 7))) for j in groups[k]]
        at = sum(c * planted[j] for j, c in terms)
        slack = step * float(rng.integers(0, 3))
        side = rng.random()
        if side < 0.45:
            rows.append((terms, at - slack, np.inf))
        elif side < 0.9:
            rows.append((terms, -np.inf, at + slack))
        else:
            rows.append((terms, at - slack, at + step * float(rng.integers(0, 3))))
    if rng.random() < 0.5:  # a row over three groups
        pick = rng.choice(len(groups), size=min(3, len(groups)), replace=False)
        terms = [(j, float(rng.integers(1, 4))) for k in pick for j in groups[k]]
        rows.append((terms, -np.inf, sum(c * planted[j] for j, c in terms)))
    objective = [float(rng.integers(-5, 6)) if kinds[j] == "binary" else float(rng.integers(-2, 3))
                 for j in range(n)]
    return dict(n=n, kinds=kinds, lower=lower, upper=upper, rows=rows, objective=objective)


def dense(m):
    a = np.zeros((len(m["rows"]), m["n"]))
    for i, (terms, _, _) in enumerate(m["rows"]):
        for j, c in terms:
            a[i, j] += c
    return a


def exact_solve(m):
    """The exact optimum and an optimal point, by enumerating group choices."""
    import itertools
    from fractions import Fraction
    groups = [terms for terms, lo, hi in m["rows"] if lo == hi == 1.0
              and all(m["kinds"][j] == "binary" and c == 1.0 for j, c in terms)]
    groups = [[j for j, _ in g] for g in groups]
    dates = [(terms[0][0], terms[1:]) for terms, lo, hi in m["rows"]
             if lo == hi == 0.0 and m["kinds"][terms[0][0]] == "continuous"]
    best = None
    for choice in itertools.product(*groups):
        x = [Fraction(0)] * m["n"]
        for j in choice:
            x[j] = Fraction(1)
        for y, terms in dates:
            x[y] = -sum(Fraction(c) * x[j] for j, c in terms)
        if any(not (Fraction(lo) <= x[j] <= Fraction(hi)) for j, lo, hi in
               zip(range(m["n"]), m["lower"], m["upper"])):
            continue
        ok = True
        for terms, lo, hi in m["rows"]:
            act = sum(Fraction(c) * x[j] for j, c in terms)
            if (lo != -np.inf and act < Fraction(lo)) or (hi != np.inf and act > Fraction(hi)):
                ok = False
                break
        if ok:
            value = sum(Fraction(c) * v for c, v in zip(m["objective"], x))
            if best is None or value < best[0]:
                best = (value, x)
    if best is None:
        return "infeasible", None, None
    return "optimal", float(best[0]), [float(v) for v in best[1]]


def native_solve(m, start, options):
    from lp_ip_craft import Model, NativeOptions, Options, solve
    a = dense(m)
    indptr, indices, values = [0], [], []
    for row in a:
        nz = np.nonzero(row)[0]
        indices += [int(j) for j in nz]
        values += [float(row[j]) for j in nz]
        indptr.append(len(indices))
    model = Model(objective=m["objective"], lower=m["lower"], upper=m["upper"],
                  row_lower=[r[1] for r in m["rows"]], row_upper=[r[2] for r in m["rows"]],
                  indptr=indptr, indices=indices, values=values, kinds=m["kinds"])
    r = solve(model, backend="native", start=start, options=Options(threads=1),
              backend_options=NativeOptions(time_limit_seconds=30, mip_relative_gap=0.0,
                                            mip_absolute_gap=0.0, **options))
    cuts = int(r.backend.effective_options.get("diagnostics.group_conflict_cuts", 0))
    return r.status, (r.evaluation.objective if r.evaluation else None), cuts


def main():
    parser = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
    parser.add_argument("--cases", type=int, default=300)
    parser.add_argument("--seed", type=int, default=880000)
    args = parser.parse_args()
    failures, with_cuts, statuses = [], 0, {}
    for k in range(args.cases):
        seed = args.seed + k
        m = instance(seed)
        status, best, x = exact_solve(m)
        statuses[status] = statuses.get(status, 0) + 1
        start = x
        on = {"group_conflict_cuts": True}
        runs = [("cold", None, on), ("cuts_off", None, {})]
        if start is not None:
            runs.append(("optimal_start", start, on))
        for label, s, options in runs:
            got, value, cuts = native_solve(m, s, options)
            with_cuts += label == "cold" and cuts > 0
            same = got == status and (best is None or (value is not None and abs(value - best) <= TOL * (1 + abs(best))))
            if not same:
                failures.append(dict(seed=seed, run=label, exact=[status, best], native=[got, value], cuts=cuts))
                print(json.dumps(failures[-1]), file=sys.stderr)
    print(json.dumps(dict(cases=args.cases, seed=args.seed, exact_statuses=statuses,
                          cold_runs_with_cuts=with_cuts, failures=failures), indent=1))
    sys.exit(1 if failures else 0)


if __name__ == "__main__":
    main()
