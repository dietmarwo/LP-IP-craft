#!/usr/bin/env python3
"""Time both kernels on one frozen lectsched-2 child and parent basis."""
import argparse
import ctypes as ct
import gzip
import json
from pathlib import Path
from statistics import median
from time import perf_counter

from serial_primal import read_events, reference_model
from serial_proof import executable, finite
from simplex_ab import evaluate
from stage2 import finite as unbounded


def freeze(trace):
    parent, child = [e for e in read_events(trace) if e["phase"] == "evaluate" and e["level"] == 0][:2]
    unchanged = ("ptr", "idx", "val", "cost", "row_lower", "row_upper", "offset")
    assert all(parent[key] == child[key] for key in unchanged)
    model = reference_model(child)
    model["schema_version"] = "lp-ip.model/1"
    model["kinds"] = ["continuous"] * child["n"]
    for key in ("variable_lower", "variable_upper", "row_lower", "row_upper"):
        model[key] = list(map(finite, model[key]))
    return {
        "name": "lectsched-2", "model": model,
        "basis": parent["col_basis"] + parent["row_basis"],
        "changed_columns": sum(a != b or c != d for a, b, c, d in zip(
            parent["lower"], child["lower"], parent["upper"], child["upper"], strict=True)),
    }


def reference(path, fixture):
    h = ct.CDLL(str(path))
    d, i, p, s = ct.c_double, ct.c_int, ct.c_void_p, ct.c_char_p
    D, I = ct.POINTER(d), ct.POINTER(i)
    signatures = {
        "create": (p, []), "destroy": (None, [p]),
        "setBoolOptionValue": (i, [p, s, i]),
        "setDoubleOptionValue": (i, [p, s, d]),
        "setIntOptionValue": (i, [p, s, i]),
        "setStringOptionValue": (i, [p, s, s]),
        "passLp": (i, [p, i, i, i, i, i, d, D, D, D, D, D, I, I, D]),
        "getNumNz": (i, [p]), "setBasis": (i, [p, I, I]),
        "run": (i, [p]), "getModelStatus": (i, [p]),
        "getIntInfoValue": (i, [p, s, I]),
        "getSolution": (i, [p, D, D, D, D]),
    }
    for key, (restype, argtypes) in signatures.items():
        method = getattr(h, "Highs_" + key)
        method.restype = restype
        method.argtypes = argtypes

    model = fixture["model"]
    n, m = len(model["objective"]), len(model["row_lower"])
    arr = lambda typ, v: (typ * len(v))(*v)
    def call(name, *args):
        result = getattr(h, "Highs_" + name)(*args)
        assert result is None or result >= 0, (name, result)
        return result

    solver = h.Highs_create()
    try:
        call("setBoolOptionValue", solver, b"output_flag", 0)
        for opt, val in [(b"presolve", b"off"), (b"parallel", b"off"), (b"solver", b"simplex")]:
            call("setStringOptionValue", solver, opt, val)
        for opt, val in [(b"threads", 1), (b"random_seed", 0), (b"simplex_strategy", 1),
                         (b"simplex_iteration_limit", 300000)]:
            call("setIntOptionValue", solver, opt, val)
        for opt, val in [(b"time_limit", 15.), (b"small_matrix_value", 1e-12),
                         (b"primal_feasibility_tolerance", 1e-8), (b"dual_feasibility_tolerance", 1e-8)]:
            call("setDoubleOptionValue", solver, opt, val)
        a = model["matrix"]
        nnz = len(a["values"])
        call("passLp", solver, n, m, nnz, 2, 1, model["objective_offset"],
             arr(d, model["objective"]),
             arr(d, unbounded(model["variable_lower"], -1)), arr(d, unbounded(model["variable_upper"], 1)),
             arr(d, unbounded(model["row_lower"], -1)), arr(d, unbounded(model["row_upper"], 1)),
             arr(i, a["indptr"]), arr(i, a["indices"]), arr(d, a["values"]))
        assert h.Highs_getNumNz(solver) == nnz
        basis = fixture["basis"]
        call("setBasis", solver, arr(i, basis[:n]), arr(i, basis[n:]))
        started = perf_counter()
        call("run", solver)
        elapsed = perf_counter() - started
        assert h.Highs_getModelStatus(solver) == 7
        pivots, point, dual = i(), (d * n)(), (d * m)()
        call("getIntInfoValue", solver, b"simplex_iteration_count", ct.byref(pivots))
        call("getSolution", solver, point, None, None, dual)
        return {
            "status": "optimal", "lp_seconds": elapsed, "pivots": pivots.value,
            "point": list(point), "row_duals": list(dual),
        }
    finally:
        h.Highs_destroy(solver)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--trace", type=Path)
    parser.add_argument("--fixture", type=Path, required=True)
    parser.add_argument("--native", type=Path, required=True)
    parser.add_argument("--highs", type=Path, required=True)
    parser.add_argument("--out", type=Path, required=True)
    args = parser.parse_args()
    args.seconds, args.pivots = 15, 300_000
    if args.trace:
        fixture = freeze(args.trace)
        args.fixture.write_bytes(gzip.compress(json.dumps(fixture, allow_nan=False).encode(), mtime=0))
    else:
        fixture = json.loads(gzip.decompress(args.fixture.read_bytes()))
    model = fixture["model"]
    domain = {"lower": model["variable_lower"], "upper": model["variable_upper"]}

    def native():
        row, = executable(args, model, "tree", events=[{"op": "root"}], basis=fixture["basis"])
        return row

    runs = {"native": [], "highs": []}
    for rep in range(7):
        for label in (("native", "highs") if rep % 2 == 0 else ("highs", "native")):
            row = native() if label == "native" else reference(args.highs, fixture)
            row["evaluation"] = evaluate(model, row["point"])
            row["bound"] = executable(args, model, "repaired_dual", domain=domain,
                                      row_dual=row["row_duals"])["safe_bound"]
            assert row["status"] == "optimal"
            assert max(row["evaluation"][k] for k in ("variable", "rows")) <= 1e-7
            assert row["bound"] is not None and abs(row["bound"] - row["evaluation"]["objective"]) <= 1e-5
            runs[label].append({key: row[key] for key in ("status", "lp_seconds", "pivots", "bound", "evaluation")})
    result = {"changed_columns": fixture["changed_columns"], "runs": runs}
    for label, rows in runs.items():
        result[label] = {"median_seconds": median(r["lp_seconds"] for r in rows),
                         "median_pivots": median(r["pivots"] for r in rows)}
    args.out.write_text(json.dumps(result, allow_nan=False, indent=2) + "\n")
    print({k: v for k, v in result.items() if k != "runs"})


if __name__ == "__main__":
    main()
