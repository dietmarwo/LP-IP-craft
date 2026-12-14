#!/usr/bin/env python3
"""Replay identical LP sequences in isolated subprocesses and keep raw measurements."""

import argparse
from collections import Counter
from concurrent.futures import ThreadPoolExecutor
import json
import os
from pathlib import Path
import platform
import resource
from statistics import median
import subprocess
import sys
from time import perf_counter

ARMS = ("native-cold", "native-batch", "native-session", "native-streams", "highs-cold", "highs-session")
FAMILIES = ("bounded", "degenerate", "scaled", "interruptions", "maximize")


def parser():
    result = argparse.ArgumentParser(description=__doc__)
    result.add_argument("--workload", choices=("scenario", "growing"), required=True)
    result.add_argument("--family", choices=FAMILIES, default="bounded")
    result.add_argument("--counts", nargs="+", type=int)
    result.add_argument("--workers", nargs="+", type=int, choices=(1, 2))
    result.add_argument("--settings", nargs="+", choices=("aligned", "normal"), default=["aligned", "normal"])
    result.add_argument("--arms", nargs="+", choices=ARMS, default=ARMS)
    result.add_argument("--seed", type=int, default=2046)
    result.add_argument("--repetitions", type=int, default=7)
    result.add_argument("--output", type=Path)
    result.add_argument("--child", action="store_true", help=argparse.SUPPRESS)
    return result


def read_peak_rss():
    # On Linux getrusage can carry the driver's peak across fork and exec.
    status = Path("/proc/self/status")
    if sys.platform == "linux" and status.is_file():
        for line in status.read_text(encoding="ascii").splitlines():
            if line.startswith("VmHWM:"):
                return int(line.split()[1]), "proc_vm_hwm"
    peak_rss = resource.getrusage(resource.RUSAGE_SELF).ru_maxrss
    return (peak_rss / 1024 if sys.platform == "darwin" else peak_rss), "getrusage"


def child(args):
    arm, = args.arms
    workers, = args.workers
    count, = args.counts
    settings, = args.settings
    affinity = None
    if hasattr(os, "sched_getaffinity"):
        cpus = sorted(os.sched_getaffinity(0))
        os.sched_setaffinity(0, cpus[:min(workers, count)])
        affinity = sorted(os.sched_getaffinity(0))

    from .backends import run_batch, run_block, run_streams
    from .traces import growing_trace, scenario_trace

    trace = (scenario_trace(args.seed, count, family=args.family) if args.workload == "scenario"
             else growing_trace(args.seed, count))
    started = perf_counter()
    if arm == "native-batch":
        version, rows = run_batch(trace, workers, settings)
    elif arm == "native-streams":
        version, rows = run_streams(trace, workers)
    elif workers == 1 or not trace.edits:
        version, rows = run_block(trace.initial, trace.edits, arm, settings)
    else:
        # Each worker builds its own state at the start of a contiguous chunk.
        # Any edit crossing the split is already included in the second initial model.
        cut = (len(trace.edits) + 2) // 2
        second = trace.initial
        for edit in trace.edits[:cut]:
            second = second.apply(edit)
        with ThreadPoolExecutor(workers) as pool:
            first_future = pool.submit(run_block, trace.initial, trace.edits[:cut - 1], arm, settings)
            second_future = pool.submit(run_block, second, trace.edits[cut:], arm, settings)
            version, rows = first_future.result()
            _, tail = second_future.result()
        rows.extend(tail)
        rows[cut]["edit"] = trace.edits[cut - 1].kind
    elapsed = perf_counter() - started
    peak_rss, rss_source = read_peak_rss()
    return dict(version=version, cpu_affinity=affinity, digest=trace.digest, rows=rows,
                runtime_seconds=elapsed, peak_rss_kib=peak_rss, rss_source=rss_source,
                dimensions=[len(trace.initial.rows), len(trace.initial.ids),
                            sum(len(col) for col in trace.initial.matrix)])


def correctness(record, oracle, workload):
    from math import isclose

    rows = record["rows"]
    if oracle["digest"] != record["digest"] or len(oracle["rows"]) != len(rows):
        raise ValueError("solver did not replay the reference trace")
    previous = None
    for i, (row, reference) in enumerate(zip(rows, oracle["rows"], strict=True)):
        expected_status = "infeasible" if record["family"] == "interruptions" and i % 10 == 1 else "optimal"
        if row["status"] != expected_status:
            row["failures"].append(f"synthetic trace expects {expected_status}, got {row['status']}")
        if row["status"] != reference["status"]:
            row["failures"].append(f"status {row['status']} differs from {reference['status']}")
        objective = row.get("objective")
        expected = reference.get("objective")
        if objective is not None and expected is not None:
            if not isclose(objective, expected, rel_tol=1e-7, abs_tol=1e-7):
                row["failures"].append(f"objective {objective} differs from {expected}")
            bound = row.get("bound")
            if bound is not None:
                gap = expected - bound if record["family"] != "maximize" else bound - expected
                if gap < -1e-7 * max(1.0, abs(expected)):
                    row["failures"].append(f"bound {bound} crosses oracle objective {expected}")
        if (workload == "growing" and row["edit"] == "append" and objective is not None
                and previous is not None and objective > previous + 1e-7 * max(1.0, abs(previous))):
            row["failures"].append("append raised the minimization objective")
        previous = objective


def run_child(args, count, workers, settings, arm):
    call = [sys.executable, "-m", "benchmarks.lp_session.run", "--child", "--workload", args.workload,
            "--family", args.family,
            "--seed", str(args.seed), "--counts", str(count), "--workers", str(workers),
            "--settings", settings, "--arms", arm]
    env = dict(os.environ, OPENBLAS_NUM_THREADS="1", OMP_NUM_THREADS="1", MKL_NUM_THREADS="1")
    started = perf_counter()
    finished = subprocess.run(call, env=env, text=True, capture_output=True, check=False)
    wall_seconds = perf_counter() - started
    if finished.returncode:
        raise RuntimeError(f"{' '.join(call)} exited {finished.returncode}\n{finished.stderr}")
    result = json.loads(finished.stdout)
    result.update(arm=arm, workers=workers, settings=settings, workload=args.workload,
                  family=args.family, count=count, seed=args.seed, wall_seconds=wall_seconds)
    return result


def summary(records):
    values = [row["wall_seconds"] for row in records]
    latency = sorted(r["update_seconds"] for record in records for r in record["rows"]
                     if r["edit"] != "initial" and "update_seconds" in r)
    p95 = "—" if not latency else f"{1000 * latency[(95 * len(latency) + 99) // 100 - 1]:.3f}"
    failures = sum(bool(row["failures"]) for record in records for row in record["rows"])
    rss = max(r["peak_rss_kib"] for r in records) / 1024
    final = records[0]
    counts = Counter()
    for row in final["rows"]:
        if "reuse" in row:
            counts[row["reuse"]] += 1
    reuse = ", ".join(f"{key}={value}" for key, value in sorted(counts.items())) or "—"
    print(f"| {final['settings']} | {final['count']} | {final['workers']} | {final['arm']} | "
          f"{median(values):.3f} | {p95} | {rss:.1f} | {failures} | {reuse} |", flush=True)
    return failures


def main():
    cli = parser()
    args = cli.parse_args()
    if args.child:
        print(json.dumps(child(args), allow_nan=False))
        return 0
    if not args.output:
        cli.error("--output is required")
    counts = args.counts or ([1, 100, 1500] if args.workload == "scenario" else [10, 50, 100])
    worker_counts = args.workers or ([1, 2] if args.workload == "scenario" else [1])
    if any(count < 1 for count in counts) or args.repetitions < 1:
        cli.error("counts and repetitions must be positive")
    if args.workload == "growing" and worker_counts != [1]:
        cli.error("dependent growing rounds use one worker")
    if args.workload == "growing":
        args.arms = [arm for arm in args.arms if arm not in ("native-batch", "native-streams")]
    if not args.arms:
        cli.error("at least one solver arm is required")
    print("| Settings | Count | Workers | Arm | Median wall s | p95 update ms | Peak RSS MiB | Failures | Reuse (first repeat) |", flush=True)
    print("|---|---:|---:|---|---:|---:|---:|---:|---|", flush=True)
    total_failures = 0
    with args.output.open("w", encoding="utf-8") as output:
        output.write(json.dumps({"metadata": {"python": sys.version, "executable": sys.executable,
                                              "platform": platform.platform(), "command": sys.argv}}) + "\n")
        for settings in args.settings:
            for count in counts:
                for workers in worker_counts:
                    previous = {arm: [] for arm in args.arms}
                    for repetition in range(args.repetitions):
                        order = args.arms if repetition % 2 == 0 else list(reversed(args.arms))
                        pair = {arm: run_child(args, count, workers, settings, arm) for arm in order}
                        oracle = pair.get("highs-cold", pair.get("native-cold", pair[order[0]]))
                        for arm, record in pair.items():
                            correctness(record, oracle, args.workload)
                            record["repetition"] = repetition
                            output.write(json.dumps(record, allow_nan=False) + "\n")
                            previous[arm].append(record)
                        output.flush()
                    for arm in args.arms:
                        total_failures += summary(previous[arm])
    return int(total_failures != 0)


if __name__ == "__main__":
    raise SystemExit(main())
