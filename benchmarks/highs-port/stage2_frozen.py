#!/usr/bin/env python3
"""Replay matched HiGHS root prices and compare the retained deductions."""
import argparse
import csv
from fractions import Fraction
import json
import math
from pathlib import Path
import subprocess
import sys

from stage2 import ROOT, digest, dump
from stage2_bound import solve_box


def loaded_csv(path):
    with path.open() as stream:
        return list(csv.DictReader(stream))


def number(value):
    parsed = float(value)
    return parsed if math.isfinite(parsed) else None


def signed_representative(model, j):
    """Check replacing one objective carrier by its improving integer rounding."""
    c = Fraction(model["objective"][j])
    if model["sense"] == "maximize":
        c = -c
    if not c:
        return False
    side = "lower" if c > 0 else "upper"
    endpoint = model[f"variable_{side}"][j]
    if endpoint is not None and Fraction(endpoint).denominator != 1:
        return False
    a = model["matrix"]
    for i in range(len(model["row_lower"])):
        p, q = a["indptr"][i:i + 2]
        row = dict(zip(a["indices"][p:q], a["values"][p:q]))
        coefficient = Fraction(row.pop(j, 0))
        if not coefficient:
            continue
        active_side = "lower" if c * coefficient > 0 else "upper"
        bound = model[f"row_{active_side}"][i]
        if bound is None:
            continue
        if (Fraction(bound) / coefficient).denominator != 1:
            return False
        if any(model["kinds"][k] == "continuous" or (Fraction(value) / coefficient).denominator != 1
               for k, value in row.items() if value):
            return False
    return True


def frozen_model(model, bounds, rows, snapshot_mps):
    sys.path.insert(0, str(ROOT / "scripts"))
    from mps_to_model import parse_mps

    snapshot, _ = parse_mps(snapshot_mps.read_text())
    columns = [int(entry["original"]) for entry in bounds]
    original_rows = [int(entry["original"]) for entry in rows]
    if sorted(columns) != list(range(len(model["objective"]))) or sorted(original_rows) != list(range(len(model["row_lower"]))):
        raise ValueError("frozen replay needs a complete original row and column map")
    if [int(entry["col"]) for entry in bounds] != list(range(len(columns))):
        raise ValueError("unordered frozen columns")
    if [int(entry["row"]) for entry in rows] != list(range(len(original_rows))):
        raise ValueError("unordered frozen rows")
    for i, k in enumerate(original_rows):
        old = model["matrix"]
        new = snapshot["matrix"]
        a, b = old["indptr"][k:k + 2]
        p, q = new["indptr"][i:i + 2]
        if dict(zip(old["indices"][a:b], old["values"][a:b])) != {
            columns[j]: v for j, v in zip(new["indices"][p:q], new["values"][p:q])
        }:
            raise ValueError(f"row {i} differs from original row {k}")
        for field in ("lower", "upper"):
            if model[f"row_{field}"][k] != number(rows[i][field]):
                raise ValueError(f"row {i} has transformed {field} endpoint")
    if snapshot["objective_offset"] != model["objective_offset"] or snapshot["sense"] != model["sense"]:
        raise ValueError("frozen objective offset or sense differs from original")
    kinds = list(model["kinds"])
    canonical = []
    for i, j in enumerate(columns):
        if model["objective"][j] != float(bounds[i]["cost"]) or model["objective"][j] != snapshot["objective"][i]:
            raise ValueError(f"original cost differs at {j}")
        if int(bounds[i]["integrality"]) == 4 and kinds[j] == "continuous":
            if not signed_representative(model, j):
                raise ValueError(f"cannot verify original integer representative for {j}")
            kinds[j] = "integer"
            canonical.append(j)
    return {**model, "kinds": kinds}, columns, original_rows, canonical


def frozen_vector(rows, original, field):
    return [number(rows[i][field]) for i in sorted(range(len(rows)), key=original.__getitem__)]


def reference_fixes(events, pivots, cutoff, columns):
    fixes = {}
    for line in events.read_text().splitlines():
        if not line.startswith("retained_fix,"):
            continue
        _, j, side, value, score, scope, step = line.split(",")
        if int(step) != pivots or float(scope) != cutoff:
            continue
        key = (columns[int(j)], side, float(value))
        fixes[key] = float(score)
    if not fixes:
        raise ValueError("no retained decisions in the declared frozen state")
    return fixes


def native_run(binary, fixture, seconds):
    output = subprocess.run([str(binary.resolve())], input=json.dumps(fixture, allow_nan=False),
                            capture_output=True, text=True, timeout=seconds + 5, check=True)
    return json.loads(output.stdout)


def recorded_fixes(native, fixture):
    lower = list(fixture["lower"])
    upper = list(fixture["upper"])
    found = {}
    for change in native["changes"]:
        j = change["column"]
        for side, vector, name in (("L", lower, "lower"), ("U", upper, "upper")):
            value = change[name]
            if value != vector[j] and change["reason"].startswith("ReducedCost"):
                found[(j, side, value)] = change["cutoff"]
            vector[j] = value
    return found


def main():
    p = argparse.ArgumentParser(description=__doc__)
    for name in ("model", "prefix", "events", "native", "out"):
        p.add_argument(f"--{name}", type=Path, required=True)
    p.add_argument("--pivots", type=int, required=True, help="reference pivot number identifying the frozen LP")
    p.add_argument("--cutoff", type=float, required=True)
    p.add_argument("--incumbent", type=Path)
    p.add_argument("--seconds", type=float, default=45.0)
    args = p.parse_args()
    src = args.model.read_bytes()
    input_paths = {suffix: Path(f"{args.prefix}.{suffix}") for suffix in ("bounds", "rows", "mps")}
    bounds = loaded_csv(input_paths["bounds"])
    rows = loaded_csv(input_paths["rows"])
    model, columns, original_rows, canonical = frozen_model(json.loads(src), bounds, rows, input_paths["mps"])
    fixture = dict(model=model, lower=frozen_vector(bounds, columns, "lower"),
                   upper=frozen_vector(bounds, columns, "upper"),
                   x=frozen_vector(bounds, columns, "value"),
                   column_dual=frozen_vector(bounds, columns, "reduced_cost"),
                   row_dual=frozen_vector(rows, original_rows, "dual"), cutoff=args.cutoff,
                   seconds=args.seconds,
                   incumbent=None if args.incumbent is None else json.loads(args.incumbent.read_text()))
    expected = reference_fixes(args.events, args.pivots, args.cutoff, columns)
    replay = native_run(args.native, fixture, args.seconds)
    actual = recorded_fixes(replay, fixture)
    delta = dict(missing=[list(key) for key in expected if key not in actual],
                 extra=[list(key) for key in actual if key not in expected])
    first = next(iter(expected))
    # Mutate the actual frozen prices while retaining objective, box and cutoff.
    # A zero row price vector remains a valid (weaker) bound input.
    muted = {**fixture, "row_dual": [0.] * len(fixture["row_dual"]),
             "column_dual": list(model["objective"])}
    mutated = native_run(args.native, muted, args.seconds)
    altered = recorded_fixes(mutated, fixture)
    working = {**model, "variable_lower": fixture["lower"], "variable_upper": fixture["upper"]}
    box_after = {**model, "variable_lower": replay["lower"], "variable_upper": replay["upper"]}
    pre = solve_box(working, seconds=args.seconds, log=Path(f"{args.out}.before.log"))
    post = None if replay["conflict"] else solve_box(box_after, seconds=args.seconds, log=Path(f"{args.out}.after.log"))
    verdict = dict(
        original_model_sha256=digest(src),
        reference_inputs={key: digest(path.read_bytes()) for key, path in input_paths.items()},
        events_sha256=digest(args.events.read_bytes()), native_probe_sha256=digest(args.native.read_bytes()),
        basis_coordinate="original", cutoff=args.cutoff,
        integer_representative_columns=canonical,
        reference_fixes=[[*key, value] for key, value in expected.items()],
        native_fixes=[[*key, value] for key, value in actual.items()],
        first_order_difference=next((dict(index=i, reference=list(a), native=list(b))
                                      for i, (a, b) in enumerate(zip(expected, actual)) if a != b), None),
        differences=delta,
        price_mutation=dict(row_duals_zeroed=True, first_reference_face=list(first),
                             found_before=first in actual, found_after=first in altered,
                             detected=first in actual and first not in altered),
        independent_before=pre, independent_after=post,
        native_replay=replay, mutated_native_replay=mutated,
    )
    dump(Path(f"{args.out}.input.json"), fixture)
    dump(args.out, verdict)


if __name__ == "__main__":
    main()
