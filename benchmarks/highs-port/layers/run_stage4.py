#!/usr/bin/env python3
"""Compare continuous LP presolve and postsolve with pinned HiGHS."""

import argparse
from hashlib import sha256
import json
import os
from pathlib import Path
import re
import subprocess


def run(command, directory, env=None):
    return subprocess.run(
        command, cwd=directory, env=env, check=True, text=True,
        stdout=subprocess.PIPE, stderr=subprocess.STDOUT, timeout=120,
    ).stdout


def decimal(line):
    return " ".join(
        str(float.fromhex(word)) if word.lstrip("-").startswith("0x") else word
        for word in line.split()
    )


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    for arg in ("oracle", "sweep", "doubleton", "captures", "out"):
        parser.add_argument("--" + arg, type=lambda p: Path(p).resolve(), required=True)
    args = parser.parse_args()
    args.out.mkdir(parents=True)
    cpu = str(min(os.sched_getaffinity(0)))
    task = ["taskset", "-c", cpu]
    root = Path(__file__).resolve().parent
    fixture = root / "fixtures" / "sweep-fixed-singleton.mps"
    report = {"native_rule_sequence_agreement_on_frozen_lps": True, "scheduling": {}}
    combined_rules = []
    for model in ("lectsched-2-1", "lectsched-2-2", "lectsched-2-3", "lectsched-2-depth4"):
        source = args.captures / f"{model}.mps"
        tape = args.out / f"{model}.bin"
        rules = args.out / f"{model}.rules"
        replay = args.out / f"{model}.decimal"
        env = os.environ | {
            "LPIP_LAYER_PRESOLVE_RULES": str(rules),
            "LPIP_LAYER_FULL_PRESOLVE_LOG": "1",
        }
        reference = run([*task, args.oracle, source, tape], args.out, env)
        (args.out / f"{model}.reference.log").write_text(reference)
        lines = [decimal(line) for line in rules.read_text().splitlines()]
        combined_rules.extend(lines)
        replay.write_text("\n".join(lines) + "\n")
        output = run([*task, args.sweep, tape, replay, str(tape) + ".full"], args.out)
        (args.out / f"{model}.rust.log").write_text(output)
        print(model, output, end="")
        for gate in ("independent_initial_columns", "projected_row_worklist",
                     "independent_parallel_and_tail", "independent_parallel_rows"):
            match = re.search(rf"{gate}=(\d+)/(\d+) actual_count=(\d+)", output)
            assert match and len(set(match.groups())) == 1, (model, gate, output)
        assert "undo=true\n" in output and "next=end of traced reduction prefix" in output
        assert output.count("columns_with_raw_order_difference=0 full_undo=true") == 2
        assert "original_basis_differences=0" in output
        report["scheduling"][model] = {
            "fixture_sha256": sha256(source.read_bytes()).hexdigest(),
            "rule_trace_sha256": sha256(rules.read_bytes()).hexdigest(),
            "rust": output.splitlines(),
        }

    rules = args.out / "all-rules.decimal"
    rules.write_text("\n".join(combined_rules) + "\n")
    report["doubletons"] = run([*task, args.doubleton, rules], args.out).strip()
    assert report["doubletons"] == "doubleton_decisions=3"

    for model, source, flags, expected in [
        ("signed_singletons", fixture, [], "status=Complete fixed=1 singleton=2 redundant=1"),
        ("infeasible_box", args.captures / "lectsched-2-depth4.mps", ["--infeasible"],
         "status=Infeasible fixed=774"),
    ]:
        tape = args.out / f"{model}.bin"
        trace = args.out / f"{model}.rules"
        env = os.environ | {"LPIP_LAYER_PRESOLVE_RULES": str(trace)}
        reference = run([*task, args.oracle, source, tape, *flags], args.out, env)
        replay = []
        if model == "signed_singletons":
            decimal_tape = args.out / f"{model}.decimal"
            decimal_tape.write_text("\n".join(map(decimal, trace.read_text().splitlines())) + "\n")
            replay = [decimal_tape, str(tape) + ".full"]
        output = run([*task, args.sweep, tape, *replay], args.out).strip()
        assert expected in output, output
        if replay:
            assert "projected_row_worklist=4/4 actual_count=4" in output
            assert "rows=0 cols=0 nnz=0" in output
            assert output.count("columns_with_raw_order_difference=0 full_undo=true") == 2
        report[model] = {
            "fixture_sha256": sha256(source.read_bytes()).hexdigest(),
            "reference": reference.strip(),
            "rust": output,
        }
        print(model, output)

    (args.out / "summary.json").write_text(json.dumps(report, indent=2) + "\n")


if __name__ == "__main__":
    main()
