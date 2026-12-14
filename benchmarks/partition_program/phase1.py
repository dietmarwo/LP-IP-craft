"""Direct construction followed by optional repair, at equal total wall time.

    taskset -c 3 python phase1.py run --output /tmp/phase1.jsonl
    python phase1.py summarize /tmp/phase1.jsonl

`run` calibrates the guard on the development fixtures, checks that typed
operations and the JSON repair control make identical decisions, and then
times every arm at 25, 100 and 250 ms on the feasible development and
original holdout matrices. Continuation arms reuse the checked construct-64
cover of the same pair and are charged its full wall time, so they differ
from `construct-64` only in how the remaining time is spent.
"""

from __future__ import annotations

import argparse
import json
import statistics
from pathlib import Path

from analyze import full_singleton, read_jsonl
from fixtures import PAIRED_SEEDS, fixtures
from incumbent import REPAIR_CONTROL, Stage, calibrate_guard, percentile, run_pipeline, typed_repair
from selection import BASELINE_OPTIONS, source_digest

HERE = Path(__file__).resolve().parent
BUDGETS = (0.025, 0.1, 0.25)
CONTROL = "construct-64"
TRIAL_19_HASH = "df4822ff762d110de2998d48ea0d1f4be8297ce2bb9bba8813e89271e5ad67f2"
REPEATS = {0.025: 2, 0.1: 1, 0.25: 1}
MANY = 4096


def trial_19():
    source = json.loads((HERE / "policies" / "trial-19.json").read_text())
    if source_digest(source) != TRIAL_19_HASH:
        raise ValueError("policies/trial-19.json differs from the frozen finalist")
    return source


def arms(lp):
    repair = lp.compile_heuristic(REPAIR_CONTROL)
    typed = typed_repair(lp)
    c64 = BASELINE_OPTIONS["construct-64"]
    c8 = BASELINE_OPTIONS["construct-8"]
    loop = {"needs_start": True, "cycles": 64, "patience": 2}
    standalone = {
        CONTROL: [Stage(CONTROL, options=c64)],
        "direct": [Stage("direct")],
        "trial-19": [Stage("trial-19", program=lp.compile_heuristic(trial_19()))],
        "c8+json": [Stage("construct-8", options=c8), Stage("json", program=repair, **loop)],
        "c8+c56": [
            Stage("construct-8", options=c8),
            Stage("construct-56", options={"construction_restarts": 56, "improvement_iterations": 0},
                  needs_start=True, seed_offset=1),
        ],
    }
    continuation = {
        "c64+none": [],
        "c64+direct": [Stage(
            "direct-improve", options={"construction_restarts": 0, "improvement_iterations": MANY},
            needs_start=True, max_residual_calls=MANY,
        )],
        "c64+typed": [Stage("typed", operations=typed, **loop)],
        "c64+json": [Stage("json", program=repair, **loop)],
        "c64+json-cold": [Stage("json-cold", source=REPAIR_CONTROL, cache=False, **loop)],
        # Repeats the 16-iteration control until the guard binds.
        "c64+json-until-guard": [Stage(
            "json-until-guard", program=repair, needs_start=True, cycles=MANY, patience=MANY,
        )],
    }
    return standalone, continuation


def check_parity(lp, cases, emit):
    """Same start, seed, operations and work cap: identical decisions and work."""
    program = lp.compile_heuristic(REPAIR_CONTROL)
    typed = typed_repair(lp)
    limits = lp.PartitionLimits(time_limit_seconds=None, max_work=2_000_000)
    compared = matched = 0
    for case in cases:
        snapshot = case.snapshot(lp)
        for seed in PAIRED_SEEDS:
            start = lp.solve_partition(
                snapshot, seed=seed, limits=lp.PartitionLimits(
                    time_limit_seconds=None, **BASELINE_OPTIONS[CONTROL],
                ),
            ).selected_ids
            if start is None:
                continue
            results = [
                lp.solve_partition(snapshot, seed=seed, start=start, limits=limits, operations=typed),
                lp.solve_partition(snapshot, seed=seed, start=start, limits=limits, heuristic=program),
                lp.solve_partition(snapshot, seed=seed, start=start, limits=limits, heuristic=program,
                                   execution="reference"),
            ]
            signatures = [
                (r.selected_ids, r.objective, r.stop_reason,
                 tuple((e.operation, e.objective, e.work) for e in r.trace),
                 r.diagnostics.work, r.diagnostics.trace_hash, r.diagnostics.repair_calls)
                for r in results
            ]
            compared += 1
            matched += all(signature == signatures[0] for signature in signatures)
    report = {"kind": "parity", "compared": compared, "matched": matched}
    emit(report)
    return report


def row_for(case, seed, budget, repetition, arm, outcome, *, start_cost=None):
    stages = [event for event in outcome["events"] if event.get("stage")]
    return {
        "kind": "phase1", "arm": arm, "case": case.name, "family": case.family, "fold": case.fold,
        "case_hash": case.digest(), "seed": seed, "budget_seconds": budget, "repetition": repetition,
        "every_row_singleton": full_singleton(case), "start_cost": start_cost,
        **{key: outcome[key] for key in (
            "objective", "objective_at_budget", "selected_ids", "first_cover_seconds", "first_cost",
            "native_first_cover_seconds", "wall_seconds", "late_seconds", "time_left_seconds",
            "checker", "rejected_covers",
        )},
        "solver_calls": sum("stop_reason" in event for event in stages),
        "refused": [event["outcome"] for event in stages if event["outcome"] in ("guard", "no_incumbent")],
        "errors": [event["error"] for event in stages if "error" in event],
        "repair_calls": sum(event.get("repair_calls", 0) for event in stages),
        "truncated_repairs": sum(event.get("truncated_repairs", 0) for event in stages),
        "accepted_improvements": sum(event.get("accepted_improvements", 0) for event in stages),
        "stop_reasons": [event["stop_reason"] for event in stages if "stop_reason" in event],
    }


def run(lp, args, emit):
    from qualify import metadata

    emit(metadata(lp))
    development = [case for case in fixtures("development") if case.planted is not None]
    holdout = [case for case in fixtures("holdout") if case.planted is not None]
    guard, calibration = calibrate_guard(lp, development, PAIRED_SEEDS)
    emit({"kind": "guard", "reserve_seconds": guard.reserve_seconds,
          "min_stage_seconds": guard.min_stage_seconds, **calibration})
    print(json.dumps({"guard": guard.__dict__, **calibration}), flush=True)
    print(json.dumps(check_parity(lp, development, emit)), flush=True)
    standalone, continuation = arms(lp)
    cases = development + (holdout if args.holdout else [])
    budgets = tuple(args.budgets)
    for budget in budgets:
        for repetition in range(REPEATS.get(budget, 1)):
            for index, case in enumerate(cases):
                for seed_index, seed in enumerate(PAIRED_SEEDS):
                    names = list(standalone)
                    offset = (index + seed_index + repetition) % len(names)
                    for name in names[offset:] + names[:offset]:
                        outcome = run_pipeline(lp, case, standalone[name], seed, budget=budget, guard=guard)
                        emit(row_for(case, seed, budget, repetition, name, outcome))
                        if name != CONTROL or outcome["selected_ids"] is None:
                            continue
                        # Continuations share this checked start and are charged its wall time.
                        follow = list(continuation)
                        shift = (index + seed_index) % len(follow)
                        for other in follow[shift:] + follow[:shift]:
                            extended = run_pipeline(
                                lp, case, continuation[other], seed, budget=budget, guard=guard,
                                start=outcome["selected_ids"], start_seconds=outcome["wall_seconds"],
                            )
                            extended["first_cover_seconds"] = outcome["first_cover_seconds"]
                            extended["native_first_cover_seconds"] = outcome["native_first_cover_seconds"]
                            extended["first_cost"] = outcome["first_cost"]
                            emit(row_for(case, seed, budget, repetition, other, extended,
                                         start_cost=outcome["objective"]))
            print(f"budget {budget} repetition {repetition} done", flush=True)


def paired_stats(rows, arm, *, control=CONTROL, select=lambda row: True):
    index = {
        (row["case"], row["seed"], row["budget_seconds"], row["repetition"]): row
        for row in rows if row["arm"] == control and select(row)
    }
    changes = []
    lost = gained = 0
    contender = [row for row in rows if row["arm"] == arm and select(row)]
    for row in contender:
        base = index.get((row["case"], row["seed"], row["budget_seconds"], row["repetition"]))
        if base is None:
            continue
        before, after = base["objective_at_budget"], row["objective_at_budget"]
        if before is None or after is None:
            lost += before is not None and after is None
            gained += before is None and after is not None
            continue
        changes.append((after - before) / max(1, abs(before)))
    walls = [row["wall_seconds"] for row in contender]
    budget = contender[0]["budget_seconds"] if contender else 0
    return {
        "arm": arm, "pairs": len(changes), "lost": lost, "gained": gained,
        "better": sum(c < 0 for c in changes), "equal": sum(c == 0 for c in changes),
        "worse": sum(c > 0 for c in changes),
        "mean_pct": 100 * statistics.mean(changes) if changes else None,
        "median_pct": 100 * statistics.median(changes) if changes else None,
        "worst_pct": 100 * max(changes) if changes else None,
        "best_pct": 100 * min(changes) if changes else None,
        "late": sum(row["wall_seconds"] > budget for row in contender),
        "late_over_1ms": sum(row["wall_seconds"] > budget + 0.001 for row in contender),
        "max_late_ms": 1000 * max((row["late_seconds"] for row in contender), default=0.0),
        "median_wall_ms": 1000 * statistics.median(walls) if walls else None,
        "p95_wall_ms": 1000 * percentile(walls, 0.95) if walls else None,
        "repair_calls": sum(row["repair_calls"] for row in contender),
        "truncated": sum(row["truncated_repairs"] for row in contender),
        "refused": sum(bool(row["refused"]) for row in contender),
        "errors": sum(bool(row["errors"]) for row in contender),
    }


def summarize(path, *, fold=None):
    rows = [row for row in read_jsonl(path) if row.get("kind") == "phase1"]
    if fold is not None:
        rows = [row for row in rows if row["fold"] == fold]
    invalid = [row for row in rows if row["checker"] != "valid"]
    lost_start = [row for row in rows if row["start_cost"] is not None and (
        row["objective"] is None or row["objective"] > row["start_cost"])]
    report = {"rows": len(rows), "invalid": len(invalid), "lost_start": len(lost_start), "budgets": {}}
    arm_names = sorted({row["arm"] for row in rows})
    for budget in sorted({row["budget_seconds"] for row in rows}):
        chosen = [row for row in rows if row["budget_seconds"] == budget]
        report["budgets"][str(budget)] = {
            "all": [paired_stats(chosen, arm) for arm in arm_names],
            "every_row_singleton": [
                paired_stats(chosen, arm, select=lambda row: row["every_row_singleton"]) for arm in arm_names
            ],
            "some_rows_lack_one": [
                paired_stats(chosen, arm, select=lambda row: not row["every_row_singleton"]) for arm in arm_names
            ],
            "families": {
                family: [paired_stats(chosen, arm, select=lambda row, f=family: row["family"] == f)
                         for arm in arm_names]
                for family in sorted({row["family"] for row in chosen})
            },
        }
    return report


def table(stats):
    lines = [
        "| Arm | Pairs | Better / equal / worse | Mean | Median | Worst | Late >1 ms | Median wall | Repair calls | Truncated |",
        "|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|",
    ]
    for entry in stats:
        if not entry["pairs"]:
            continue
        lines.append(
            f"| {entry['arm']} | {entry['pairs']} | {entry['better']} / {entry['equal']} / {entry['worse']} "
            f"| {entry['mean_pct']:+.3f}% | {entry['median_pct']:+.2f}% | {entry['worst_pct']:+.2f}% "
            f"| {entry['late_over_1ms']} | {entry['median_wall_ms']:.2f} ms | {entry['repair_calls']} "
            f"| {entry['truncated']} |"
        )
    return "\n".join(lines)


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    sub = parser.add_subparsers(dest="mode", required=True)
    go = sub.add_parser("run")
    go.add_argument("--output", type=Path, required=True)
    go.add_argument("--budgets", type=float, nargs="+", default=list(BUDGETS))
    go.add_argument("--no-holdout", dest="holdout", action="store_false")
    show = sub.add_parser("summarize")
    show.add_argument("path", type=Path)
    show.add_argument("--fold", choices=("development", "holdout"))
    show.add_argument("--json", action="store_true")
    args = parser.parse_args()
    if args.mode == "run":
        import lp_ip_craft as lp

        with args.output.open("x", encoding="utf-8") as stream:
            def emit(record):
                print(json.dumps(record, allow_nan=False), file=stream, flush=True)

            run(lp, args, emit)
        return
    report = summarize(args.path, fold=args.fold)
    if args.json:
        print(json.dumps(report, indent=1))
        return
    print(f"rows {report['rows']}, invalid {report['invalid']}, lost starts {report['lost_start']}")
    for budget, groups in report["budgets"].items():
        for name in ("all", "every_row_singleton", "some_rows_lack_one"):
            print(f"\n### {1000 * float(budget):.0f} ms, {name}\n")
            print(table(groups[name]))


if __name__ == "__main__":
    main()
