"""Compare two LP providers and optional program-based cover repair on route pools.

Development benchmark only. Requires vrp-craft with the VRPDDP bindings,
lp-ip-craft from this checkout, highspy, NumPy and SciPy. Supply original
generated VRPDDP JSON files. No routing dependency is added to the library.
"""
import argparse
import hashlib
import json
import time
from pathlib import Path

import highspy as hs
import numpy as np
from scipy.sparse import csc_matrix

import lp_ip_craft as lp
from vrp_craft import vrpddp as vrp


def pool(data, seed, iterations, max_columns):
    instance = vrp._instance(data)
    incumbent, routes, _ = vrp._run_native(
        instance, None, dict(workers=1, time_limit=None, seed=seed,
                             iterations=iterations, pool_limit=max_columns)
    )
    # Incumbent supports come first and remain in every prefix.
    warm = [r[1:-1] for r in incumbent["routes"]]
    unique = {}
    for route in warm + list(routes):
        key = tuple(sorted(route))
        value = (vrp._route_cost(instance, route), list(route))
        if key not in unique or value < unique[key]:
            unique[key] = value
    costs, paths = zip(*unique.values())
    ptr = np.r_[0, np.cumsum([len(key) for key in unique])]
    rows = [i - 1 for key in unique for i in key]
    a = csc_matrix((np.ones(len(rows)), rows, ptr),
                   shape=(2 * instance.n, len(unique)))
    return a, np.array(costs, dtype=float), paths, list(range(len(warm)))


def master(a, c, integer=False):
    h = hs.Highs()
    for key, value in (("threads", 1), ("output_flag", False), ("mip_rel_gap", 0.)):
        assert h.setOptionValue(key, value) == hs.HighsStatus.kOk
    m, n = a.shape
    b = np.ones(m)
    assert h.addRows(m, b, b, 0, [0], [], []) == hs.HighsStatus.kOk
    add(h, a, c, integer)
    return h


def add(h, a, c, integer=False):
    n = len(c)
    upper = np.full(n, 1. if integer else np.inf)
    assert h.addCols(n, c, np.zeros(n), upper, a.nnz, a.indptr,
                     a.indices, a.data) == hs.HighsStatus.kOk
    if integer:
        assert h.changeColsIntegrality(n, np.arange(n, dtype=np.int32),
                                       np.ones(n, dtype=np.uint8)) == hs.HighsStatus.kOk


def remaining(end):
    left = end - time.perf_counter()
    if left <= 0:
        raise TimeoutError("exhausted master allowance")
    return left


def pricing(a, c, split, native, end):
    m, n = a.shape
    if native:
        csr = a[:, :split].tocsr()
        model = lp.Model(objective=c[:split].tolist(), lower=[0.] * split,
                         upper=[float("inf")] * split, kinds=["continuous"] * split,
                         row_lower=[1.] * m, row_upper=[1.] * m, sense="minimize",
                         indptr=csr.indptr.tolist(), indices=csr.indices.tolist(),
                         values=csr.data.tolist())
        with lp.LpSession(model) as session:
            r = session.solve(lp.SessionLimits(time_limit_seconds=remaining(end)))
            if r.result.status == "time_limit":
                raise TimeoutError("session pricing timed out")
            if r.result.status != "optimal":
                raise RuntimeError(r.result.status)
            if split < n:
                cols = [lp.SessionColumn(j, a.indices[a.indptr[j]:a.indptr[j + 1]].tolist(),
                                         [1.] * int(a.indptr[j + 1] - a.indptr[j]), float(c[j]))
                        for j in range(split, n)]
                session.apply([lp.AppendColumns(cols)], r.revision)
                r = session.solve(lp.SessionLimits(time_limit_seconds=remaining(end)))
            if r.result.status == "time_limit":
                raise TimeoutError("session repricing timed out")
            if r.result.status != "optimal" or r.result.duals is None:
                raise RuntimeError(r.result.status)
            x = np.array(r.result.candidate)
            y = np.array(r.result.duals.row_duals)
            reuse = str(r.reuse)
    else:
        h = master(a[:, :split], c[:split])
        for j in range(1 + int(split < n)):
            if j:
                add(h, a[:, split:], c[split:])
            h.setOptionValue("time_limit", remaining(end))
            h.run()
            if h.getModelStatus() == hs.HighsModelStatus.kTimeLimit:
                raise TimeoutError("HiGHS pricing timed out")
            if h.getModelStatus() != hs.HighsModelStatus.kOptimal:
                raise RuntimeError(str(h.getModelStatus()))
        sol = h.getSolution()
        x, y = np.array(sol.col_value), np.array(sol.row_dual)
        reuse = "highspy"
    rc = c - a.T @ y
    if not (np.isfinite(x).all() and np.isfinite(y).all() and min(x) >= -1e-6
            and max(abs(a @ x - 1)) <= 1e-6 and min(rc) >= -1e-5
            and abs(c @ x - y.sum()) <= 1e-5 * max(1., abs(c @ x))):
        raise ValueError("inconsistent LP solution")
    return x, y, rc, reuse


def checked(data, paths, selected, cost):
    solution = vrp._encode_solution(vrp._instance(data), [paths[j] for j in selected])
    value = vrp.validate_solution(data, solution)
    if abs(cost - value) > 1e-6:
        raise ValueError("recomputed cost differs")
    return value


def run(data, seed, native, policy, args):
    start = time.perf_counter()
    a, c, paths, warm = pool(data, seed, args.iterations, args.max_columns)
    m, n = a.shape
    digest = hashlib.sha256(json.dumps(paths).encode()).hexdigest()
    best = checked(data, paths, warm, sum(c[warm]))
    pricing_start = time.perf_counter()
    end = pricing_start + args.seconds
    record = dict(pool_sha256=digest, columns=n, rows=m, seed=seed,
                  native_lp=native, program=policy, initial=best,
                  generator_s=pricing_start-start)
    try:
        x, y, rc, reuse = pricing(a, c, max(len(warm), n // 2), native, end)
        record.update(lp_s=time.perf_counter()-pricing_start, lp_value=float(c @ x), reuse=reuse)
        if policy:
            spec = (Path(__file__).resolve().parents[1] / "partition_program/policies/priced.json").read_text()
            program = lp.compile_heuristic(spec, cache=False)
            snapshot = lp.PartitionSnapshot(digest, 1, list(range(m)), list(range(n)),
                                             a.indptr.tolist(), a.indices.tolist(),
                                             c.tolist(), warm)
            result = lp.solve_partition(
                snapshot, prices=y.tolist(), lp_primal=x.tolist(), feature_revision=(digest, 1),
                seed=seed, heuristic=program,
                limits=lp.PartitionLimits(time_limit_seconds=min(0.15, remaining(end) / 4)))
            value = checked(data, paths, result.selected_ids, result.objective)
            if value < best:
                warm, best = result.selected_ids, value
            record.update(after_program=best, program_stop=result.stop_reason)
        # The same checked fallback, feature screen and MIP solver in all arms.
        keep = set(warm) | set(np.flatnonzero(x > 1e-7))
        for j in np.argsort(rc, kind="stable"):
            if len(keep) >= args.active:
                break
            keep.add(int(j))
        active = sorted(keep)
        h = master(a[:, active], c[active], integer=True)
        z = np.zeros(n)
        z[list(warm)] = 1.
        assert h.setSolution(len(active), np.arange(len(active), dtype=np.int32),
                             z[active]) == hs.HighsStatus.kOk
        h.setOptionValue("time_limit", remaining(end))
        h.run()
        sol = h.getSolution()
        record.update(status=str(h.getModelStatus()), active=len(active))
        if sol.value_valid:
            ids = [j for j, value in zip(active, sol.col_value) if value > .5]
            best = min(best, checked(data, paths, ids, h.getObjectiveValue()))
    except TimeoutError:
        record["status"] = "budget_exhausted"
    record.update(cost=best, elapsed_s=time.perf_counter()-start,
                  master_s=time.perf_counter()-pricing_start)
    return record


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("instances", nargs="+", type=Path)
    parser.add_argument("--seconds", type=float, default=2.)
    parser.add_argument("--iterations", type=int, default=100)
    parser.add_argument("--max-columns", type=int, default=2000)
    parser.add_argument("--active", type=int, default=800)
    parser.add_argument("--seeds", nargs="+", type=int, default=[41, 59])
    args = parser.parse_args()
    for instance in args.instances:
        data = json.loads(instance.read_text())
        for i, seed in enumerate(args.seeds):
            reference = None
            arms = [(False, False), (True, False), (False, True), (True, True)]
            for native, policy in (arms if i % 2 == 0 else reversed(arms)):
                record = run(data, seed, native, policy, args)
                if reference is None:
                    reference = record
                if record["pool_sha256"] != reference["pool_sha256"]:
                    raise RuntimeError("unmatched route pools")
                if "lp_value" in record and "lp_value" in reference:
                    assert np.isclose(record["lp_value"], reference["lp_value"], rtol=1e-7)
                print(json.dumps(dict(instance=instance.name, **record)), flush=True)


if __name__ == "__main__":
    main()
