"""Tiny mixed models with exactly representable data, and their freezing.

The structure follows `benchmarks/gtoc12/validate_proofs.py`: exactly-one
binary groups, general integers, big-M links to continuous columns and
knapsack rows, with a known feasible start (all continuous columns zero).
Every number is an integer or a multiple of 1/4 (1/2 for big-M), so it is a
double, prints as a short exact decimal and reads back as the same rational.

    python models.py freeze --seed 27 --name A --out models/A.json
    python models.py freeze --seed 25 --name D --integer-only --out models/D.json

`capture.py scan` finds seeds whose solves take each kind of decision.
"""
import argparse
from fractions import Fraction
import json
from pathlib import Path

import numpy as np

HERE = Path(__file__).resolve().parent


def quarter(v):
    return round(float(v) * 4) / 4


def instance(seed, integer_only=False):
    rng = np.random.default_rng(seed)
    sizes = rng.integers(3, 5, int(rng.integers(3, 5)))
    nb, nz = int(sizes.sum()), int(rng.integers(1, 3))
    ny = 0 if integer_only else int(rng.integers(2, 5))
    n = nb + nz + ny
    kinds = ["binary"] * nb + ["integer"] * nz + ["continuous"] * ny
    lower = [0.0] * n
    upper = [1.0] * nb + [float(v) for v in rng.integers(2, 6, nz)] + \
        [quarter(v) for v in rng.uniform(4, 12, ny)]
    x = [0.0] * n
    rows, rl, ru = [], [], []
    start = 0
    for size in sizes:
        x[start + int(rng.integers(size))] = 1.0
        rows.append({j: 1.0 for j in range(start, start + size)})
        rl.append(1.0), ru.append(1.0)
        start += size
    for k in range(nz):
        x[nb + k] = float(rng.integers(0, int(upper[nb + k]) + 1))
    for i in range(ny):  # y_i <= sum M_k x_k over a few binaries; the start keeps y = 0
        row = {nb + nz + i: 1.0}
        for j in rng.choice(nb, size=int(rng.integers(2, 4)), replace=False):
            row[int(j)] = -round(float(rng.uniform(2, 9)) * 2) / 2
        rows.append(row), rl.append(None), ru.append(0.0)
    for _ in range(int(rng.integers(3, 6))):
        row = {}
        for j in range(nb + nz):
            if rng.random() < 0.3:
                row[j] = float(rng.integers(1, 9))
        for j in range(nb + nz, n):
            if rng.random() < 0.5:
                row[j] = quarter(rng.uniform(0.5, 3))
        if not row:
            continue
        activity = sum(c * x[j] for j, c in row.items())
        rows.append(row), rl.append(None), ru.append(activity + quarter(rng.uniform(0, 5)))
    if integer_only:
        c = [float(v) for v in rng.integers(-3, 9, nb)] + [float(v) for v in rng.integers(-4, 5, nz)]
    else:
        c = [float(v) for v in rng.integers(-3, 9, nb)] + [float(v) for v in rng.integers(-4, 5, nz)] + \
            [-quarter(v) for v in rng.uniform(1, 6, ny)]
    indptr, indices, values = [0], [], []
    for row in rows:
        for j in sorted(row):
            indices.append(j), values.append(row[j])
        indptr.append(len(indices))
    model = dict(sense="minimize", objective=c, lower=lower, upper=upper, kinds=kinds,
                 row_lower=rl, row_upper=ru, indptr=indptr, indices=indices, values=values,
                 start=x)
    check_dyadic(model)
    return model


def check_dyadic(model):
    for key in ("objective", "lower", "upper", "row_lower", "row_upper", "values", "start"):
        for v in model[key]:
            if v is None:
                continue
            f = Fraction(v)
            assert f.denominator in (1, 2, 4), (key, v)
            assert float(f) == v and abs(f) < 2 ** 24, (key, v)


def native_model(model):
    from lp_ip_craft import Model
    inf = float("inf")
    return Model(objective=model["objective"], lower=model["lower"], upper=model["upper"],
                 row_lower=[-inf if v is None else v for v in model["row_lower"]],
                 row_upper=[inf if v is None else v for v in model["row_upper"]],
                 indptr=model["indptr"], indices=model["indices"], values=model["values"],
                 kinds=model["kinds"], sense=model["sense"])


def scipy_optimum(model):
    from scipy.optimize import Bounds, LinearConstraint, milp
    from scipy.sparse import csr_matrix
    n, m = len(model["objective"]), len(model["row_lower"])
    a = csr_matrix((model["values"], model["indices"], model["indptr"]), shape=(m, n))
    inf = np.inf
    r = milp(model["objective"], integrality=[int(k != "continuous") for k in model["kinds"]],
             bounds=Bounds(model["lower"], model["upper"]),
             constraints=LinearConstraint(a, [-inf if v is None else v for v in model["row_lower"]],
                                          [inf if v is None else v for v in model["row_upper"]]),
             options={"mip_rel_gap": 0.})
    assert r.status == 0, r.message
    return r.fun, r.x


def main():
    parser = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
    sub = parser.add_subparsers(dest="command", required=True)
    freeze = sub.add_parser("freeze")
    freeze.add_argument("--seed", type=int, required=True)
    freeze.add_argument("--name", required=True)
    freeze.add_argument("--integer-only", action="store_true")
    freeze.add_argument("--out", required=True)
    args = parser.parse_args()
    model = instance(args.seed, args.integer_only)
    model = dict(name=args.name, seed=args.seed, integer_only=args.integer_only, **model)
    Path(args.out).write_text(json.dumps(model, indent=1) + "\n")


if __name__ == "__main__":
    main()
