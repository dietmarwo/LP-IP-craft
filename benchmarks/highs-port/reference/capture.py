#!/usr/bin/env python3
"""Feed the frozen Stage 0 fixtures to the pinned HiGHS decision probe."""
import argparse
from fractions import Fraction
import hashlib
import json
import math
from pathlib import Path
import struct
import subprocess
import sys


ARCHIVE = Path(__file__).resolve().parents[2] / "exact-decisions"
SOURCE = "A-gtoc12-feasible.jsonl"
EVENT_INDEX = 2
FROZEN = Path(__file__).with_name("fixtures") / "A-historical-nine-row.json"


def float_bits(value):
    return struct.pack(">d", value).hex()


def from_bits(value):
    return struct.unpack(">d", bytes.fromhex(value))[0]


def digest(value):
    return hashlib.sha256(
        json.dumps(value, sort_keys=True, separators=(",", ":")).encode()
    ).hexdigest()


def model_fields(model):
    def field(name, unbounded=None):
        return [float_bits(unbounded if x is None else x) for x in model[name]]

    if model["sense"] != "minimize":
        raise ValueError("Stage 0 probe supports minimization fixtures")
    return {
        "columns": len(model["objective"]),
        "rows": len(model["row_lower"]),
        "sense": model["sense"],
        "offset": float_bits(model["objective_offset"]),
        "objective": field("objective"),
        "lower": field("lower", -math.inf),
        "upper": field("upper", math.inf),
        "integrality": [int(kind != "continuous") for kind in model["kinds"]],
        "row_lower": field("row_lower", -math.inf),
        "row_upper": field("row_upper", math.inf),
        "indptr": model["indptr"],
        "indices": model["indices"],
        "values": field("values"),
    }


def model_input(fields):
    yield fields["columns"]
    yield fields["rows"]
    yield len(fields["values"])
    yield fields["offset"]
    for key in ("objective", "lower", "upper", "integrality", "row_lower",
                "row_upper", "indptr", "indices", "values"):
        yield from fields[key]


def run_probe(binary, mode, model, arguments):
    fields = model_fields(model)
    result = subprocess.run(
        [str(binary)], input=" ".join(map(str, [mode, *model_input(fields), *arguments])),
        text=True, stdout=subprocess.PIPE, check=True,
    )
    reply = json.loads(result.stdout)
    if reply["loaded_model"] != fields:
        raise ValueError(f"C++ loaded model differs from transported fixture in {mode}")
    return reply["result"]


def snapshot(case, kind, model, start):
    return {
        "schema": "lpip-highs-decision/1",
        "case": case,
        "sequence": 0,
        "kind": kind,
        "sense": model["sense"],
        "offset": float_bits(model["objective_offset"]),
        "model_sha256": digest(model),
        "start_sha256": digest(start),
        "original_column_map": list(range(len(model["objective"]))),
        "original_row_map": list(range(len(model["row_lower"]))),
        "active_original_rows": list(range(len(model["row_lower"]))),
        "original_row_scope": "global",
        "objective": None,
        "bound": None,
        "cutoff": None,
        "cutoff_scope": "none",
    }


def restricted_row(csr, bounds, box, row):
    coefficients = {}
    constant = Fraction(0)
    for p in range(csr["indptr"][row], csr["indptr"][row + 1]):
        column = csr["indices"][p]
        coefficient = Fraction(from_bits(csr["values"][p]))
        if box["lower"][column] == box["upper"][column]:
            constant += coefficient * Fraction(from_bits(box["lower"][column]))
        else:
            coefficients[column] = coefficient
    sides = []
    for side in ("lower", "upper"):
        rhs = from_bits(bounds[side][row])
        sides.append(Fraction(rhs) - constant if math.isfinite(rhs) else rhs)
    scale = abs(next(iter(coefficients.values()))) if coefficients else Fraction(1)
    return ({column: value / scale for column, value in coefficients.items()},
            [value / scale if isinstance(value, Fraction) else value for value in sides])


def frozen_relaxation(path, original, archived):
    event = json.loads(path.read_text())
    for reproduced_key, archive_key in (
        ("node", "node"), ("depth", "depth"), ("path", "path"), ("bound", "bound"),
        ("cutoff", "incumbent_upper"), ("node_domain", "node_box"),
    ):
        if event[reproduced_key] != archived[archive_key]:
            raise ValueError(f"Reconstruction disagrees with archived {archive_key}")
    if event["row_duals"] != archived["proofs"][0]["row_duals"]:
        raise ValueError("Reconstruction disagrees with archived row dual")
    active = event["model"]
    original_fields = model_fields(original)
    for key in ("sense", "offset", "objective"):
        if active[key] != original_fields[key]:
            raise ValueError(f"Reconstruction changed {key}")
    if active["kinds"] != original["kinds"]:
        raise ValueError("Reconstruction changed the original variable types")
    rows = original_fields["rows"]
    original_bounds = {
        "lower": original_fields["row_lower"], "upper": original_fields["row_upper"],
    }
    if len(active["rows"]["lower"]) != archived["rows"]:
        raise ValueError("Reconstruction has the wrong row count")
    for row in range(rows):
        box = event["node_domain"]
        if (restricted_row(original_fields, original_bounds, box, row)
                != restricted_row(active, active["rows"], box, row)):
            raise ValueError(f"Reconstructed row {row} differs on the archived box")
    lp = {
        **original,
        "kinds": ["continuous"] * original_fields["columns"],
        "lower": [from_bits(value) for value in event["node_domain"]["lower"]],
        "upper": [from_bits(value) for value in event["node_domain"]["upper"]],
        "row_lower": [from_bits(value) for value in active["rows"]["lower"]],
        "row_upper": [from_bits(value) for value in active["rows"]["upper"]],
        "indptr": active["indptr"],
        "indices": active["indices"],
        "values": [from_bits(value) for value in active["values"]],
    }
    original_lp = {
        **original, "kinds": lp["kinds"], "lower": lp["lower"], "upper": lp["upper"],
    }
    return event, lp, original_lp


def exact_dual_lower(model, row_duals):
    """Evaluate the boxed minimization Lagrangian at binary64 multipliers exactly."""
    bound = Fraction(model["objective_offset"])
    residual = list(map(Fraction, model["objective"]))
    for row, raw in enumerate(row_duals):
        multiplier = Fraction(from_bits(raw))
        if not multiplier:
            continue
        side = model["row_lower"] if multiplier > 0 else model["row_upper"]
        rhs = side[row]
        if rhs is None or not math.isfinite(rhs):
            raise ValueError("Invalid sign for row multiplier on an unbounded side")
        bound += multiplier * Fraction(rhs)
        for position in range(model["indptr"][row], model["indptr"][row + 1]):
            residual[model["indices"][position]] -= multiplier * Fraction(model["values"][position])
    for col, value in enumerate(residual):
        if value:
            side = model["lower"] if value > 0 else model["upper"]
            bound += value * Fraction(side[col])
    return bound


def independent_lp(binary, lp, archived):
    result = run_probe(binary, "relax", lp, [])
    if result["status"] != "Optimal":
        raise ValueError(f"Frozen LP did not reach numerical optimum: {result['status']}")
    exact_lower = exact_dual_lower(lp, result["row_duals"])
    result.update(
        bound_provenance="HiGHS numerical simplex optimum on frozen box",
        exact_dual_lower_bound=str(exact_lower),
        exact_dual_bound_supports_prune=(
            exact_lower >= Fraction(from_bits(archived["incumbent_upper"]))
        ),
        numerical_delta_from_archived_bound=float_bits(
            from_bits(result["bound"]) - from_bits(archived["bound"])
        ),
    )
    return result


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--probe", required=True, type=Path)
    parser.add_argument("--archive", type=Path, default=ARCHIVE)
    parser.add_argument("--frozen-relaxation", type=Path, default=FROZEN)
    parser.add_argument("--mutate-offset", action="store_true",
                        help="raise the transported accepted-start model offset by 1")
    parser.add_argument("--write-models", type=Path, metavar="DIR",
                        help="write timing-arm MPS fixtures and report probe full solves to stderr")
    args = parser.parse_args()
    model = json.loads((args.archive / "models" / "A.json").read_text())
    start = model.pop("start")
    candidates = [("accepted-start", start), ("rejected-start", [2.0, *start[1:]])]
    for case, point in candidates:
        model["objective_offset"] = 16.0 + float(args.mutate_offset and case == "accepted-start")
        candidate = [float_bits(value) for value in point]
        result = run_probe(args.probe, "candidate", model, candidate)
        record = snapshot(case, "candidate", model, point)
        if result["candidate"] != candidate:
            raise ValueError("C++ candidate echo differs from transported candidate")
        record.update(result, node_depth=0, node_ancestry=[],
                      decision_source="HighsMipSolverData::trySolution")
        if record["decision"] == "accepted":
            record.update(cutoff=record["new_search_limit"], cutoff_scope="numerical",
                          cutoff_provenance="HiGHS computeNewUpperLimit")
        print(json.dumps(record, separators=(",", ":")))

    model["objective_offset"] = 0.0
    with (args.archive / "decisions" / SOURCE).open() as source:
        event = json.loads(next(line for i, line in enumerate(source) if i == EVENT_INDEX))
    if (event["kind"], event["path"]) != ("cutoff", "after_optimum"):
        raise ValueError("Historical event index no longer points to the intended cutoff")
    box = event["node_box"]
    result = run_probe(args.probe, "prune", model, [
        event["bound"], event["incumbent_upper"], event["depth"], *box["lower"], *box["upper"],
    ])
    if result["node_domain"] != box:
        raise ValueError("C++ domain echo differs from transported historical box")
    frozen, full_lp, original_lp = frozen_relaxation(args.frozen_relaxation, model, event)
    record = snapshot("historical-prune", "prune", model, start)
    record.update(result, cutoff_scope="exact",
                  cutoff_provenance="recorded certified incumbent as supplied to the queue",
                  bound_provenance="recorded native lower bound as supplied to the queue",
                  node_depth=event["depth"], node_id=event["node"],
                  node_ancestry=frozen["ancestry"], incumbent=event["incumbent"],
                  active_row_count=event["rows"], generated_rows_captured=True,
                  generated_row_original_capture=False,
                  active_rows_provenance="matching live reconstruction of historical node",
                  generated_row_validity_scope="scope relative to historical node not established",
                  full_relaxation_lp=independent_lp(args.probe, full_lp, event),
                  original_rows_lp=independent_lp(args.probe, original_lp, event),
                  historical_capture=SOURCE, historical_event_index=EVENT_INDEX)
    print(json.dumps(record, separators=(",", ":")))

    if args.write_models:
        args.write_models.mkdir(parents=True, exist_ok=True)
        for offset in (0.0, 16.0):
            model["objective_offset"] = offset
            path = args.write_models.resolve() / f"A-offset-{int(offset)}.mps"
            result = run_probe(args.probe, "solve", model, [path])
            print(json.dumps(dict(result, fixture=path.name)), file=sys.stderr)


if __name__ == "__main__":
    main()
