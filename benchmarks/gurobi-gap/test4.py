"""Run one cold, single-thread Test 4 comparison from the original uncompressed MPS."""

import argparse
import hashlib
from importlib import import_module
import json
import math
from pathlib import Path
from time import perf_counter

import test2

JANUARY = {
    "rts-gmlc-2020-01-27-8h": (
        "8f58a56d4db3e27331d7ba8e0e8fcd3d1c9d9119c46182979cf8c45d24e9f387",
        125254.03936217065,
    ),
    "rts-gmlc-2020-01-27-1h": (
        "62bbda77828148da0aa65523ad91d5936b4ffb533f744867dcf29209bdb7a05b",
        7777.346864516129,
    ),
    "rts-gmlc-2020-01-27-2h": (
        "92705467b1790ba66e4d09abede7c135aa8a541975ba6d1ff99ad0fb70dadefa",
        13583.32,
    ),
}


def audit(model, point):
    if point is None:
        return None, None
    if len(point) != len(model["objective"]) or any(
        not math.isfinite(v) for v in point
    ):
        return None, None
    a = model["matrix"]
    rows = [
        math.fsum(a["values"][k] * point[a["indices"][k]] for k in range(first, last))
        for first, last in zip(a["indptr"], a["indptr"][1:])
    ]
    violation = max(
        (abs(v - round(v)) for v, k in zip(point, model["kinds"]) if k != "continuous"),
        default=0.0,
    )
    for values, stem in ((rows, "row"), (point, "variable")):
        for v, lo, hi in zip(values, model[stem + "_lower"], model[stem + "_upper"]):
            if lo is not None:
                violation = max(violation, lo - v)
            if hi is not None:
                violation = max(violation, v - hi)
    return math.fsum(c * v for c, v in zip(model["objective"], point)) + model[
        "objective_offset"
    ], violation


def run(path, arm, settings, cap, rep, diagnostic):
    # Import and initialize optional reference engines outside their timed calls.
    if arm == "highs":
        import_module("highspy")
        import_module("numpy")
    elif arm == "gurobi":
        import gurobipy as g

    original_bytes = path.read_bytes()
    sha = hashlib.sha256(original_bytes).hexdigest()
    original, _ = test2.parse_mps(original_bytes.decode("ascii"))
    if path.stem in JANUARY and sha != JANUARY[path.stem][0]:
        raise ValueError("January benchmark hash mismatch")
    if arm == "native":
        began = perf_counter()
        data, names = test2.parse_mps(path.read_text(encoding="ascii"))
        reading = perf_counter() - began
        record = test2.native(
            "open",
            path.stem,
            data,
            names,
            None,
            max(0.0, cap - reading),
            None,
            diagnostic,
            settings,
        )
        record["seconds"] += reading
    elif arm == "highs":
        record = test2.external(
            arm, path, original, None, cap, 0, None, end_to_end=True
        )
    else:
        env = g.Env(empty=True)
        try:
            env.setParam("OutputFlag", 0)
            env.start()
            record = test2.external(
                arm, path, original, None, cap, 0, env, end_to_end=True
            )
        except g.GurobiError as err:
            if err.errno != g.GRB.Error.SIZE_LIMIT_EXCEEDED:
                raise
            record = dict(
                status="license_limit",
                point=None,
                bound=None,
                seconds=None,
                solve_seconds=None,
            )
        finally:
            env.dispose()
    cost, residual = audit(original, record.pop("point"))
    feasible = residual is not None and residual <= 1e-7
    bound = record["bound"]
    target = JANUARY.get(path.stem, (None, None))[1]
    consistent = (
        feasible
        and bound is not None
        and math.isfinite(bound)
        and math.isclose(cost, bound, rel_tol=1e-7, abs_tol=1e-6)
    )
    proof = bool(
        consistent
        and record["status"] == "optimal"
        and record["seconds"] <= cap
        and (target is None or math.isclose(cost, target, rel_tol=1e-7, abs_tol=1e-6))
    )
    return dict(
        case=path.stem,
        sha256=sha,
        arm=arm,
        settings=settings if arm == "native" else {},
        cap=cap,
        rep=rep,
        seed=0,
        objective=cost if feasible else None,
        residual=residual,
        proof=proof,
        **record,
    )


if __name__ == "__main__":
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument("mps", type=Path)
    p.add_argument("arm", choices=["native", "gurobi", "highs"])
    p.add_argument("--settings", type=json.loads, default={})
    p.add_argument("--cap", type=float, default=15.0)
    p.add_argument("--rep", type=int, default=0)
    p.add_argument("--diagnostic", action="store_true")
    p.add_argument(
        "--require-proof",
        action="store_true",
        help="Exit with status 1 unless the run is a checked proof.",
    )
    a = p.parse_args()
    row = run(a.mps, a.arm, a.settings, a.cap, a.rep, a.diagnostic)
    print(json.dumps(row, allow_nan=False), flush=True)
    if a.require_proof and not row["proof"]:
        raise SystemExit(1)
