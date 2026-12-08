#!/usr/bin/env python3
"""Independently check the first live incumbent-conditioned restart."""
import argparse
from fractions import Fraction
import json
import math
from pathlib import Path
import struct

from stage2 import digest, dump
from stage2_bound import apply_box, boxed_lower, objective_box, solve_box
from stage2_frozen import signed_representative
from stage2_scope import verify_native_changes


def decode(bits):
    value = struct.unpack(">d", bytes.fromhex(bits))[0]
    if math.isnan(value):
        raise ValueError("NaN in native snapshot")
    return value if math.isfinite(value) else None


def vector(values):
    return [decode(bits) for bits in values]


def main():
    p = argparse.ArgumentParser(description=__doc__)
    for name in ("model", "trace", "result", "out"):
        p.add_argument(f"--{name}", type=Path, required=True)
    args = p.parse_args()
    raw = args.model.read_bytes()
    trace = args.trace.read_bytes()
    result = args.result.read_bytes()
    model = json.loads(raw)
    report = json.loads(result)
    policy = report["backend"]["effective_options"]
    steps = json.loads(policy["diagnostics.root_incumbent_rounds"])
    events = [json.loads(line) for line in trace.splitlines()]
    if any(event.get("event") not in ("lp", "deductions") for event in events):
        raise ValueError("unknown native root trace event")
    first, middle, end = events[:3]
    if ((first["event"], first["stage"], middle["event"], end["event"], end["stage"]) !=
            ("lp", "first_lp", "deductions", "lp", "restart_lp")):
        raise ValueError("expected first LP, deductions and first post-restart LP")
    if any(event["invocation"] != 0 for event in (first, middle, end)):
        raise ValueError("the first restart must belong to the first invocation")
    original_box = {side: vector(first["box"][side]) for side in ("lower", "upper")}
    if any(original_box[side] != model[f"variable_{side}"] for side in original_box):
        raise ValueError("first native LP must use the original domain")
    declared = next(entry for entry in steps if entry["stage"] == "deductions")
    carrier = declared["integral_carrier"]
    if carrier is not None:
        if not signed_representative(model, carrier):
            raise ValueError("unverified objective carrier")
        model["kinds"][carrier] = "integer"
    cutoff = decode(middle["oriented_cutoff"])
    if cutoff is None or cutoff != declared["cutoff"]:
        raise ValueError("invalid oriented cutoff")
    fixture = dict(model=model, cutoff=cutoff, row_dual=vector(first["row_duals"]), **original_box)
    after = {side: list(values) for side, values in original_box.items()}
    changes = []
    for move in middle["changes"]:
        j = move["column"]
        if vector(move["before"]) != [after["lower"][j], after["upper"][j]]:
            raise ValueError(f"inconsistent deduction predecessor for column {j}")
        lower, upper = vector(move["after"])
        changes.append(dict(column=j, lower=lower, upper=upper, cutoff=cutoff, reason=move["reason"]))
        after["lower"][j] = lower
        after["upper"][j] = upper
    counts = verify_native_changes(fixture, {**after, "changes": changes})
    claimed = {side: vector(end["box"][side]) for side in after}
    if carrier is not None:
        for side in after:
            after[side][carrier] = original_box[side][carrier]
    if after != claimed:
        raise ValueError("restart box differs after carrier lifting")
    box = {**model, **{f"variable_{side}": values for side, values in after.items()}}
    checked = solve_box(box, log=Path(f"{args.out}.restart.log"))
    proof = checked["exact_oriented_lower"]
    proof_source = "original_rows_and_restart_box"
    if proof is None and not checked.get("exact_infeasibility"):
        # A finite, independently derived objective enclosure prevents a
        # tiny residual on the carrier's open side from voiding the check.
        cap = cutoff + max(100.0, abs(cutoff) * 0.001)
        derived = objective_box(box, cap)
        capped = apply_box(box, derived)
        capped_check = solve_box(capped, log=Path(f"{args.out}.restart-capped.log"))
        proof = capped_check["exact_oriented_lower"]
        if proof is not None:
            proof = min(proof, cap)
        elif capped_check.get("exact_infeasibility"):
            proof = cap
        checked["exact_objective_enclosure"] = dict(cap=cap, derived_bounds=derived, check=capped_check)
        proof_source = "original_rows_restart_box_and_objective_enclosure"
    excluded = cutoff
    if checked.get("exact_infeasibility"):
        whole = excluded
    elif proof is not None:
        whole = min(proof, excluded)
    else:
        whole = None
    integer_objective = all(Fraction(c).denominator == 1 and kind != "continuous"
                            for c, kind in zip(model["objective"], model["kinds"]) if c)
    if whole is not None and integer_objective:
        sign = 1 if model["sense"] == "minimize" else -1
        offset = Fraction(sign * model["objective_offset"])
        whole = float(offset + math.ceil(Fraction(whole) - offset))
    verdict = dict(model_sha256=digest(raw), native_trace_sha256=digest(trace),
                   native_report_sha256=digest(result), model_original_offset=model["objective_offset"],
                   expected_cutoff=cutoff, exact_deduction_steps=counts, carrier=carrier,
                   independent_restart_box=checked, independent_proof_source=proof_source,
                   original_oriented_lower=whole,
                   reported_original_bound=report["best_bound"])
    if "farkas_prices" in end:
        prices = vector(end["farkas_prices"])
        checks = []
        for sign in (1, -1):
            contradiction, failure = boxed_lower(box, [sign * v for v in prices],
                                                 [0] * len(model["objective"]))
            checks.append(dict(sign=sign, lower=None if contradiction is None else str(contradiction),
                               open_residual=failure))
        verdict["exact_native_row_ray"] = checks
    dump(args.out, verdict)


if __name__ == "__main__":
    main()
