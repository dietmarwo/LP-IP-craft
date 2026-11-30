"""Check the native proof-search options against SciPy's MILP optimum.

Each random model has exactly-one binary groups, general integers, big-M
links to continuous columns and knapsack rows, and a known feasible point
that is passed as the start. A second mode starts from the oracle's optimum,
so every proof rule fires as early as possible. The `all` profile forces
every proof option on, including a cutoff check after every simplex pivot;
`gtoc12` is the 44-asteroid profile in `profiles/suggestions.json`.

A failure is a wrong status, a wrong or infeasible optimum, or a returned
bound past the oracle's optimum. The `all` profile must also exercise the
simplex cutoff, probe proofs, cutoff clauses and root probes at least once.

    python benchmarks/gtoc12/validate_proofs.py [--cases 120] [--seed 1]
"""
import argparse
import json
import math
import os
from pathlib import Path
import sys

import numpy as np
from scipy.optimize import Bounds as ScipyBounds, LinearConstraint, milp

from lp_ip_craft import Model, NativeOptions, Options, solve

HERE = Path(__file__).resolve().parent
ALL = dict(
    branch_probe_actual_work=True, branch_probe_pivot_share=8, branch_probe_proofs=True,
    branch_probe_score=True, scalable_branching=True, reliability_max_probes=1024,
    branch_probe_pivots=64, mixed_fix_trials=64, mixed_fix_depth=0,
    cutoff_pseudocosts=True, dual_cutoff_interval=1, safe_node_pruning=True,
    root_probe_limit=4096, proof_conflict_limit=256, estimated_diving=True,
    dive_node_limit=3, gmi_cuts=True, mir_cuts=True, root_cut_gap=1.0,
    root_cut_progress=0.0001, mip_cut_limit=32, root_refit_sweeps=2,
    root_refit_fraction=0.0, mixed_root_rounds=3,
)
FIRED = ("dual_cutoff_prunes", "probe_proof_prunes", "probe_proof_fixings",
         "conflict_implications", "root_probe_fixed")


def instance(seed):
    rng = np.random.default_rng(seed)
    sizes = rng.integers(3, 7, int(rng.integers(8, 17)))
    nb, nz, ny = int(sizes.sum()), int(rng.integers(2, 6)), int(rng.integers(4, 12))
    n = nb + nz + ny
    integer = np.r_[np.ones(nb + nz, bool), np.zeros(ny, bool)]
    lower = np.zeros(n)
    upper = np.r_[np.ones(nb), rng.integers(2, 7, nz), rng.uniform(4, 12, ny).round(2)]
    x = np.zeros(n)
    rows, rl, ru, start = [], [], [], 0
    for size in sizes:
        x[start + rng.integers(size)] = 1
        row = np.zeros(n)
        row[start:start + size] = 1
        rows.append(row), rl.append(1.), ru.append(1.)
        start += size
    x[nb:nb + nz] = rng.integers(0, upper[nb:nb + nz] + 1)
    for i in range(ny):  # y_i <= M * (selected choices); the start keeps y = 0
        row = np.zeros(n)
        row[nb + nz + i] = 1
        picks = rng.choice(nb, size=int(rng.integers(2, 6)), replace=False)
        row[picks] = -rng.uniform(2, 9, len(picks)).round(1)
        rows.append(row), rl.append(-math.inf), ru.append(0.)
    for _ in range(int(rng.integers(4, 10))):
        row = np.where(rng.random(n) < 0.25, rng.integers(1, 9, n), 0).astype(float)
        row[nb + nz:] = np.where(rng.random(ny) < 0.4, rng.uniform(0.5, 3, ny).round(1), 0)
        rows.append(row), rl.append(-math.inf), ru.append(row @ x + rng.uniform(0, 6))
    c = np.r_[rng.integers(-3, 9, nb), rng.integers(-4, 5, nz),
              -rng.uniform(1, 6, ny).round(1)].astype(float)
    return np.array(rows), c, lower, upper, np.array(rl), np.array(ru), integer, x


def oracle(a, c, lower, upper, rl, ru, integer):
    r = milp(c, integrality=integer.astype(int), bounds=ScipyBounds(lower, upper),
             constraints=LinearConstraint(a, rl, ru), options={"mip_rel_gap": 0.})
    if r.status != 0:
        raise RuntimeError(f"oracle status {r.status}")
    return r.fun, r.x


def native(data, start, settings):
    a, c, lower, upper, rl, ru, integer = data
    indptr, indices, values = [0], [], []
    for row in a:
        nz = np.flatnonzero(row)
        indices += [int(j) for j in nz]
        values += [float(row[j]) for j in nz]
        indptr.append(len(indices))
    kinds = ["binary" if k and u == 1 else "integer" if k else "continuous"
             for k, u in zip(integer, upper)]
    m = Model(objective=c, lower=lower, upper=upper, row_lower=rl, row_upper=ru,
              indptr=indptr, indices=indices, values=values, kinds=kinds)
    options = NativeOptions(**dict(settings, time_limit_seconds=20.0, component_threads=1,
                                   node_limit=None, mip_absolute_gap=0.0))
    return solve(m, backend="native", start=start, options=Options(threads=1),
                 backend_options=options)


def main():
    parser = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
    parser.add_argument("--cases", type=int, default=120)
    parser.add_argument("--seed", type=int, default=1)
    args = parser.parse_args()
    profiles = {"all": ALL,
                "gtoc12": json.loads((HERE / "profiles" / "suggestions.json").read_text())}
    report, failures = {}, []
    for name, settings in profiles.items():
        for mode in ("feasible_start", "optimal_start"):
            fired = dict.fromkeys(FIRED, 0)
            nodes = solved = 0
            for seed in range(args.seed, args.seed + args.cases):
                *data, witness = instance(seed)
                reference, xopt = oracle(*data)
                start = witness
                if mode == "optimal_start":
                    start = xopt.copy()
                    start[data[6]] = np.round(start[data[6]])
                r = native(data, start, settings)
                nodes += r.nodes
                stats = r.backend.effective_options
                for key in FIRED:
                    fired[key] += int(stats.get(f"diagnostics.{key}", 0) or 0)
                tol = 1e-6 * (1 + abs(reference))
                case = f"{name}/{mode}/{seed}"
                if r.status != "optimal":
                    failures.append(f"{case}: status {r.status}")
                    continue
                solved += 1
                if not r.evaluation.feasible_candidate:
                    failures.append(f"{case}: infeasible candidate")
                if abs(r.evaluation.objective - reference) > tol:
                    failures.append(f"{case}: {r.evaluation.objective} != {reference}")
                if r.best_bound is not None and r.best_bound > reference + tol:
                    failures.append(f"{case}: bound {r.best_bound} past {reference}")
            if name == "all":
                failures += [f"{name}/{mode}: {k} never fired" for k, v in fired.items()
                             if v == 0 and (k != "root_probe_fixed" or mode == "optimal_start")]
            report[f"{name}/{mode}"] = dict(solved=solved, nodes=nodes, fired=fired)
    print(json.dumps(dict(cases=args.cases, seed=args.seed, report=report,
                          failures=failures), indent=1))
    if failures:
        sys.exit(1)


if __name__ == "__main__":
    os.environ.setdefault("OMP_NUM_THREADS", "1")
    main()
