"""Paired, resumable benchmark of checked neighbourhood MIP starts."""

from __future__ import annotations

import argparse
import concurrent.futures
import dataclasses
import fcntl
import json
import math
import os
import random
import statistics
import subprocess
import sys
import time
from pathlib import Path

import lp_ip_craft as lp
from generators import facility_location, lot_sizing, network_design
from lp_ip_craft import neighbourhood as nb
from lp_ip_craft.decomposition import HighsBackend

FAMILIES = {
    "lot_sizing": (lot_sizing, ((10, 10), (18, 15), (30, 20), (50, 30))),
    "network_design": (network_design, ((20, 8), (40, 14), (70, 24), (100, 36))),
    "facility_location": (facility_location, ((50, 75), (85, 128), (130, 195), (200, 300))),
}
ARMS = ("plain", "relax_fix", "first_incumbent")
COUNTS = {10: 24, 60: 24, 300: 8}
DEFAULT_SEED = 128578583


def _highs(model):
    backend = HighsBackend(model, mip=True)
    backend.h.setOptionValue("threads", 1)
    return backend


def _generate(family, ordinal, seed):
    factory, sizes = FAMILIES[family]
    dim = sizes[ordinal % len(sizes)]
    return factory(seed, *dim), dim


def solve_arm(family, ordinal, seed, budget, arm):
    case, dimensions = _generate(family, ordinal, seed)
    model, blocks = case.model, case.blocks
    reference_start = lp.evaluate(model, case.start)
    assert reference_start.feasible_candidate
    generated = time.monotonic()
    deadline = generated + budget
    reserve = max(0.2, budget * 0.05)
    last_improvement = None
    start_seconds = None
    source = None
    best_objective = None
    bound = None
    best_point = None
    trace = []
    seed_status = None

    def publish(point, _objective):
        nonlocal last_improvement, best_objective, best_point
        value = lp.evaluate(model, point)
        assert value.feasible_candidate
        if best_objective is None or value.objective < best_objective:
            last_improvement = time.monotonic() - generated
            best_objective = value.objective
            best_point = tuple(point)

    def full_highs(until, first):
        solver = _highs(model)

        def capture(event):
            point = event.data_out.mip_solution
            if len(point) == model.n and lp.evaluate(model, point).feasible_candidate:
                publish(point, None)
        solver.h.cbMipImprovingSolution.subscribe(capture)
        try:
            if first:
                solver.h.setOptionValue("mip_max_improving_sols", 1)
            return solver.solve(max(0.0, until - time.monotonic()))
        finally:
            solver.close()

    if arm == "plain":
        result = full_highs(deadline - reserve, first=False)
        point, status, bound = result.x, result.status, result.best_bound
        if point is None or not lp.evaluate(model, point).feasible_candidate:
            point = best_point
    else:
        seed_point = None
        if arm == "relax_fix":
            initial = nb.relax_and_fix(model, blocks, window=3, overlap=1,
                                       deadline=generated + budget * 0.40, reserve=0.05,
                                       slice_seconds=max(0.12, budget / 9), backend=_highs)
            seed_status = initial.stop_reason
            trace.extend(dataclasses.asdict(row) for row in initial.trace)
            seed_point = initial.x
            if seed_point is not None:
                source = "relax_and_fix"
        if seed_point is None:
            seed_deadline = deadline - reserve if arm == "first_incumbent" else generated + budget * 0.72
            high_seed = full_highs(seed_deadline, first=True)
            seed_point = high_seed.x
            if seed_point is None or not lp.evaluate(model, seed_point).feasible_candidate:
                seed_point = best_point
            source = "highs_first" if seed_point is not None else None
            if high_seed.status == "optimal":
                source = "highs_optimal"
            if arm == "first_incumbent":
                seed_status = high_seed.status
        if seed_point is not None:
            start_seconds = time.monotonic() - generated
            publish(seed_point, None)
            if source == "highs_optimal":
                point, status = seed_point, "optimal_seed"
            else:
                best = nb.fix_and_optimize(model, blocks, start=seed_point, deadline=deadline,
                                           reserve=reserve, seed=seed,
                                           slice_seconds=max(0.25, budget / 20), backend=_highs,
                                           on_incumbent=publish)
                trace.extend(dataclasses.asdict(row) for row in best.trace)
                point, status = best.x, best.stop_reason
        else:
            point, status = None, "no_start"

    checked = None if point is None else lp.evaluate(model, point)
    elapsed = time.monotonic() - generated
    if checked is not None:
        assert checked.feasible_candidate
    return {
        "arm": arm, "family": family, "dimensions": dimensions, "ordinal": ordinal, "seed": seed, "budget": budget,
        "objective": None if checked is None else checked.objective, "bound": bound, "status": status,
        "elapsed": elapsed, "late": elapsed > budget, "last_improvement": last_improvement,
        "start_seconds": start_seconds, "start_source": source, "seed_status": seed_status,
        "trace": trace, "construction_objective": reference_start.objective, "columns": model.n,
        "rows": model.m,
    }


def jobs_for(out, seed, budgets, counts, families, ordinals=None):
    for budget in budgets:
        count = min(COUNTS[budget], counts or COUNTS[budget])
        requested = range(count) if ordinals is None else dict.fromkeys(ordinals)
        for ordinal in requested:
            if ordinal >= count:
                continue
            for index, family in enumerate(FAMILIES):
                if family not in families:
                    continue
                case_seed = seed + 100_000 * index + ordinal
                for arm in ARMS:
                    filename = f"{budget}s-{family}-{ordinal:02d}-{arm}.json"
                    yield (out / filename, family, ordinal, case_seed, budget, arm)


def run_campaign(args):
    out = args.out.resolve()
    out.mkdir(parents=True, exist_ok=True)
    cpus = tuple(int(cpu) for cpu in args.cpus.split(","))
    if len(cpus) != 2 or len(set(cpus)) != 2 or set(cpus) - os.sched_getaffinity(0):
        raise ValueError("choose two distinct available CPUs")
    folder = out / f"seed-{args.seed}"
    folder.mkdir(exist_ok=True)
    jobs = list(jobs_for(folder, args.seed, args.budgets, args.cases, args.families, args.ordinals))
    shards = [jobs[index::2] for index in range(2)]

    def run_shard(shard, cpu):
        for job in shard:
            receipt = job[0]
            if receipt.exists():
                continue
            with receipt.with_suffix(".lock").open("a") as claim:
                try:
                    fcntl.flock(claim, fcntl.LOCK_EX | fcntl.LOCK_NB)
                except BlockingIOError:
                    continue
                if not receipt.exists():
                    run_job(job, cpu, claim.fileno())

    if args.dry_run:
        print(f"{len(jobs)} planned jobs with a solve-budget ceiling of "
              f"{sum(job[-2] for job in jobs) / 7200:.2f} wall hours on two CPUs")
        return
    with concurrent.futures.ThreadPoolExecutor(max_workers=2) as pool:
        tasks = [pool.submit(run_shard, shard, cpu) for shard, cpu in zip(shards, cpus)]
        for task in tasks:
            task.result()


def run_job(job, cpu, claim_fd):
    receipt, family, ordinal, seed, budget, arm = job
    worker_args = [sys.executable, __file__, "worker", str(cpu), family, str(ordinal),
                   str(seed), str(budget), arm]
    log = receipt.with_suffix(".log")
    if log.exists():
        log.rename(log.with_name(f"{log.stem}.{time.time_ns()}.log"))
    before = time.monotonic()
    failure = None
    env = {**os.environ, "OPENBLAS_NUM_THREADS": "1", "OMP_NUM_THREADS": "1"}
    with log.open("w") as stream:
        try:
            result = subprocess.run(worker_args, stdout=subprocess.PIPE, stderr=stream,
                                    text=True, check=True, timeout=budget + 10, env=env,
                                    pass_fds=(claim_fd,))
            row = json.loads(result.stdout)
        except subprocess.TimeoutExpired:
            failure = "subprocess_timeout"
        except (subprocess.CalledProcessError, ValueError):
            failure = "worker_error"
    if failure is not None:
        row = {"failure": failure, "family": family, "budget": budget, "ordinal": ordinal, "arm": arm,
               "seed": seed, "elapsed": time.monotonic() - before,
               "late": failure == "subprocess_timeout", "objective": None, "bound": None}
        target = receipt.with_suffix(".failed.json")
    else:
        target = receipt
        receipt.with_suffix(".failed.json").unlink(missing_ok=True)
    row["cpu"] = cpu
    row["process_seconds"] = time.monotonic() - before
    temporary = target.with_suffix(".tmp")
    temporary.write_text(json.dumps(row, allow_nan=False, sort_keys=True) + "\n")
    temporary.replace(target)
    print(receipt.stem, cpu, row.get("status", failure), row.get("objective"),
          f'{row["elapsed"]:.3f}s', flush=True)


def interval(values, seed=91732, draws=10_000):
    if not values:
        return None
    rng = random.Random(seed)
    simulations = sorted(statistics.mean(rng.choices(values, k=len(values))) for _ in range(draws))
    return [simulations[int(0.025 * draws)], simulations[int(0.975 * draws)]]


def report(out, seed):
    folder = out / f"seed-{seed}"
    rows = []
    for file in sorted(folder.glob("*.json")):
        try:
            rows.append(json.loads(file.read_text()))
        except FileNotFoundError:
            # A successful retry removes the prior failure receipt.
            continue
    cases = {}
    failures = []
    late = []
    missing = []
    no_incumbent = []
    for row in rows:
        key = (row["budget"], row["family"], row["ordinal"])
        cases.setdefault(key, {})[row["arm"]] = row
        if row["late"]:
            late.append([*key, row["arm"], row["elapsed"]])
        if row.get("failure"):
            failures.append([*key, row["arm"], row["failure"]])
        if row["objective"] is None and row["arm"] != "plain":
            no_incumbent.append([*key, row["arm"], row.get("status", row.get("failure"))])

    results, size_results = [], []
    for budget in COUNTS:
        for family in (*FAMILIES, "pooled"):
            sample = [(key, arms) for key, arms in cases.items()
                      if key[0] == budget and (family == "pooled" or key[1] == family)]
            for arm in ARMS:
                gains, gaps, elapsed, improvements = [], [], [], []
                by_size = {}
                wins = ties = losses = checked = proven = paired = 0
                for key, arms in sample:
                    if arm not in arms:
                        continue
                    row = arms[arm]
                    elapsed.append(row["elapsed"])
                    if row.get("last_improvement") is not None:
                        improvements.append(row["last_improvement"])
                    dimensions = tuple(row.get("dimensions", ()))
                    size = by_size.setdefault(dimensions, {"gains": [], "gaps": [], "runs": 0, "checked": 0})
                    size["runs"] += 1
                    size["checked"] += row["objective"] is not None
                    if "plain" not in arms:
                        continue
                    paired += 1
                    value, plain = row["objective"], arms["plain"]["objective"]
                    bound = arms["plain"]["bound"]
                    if value is None:
                        if plain is not None and family == "pooled":
                            missing.append([*key, arm])
                        continue
                    checked += 1
                    if plain is not None:
                        gain = 100 * (plain - value) / max(1.0, abs(plain))
                        gains.append(gain)
                        size["gains"].append(gain)
                        wins += gain > 1e-8
                        ties += abs(gain) <= 1e-8
                        losses += gain < -1e-8
                    if bound is not None:
                        gap = 100 * (value - bound) / max(1.0, abs(bound))
                        gaps.append(gap)
                        size["gaps"].append(gap)
                        proven += abs(gap) <= 1e-8 and arms["plain"].get("status") == "optimal"
                if family != "pooled":
                    for dimensions, size in sorted(by_size.items()):
                        size_results.append({
                            "budget": budget, "family": family, "arm": arm, "dimensions": dimensions,
                            "runs": size["runs"], "checked": size["checked"],
                            "mean_gain_pct": statistics.mean(size["gains"]) if size["gains"] else None,
                            "mean_bound_gap_pct": statistics.mean(size["gaps"]) if size["gaps"] else None,
                        })
                results.append({
                    "budget": budget, "family": family, "arm": arm, "runs": len(elapsed), "paired": paired,
                    "checked": checked, "wins": wins, "ties": ties, "losses": losses,
                    "mean_gain_pct": statistics.mean(gains) if gains else None,
                    "bootstrap_95_pct": interval(gains) if family == "pooled" and arm != "plain" else None,
                    "mean_bound_gap_pct": statistics.mean(gaps) if gaps else None, "exact_at_bound": proven,
                    "mean_seconds": statistics.mean(elapsed) if elapsed else None,
                    "last_improvement_mean": statistics.mean(improvements) if improvements else None,
                })

    gate = [row for row in results if row["budget"] == 60 and row["family"] == "pooled"
            and row["arm"] != "plain"]
    complete = all(len(arms) == len(ARMS) for arms in cases.values()) and len(cases) == (
        sum(COUNTS.values()) * len(FAMILIES)
    ) and not failures
    better = max(gate, key=lambda row: -math.inf if row["mean_gain_pct"] is None else row["mean_gain_pct"])
    interval95 = better["bootstrap_95_pct"]
    pass_gain = interval95 is not None and better["mean_gain_pct"] >= 0.3 and interval95[0] > 0.0
    return {"runs": len(rows), "complete": complete, "better_60s": better, "accepted": bool(
        complete and pass_gain and not missing and not late), "no_incumbent": no_incumbent,
        "lost_plain_incumbent": missing, "late": late, "failures": failures,
        "results": results, "size_results": size_results}


def main():
    if sys.argv[1:2] == ["pilot"]:
        from pilot import main as pilot_main

        return pilot_main(sys.argv[2:])
    parser = argparse.ArgumentParser(description=__doc__)
    sub = parser.add_subparsers(dest="mode", required=True)
    run = sub.add_parser("run")
    run.add_argument("--out", type=Path, required=True)
    run.add_argument("--seed", type=int, default=DEFAULT_SEED)
    run.add_argument("--budgets", type=int, nargs="+", choices=COUNTS, default=[300, 60, 10])
    run.add_argument("--families", nargs="+", choices=tuple(FAMILIES), default=tuple(FAMILIES))
    run.add_argument("--cases", type=int, help="small pilot cap per budget and family")
    run.add_argument("--ordinals", type=int, nargs="+", choices=range(24),
                     help="zero-based case ordinals in the desired order")
    run.add_argument("--cpus", default="0,1")
    run.add_argument("--dry-run", action="store_true")
    summary = sub.add_parser("report")
    summary.add_argument("--out", type=Path, required=True)
    summary.add_argument("--seed", type=int, default=DEFAULT_SEED)
    worker = sub.add_parser("worker")
    worker.add_argument("cpu", type=int)
    worker.add_argument("family", choices=FAMILIES)
    worker.add_argument("ordinal", type=int)
    worker.add_argument("seed", type=int)
    worker.add_argument("budget", type=float)
    worker.add_argument("arm", choices=ARMS)
    args = parser.parse_args()
    if args.mode == "run":
        run_campaign(args)
    elif args.mode == "report":
        print(json.dumps(report(args.out, args.seed), indent=2, allow_nan=False))
    else:
        os.sched_setaffinity(0, {args.cpu})
        # Import the optional numerical bindings before the timed solve phase.
        import highspy  # noqa: F401
        import numpy  # noqa: F401

        print(json.dumps(solve_arm(args.family, args.ordinal, args.seed, args.budget, args.arm),
                         allow_nan=False))


if __name__ == "__main__":
    main()
