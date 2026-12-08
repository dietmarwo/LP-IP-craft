#!/usr/bin/env python3
"""Compare original-coordinate MIP presolve boundaries and ordered reductions."""

import argparse
from hashlib import sha256
from itertools import zip_longest
import json
import os
from pathlib import Path
import subprocess

from run_stage6_live import model_tape, parse_mps, read_text


def number(token):
    return float.fromhex(token) if token.lstrip("-").startswith("0x") else float(token)


def records(path):
    return parse_records(path.read_text().splitlines())


def parse_records(lines):
    for line in lines:
        mode, *words = line.split()
        yield (mode, *(number(word) for word in words))


def compare(left, right):
    count = 0
    for a, b in zip_longest(left, right):
        if a != b:
            return {
                "matched_prefix": count,
                "first_difference": {"highs": a[:24] if a else None, "rust": b[:24] if b else None},
            }
        count += 1
    return {"matched_prefix": count, "first_difference": None}


def fast_milestones(lines):
    return [line for line in lines if line.startswith("presolve-fast ")]


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    for name in ("highs", "rust", "model", "out"):
        parser.add_argument("--" + name, required=True, type=Path)
    phases = ("initial-rows", "initial-columns", "fast", "parallel", "after-parallel",
              "strengthen", "after-strengthen", "enumeration", "after-enumeration",
              "parallel-after-enumeration", "before-probing", "probing-input")
    parser.add_argument("--through", choices=phases, default="probing-input")
    parser.add_argument("--require-match", action="store_true")
    args = parser.parse_args()
    args.out.mkdir(parents=True, exist_ok=True)
    model, _ = parse_mps(read_text(args.model))
    source = ("\n".join(model_tape(model)) + "\n").encode()
    rules = args.out / "highs.rules"
    rules.write_text("")
    env = dict(os.environ, LPIP_LAYER_PRESOLVE_RULES=str(rules),
               LPIP_LAYER_PRESOLVE_STATE=str(args.out / "highs"))
    trace_path = args.out / "highs.search"
    subprocess.run([args.highs, "live", args.model, trace_path, "on", "30"],
                   env=env, check=True, timeout=60)
    trace_lines = trace_path.read_text().splitlines()
    pass_counts = {
        words[2]: int(words[-1])
        for line in trace_lines if line.startswith("presolve-pass 0 ")
        for words in (line.split(),)
    }
    checkpoints = {
        "fast": "presolve-outer 0 fast ",
        "parallel": "presolve-outer 1 parallel ",
        "after-parallel": "presolve-outer 1 fast ",
        "strengthen": "presolve-outer 2 strengthen ",
        "after-strengthen": "presolve-outer 2 before-dominated ",
        "enumeration": "presolve-outer 2 enumeration ",
        "after-enumeration": "presolve-outer 2 fast ",
        "parallel-after-enumeration": "presolve-outer 3 parallel ",
        "before-probing": "presolve-outer 3 fast ",
        "probing-input": "presolve-outer 4 enumeration ",
    }
    milestone_counts = {}
    for phase, prefix in checkpoints.items():
        index = next(i for i, line in enumerate(trace_lines) if line.startswith(prefix))
        pass_counts[phase] = int(trace_lines[index].split()[-1])
        milestone_counts[phase] = fast_milestones(trace_lines[:index])
    modes = {"main-singleton", "main-redundant", "mip-fixed", "mip-transform", "mip-substitution",
             "doubleton", "fixed-lower", "fixed-upper", "fixed-zero", "implied-equation",
             "parallel-row"}
    # The model snapshot independently checks the retained row's updated bounds.
    events = [record[:6] if record[0] == "parallel-row" else record
              for record in records(rules) if record[0] in modes]
    metrics = {}
    for phase in phases:
        additional = {"initial-rows": [], "initial-columns": ["columns"]}.get(phase, [phase])
        native_state = args.out / f"rust.{phase}"
        env = dict(os.environ, LPIP_LAYER_NATIVE_PRESOLVE_STATE=str(native_state))
        result = subprocess.run([args.rust, "mip-presolve-prefix", *additional], input=source,
                                capture_output=True, env=env, check=True, timeout=120)
        native_trace = args.out / f"rust.{phase}.rules"
        native_trace.write_bytes(result.stdout)
        expected_count = pass_counts[phase]
        reference_model = list(records(args.out / f"highs.{phase}"))
        rust_model = list(records(native_state))
        metrics[phase] = {
            "reference_reductions": expected_count,
            "rule_trace": compare(events[:expected_count], records(native_trace)),
            "reference_shape": reference_model[0][1:4],
            "rust_shape": rust_model[0][1:4],
            "ordered_model": compare(reference_model, rust_model),
            "rust_progress": result.stderr.decode().splitlines(),
        }
        if metrics[phase]["ordered_model"]["first_difference"]:
            metrics[phase]["model_by_original_coordinate"] = compare(
                sorted(reference_model[1:]), sorted(rust_model[1:])
            )
        if phase in milestone_counts:
            metrics[phase]["milestones_match"] = (
                milestone_counts[phase] == fast_milestones(metrics[phase]["rust_progress"])
            )
        if phase == args.through:
            break
    report = {"model_sha256": sha256(args.model.read_bytes()).hexdigest(), "passes": metrics}
    if args.through == "probing-input":
        initial_order = []
        for line in trace_lines:
            if line.startswith("probing-rank "):
                initial_order.append(line)
            if line.startswith("probing-decision "):
                break
        output = subprocess.run([args.rust, "mip-presolve-prefix", "probing-order"], input=source,
                                capture_output=True, check=True, timeout=120)
        native_order = output.stdout.decode().splitlines()
        (args.out / "rust.probing-order").write_bytes(output.stdout)
        report["initial_probing_order"] = {
            "reference_candidates": len(initial_order),
            "rust_candidates": len(native_order),
            **compare(parse_records(initial_order), parse_records(native_order)),
        }
    (args.out / "report.json").write_text(json.dumps(report, indent=2) + "\n")
    print(json.dumps(report, indent=2))
    if args.require_match:
        unmatched_probe = report.get("initial_probing_order", {}).get("first_difference")
        if unmatched_probe or any(
            metric["rule_trace"]["first_difference"] or metric["ordered_model"]["first_difference"]
            or not metric.get("milestones_match", True)
            for metric in metrics.values()
        ):
            raise SystemExit(1)


if __name__ == "__main__":
    main()
