#!/usr/bin/env python3
"""Replay the first RENS interval pass from archived HiGHS LP responses."""
import argparse
from hashlib import sha256
import json
from pathlib import Path
import subprocess
import sys

sys.path.insert(0, str(Path(__file__).resolve().parent.parent))
from serial_primal import read_events, unbits


def tape(initial, clauses):
    n, m = initial["n"], initial["m"]
    yield f"{n} {m} {len(clauses)} {len(initial['order'])} {unbits(initial['tolerance'])} 1.0"
    for lo, hi, integral in zip(initial["lower"], initial["upper"], initial["integrality"]):
        yield f"{unbits(lo)} {unbits(hi)} {integral}"
    for i, (lo, hi) in enumerate(zip(initial["row_lower"], initial["row_upper"])):
        begin, end = initial["ptr"][i:i + 2]
        terms = " ".join(f"{initial['idx'][j]} {unbits(initial['val'][j])}" for j in range(begin, end))
        yield f"{unbits(lo)} {unbits(hi)} {end - begin} {terms}"
    for clause in clauses:
        literals = " ".join(f"{j} {'U' if side else 'L'} {unbits(value)}" for j, side, value in clause)
        yield f"{len(clause)} {literals}"
    yield " ".join(str(unbits(x)) for x in initial["point"])
    yield " ".join(map(str, initial["order"]))


def compare(rust, initial, expected, clauses, learn=False):
    inputs = ("\n".join(tape(initial, clauses)) + "\n").encode()
    output = subprocess.check_output([rust, "rens", "learn" if learn else "off"], input=inputs, timeout=30)
    *lines, final_line = output.decode().splitlines()
    observed = []
    first_box = lines[0]
    for decision, box in zip(lines[1::2], lines[2::2], strict=True):
        _, column, side, bound = decision.split()
        observed.append((int(column), side.lower(), float(bound), box))
    mismatch = None
    checked = 0
    for step, (reference, actual) in enumerate(zip(expected, observed), start=1):
        column, side, value, box = actual
        expected_side = (reference["column"], reference["phase"], unbits(reference["value"]))
        matching_side = expected_side == (column, side, value)
        _, conflict, *bounds = box.split()
        expected_bounds = zip(map(unbits, reference["lower"]), map(unbits, reference["upper"]))
        actual_bounds = zip(map(float, bounds[::2]), map(float, bounds[1::2]))
        differences = [j for j, (a, b) in enumerate(zip(expected_bounds, actual_bounds, strict=True)) if a != b]
        if not matching_side or differences or bool(int(conflict)) != reference["conflict"]:
            mismatch = {"step": step, "expected_side": expected_side, "actual_side": (column, side, value),
                        "expected_conflict": reference["conflict"], "actual_conflict": bool(int(conflict)),
                        "differing_columns": len(differences), "first_columns": differences[:8],
                        "reference_clauses": reference["clauses"]}
            break
        checked += 1
    if mismatch is None and len(expected) != len(observed):
        mismatch = {"step": checked + 1, "missing_or_extra_decision": True}
    return {"input_sha256": sha256(inputs).hexdigest(), "rust_trace_sha256": sha256(output).hexdigest(),
            "reference_sides": len(expected), "rust_sides": len(observed), "matched_prefix": checked,
            "initial_infeasible": first_box.startswith("box 1 "), "first_difference": mismatch,
            "learned_endpoint_proofs": int(final_line.split()[1])}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    for name in ("rust", "capture", "out"):
        parser.add_argument("--" + name, type=Path, required=True)
    args = parser.parse_args()
    events = read_events(args.capture)
    args.out.mkdir(parents=True, exist_ok=True)
    results = {"capture_sha256": sha256(args.capture.read_bytes()).hexdigest(), "passes": {}}
    for depth in (0, 4):
        initial, *following = [event for event in events if event["level"] == depth]
        reference = [event for event in following if event["phase"] in ("lower", "upper")]
        clauses = sorted({tuple(map(tuple, clause["literals"]))
                          for event in reference for clause in event["clauses"]})
        results["passes"][depth] = {
            "with_model_rows": compare(args.rust, initial, reference, []),
            "with_local_probing": compare(args.rust, initial, reference, [], learn=True),
            "with_archived_clauses": compare(args.rust, initial, reference, clauses),
        }
    (args.out / "rens.json").write_text(json.dumps(results, indent=2) + "\n")
    print(json.dumps(results, indent=2))


if __name__ == "__main__":
    main()
