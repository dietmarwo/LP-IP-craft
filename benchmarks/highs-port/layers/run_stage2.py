#!/usr/bin/env python3
"""Check native basis operations from two independent reference executions."""
import argparse
from hashlib import sha256
import json
import os
from pathlib import Path
import random
import subprocess

from run_stage0 import MODEL, first_diff, records


def probe_inputs():
    gen = random.Random(64128)
    count = 96
    output = [str(count)]
    for case in range(count):
        n = 1 + case % 24
        pattern = case // 24
        basics = list(range(n))
        start, index, value = [0], [], []
        for j in range(n):
            entries = []
            for i in range(n):
                if i == j:
                    continue
                if (
                    (pattern == 0 and abs(i - j) == 1)
                    or (pattern == 1 and i < j and gen.random() < 0.2)
                    or (pattern == 2 and gen.random() < 0.5)
                    or (pattern == 3 and gen.random() < 0.22)
                ):
                    entries.append((i, gen.choice([-2., -1., -0.25, 0.5, 1.5])))
            diagonal = 2. * n + gen.choice([0.75, 1.25, 1.5, 1.75])
            if pattern == 3 and j % 4 == 0:
                basics[j] = n + j
            elif pattern == 1 and not entries:
                diagonal = -1.
            entries.append((j, diagonal))
            gen.shuffle(entries)
            for i, v in entries:
                index.append(i)
                value.append(v)
            start.append(len(index))
        gen.shuffle(basics)
        output.append(f"{n} {len(index)}")
        output.extend(" ".join(map(str, data)) for data in (basics, start, index, value))
    return count, ("\n".join(output) + "\n").encode()


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    for name in ("oracle", "rust", "model", "stage0", "stage1", "out"):
        parser.add_argument("--" + name, type=lambda value: Path(value).resolve(), required=True)
    args = parser.parse_args()
    if sha256(args.model.read_bytes()).hexdigest() != MODEL:
        raise ValueError("reference requires the original lectsched-2 MPS")
    args.out.mkdir(parents=True, exist_ok=True)
    cpu = min(os.sched_getaffinity(0))
    live = args.out / "live"
    restored = args.out / "restored"
    scale = args.stage1 / "composed_scale.txt"
    checkpoints = args.stage0 / "fresh-one"
    replay = {}
    for directory, command in (
        (live, ["capture", args.model, "--options_file", args.stage0 / "reference.options"]),
        (restored, ["restore", checkpoints, restored]),
    ):
        directory.mkdir()
        tape = directory / "tape.bin"
        env = os.environ | {
            "LPIP_LAYER_CAPTURE": str(directory),
            "LPIP_LAYER_FACTOR_TAPE": str(tape),
        }
        with (directory / "process.log").open("w") as log:
            subprocess.run(
                ["taskset", "-c", str(cpu), str(args.oracle / command[0]), *map(str, command[1:])],
                cwd=directory, env=env, stdout=log, stderr=subprocess.STDOUT, check=True, timeout=80,
            )
        for name in ("1.trace", "2.trace"):
            divergence = first_diff(records(checkpoints / name), records(directory / name))
            if divergence:
                raise AssertionError((directory.name, name, divergence))
        output = subprocess.check_output([args.rust, tape, scale], text=True, timeout=30)
        (directory / "rust.log").write_text(output)
        replay[directory.name] = {
            "tape_sha256": sha256(tape.read_bytes()).hexdigest(),
            "rust": output.splitlines(),
        }
    if replay["live"] != replay["restored"]:
        raise AssertionError(("live and restored factor witnesses differ", replay))

    count, probes = probe_inputs()
    probe_tape = args.out / "probes.bin"
    (args.out / "probes.input").write_bytes(probes)
    subprocess.run(
        [str(args.oracle / "factor_probe")], input=probes, check=True, timeout=20,
        env=os.environ | {"LPIP_LAYER_FACTOR_TAPE": str(probe_tape)},
    )
    output = subprocess.check_output([args.rust, probe_tape, "--probes"], text=True, timeout=20)
    (args.out / "probes.log").write_text(output)
    total = f"events={count * 6} checkpoints={count} ftran={count * 2} btran={count * 2} updates=0"
    if total not in output.splitlines():
        raise AssertionError(("incomplete generated factor probes", output))
    report = {
        "model_sha256": MODEL,
        "scaled_stage1_sha256": sha256(scale.read_bytes()).hexdigest(),
        "probe_cases": count,
        "probe_input_sha256": sha256(probes).hexdigest(),
        "probe_tape_sha256": sha256(probe_tape.read_bytes()).hexdigest(),
        "probe_counts": total,
        **replay,
    }
    (args.out / "summary.json").write_text(json.dumps(report, indent=2) + "\n")
    print("\n".join(report["live"]["rust"]))
    print(total)


if __name__ == "__main__":
    main()
