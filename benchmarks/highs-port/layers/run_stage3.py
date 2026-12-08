#!/usr/bin/env python3
"""Execute the warm/cold serial simplex and original-model certificate gates."""
import argparse
from hashlib import sha256
import json
import os
from pathlib import Path
import subprocess


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    for arg in ("oracle", "rust", "rust-ray", "stage0", "stage1", "out"):
        parser.add_argument("--" + arg, type=lambda p: Path(p).resolve(), required=True)
    args = parser.parse_args()
    args.out.mkdir(parents=True, exist_ok=True)
    cpu = str(min(os.sched_getaffinity(0)))
    fixture = args.stage0 / "fresh-one"
    scale = args.stage1 / "composed_scale.txt"
    report = {}
    for mode in ("warm", "cold"):
        directory = args.out / mode
        directory.mkdir()
        tape = directory / "simplex.bin"
        cmd = ["taskset", "-c", cpu, args.oracle / "restore", fixture, directory]
        if mode == "cold":
            cmd.append("--cold")
        env = os.environ | {"LPIP_LAYER_DUAL_TAPE": str(tape)}
        subprocess.run(cmd, cwd=directory, env=env, check=True, timeout=120)
        if mode == "warm":
            for name in ("1.trace", "2.trace"):
                if (directory / name).read_bytes() != (fixture / name).read_bytes():
                    raise AssertionError(f"warm reference witness diverged: {name}")
        expected = {"warm": (495, 2), "cold": (1539, 10)}[mode]
        output = subprocess.check_output([args.rust, tape, scale], text=True, timeout=120)
        if f"composed_pivots={expected[0]} reinversions={expected[1]}" not in output:
            raise AssertionError((mode, output))
        (directory / "rust.log").write_text(output)
        report[mode] = {
            "trace_sha256": sha256((directory / "2.trace").read_bytes()).hexdigest(),
            "tape_sha256": sha256(tape.read_bytes()).hexdigest(),
            "rust": output.splitlines(),
        }
        print(mode, output, end="")
    ray = args.out / "reference-rays.txt"
    ray.write_bytes(subprocess.check_output([args.oracle / "ray"], timeout=20))
    report["rays"] = subprocess.check_output([args.rust_ray, ray], text=True, timeout=20).strip()
    print(report["rays"])
    (args.out / "summary.json").write_text(json.dumps(report, indent=2) + "\n")


if __name__ == "__main__":
    main()
