#!/usr/bin/env python3
"""Compare the native IPX phases of the live serial MIP root with pinned HiGHS."""

import argparse
import hashlib
import json
import os
from itertools import zip_longest
import math
from pathlib import Path
import subprocess

from run_stage6_live import model_tape, parse_mps, read_text
from run_stage6_presolve import number


VECTORS = ("x", "xl", "xu", "y", "zl", "zu")


def read_ipx(path, reference):
    model = {"columns": []}
    states, basis_states = {}, {}
    phase, exit_, finish = None, None, None
    bases = {}
    for line in path.open():
        key, *args = line.split()
        if key == "phase" and args[0] == "diagonal":
            if exit_ is not None:
                raise ValueError("encountered a new IPX run before the prior run finished")
            exit_ = args[1:]
        elif key == "phase" and args[0] == "preconditioned":
            finish = (int(args[1]), int(args[2]) == 1, int(args[4]) == 1)
            break
        elif key == "basis-live-finish":
            finish = (int(args[0]), bool(int(args[1])), bool(int(args[2])))
            break
        elif key == "basis-live-stop":
            finish = tuple(args)
            break
        elif key == "iterate":
            target = basis_states if exit_ is not None else states
            iteration = int(args[0])
            phase = target.setdefault(iteration, {})
            phase["metrics"] = tuple(map(number, args[1:]))
        elif key == "basis-iterate":
            iteration, work, changes, dual_dropped = map(int, args)
            phase = basis_states.setdefault(iteration, {})
            phase["work"] = (work, changes, 0, dual_dropped)
        elif key == "column":
            model["columns"].append(tuple(map(number, args)))
        elif key in {"matrix", "b", "c", "lb", "ub"}:
            model[key] = tuple(map(number, args))
        elif key in {"crash-guess", "crash-final", "basis-first"}:
            bases.setdefault(key, tuple(map(int, args)))
        elif phase is not None and (key in VECTORS or key == "work" and reference):
            phase[key] = tuple(map(number, args))
    if exit_ is None:
        raise ValueError("missing diagonal-phase exit")
    return model, states, exit_, bases, basis_states, finish


def compare(a, b, tolerance=0.):
    if a is None or b is None:
        return {"available": False, "matches": False}
    max_delta = 0.
    first = None
    for i, (x, y) in enumerate(zip_longest(a, b)):
        if x == y:
            continue
        delta = abs(x - y) if x is not None and y is not None else float("inf")
        if not math.isfinite(delta):
            delta = float("inf")
        max_delta = max(max_delta, delta)
        if delta > tolerance and first is None:
            first = {"index": i, "highs": str(x), "rust": str(y)}
    return {
        "matches": first is None,
        "first_difference": first,
        "maximum_absolute_delta": max_delta if max_delta < float("inf") else "inf",
    }


def compare_states(reference, native, fields, tolerance):
    record = {}
    for i in sorted(reference.keys() | native.keys()):
        ref, rust = reference.get(i, {}), native.get(i, {})
        record[i] = {
            key: compare(ref.get(key), rust.get(key), tolerance if key in VECTORS else 0.)
            for key in fields
        }
    return record, bool(record) and all(
        comparison["matches"] for row in record.values() for comparison in row.values()
    )


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    for name in ("highs", "rust", "model", "out"):
        parser.add_argument("--" + name, required=True, type=Path)
    parser.add_argument("--require-prefix-match", action="store_true")
    parser.add_argument("--require-match", action="store_true")
    args = parser.parse_args()
    out = args.out.resolve()
    out.mkdir(parents=True, exist_ok=True)
    ref, rust = out / "highs.ipx", out / "rust.ipx"
    ref.write_text("")
    subprocess.run([args.highs, "live", args.model, out / "highs.trace", "on", "30"],
                   env=dict(os.environ, LPIP_LAYER_IPX_STATE=str(ref)), check=True, timeout=75)
    model, _ = parse_mps(read_text(args.model))
    original_tape = ("\n".join(model_tape(model)) + "\n").encode()
    with (out / "rust.trace").open("wb") as trace, (out / "rust.log").open("wb") as log:
        subprocess.run([args.rust, "mip-presolve-prefix", "ipx-prefix"],
                       input=original_tape, stdout=trace, stderr=log,
                       env=dict(os.environ, LPIP_LAYER_IPX_STATE=str(rust)), check=True, timeout=75)
    ref_model, ref_states, ref_exit, ref_basis, ref_main, ref_finish = read_ipx(ref, True)
    rus_model, rus_states, rus_exit, rus_basis, rus_main, rus_finish = read_ipx(rust, False)
    model_matches = all(c == 0. for c in ref_model.pop("c")) and ref_model == rus_model
    diagonal, diagonal_matches = compare_states(
        ref_states, rus_states, (*VECTORS, "metrics"), 0.)
    bases = {key: compare(ref_basis.get(key), rus_basis.get(key))
             for key in ("crash-guess", "crash-final", "basis-first")}
    prefix_matches = (model_matches and diagonal_matches
                      and ref_exit[0] == rus_exit[0]
                      and ref_exit[1:] == ["0", "0", "0"]
                      and rus_exit[1] in ("Some(IterationLimit)", "Some(Stalled)")
                      and all(item["matches"] for item in bases.values()))
    tolerance = 0.
    main_states, main_matches = compare_states(
        ref_main, rus_main, (*VECTORS, "work"), tolerance)
    matches = prefix_matches and main_matches and ref_finish == rus_finish
    report = {
        "model_sha256": hashlib.sha256(args.model.read_bytes()).hexdigest(),
        "model_matches": model_matches, "diagonal": diagonal,
        "reference_exit": ref_exit, "rust_exit": rus_exit,
        "basis_columns": bases, "prefix_matches": prefix_matches,
        "basis_iterations": main_states, "reference_finish": ref_finish, "rust_finish": rus_finish,
        "basis_absolute_tolerance": tolerance, "matches": matches,
    }
    data = json.dumps(report, indent=2, allow_nan=False)
    (out / "report.json").write_text(data + "\n")
    print(data)
    if (args.require_prefix_match and not prefix_matches) or (args.require_match and not matches):
        raise SystemExit(1)


if __name__ == "__main__":
    main()
