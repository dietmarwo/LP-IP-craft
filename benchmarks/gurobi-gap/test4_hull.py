"""Group exact copies of PGLib-UC unit trajectories for one- and two-hour views.

The tuple of variable metadata, linking-row coefficients and local row multisets
certifies interchangeability. An integer count selects copies of each discrete
trajectory. A scaled continuous point in its polyhedron is the sum of their
dispatches. Dividing by a positive count recovers identical feasible schedules
for that many units. Finite proven bounds force zero dispatch at zero count.

The reformulation uses exact rational arithmetic to produce binary64 arrays.
A coefficient requiring multiple binary64 terms is split across equal columns.
"""

import argparse
import hashlib
from importlib import import_module
import json
import math
from fractions import Fraction as F
from pathlib import Path
from time import perf_counter

import test2
from test4 import audit
from collections import Counter, defaultdict
from itertools import product
from test2_windows import sparse_rows


def verified_blocks(spec, names, mapping, include_singletons=False):
    groups = defaultdict(dict)
    for j, name in enumerate(names["columns"]):
        label = mapping.get(name, "")
        if "[" not in label:
            continue
        family, fields = label[:-1].split("[")
        unit, *sub = fields.split(",")
        groups[unit][(family, *sub)] = j
    groups = {k: v for k, v in groups.items() if any(key[0] == "ug" for key in v)}
    owner = {j: g for g, v in groups.items() for j in v.values()}
    local = defaultdict(list)
    linking = defaultdict(list)
    for i, row in enumerate(sparse_rows(spec)):
        owners = {owner.get(j) for j in row}
        if len(owners) == 1 and None not in owners:
            local[next(iter(owners))].append(
                (spec["row_lower"][i], spec["row_upper"][i], row)
            )
        else:
            for j, val in row.items():
                linking[j].append((i, val))
    types = defaultdict(list)
    for g, v in groups.items():
        inv = {j: k for k, j in v.items()}
        sig1 = tuple(
            sorted(
                (
                    k,
                    spec["kinds"][j],
                    spec["variable_lower"][j],
                    spec["variable_upper"][j],
                    spec["objective"][j],
                    tuple(linking[j]),
                )
                for k, j in v.items()
            )
        )
        sig2 = frozenset(
            Counter(
                (l, u, tuple(sorted((inv[j], a) for j, a in row.items())))
                for l, u, row in local[g]
            ).items()
        )
        types[sig1, sig2].append(g)
    return [
        tuple(groups[g] for g in gs)
        for gs in types.values()
        if include_singletons or len(gs) > 1
    ]


def patterns(d, rows, group):
    keys = [k for k, j in group.items() if d["kinds"][j] != "continuous"]
    js = [group[k] for k in keys]
    if len(js) > 16 or any(
        d["variable_lower"][j] != 0 or d["variable_upper"][j] != 1 for j in js
    ):
        raise ValueError(
            "Short-horizon hull requires at most 16 binary columns per local unit"
        )
    support = set(js)
    index = {j: i for i, j in enumerate(js)}
    cons = [
        (l, u, [(index[j], int(v)) for j, v in row.items()])
        for l, u, row in rows
        if row and set(row) <= support and all(int(v) == v for v in row.values())
    ]
    feasible = []
    for b in product((0, 1), repeat=len(keys)):
        if all(
            (l is None or sum(v * b[i] for i, v in terms) >= l)
            and (u is None or sum(v * b[i] for i, v in terms) <= u)
            for l, u, terms in cons
        ):
            feasible.append(b)
    return keys, feasible


def build(d, names, mapping, merge):
    """Return the count model, a point-lifting function and structural statistics."""
    groups = verified_blocks(d, names, mapping, True)
    if not merge:
        groups = [[v] for g in groups for v in g]
    owners = {
        j: (g, i, key)
        for g, grp in enumerate(groups)
        for i, v in enumerate(grp)
        for key, j in v.items()
    }
    original = list(zip(d["row_lower"], d["row_upper"], sparse_rows(d)))
    spec = dict(
        sense=d["sense"],
        objective_offset=d["objective_offset"],
        objective=[],
        kinds=[],
        variable_lower=[],
        variable_upper=[],
        row_lower=[],
        row_upper=[],
        matrix=dict(indptr=[0], indices=[], values=[]),
    )
    rewrites = []
    aliases = {}
    splits = 0

    def rawvar(k, lo, hi, c):
        j = len(spec["objective"])
        spec["kinds"].append(k)
        spec["objective"].append(c)
        spec["variable_lower"].append(lo)
        spec["variable_upper"].append(hi)
        return j

    def rawrow(l, u, terms):
        a = spec["matrix"]
        for j, c in sorted(terms.items()):
            if c:
                a["indices"].append(j)
                a["values"].append(c)
        a["indptr"].append(len(a["indices"]))
        spec["row_lower"].append(l)
        spec["row_upper"].append(u)

    def expansion(value):
        q = F(value)
        parts = []
        while q:
            v = float(q)
            if (
                not math.isfinite(v)
                or v == 0
                or len(parts) > 24
                or q.denominator & (q.denominator - 1)
            ):
                raise ArithmeticError("coefficient lacks a bounded binary64 expansion")
            parts.append(v)
            q -= F(v)
        return parts or [0.0]

    def copycol(j, k):
        slot = (j, k)
        if slot not in aliases:
            j2 = rawvar(
                "continuous", spec["variable_lower"][j], spec["variable_upper"][j], 0.0
            )
            aliases[slot] = j2
            rawrow(0.0, 0.0, {j: 1.0, j2: -1.0})
        return aliases[slot]

    def var(k, lo, hi, c):
        nonlocal splits
        parts = expansion(c)
        j = rawvar(k, lo, hi, parts[0])
        for i, value in enumerate(parts[1:], 1):
            spec["objective"][copycol(j, i)] = value
            splits += 1
        return j

    def row(l, u, terms):
        nonlocal splits
        terms = {j: c for j, c in terms.items() if c}
        if not terms:
            if (l is not None and l > 0) or (u is not None and u < 0):
                raise ValueError("Infeasible constant row")
            return
        out = {}
        for j, c in terms.items():
            vals = expansion(c)
            out[j] = vals[0]
            for i, v in enumerate(vals[1:], 1):
                out[copycol(j, i)] = v
                splits += 1
        if any(F(float(v)) != v for v in (l, u) if v is not None):
            raise ArithmeticError("Row bound is not exactly representable")
        rawrow(None if l is None else float(l), None if u is None else float(u), out)

    single = {
        j: var(
            d["kinds"][j],
            d["variable_lower"][j],
            d["variable_upper"][j],
            F(d["objective"][j]),
        )
        for j in range(len(d["kinds"]))
        if j not in owners
    }
    local = [[] for g in groups]
    links = []
    for l, u, terms in original:
        ids = {owners.get(j, (None,))[:2] for j in terms}
        if len(ids) == 1 and next(iter(ids))[0] is not None:
            g, i = next(iter(ids))
            if i == 0:
                local[g].append((l, u, terms))
        else:
            links.append((l, u, terms))
    globalrows = [
        Counter({single[j]: F(v) for j, v in terms.items() if j in single})
        for l, u, terms in links
    ]
    total_paths = 0
    for g, grp in enumerate(groups):
        rep = grp[0]
        keys, opts = patterns(d, local[g], rep)
        genpaths = []
        binary = [rep[k] for k in keys]
        for bits in opts:
            # Track exact interval consequences, including singleton cost/output definitions,
            # before forming the perspective polyhedron for a path.
            bounds = {
                j: [
                    None
                    if d["variable_lower"][j] is None
                    else F(d["variable_lower"][j]),
                    None
                    if d["variable_upper"][j] is None
                    else F(d["variable_upper"][j]),
                ]
                for j in rep.values()
            }
            for j, v in zip(binary, bits):
                bounds[j] = [F(v), F(v)]
            valid = True
            for _ in range(8):
                changed = False
                for l, u, terms in local[g]:
                    for rhs, sign in [(u, 1), (None if l is None else -l, -1)]:
                        if rhs is None:
                            continue
                        coeff = {j: F(sign * c) for j, c in terms.items() if c}
                        mins = {
                            j: None
                            if (v := bounds[j][0 if a > 0 else 1]) is None
                            else a * v
                            for j, a in coeff.items()
                        }
                        open_count = sum(v is None for v in mins.values())
                        total = sum(v for v in mins.values() if v is not None)
                        if not open_count and total > F(rhs):
                            valid = False
                            break
                        for j, a in coeff.items():
                            if open_count - (mins[j] is None):
                                continue
                            v = (F(rhs) - total + (mins[j] or 0)) / a
                            ix = 1 if a > 0 else 0
                            old = bounds[j][ix]
                            if (
                                old is None
                                or (a > 0 and v < old)
                                or (a < 0 and v > old)
                            ):
                                bounds[j][ix] = v
                                changed = True
                        if not valid:
                            break
                    if not valid:
                        break
                if not valid or not changed:
                    break
            if not valid:
                continue
            if any(l is None or u is None or l > u for l, u in bounds.values()):
                raise ValueError("unproved finite path box")
            fixed = {
                j: l
                for j, (l, u) in bounds.items()
                if l == u and not (l.denominator & (l.denominator - 1))
            }
            if any(
                (l is not None and sum(F(a) * fixed[j] for j, a in row.items()) < F(l))
                or (
                    u is not None
                    and sum(F(a) * fixed[j] for j, a in row.items()) > F(u)
                )
                for l, u, row in local[g]
                if all(j in fixed for j in row)
            ):
                continue
            mult = var(
                "binary" if len(grp) == 1 else "integer",
                0.0,
                float(len(grp)),
                sum(F(d["objective"][j]) * v for j, v in fixed.items()),
            )
            z = {
                j: var("continuous", None if l < 0 else 0.0, None, F(d["objective"][j]))
                for j, (l, u) in bounds.items()
                if j not in fixed
            }
            for j, k in z.items():
                l, u = bounds[j]
                # Round variable bounds that multiply the count outwards. Original rows
                # remain in the path polyhedron. At count zero these bounds force z=0.
                lower = float(l)
                upper = float(u)
                if F(lower) > l:
                    lower = math.nextafter(lower, -math.inf)
                if F(upper) < u:
                    upper = math.nextafter(upper, math.inf)
                row(0, None, {k: 1, mult: -F(lower)})
                row(None, 0, {k: 1, mult: -F(upper)})
            for l, u, terms in local[g]:
                rest = {z[j]: F(a) for j, a in terms.items() if j in z}
                constant = sum(F(a) * fixed[j] for j, a in terms.items() if j in fixed)
                if not rest:
                    continue
                if l == u:
                    row(0, 0, {**rest, mult: constant - F(l)})
                else:
                    if l is not None:
                        row(0, None, {**rest, mult: constant - F(l)})
                    if u is not None:
                        row(None, 0, {**rest, mult: constant - F(u)})
            for ir, (_, _, terms) in enumerate(links):
                for j in rep.values():
                    if j not in terms:
                        continue
                    if j in z:
                        globalrows[ir][z[j]] += F(terms[j])
                    else:
                        globalrows[ir][mult] += F(terms[j]) * fixed[j]
            genpaths.append((mult, z, fixed))
        total_paths += len(genpaths)
        row(len(grp), len(grp), {mult: 1 for mult, z, f in genpaths})
        rewrites.append((grp, genpaths))
    for (l, u, _), coefs in zip(links, globalrows):
        row(l, u, coefs)

    def lift(p):
        x = [0.0] * len(d["kinds"])
        for j, k in single.items():
            x[j] = p[k]
        for grp, paths in rewrites:
            next_unit = 0
            for k, z, fixed in paths:
                count = round(p[k])
                if abs(count - p[k]) > 1e-7 or count < 0:
                    raise ValueError("nonintegral count")
                if count:
                    for unit in grp[next_unit : next_unit + count]:
                        for key, j in grp[0].items():
                            x[unit[key]] = (
                                float(fixed[j]) if j in fixed else p[z[j]] / count
                            )
                    next_unit += count
            if next_unit != len(grp):
                raise ValueError("Path counts do not sum to the group size")
        return x

    return (
        spec,
        lift,
        dict(
            groups=len(groups),
            paths=total_paths,
            rounded_coefficients=0,
            split_coefficients=splits,
            alias_columns=len(aliases),
            rows=len(spec["row_lower"]),
            columns=len(spec["kinds"]),
        ),
    )


def solve_reference(s, arm, cap, env):
    import numpy as np
    from scipy.sparse import csr_matrix

    if arm == "gurobi":
        import gurobipy as gp
    else:
        import highspy

    n = len(s["kinds"])
    m = len(s["row_lower"])
    bounds = lambda key, edge: np.array([edge if x is None else x for x in s[key]])
    lo = bounds("row_lower", -np.inf)
    hi = bounds("row_upper", np.inf)
    lb = bounds("variable_lower", -np.inf)
    ub = bounds("variable_upper", np.inf)
    a = s["matrix"]
    mat = csr_matrix((a["values"], a["indices"], a["indptr"]), shape=(m, n))
    if arm == "gurobi":
        with gp.Model(env=env) as grb:
            grb.Params.Threads = 1
            grb.Params.Seed = 0
            grb.Params.MIPGap = grb.Params.MIPGapAbs = 0.0
            grb.Params.IntFeasTol = grb.Params.FeasibilityTol = 1e-7
            x = grb.addMVar(
                n,
                lb=lb,
                ub=ub,
                obj=s["objective"],
                vtype=np.array(
                    [
                        {"binary": "B", "continuous": "C", "integer": "I"}[k]
                        for k in s["kinds"]
                    ]
                ),
            )
            eq = lo == hi
            lower = ~eq & np.isfinite(lo)
            upper = ~eq & np.isfinite(hi)
            grb.addMConstr(mat[eq], x, "=", lo[eq])
            grb.addMConstr(mat[lower], x, ">", lo[lower])
            grb.addMConstr(mat[upper], x, "<", hi[upper])
            grb.ObjCon = s["objective_offset"]
            grb.update()
            grb.Params.TimeLimit = max(0.0, cap - perf_counter())
            t = perf_counter()
            grb.optimize()
            return dict(
                status={
                    gp.GRB.OPTIMAL: "optimal",
                    gp.GRB.TIME_LIMIT: "time_limit",
                    gp.GRB.INFEASIBLE: "infeasible",
                    gp.GRB.INF_OR_UNBD: "infeasible_or_unbounded",
                    gp.GRB.UNBOUNDED: "unbounded",
                }.get(grb.Status, str(grb.Status)),
                solve_seconds=perf_counter() - t,
                nodes=int(grb.NodeCount),
                bound=grb.ObjBound,
                point=x.X.tolist() if grb.SolCount else None,
            )
    h = highspy.Highs()
    for k, v in dict(
        output_flag=False,
        threads=1,
        mip_abs_gap=0.0,
        mip_rel_gap=0.0,
        mip_feasibility_tolerance=1e-7,
        random_seed=0,
    ).items():
        h.setOptionValue(k, v)
    h.addVars(n, lb, ub)
    idx = np.arange(n, dtype=np.int32)
    h.changeColsCost(n, idx, np.array(s["objective"]))
    i = idx[[k != "continuous" for k in s["kinds"]]]
    h.changeColsIntegrality(len(i), i, np.ones(len(i), dtype=np.uint8))
    h.changeObjectiveOffset(s["objective_offset"])
    h.addRows(m, lo, hi, mat.nnz, mat.indptr, mat.indices, mat.data)
    h.setOptionValue("time_limit", max(0.0, cap - perf_counter()))
    t = perf_counter()
    h.run()
    tm = perf_counter() - t
    info = h.getInfo()
    sol = h.getSolution()
    return dict(
        status={
            highspy.HighsModelStatus.kOptimal: "optimal",
            highspy.HighsModelStatus.kTimeLimit: "time_limit",
            highspy.HighsModelStatus.kInfeasible: "infeasible",
            highspy.HighsModelStatus.kUnbounded: "unbounded",
            highspy.HighsModelStatus.kUnboundedOrInfeasible: "infeasible_or_unbounded",
        }.get(h.getModelStatus(), h.modelStatusToString(h.getModelStatus())),
        solve_seconds=tm,
        nodes=info.mip_node_count,
        bound=info.mip_dual_bound,
        point=sol.col_value if sol.value_valid else None,
    )


def one(path, arm, rep, seconds):
    env = None
    if arm != "native":
        import_module("numpy")
        import_module("scipy.sparse")
    if arm == "highs":
        import_module("highspy")
    if arm == "gurobi":
        import gurobipy

        env = gurobipy.Env(empty=True)
        env.setParam("OutputFlag", 0)
        env.start()
    try:
        t = perf_counter()
        content = path.read_bytes()
        d, n = test2.parse_mps(content.decode("ascii"))
        if not path.stem.endswith(("-1h", "-2h")):
            raise ValueError("Expected a 1h or 2h export")
        if d["sense"] != "minimize":
            raise ValueError("Expected a cost minimization")
        mapping = json.loads(path.with_suffix(".columns.json").read_bytes())
        spec, lift, stats = build(d, n, mapping, True)
        ready = perf_counter()
        if arm == "native":
            r = test2.native(
                "open",
                path.stem,
                spec,
                {},
                None,
                max(0.0, seconds - (ready - t)),
                None,
                False,
                {"dual_cutoff_interval": 2},
            )
        else:
            r = solve_reference(spec, arm, t + seconds, env)
        p = r.pop("point")
        original = lift(p) if p is not None else None
        elapsed = perf_counter() - t
        cost, residual = audit(d, original)
        # Reference solvers can return infinite sentinel bounds at a time limit.
        bound = test2.finite(r["bound"])
        checked = (
            cost is not None
            and residual <= 1e-7
            and r["status"] == "optimal"
            and elapsed <= seconds
            and bound is not None
            and math.isclose(bound, cost, rel_tol=1e-7, abs_tol=1e-6)
        )
        return dict(
            case=path.stem,
            arm=arm,
            rep=rep,
            sha256=hashlib.sha256(content).hexdigest(),
            seconds=elapsed,
            setup_seconds=ready - t,
            solve_seconds=r["solve_seconds"],
            status=r["status"],
            nodes=r["nodes"],
            bound=bound,
            objective=cost,
            residual=residual,
            proof=checked,
            stats=stats,
        )
    finally:
        if env is not None:
            env.dispose()


if __name__ == "__main__":
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument("mps", type=Path)
    p.add_argument("arm", choices=["native", "gurobi", "highs"])
    p.add_argument("--rep", type=int, default=0)
    p.add_argument("--seconds", type=float, default=15.0)
    a = p.parse_args()
    print(json.dumps(one(a.mps, a.arm, a.rep, a.seconds), allow_nan=False))
