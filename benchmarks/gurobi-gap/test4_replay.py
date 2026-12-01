"""Independently replay the rejected native child LP, including its stored duals."""

import argparse
import gzip
import json
import struct
from fractions import Fraction
from pathlib import Path

import numpy as np
from scipy.optimize import linprog
from scipy.sparse import csr_matrix, vstack


def read(path):
    opener = gzip.open if path.suffix == ".gz" else open
    with opener(path, "rt") as stream:
        return json.loads(next(stream))


def floats(values):
    return np.array([struct.unpack(">d", bytes.fromhex(v))[0] for v in values])


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("model", type=Path)
    parser.add_argument("node", type=Path)
    args = parser.parse_args()
    model, node = read(args.model), read(args.node)
    c = floats(model["objective"])
    a = csr_matrix(
        (floats(model["values"]), model["indices"], model["indptr"]),
        shape=(len(model["indptr"]) - 1, len(c)),
    )
    x, y, z = (floats(node[k]) for k in ("point", "row_duals", "reduced_costs"))
    lb, ub = (floats(node["box"][k]) for k in ("lower", "upper"))
    lo, hi = (floats(model["rows"][k]) for k in ("lower", "upper"))
    violations = []
    total = Fraction()
    for i, price in enumerate(y):
        if price == 0:
            continue
        activity = sum(
            Fraction(v) * Fraction(x[j]) for j, v in zip(a[i].indices, a[i].data)
        )
        side = lo[i] if price > 0 else hi[i]
        term = Fraction(price) * (activity - Fraction(side))
        violations.append((abs(float(term)), "row", i, price, float(activity), side))
        total += term
    for j, rc in enumerate(z):
        if rc == 0:
            continue
        side = lb[j] if rc > 0 else ub[j]
        term = Fraction(rc) * (Fraction(x[j]) - Fraction(side))
        violations.append((abs(float(term)), "column", j, rc, x[j], side))
        total += term
    eq = lo == hi
    upper, lower = ~eq & np.isfinite(hi), ~eq & np.isfinite(lo)
    ref = linprog(
        c,
        A_eq=a[eq],
        b_eq=hi[eq],
        A_ub=vstack([a[upper], -a[lower]]),
        b_ub=np.r_[hi[upper], -lo[lower]],
        bounds=list(zip(lb, ub)),
        method="highs",
    )
    assert ref.success
    import gurobipy as gp
    import highspy

    h = highspy.Highs()
    h.silent()
    h.addVars(len(c), lb, ub)
    h.changeColsCost(len(c), np.arange(len(c), dtype=np.int32), c)
    h.addRows(len(lo), lo, hi, a.nnz, a.indptr, a.indices, a.data)
    h.setOptionValue("threads", 1)
    h.run()
    assert h.getModelStatus() == highspy.HighsModelStatus.kOptimal
    with gp.Env(empty=True) as env:
        env.setParam("OutputFlag", 0)
        env.start()
        with gp.Model(env=env) as g:
            g.Params.Threads = 1
            cols = g.addMVar(len(c), lb=lb, ub=ub, obj=c)
            g.addMConstr(a[eq], cols, "=", hi[eq])
            g.addMConstr(a[upper], cols, "<", hi[upper])
            g.addMConstr(a[lower], cols, ">", lo[lower])
            g.optimize()
            assert g.Status == gp.GRB.OPTIMAL
            grb = g.ObjVal
    print(
        json.dumps(
            dict(
                node=node["node"],
                depth=node["depth"],
                rows=a.shape[0],
                cols=len(c),
                point_cost=float(c @ x),
                sum_complementarity=float(total),
                largest=sorted(violations, reverse=True)[:8],
                scipy_cost=ref.fun,
                highs_cost=h.getObjectiveValue(),
                gurobi_cost=grb,
            )
        )
    )


if __name__ == "__main__":
    main()
