#!/usr/bin/env python3
"""Reoptimize a given box on original rows and check its dual bound exactly."""
import argparse
from fractions import Fraction
import json
import math
from pathlib import Path
from time import perf_counter

from stage2 import dump, digest, finite


def boxed_lower(model, y, cost=None):
    """Exact bound for binary64 coefficients and arbitrary binary64 duals."""
    if len(y) != len(model["row_lower"]):
        raise ValueError("row dual count does not match original rows")
    objective = model["objective"] if cost is None else cost
    sign = -1 if cost is None and model["sense"] == "maximize" else 1
    value = Fraction(sign * model["objective_offset"]) if cost is None else Fraction(0)
    residual = [Fraction(sign * c) for c in objective]
    a = model["matrix"]
    for i, raw_dual in enumerate(y):
        dual = Fraction(sign * float(raw_dual))
        if not dual:
            continue
        side = "row_lower" if dual > 0 else "row_upper"
        bound = model[side][i]
        if bound is None:
            # Arbitrary multipliers are valid only on the side that exists.
            continue
        value += dual * Fraction(bound)
        for p in range(a["indptr"][i], a["indptr"][i + 1]):
            residual[a["indices"][p]] -= dual * Fraction(a["values"][p])
    for j, rc in enumerate(residual):
        if not rc:
            continue
        side = "variable_lower" if rc > 0 else "variable_upper"
        bound = model[side][j]
        if bound is None:
            return None, dict(column=j, side=side, residual=str(rc))
        value += rc * Fraction(bound)
    return value, None


def pass_lp(highs, model):
    import highspy

    inf = highspy.kHighsInf
    lp = highspy.HighsLp()
    lp.num_col_ = len(model["objective"])
    lp.num_row_ = len(model["row_lower"])
    lp.col_cost_ = model["objective"]
    lp.offset_ = model["objective_offset"]
    lp.sense_ = highspy.ObjSense.kMinimize if model["sense"] == "minimize" else highspy.ObjSense.kMaximize
    lp.col_lower_ = [max(-inf, x) for x in finite(model["variable_lower"], -1)]
    lp.col_upper_ = [min(inf, x) for x in finite(model["variable_upper"], 1)]
    lp.row_lower_ = [max(-inf, x) for x in finite(model["row_lower"], -1)]
    lp.row_upper_ = [min(inf, x) for x in finite(model["row_upper"], 1)]
    lp.a_matrix_.format_ = highspy.MatrixFormat.kRowwise
    lp.a_matrix_.start_ = model["matrix"]["indptr"]
    lp.a_matrix_.index_ = model["matrix"]["indices"]
    lp.a_matrix_.value_ = model["matrix"]["values"]
    if highs.passModel(lp) != highspy.HighsStatus.kOk:
        raise ValueError("HiGHS failed to import the original LP")


def solve_box(model, *, seconds=45.0, pivots=300_000, log=None):
    import highspy

    highs = highspy.Highs()
    if highs.version() != "1.16.0" or highs.githash() != "f3f113d":
        raise RuntimeError(f"expected HiGHS 1.16.0 f3f113d, got {highs.version()} {highs.githash()}")
    options = dict(log_to_console=False, output_flag=log is not None, threads=1,
                   parallel="off", random_seed=0, solver="simplex", presolve="off",
                   time_limit=seconds, simplex_iteration_limit=pivots)
    if log is not None:
        options["log_file"] = str(log)
    for key, value in options.items():
        if highs.setOptionValue(key, value) != highspy.HighsStatus.kOk:
            raise ValueError(f"HiGHS rejected {key}={value}")
    pass_lp(highs, model)
    t = perf_counter()
    highs.run()
    elapsed = perf_counter() - t
    info = highs.getInfo()
    status = highs.getModelStatus()
    report = dict(highs_version=highs.version(), highs_revision=highs.githash(),
                  settings=options, seconds=elapsed, pivots=info.simplex_iteration_count,
                  status=highs.modelStatusToString(status),
                  exact_oriented_lower=None, exact_rational=None)
    if status == highspy.HighsModelStatus.kOptimal:
        sol = highs.getSolution()
        proof, failure = boxed_lower(model, sol.row_dual)
        report.update(lp_objective=highs.getObjectiveValue(), row_dual=sol.row_dual,
                      column_dual=sol.col_dual, x=sol.col_value,
                      unbounded_residual=failure)
    elif status == highspy.HighsModelStatus.kInfeasible:
        ray_status, ray_exists, ray = highs.getDualRay()
        report.update(ray_exists=bool(ray_exists), ray_status=str(ray_status),
                      total_pivots=highs.getInfo().simplex_iteration_count,
                      seconds_with_ray=perf_counter() - t)
        proof = None
        if ray_status == highspy.HighsStatus.kOk and ray_exists:
            contradiction, failure = boxed_lower(model, ray, [0] * len(model["objective"]))
            report.update(ray=ray.tolist(), contradiction=None if contradiction is None else str(contradiction),
                          unbounded_residual=failure)
            report["exact_infeasibility"] = contradiction is not None and contradiction > 0
    else:
        proof = None
    if proof is not None:
        bound = float(proof)
        if Fraction(bound) > proof:
            bound = math.nextafter(bound, -math.inf)
        report.update(exact_oriented_lower=bound, exact_rational=str(proof))
    return report


def apply_box(model, changes):
    box = {**model, "variable_lower": list(model["variable_lower"]),
           "variable_upper": list(model["variable_upper"])}
    for change in changes:
        j = change["column"]
        if not isinstance(j, int) or not 0 <= j < len(model["objective"]):
            raise ValueError(f"invalid original column: {j}")
        for sense, op in (("lower", max), ("upper", min)):
            value = change.get(sense)
            if value is None:
                continue
            side = box[f"variable_{sense}"]
            if not math.isfinite(value):
                raise ValueError(f"nonfinite changed bound at {j}")
            side[j] = value if side[j] is None else op(side[j], value)
        lo, hi = box["variable_lower"][j], box["variable_upper"][j]
        if lo is not None and hi is not None and lo > hi:
            raise ValueError(f"inconsistent original box at {j}")
    return box


def outward(value, side):
    nearest = float(value)
    signed = -1 if side == "lower" else 1
    return (math.nextafter(nearest, signed * math.inf)
            if signed * Fraction(nearest) < signed * value else nearest)


def objective_box(model, oriented_cap):
    """Derive original bounds with exact arithmetic for the strict improving region."""
    sign = 1 if model["sense"] == "minimize" else -1
    c = [Fraction(sign * value) for value in model["objective"]]
    floor = Fraction(sign * model["objective_offset"])
    terms = {}
    infinite = set()
    for j, cost in enumerate(c):
        if not cost:
            continue
        side = "lower" if cost > 0 else "upper"
        bound = model[f"variable_{side}"][j]
        if bound is None:
            infinite.add(j)
        else:
            terms[j] = cost * Fraction(bound)
            floor += terms[j]
    changes = []
    for j, cost in enumerate(c):
        if not cost or infinite - {j}:
            continue
        side = "upper" if cost > 0 else "lower"
        prior = model[f"variable_{side}"][j]
        implied = (Fraction(oriented_cap) - floor + terms.get(j, 0)) / cost
        rounded = outward(implied, side)
        if prior is None or (rounded < prior if side == "upper" else rounded > prior):
            changes.append(dict(column=j, **{side: rounded}))
    return changes


def main():
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument("--model", type=Path, required=True)
    p.add_argument("--box", type=Path, help="JSON list of original-coordinate changes")
    p.add_argument("--excluded-region-cap", type=float,
                   help="separately established oriented lower bound for all excluded points")
    p.add_argument("--objective-cap", type=float,
                   help="derive box bounds valid strictly below this oriented objective")
    p.add_argument("--seconds", type=float, default=45.0)
    p.add_argument("--pivots", type=int, default=300_000)
    p.add_argument("--log", type=Path)
    p.add_argument("--out", type=Path, required=True)
    args = p.parse_args()
    raw = args.model.read_bytes()
    encoded_box = args.box.read_bytes() if args.box else None
    changes = json.loads(encoded_box) if encoded_box else []
    model = apply_box(json.loads(raw), changes)
    derived = objective_box(model, args.objective_cap) if args.objective_cap is not None else []
    model = apply_box(model, derived)
    report = solve_box(model, seconds=args.seconds, pivots=args.pivots, log=args.log)
    report.update(model_sha256=digest(raw), box_sha256=digest(encoded_box) if encoded_box else None,
                  asserted_excluded_region_cap=args.excluded_region_cap,
                  objective_cap=args.objective_cap, objective_cap_changes=derived)
    within = report["exact_oriented_lower"]
    outside = args.excluded_region_cap
    whole = None
    if args.objective_cap is not None:
        outside = (args.objective_cap if not changes else
                   None if outside is None else min(outside, args.objective_cap))
    if not changes and args.objective_cap is None:
        whole = within
    elif outside is not None and math.isfinite(outside):
        if report.get("exact_infeasibility"):
            whole = outside
        elif within is not None:
            whole = min(within, outside)
    sign = 1 if model["sense"] == "minimize" else -1
    report["whole_bound_if_exclusion_cap_valid"] = None if whole is None else sign * whole
    dump(args.out, report)


if __name__ == "__main__":
    main()
