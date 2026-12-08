#!/usr/bin/env python3
"""Measure successive RENS LPs in identical coordinates and bound boxes."""

import argparse
import json
from pathlib import Path

from serial_primal import digest, read_events, reference_model, unbits
from serial_proof import executable, finite


def point_difference(a, b):
    return sum(abs(x - y) > 1e-7 for x, y in zip(a, b, strict=True))


def fractions(point):
    return sum(abs(value - round(value)) > 1e-6 for value in point)


def basis(event):
    return event["col_basis"] + event["row_basis"]


def compare(args, parent, child):
    for field in ("cost", "val", "idx", "ptr", "rows", "row_lower", "row_upper", "columns"):
        assert parent[field] == child[field], f"LP coordinates changed at {field}"
    model = reference_model(child)
    model["schema_version"] = "lp-ip.model/1"
    for key in ("variable_lower", "variable_upper", "row_lower", "row_upper"):
        model[key] = list(map(finite, model[key]))
    reference = list(map(unbits, child["point"]))
    before = list(map(unbits, parent["point"]))
    arms = {
        "cold": dict(basis=None),
        "from_parent": dict(basis=basis(parent)),
        "from_target": dict(basis=basis(child)),
    }
    if "edge_weights" in parent:
        arms["with_parent_pricing"] = dict(
            basis=basis(parent), basic_order=parent["basic_order"],
            edge_weights=list(map(unbits, parent["edge_weights"])),
        )
    outcomes = {}
    for name, payload in arms.items():
        (result,) = executable(args, model, "tree", events=[dict(op="root")], **payload)
        point = result["point"]
        outcomes[name] = dict(
            status=result["status"], pivots=result["pivots"], seconds=result["lp_seconds"],
            objective=result["objective"], point_diff=point_difference(point, reference) if point else None,
            fractions=fractions(point) if point else None,
        )
    target = outcomes["from_target"]
    assert target["status"] == "optimal" and target["pivots"] == 0 and target["point_diff"] == 0
    return dict(
        depth=parent["level"], rows=parent["m"], columns=parent["n"], next_batch=child["seq"],
        ref_moves=point_difference(before, reference), ref_pivots=child["pivots"] - parent["pivots"],
        ref_fractions=fractions(reference),
        bound_changes=sum((a, b) != (x, y) for a, b, x, y in
                          zip(parent["lower"], parent["upper"], child["lower"], child["upper"], strict=True)),
        arms=outcomes,
    )


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    for key in ("capture", "native", "out"):
        parser.add_argument(f"--{key}", type=Path, required=True)
    parser.add_argument("--seconds", type=float, default=12.)
    parser.add_argument("--pivots", type=int, default=300_000)
    args = parser.parse_args()
    events = [event for event in read_events(args.capture) if event["phase"] == "evaluate"]
    pairs = [
        (parent, child) for parent, child in zip(events, events[1:])
        if child["seq"] > parent["seq"] and child["level"] == parent["level"]
        and (parent["seq"] == 1 or ("edge_weights" in parent and child["seq"] == 3))
    ]
    if not pairs:
        parser.error("the capture contains no successive RENS LPs")
    cases = [compare(args, parent, child) for parent, child in pairs]
    output = dict(trace_sha256=digest(args.capture), native_sha256=digest(args.native), cases=cases)
    args.out.write_text(json.dumps(output, indent=2, allow_nan=False) + "\n")


if __name__ == "__main__":
    main()
