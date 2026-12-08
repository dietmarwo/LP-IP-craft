#!/usr/bin/env python3
"""Compare the clean HiGHS CLI with the probe binary on the Stage 0 full solves."""
import argparse
import json
import math
from pathlib import Path
import re
import struct
import subprocess
import sys


def get_group(pattern, text):
    match = re.search(pattern, text, re.MULTILINE)
    if match is None:
        raise ValueError(f"expected report field matching {pattern}")
    return match[1]


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--probe", required=True, type=Path)
    parser.add_argument("--clean", required=True, type=Path)
    parser.add_argument("--output", required=True, type=Path)
    args = parser.parse_args()
    args.output.mkdir(parents=True, exist_ok=True)
    capture = subprocess.run(
        [sys.executable, str(Path(__file__).with_name("capture.py")),
         "--probe", str(args.probe.resolve()), "--write-models", str(args.output)],
        check=True, text=True, capture_output=True,
    )
    (args.output / "reference.jsonl").write_text(capture.stdout)
    (args.output / "probe-full-solves.jsonl").write_text(capture.stderr)
    options = args.output / "clean.options"
    options.write_text(
        "threads = 1\nrandom_seed = 0\npresolve = off\n"
        "mip_feasibility_tolerance = 1e-7\nmip_abs_gap = 0\nmip_rel_gap = 0\n"
    )
    for line in capture.stderr.splitlines():
        probe = json.loads(line)
        model = args.output / probe["fixture"]
        solution = model.with_suffix(".sol")
        clean = subprocess.run(
            [str(args.clean.resolve()), "--options_file", str(options),
             "--solution_file", str(solution), str(model)],
            check=True, text=True, capture_output=True,
        )
        model.with_suffix(".log").write_text(clean.stdout)
        status = get_group(r"^  Status\s+(\w+)", clean.stdout)
        nodes = int(get_group(r"^  Nodes\s+(\d+)", clean.stdout))
        pivots = int(get_group(r"^  LP iterations\s+(\d+)", clean.stdout))
        reported = float(get_group(r"^Objective (\S+)", solution.read_text()))
        probe_objective, = struct.unpack(">d", bytes.fromhex(probe["objective"]))
        if (status, nodes, pivots) != (probe["status"], probe["nodes"], probe["pivots"]):
            raise ValueError(f"clean/probe status or work differs on {model.name}")
        if not math.isclose(reported, probe_objective, abs_tol=1e-12, rel_tol=1e-14):
            raise ValueError(f"clean/probe objective differs on {model.name}")
        print(json.dumps(dict(probe, clean_objective=reported,
                              objective_difference=abs(reported - probe_objective))))


if __name__ == "__main__":
    main()
