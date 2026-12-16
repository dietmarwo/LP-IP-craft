"""Single-case graph kernel gates. Run each case in its own process for peak RSS."""

from __future__ import annotations

import argparse
import gzip
import itertools
import json
import random
import resource
import time
from pathlib import Path

import lp_ip_craft as lp

import compare


def peak_rss_kib():
    return resource.getrusage(resource.RUSAGE_SELF).ru_maxrss


def colouring(n, density, seed, mode, seconds):
    rng = random.Random(seed)
    edges = [(i, j) for i in range(n) for j in range(i) if rng.random() < density]
    model = lp.AssignmentModel(n, n, open_costs=[1] * n, conflicts=edges)
    limits = lp.AssignmentLimits(time_limit_seconds=seconds, trace_limit=4096)
    options = {"mode": mode} if mode != "auto" else {}
    result = lp.solve_assignment(model, limits=limits, seed=seed, **options)
    assert model.check(result.assignment) == result.objective
    return {
        "n": n,
        "density": density,
        "seed": seed,
        "mode": result.diagnostics["mode"],
        "seconds": result.elapsed_seconds,
        "stop": result.stop_reason,
        "colours": result.objective,
        "colours_10s": min(
            (p.objective for p in result.trace if p.elapsed_seconds <= 10),
            default=None,
        ),
        "lower_bound": result.diagnostics["lower_bound"],
    }


def size(n, edges, mode):
    # A sparse graph with a planted clique and bipartite background. The
    # background has at least one edge incident to every non-planted vertex.
    k = 14
    planted = list(itertools.combinations(range(k), 2))
    part = (n - k) // 2
    rest = edges - len(planted)
    adjacent = itertools.chain(
        planted,
        (
            (k + i % part, k + part + (i % part + i // part) % part)
            for i in range(rest)
        ),
    )
    started = time.monotonic()
    if mode == "colouring":
        model = lp.AssignmentModel(n, n, open_costs=[1] * n, conflicts=adjacent)
        result = lp.solve_assignment(model, mode=mode, limits=lp.AssignmentLimits(10))
        assert model.check(result.assignment) == result.objective == k
    else:
        model = lp.SelectionModel([1] * n, sense="maximize", clique_edges=adjacent, clique_mode=mode)
        result = lp.solve_selection(model, limits=lp.SelectionLimits(10))
        assert model.check(result.selected_ids) == result.objective == k
    return {
        "n": n, "edges": edges, "mode": mode, "stop": result.stop_reason,
        "objective": result.objective, "solve_seconds": result.elapsed_seconds,
        "total_seconds": time.monotonic() - started, "peak_rss_kib": peak_rss_kib(),
    }


def archive(problem, seed):
    archive_path = Path(__file__).with_name("archive") / "kernels-10s-2026-12-14.jsonl.gz"
    with gzip.open(archive_path, "rt") as source:
        reference = next(
            row for row in map(json.loads, source)
            if row.get("arm") == "kernel" and row["problem"] == problem and row["seed"] == seed
        )
    instance = compare.instance(problem, seed)
    solution, proved = compare.solve_kernel(problem, instance, 10.0, seed)
    return {
        "problem": problem, "seed": seed, "objective": compare.check(problem, instance, solution),
        "proved": proved, "archived_objective": reference["objective"],
        "archived_proved": reference["proved"],
    }


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    commands = parser.add_subparsers(required=True, dest="command")
    cmd = commands.add_parser("colouring")
    cmd.add_argument("n", type=int)
    cmd.add_argument("density", type=float)
    cmd.add_argument("seed", type=int)
    cmd.add_argument("mode", choices=("auto", "colouring_tabu", "colouring"))
    cmd.add_argument("--seconds", type=float, default=60)
    cmd = commands.add_parser("size")
    cmd.add_argument("n", type=int)
    cmd.add_argument("edges", type=int)
    cmd.add_argument("mode", choices=("colouring", "sparse"))
    cmd = commands.add_parser("archive")
    cmd.add_argument("problem", choices=compare.PROBLEMS)
    cmd.add_argument("seed", type=int, choices=compare.SEEDS)
    args = vars(parser.parse_args())
    run = {"colouring": colouring, "size": size, "archive": archive}[args.pop("command")]
    print(json.dumps(run(**args)), flush=True)


if __name__ == "__main__":
    main()
