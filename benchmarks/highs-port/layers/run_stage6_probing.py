#!/usr/bin/env python3
"""Compare ordered live Stage 6 presolve probing on the original lectsched-2."""

import argparse
from hashlib import sha256
from itertools import zip_longest
import json
import os
from pathlib import Path
import subprocess

from run_stage6_live import model_tape, parse_mps, read_text
from run_stage6_presolve import compare, number, records


SNAPSHOTS = (
    "probing-input", "after-first-probing", "after-probing-fast",
    "after-probing-parallel", "after-probing-parallel-fast",
    "second-probing-input", "after-second-probing",
    "third-probing-input", "after-third-probing",
)


def passes(path):
    current = None
    side = None
    for line in path.read_text().splitlines():
        kind, *values = line.split()
        if kind == "probing-rank" and current is None:
            current = {key: [] for key in ("ranks", "sides", "global_bounds", "undo")}
        if current is None:
            if kind == "root":
                break
            continue
        if kind == "probing-rank":
            current["ranks"].append(tuple(map(int, values)))
        elif kind in ("probe-side", "native-side"):
            if kind == "probe-side":
                values.pop(3)  # reference's rule-enable flag
            column, value, infeasible, count, safe = map(int, values)
            # Either sentinel means all observed changes precede the zero-cost boundary.
            side = ((column, value, infeasible, count, count if safe == -1 else safe), [])
            current["sides"].append(side)
        elif kind == "probe-bound":
            side[1].append(tuple(map(number, values[2:])))
        elif kind == "probe-reason":
            side[1][-1] += (int(values[0]),)
        elif kind in ("probe-global", "native-global"):
            current["global_bounds"].append(tuple(map(number, values)))
        elif kind in ("probe-undo-fixed", "probe-undo-substituted"):
            current["undo"].append((kind, *map(number, values)))
        elif kind == "probe-pass-stop":
            current["stop"] = (tuple(map(int, values)),)
        elif (kind == "presolve-outer" and values[1] == "probing") or kind == "probe-pass-end":
            current["handoff"] = (tuple(map(int, values[-4:])),)
            yield current
            current = None


def compare_pass(reference, native):
    if reference is None or native is None:
        return {"matches": False, "missing": "HiGHS" if reference is None else "Rust"}
    metrics = {kind: compare(reference[kind], native.get(kind, []))
               for kind in ("ranks", "global_bounds", "undo", "stop", "handoff")}
    metrics["sides"] = compare((item[0] for item in reference["sides"]),
                               (item[0] for item in native["sides"]))
    ref_bounds = ((key, bound) for key, bounds in reference["sides"] for bound in bounds)
    rust_bounds = ((key, bound) for key, bounds in native["sides"] for bound in bounds)
    metrics["conditional_bounds_and_reasons"] = compare(ref_bounds, rust_bounds)
    metrics["matches"] = all(metric["first_difference"] is None for metric in metrics.values())
    return metrics


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    for name in ("highs", "rust", "model", "out"):
        parser.add_argument("--" + name, required=True, type=Path)
    parser.add_argument("--require-match", action="store_true")
    args = parser.parse_args()
    out = args.out.resolve()
    out.mkdir(parents=True, exist_ok=True)
    text = read_text(args.model)
    model, _ = parse_mps(text)
    tape = ("\n".join(model_tape(model)) + "\n").encode()
    reference_trace = out / "highs.trace"
    native_trace = out / "rust.trace"
    env = dict(os.environ, LPIP_LAYER_PRESOLVE_STATE=str(out / "highs"))
    subprocess.run([args.highs, "live", args.model, reference_trace, "on", "30"],
                   check=True, env=env, timeout=90)
    env = dict(os.environ, LPIP_LAYER_NATIVE_PROBING_STATE=str(out / "rust"))
    with native_trace.open("wb") as trace, (out / "rust.log").open("wb") as log:
        subprocess.run([args.rust, "mip-presolve-prefix", "live-probing"], input=tape,
                       stdout=trace, stderr=log, check=True, env=env, timeout=120)
    stages = [compare_pass(a, b) for a, b in
              zip_longest(passes(reference_trace), passes(native_trace))]
    snapshots = {phase: compare(records(out / f"highs.{phase}"),
                                records(out / f"rust.{phase}"))
                 for phase in SNAPSHOTS}
    success = len(stages) == 3 and all(stage["matches"] for stage in stages) and all(
        state["first_difference"] is None for state in snapshots.values()
    )
    report = {
        "original_model_sha256": sha256(text.encode()).hexdigest(),
        "passes": stages, "ordered_snapshots": snapshots, "matches": success,
    }
    report_text = json.dumps(report, indent=2)
    (out / "report.json").write_text(report_text + "\n")
    print(report_text)
    if args.require_match and not success:
        raise SystemExit(1)


if __name__ == "__main__":
    main()
