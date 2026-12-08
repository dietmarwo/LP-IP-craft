#!/usr/bin/env python3
"""Locate the first full-model divergence and audit any returned point."""
import argparse
import hashlib
import json
import math
import os
from pathlib import Path
import subprocess
import sys

sys.path.insert(0, str(Path(__file__).resolve().parents[3] / "scripts"))
from mps_to_model import parse_mps, read_text


def model_tape(model):
    costs = model["objective"]
    row_lower = model["row_lower"]
    yield f"{model['sense']} {model['objective_offset']} {len(costs)} {len(row_lower)}"
    for cost, lo, hi, kind in zip(costs, model["variable_lower"], model["variable_upper"], model["kinds"]):
        yield f"{cost} {'-inf' if lo is None else lo} {'inf' if hi is None else hi} {kind}"
    matrix = model["matrix"]
    for i, (lo, hi) in enumerate(zip(row_lower, model["row_upper"])):
        begin, end = matrix["indptr"][i:i + 2]
        terms = " ".join(f"{matrix['indices'][j]} {matrix['values'][j]}" for j in range(begin, end))
        yield f"{'-inf' if lo is None else lo} {'inf' if hi is None else hi} {end - begin} {terms}"


def audit(model, point):
    if point is None:
        return None
    if len(point) != len(model["objective"]) or not all(map(math.isfinite, point)):
        raise ValueError("invalid original-coordinate point")

    def residual(value, lower, upper):
        return max(0., value - upper if upper is not None else 0.,
                   lower - value if lower is not None else 0.)

    variables = max((residual(x, lo, hi) for x, lo, hi in
                     zip(point, model["variable_lower"], model["variable_upper"])), default=0.)
    integrality = max((abs(x - round(x)) for x, kind in zip(point, model["kinds"])
                       if kind != "continuous"), default=0.)
    rows = 0.
    matrix = model["matrix"]
    for i, (lo, hi) in enumerate(zip(model["row_lower"], model["row_upper"])):
        begin, end = matrix["indptr"][i:i + 2]
        value = math.fsum(matrix["values"][j] * point[matrix["indices"][j]] for j in range(begin, end))
        rows = max(rows, residual(value, lo, hi))
    cost = model["objective_offset"] + math.fsum(c * x for c, x in zip(model["objective"], point))
    return {"objective": cost, "max_bound_violation": variables, "max_row_violation": rows,
            "max_integrality_violation": integrality, "within_1e-6": max(rows, variables, integrality) <= 1e-6}


def point(lines, parse):
    return next(([parse(x) for x in line.split()[1:]] for line in lines if line.startswith("point ")), None)


def presolve_prefix(rust, tape, rules, out):
    expected = []
    source_lines = []
    for line in rules.read_text().splitlines():
        name, *fields = line.split()
        if name in ("main-singleton", "main-redundant", "doubleton", "mip-fixed"):
            expected.append((name, *(float.fromhex(x) if x.lstrip("-").startswith("0x") else int(x)
                                     for x in fields)))
            source_lines.append(line)
        elif name not in ("row", "doubleton-input"):
            source_lines.append(line)
            break
    result = subprocess.check_output([rust, "mip-presolve-prefix"], input=tape, timeout=30)
    (out / "rust-presolve-prefix.trace").write_bytes(result)
    actual = [(words[0], *map(float, words[1:])) for words in
              (line.split() for line in result.decode().splitlines())]
    for a, b in zip(actual, expected):
        if a != b:
            raise ValueError(f"presolve: reference {b!r}, Rust {a!r}")
    if not actual or len(actual) > len(expected):
        raise ValueError("no comparable MIP presolve prefix")
    (out / "highs-presolve-prefix.trace").write_text("\n".join(source_lines[:len(actual) + 1]) + "\n")
    return {"matched": len(actual), "unit_doubletons": sum(line[0] == "doubleton" for line in actual),
            "next_reference_rule": next(iter(source_lines[len(actual):]), None)}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    for name in ("highs", "rust", "model", "out"):
        parser.add_argument("--" + name, required=True, type=Path)
    parser.add_argument("--presolve", choices=("on", "off"), default="on")
    parser.add_argument("--nodes", type=int, default=30)
    args = parser.parse_args()
    args.out.mkdir(parents=True, exist_ok=True)
    model, _ = parse_mps(read_text(args.model))
    tape = ("\n".join(model_tape(model)) + "\n").encode()
    cols, rows = len(model["objective"]), len(model["row_lower"])
    ref_path = args.out / "highs.trace"
    rules = args.out / "highs-presolve.rules"
    rules.write_text("")
    ref_env = dict(os.environ, LPIP_LAYER_PRESOLVE_RULES=str(rules))
    subprocess.run([args.highs, "live", args.model, ref_path, args.presolve, str(args.nodes)],
                   check=True, env=ref_env, timeout=60)
    legacy_path = args.out / "rust-legacy.trace"
    shape_path = args.out / "rust-lp-shape.jsonl"
    shape_path.write_text("")
    env = dict(os.environ, LPIP_LAYER_SEARCH_SHAPE=str(shape_path))
    result = subprocess.check_output([args.rust, "legacy-mip", args.presolve, str(args.nodes)],
                                     input=tape, env=env, timeout=60)
    legacy_path.write_bytes(result)
    ref = ref_path.read_text().splitlines()
    legacy = result.decode().splitlines()
    ref_root = next((line for line in ref if line.startswith("presolve 0 0 ")), None)
    legacy_fields = dict(line.split(maxsplit=1) for line in legacy)
    shapes = [json.loads(line) for line in shape_path.read_text().splitlines()]
    legacy_shape = [shapes[0]["columns"], shapes[0]["rows"]] if shapes else None
    report = {
        "model_sha256": hashlib.sha256(args.model.read_bytes()).hexdigest(),
        "rust_input_sha256": hashlib.sha256(tape).hexdigest(),
        "model_shape": [cols, rows],
        "common_controls": {"threads": 1, "time_limit_seconds": 45, "nodes": args.nodes, "presolve": args.presolve},
        "highs": {"first_presolve": ref_root, "terminal": ref[-1],
                  "presolve_milestones": [line for line in ref if line.startswith("presolve-pass 0 ")],
                  "root_lp": next((line for line in ref if line.startswith("root 0 0 ")), None),
                  "events_excluding_point": sum(not line.startswith("point ") for line in ref),
                  "candidate": audit(model, point(ref, float.fromhex))},
        "rust_legacy": {"first_lp_shape": legacy_shape, "terminal": legacy_fields["finish"],
                        "candidate": audit(model, point(legacy, float))},
    }
    if args.presolve == "on":
        report["rust_layer_presolve"] = presolve_prefix(args.rust, tape, rules, args.out)
    (args.out / "live.json").write_text(json.dumps(report, indent=2) + "\n")
    print(json.dumps(report, indent=2))


if __name__ == "__main__":
    main()
