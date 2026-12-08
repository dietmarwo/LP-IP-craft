#!/usr/bin/env python3
"""Gate ordered repeatability, independent warm restore and a negative control."""
import argparse
from hashlib import sha256
import itertools
import json
import os
from pathlib import Path
import subprocess

MODEL = "e35e5a9862f1e630ead312f348fe6e31cf54e989b691b680cbc87e97a9051fdf"
OPTIONS = """parallel = off
threads = 1
time_limit = 60
simplex_iteration_limit = 300000
mip_max_nodes = 1000000
mip_rel_gap = 0
mip_abs_gap = 0
"""


def first_diff(a, b):
    for i, (x, y) in enumerate(itertools.zip_longest(a, b), 1):
        if x != y:
            return {"line": i, "expected": (x or "")[:220], "actual": (y or "")[:220]}
    return None


def records(path):
    return path.read_text().splitlines()


def pivots(lines):
    return [line.split()[3:6] for line in lines if line.startswith("pivot ")]


def main():
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument("--oracle", required=True, type=Path)
    p.add_argument("--model", required=True, type=Path)
    p.add_argument("--historical-trace", required=True, type=Path)
    p.add_argument("--out", required=True, type=Path)
    a = p.parse_args()
    if sha256(a.model.read_bytes()).hexdigest() != MODEL:
        raise ValueError("reference requires the original lectsched-2 MPS")
    a.out.mkdir(parents=True, exist_ok=True)
    options = a.out / "reference.options"
    options.write_text(OPTIONS)
    cpu = min(os.sched_getaffinity(0))
    def run(name, command, env=None):
        directory = a.out / name
        directory.mkdir()
        with (directory / "process.log").open("w") as log:
            subprocess.run(["taskset", "-c", str(cpu), *map(str, command(directory))],
                           env=env(directory) if env else None, stdout=log,
                           stderr=subprocess.STDOUT, check=True, timeout=80)
        return directory

    first = run("fresh-one", lambda _: [a.oracle / "capture", a.model, "--options_file", options],
                lambda d: os.environ | {"LPIP_LAYER_CAPTURE": str(d.resolve())})
    second = run("fresh-two", lambda _: [a.oracle / "capture", a.model, "--options_file", options],
                 lambda d: os.environ | {"LPIP_LAYER_CAPTURE": str(d.resolve())})
    restored = run("restored", lambda d: [a.oracle / "restore", first, d])
    alternate = run("mutated", lambda d: [a.oracle / "restore", first, d, "--mutate"])
    outcome = {"model_sha256": MODEL, "cpu": cpu}
    for i in (1, 2):
        name = f"{i}.trace"
        expected = records(first / name)
        for control in (second, restored):
            divergence = first_diff(expected, records(control / name))
            if divergence:
                raise AssertionError((control.name, name, divergence))
        outcome[str(i)] = {"events": len(expected), "pivots": len(pivots(expected)),
                           "trace_sha256": sha256((first / name).read_bytes()).hexdigest(),
                           "terminal": [line for line in expected if line.startswith("terminal ")]}
    last = records(first / "2.trace")
    old = [line.split()[1:4] for line in records(a.historical_trace) if line.startswith("S6P ")]
    assert len(old) == 8 and pivots(last)[:8] == old, (pivots(last)[:8], old)
    assert len(pivots(last)) == 495, outcome
    counterexample = records(alternate / "2.trace")
    first_change = first_diff(last, counterexample)
    first_pivot = first_diff([" ".join(e) for e in pivots(last)],
                             [" ".join(e) for e in pivots(counterexample)])
    assert first_change and first_pivot, (first_change, first_pivot)
    outcome["historical_pivot_prefix"] = len(old)
    outcome["first_mutation_divergence"] = first_change
    outcome["first_mutation_pivot"] = first_pivot
    (a.out / "summary.json").write_text(json.dumps(outcome, indent=2) + "\n")
    print(json.dumps(outcome, indent=2))


if __name__ == "__main__":
    main()
