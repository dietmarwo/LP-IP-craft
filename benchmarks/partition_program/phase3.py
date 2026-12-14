"""Screen templates on fresh training data, validate finalists, qualify once.

    taskset -c 3 python phase3.py screen   --manifest manifest-2026-12-14.json --output screen.jsonl
    taskset -c 3 python phase3.py validate --manifest manifest-2026-12-14.json --output validation.jsonl \\
        --finalists c64+adaptive c64+mip-then-direct
    taskset -c 3 python phase3.py qualify  --manifest manifest-2026-12-14.json --output test.jsonl \\
        --candidate c64+adaptive
    python phase3.py report screen.jsonl --reference c64+direct

Every template starts from its own construct-64 call (or a supplied start)
under one deadline, so all arms pay for their own construction, Python
control, solver calls and independent checks. `screen` uses 30 balanced
training matrices at 25 and 100 ms. `validate` runs the frozen finalists
once on the 36 validation matrices. `qualify` runs the frozen candidate and
the strongest direct competitor once on the 54 sealed test matrices with the
predeclared fresh seeds, with and without a supplied verified start.

The loss of a template is `mean(delta) + 0.25 * mean(max(delta, 0) over the
worst 10% of matrices)`, where `delta` is the relative cost change against a
reference arm, seeds are averaged within a matrix and families weigh equally.
"""

from __future__ import annotations

import argparse
import json
import math
import random
import statistics
from pathlib import Path

from analyze import full_singleton, read_jsonl
from incumbent import (
    REPAIR_CONTROL, Stage, adaptive_repair, calibrate_guard, percentile, run_pipeline, typed_repair,
)
from manifest import load
from selection import BASELINE_OPTIONS

HERE = Path(__file__).resolve().parent
MANY = 4096
PRIMARY_BUDGET = 0.1
STRONGEST_DIRECT = "c64+direct"
SCREEN_MATRICES_PER_FAMILY = 10
BOOTSTRAP_SAMPLES = 10_000
BOOTSTRAP_SEED = 20261214


def templates(lp):
    """At most twelve discrete templates; none has a continuous weight."""
    c64 = Stage("construct-64", options=BASELINE_OPTIONS["construct-64"])
    until = {"needs_start": True, "cycles": MANY, "patience": MANY}
    direct_improve = Stage(
        "direct-improve", options={"construction_restarts": 0, "improvement_iterations": MANY},
        needs_start=True, max_residual_calls=MANY,
    )
    repair = lp.compile_heuristic(REPAIR_CONTROL)
    return {
        "construct-64": [c64],
        "direct": [Stage("direct")],
        "c64+direct": [c64, direct_improve],
        "c64+json-until-guard": [c64, Stage("json", program=repair, **until)],
        "c64+mip-until-guard": [c64, Stage("r8m", operations=typed_repair(
            lp, columns=8, method="residual_mip"), **until)],
        "c64+random-12-until-guard": [c64, Stage("r12", operations=typed_repair(lp, columns=12), **until)],
        "c64+mip-then-direct": [c64, Stage("r8m", operations=typed_repair(
            lp, columns=8, method="residual_mip"), needs_start=True, cycles=MANY, patience=2), direct_improve],
        "c64+adaptive": "adaptive",
    }


def run_template(lp, case, name, template, seed, *, budget, guard, start=None):
    c64 = Stage("construct-64", options=BASELINE_OPTIONS["construct-64"])
    if template == "adaptive":
        base = run_pipeline(lp, case, [c64], seed, budget=budget, guard=guard, start=start)
        outcome = base
        if base["selected_ids"] is not None:
            outcome = adaptive_repair(
                lp, case, seed, budget=budget, guard=guard, start=base["selected_ids"],
                start_seconds=base["wall_seconds"], iterations=4, patience=MANY,
            )
            outcome["first_cover_seconds"] = base["first_cover_seconds"]
        calls = outcome.get("calls", 0) + 1
    else:
        outcome = run_pipeline(lp, case, template, seed, budget=budget, guard=guard, start=start)
        calls = sum("stop_reason" in event for event in outcome["events"])
    start_cost = None
    if start is not None:
        from fixtures import check_cover

        start_cost = check_cover(case, start)
    return {
        "kind": "template", "arm": name, "case": case.name, "family": case.family, "split": case.fold,
        "case_hash": case.digest(), "rows": case.rows, "singleton": full_singleton(case), "seed": seed,
        "budget_seconds": budget, "supplied_start": start is not None, "start_cost": start_cost,
        "objective": outcome["objective"], "selected_ids": outcome["selected_ids"],
        "wall_seconds": outcome["wall_seconds"], "late_seconds": outcome["late_seconds"],
        "first_cover_seconds": outcome.get("first_cover_seconds"), "checker": outcome["checker"],
        "solver_calls": calls,
    }


def screen_cases(manifest):
    cases = load(manifest, split="train")
    chosen = []
    for family in ("sparse", "clustered", "overlapping"):
        chosen += [case for case in cases if case.family == family][:SCREEN_MATRICES_PER_FAMILY]
    return chosen


def seeds_for(manifest, split):
    return tuple(json.loads(Path(manifest).read_text())["evaluation_seeds"][split])


def execute(lp, cases, arms, seeds, budgets, guard, emit, *, starts=(False,)):
    names = list(arms)
    for budget in budgets:
        for supplied in starts:
            for index, case in enumerate(cases):
                for seed_index, seed in enumerate(seeds):
                    offset = (index + seed_index) % len(names)
                    for name in names[offset:] + names[:offset]:
                        emit(run_template(
                            lp, case, name, arms[name], seed, budget=budget, guard=guard,
                            start=case.planted if supplied else None,
                        ))
            print(f"budget {budget} supplied={supplied} done", flush=True)


def deltas(rows, arm, reference):
    """Per-matrix mean relative change of `arm` against `reference` (seeds averaged)."""
    base = {(r["case"], r["seed"], r["budget_seconds"], r["supplied_start"]): r for r in rows if r["arm"] == reference}
    per_case = {}
    missing = 0
    for row in rows:
        if row["arm"] != arm:
            continue
        other = base[(row["case"], row["seed"], row["budget_seconds"], row["supplied_start"])]
        if row["objective"] is None or other["objective"] is None:
            missing += (row["objective"] is None) and (other["objective"] is not None)
            continue
        change = (row["objective"] - other["objective"]) / max(1, abs(other["objective"]))
        per_case.setdefault((row["family"], row["case"]), []).append(change)
    return {key: statistics.mean(values) for key, values in per_case.items()}, missing


def family_mean(per_case):
    families = sorted({family for family, _ in per_case})
    return statistics.mean(
        statistics.mean(value for (f, _), value in per_case.items() if f == family) for family in families
    )


def loss(per_case):
    values = sorted(per_case.values(), reverse=True)
    tail = values[:max(1, math.ceil(0.1 * len(values)))]
    return family_mean(per_case) + 0.25 * statistics.mean(max(value, 0.0) for value in tail)


def bootstrap_upper(per_case, *, samples=BOOTSTRAP_SAMPLES, seed=BOOTSTRAP_SEED):
    """Upper end of the paired 95% interval of the family-balanced mean.

    Matrices are resampled within each family; their seeds stay together."""
    rng = random.Random(seed)
    by_family = {}
    for (family, _), value in per_case.items():
        by_family.setdefault(family, []).append(value)
    means = []
    for _ in range(samples):
        means.append(statistics.mean(
            statistics.mean(rng.choice(values) for _ in values) for values in by_family.values()
        ))
    means.sort()
    return means[int(0.025 * samples)], means[int(0.975 * samples) - 1]


def report(path, reference):
    rows = [row for row in read_jsonl(path) if row.get("kind") == "template"]
    out = {"rows": len(rows), "invalid": sum(r["checker"] not in ("valid", "none") for r in rows),
           "lost_start": sum(r["start_cost"] is not None and (r["objective"] is None or r["objective"] > r["start_cost"])
                             for r in rows),
           "groups": []}
    for budget in sorted({r["budget_seconds"] for r in rows}):
        for supplied in sorted({r["supplied_start"] for r in rows}):
            chosen = [r for r in rows if r["budget_seconds"] == budget and r["supplied_start"] == supplied]
            for arm in sorted({r["arm"] for r in chosen}):
                per_case, missing = deltas(chosen, arm, reference)
                arm_rows = [r for r in chosen if r["arm"] == arm]
                lateness = [r["late_seconds"] for r in arm_rows]
                pairs = [value for value in per_case.values()]
                families = {
                    family: statistics.mean(v for (f, _), v in per_case.items() if f == family)
                    for family in sorted({f for f, _ in per_case})
                }
                entry = {
                    "budget": budget, "supplied_start": supplied, "arm": arm, "matrices": len(per_case),
                    "missing_vs_reference": missing,
                    "family_mean_pct": 100 * family_mean(per_case), "loss_pct": 100 * loss(per_case),
                    "median_pct": 100 * statistics.median(pairs), "worst_matrix_pct": 100 * max(pairs),
                    "p95_matrix_pct": 100 * percentile(pairs, 0.95),
                    "better_equal_worse": [sum(v < 0 for v in pairs), sum(v == 0 for v in pairs), sum(v > 0 for v in pairs)],
                    "families_pct": {f: 100 * v for f, v in families.items()},
                    "late_over_1ms": sum(value > 0.001 for value in lateness),
                    "p99_late_ms": 1000 * percentile(lateness, 0.99),
                    "max_late_ms": 1000 * max(lateness),
                    "median_wall_ms": 1000 * statistics.median(r["wall_seconds"] for r in arm_rows),
                }
                if arm != reference:
                    low, high = bootstrap_upper(per_case)
                    entry["bootstrap_95_pct"] = [100 * low, 100 * high]
                out["groups"].append(entry)
    return out


def format_report(data):
    lines = [f"rows {data['rows']}, invalid {data['invalid']}, lost starts {data['lost_start']}", ""]
    lines.append("| Budget | Start | Arm | Family mean | Loss | 95% CI | B / E / W matrices | Worst | Sparse | Clustered | Overlapping | Late >1 ms | p99 late |")
    lines.append("|---:|---|---|---:|---:|---|---:|---:|---:|---:|---:|---:|---:|")
    for e in data["groups"]:
        ci = e.get("bootstrap_95_pct")
        fam = e["families_pct"]
        lines.append(
            f"| {1000 * e['budget']:.0f} ms | {'supplied' if e['supplied_start'] else 'none'} | {e['arm']} "
            f"| {e['family_mean_pct']:+.3f}% | {e['loss_pct']:+.3f}% "
            f"| {'—' if ci is None else f'[{ci[0]:+.3f}, {ci[1]:+.3f}]'} "
            f"| {' / '.join(map(str, e['better_equal_worse']))} | {e['worst_matrix_pct']:+.2f}% "
            f"| {fam.get('sparse', 0):+.3f}% | {fam.get('clustered', 0):+.3f}% | {fam.get('overlapping', 0):+.3f}% "
            f"| {e['late_over_1ms']} | {e['p99_late_ms']:.2f} ms |")
    return "\n".join(lines)


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    sub = parser.add_subparsers(dest="mode", required=True)
    for mode in ("screen", "validate", "qualify"):
        command = sub.add_parser(mode)
        command.add_argument("--manifest", type=Path, required=True)
        command.add_argument("--output", type=Path, required=True)
        if mode == "validate":
            command.add_argument("--finalists", nargs="+", required=True)
        if mode == "qualify":
            command.add_argument("--candidate", required=True)
    show = sub.add_parser("report")
    show.add_argument("path", type=Path)
    show.add_argument("--reference", default=STRONGEST_DIRECT)
    show.add_argument("--json", action="store_true")
    args = parser.parse_args()
    if args.mode == "report":
        data = report(args.path, args.reference)
        print(json.dumps(data, indent=1) if args.json else format_report(data))
        return
    import lp_ip_craft as lp
    from fixtures import PAIRED_SEEDS, fixtures
    from qualify import metadata

    available = templates(lp)
    if args.mode == "screen":
        arms, split, budgets, starts = available, "train", (0.025, PRIMARY_BUDGET), (False,)
        cases = screen_cases(args.manifest)
    elif args.mode == "validate":
        if len(args.finalists) > 3:
            parser.error("at most three finalists")
        keep = ["construct-64", STRONGEST_DIRECT, *args.finalists]
        arms = {name: available[name] for name in dict.fromkeys(keep)}
        split, budgets, starts = "validation", (0.025, PRIMARY_BUDGET, 0.25), (False,)
        cases = load(args.manifest, split="validation")
    else:
        keep = ["construct-64", STRONGEST_DIRECT, args.candidate]
        arms = {name: available[name] for name in dict.fromkeys(keep)}
        split, budgets, starts = "test", (0.025, PRIMARY_BUDGET, 0.25), (False, True)
        cases = load(args.manifest, split="test")
    seeds = seeds_for(args.manifest, split)
    with args.output.open("x", encoding="utf-8") as stream:
        def emit(record):
            print(json.dumps(record, allow_nan=False), file=stream, flush=True)

        emit(metadata(lp))
        development = [case for case in fixtures("development") if case.planted is not None]
        guard, calibration = calibrate_guard(lp, development, PAIRED_SEEDS)
        emit({"kind": "protocol", "mode": args.mode, "split": split, "seeds": seeds, "budgets": budgets,
              "arms": list(arms), "matrices": [case.name for case in cases],
              "guard": {"reserve_seconds": guard.reserve_seconds, "min_stage_seconds": guard.min_stage_seconds},
              "calibration": calibration, "manifest": str(args.manifest)})
        execute(lp, cases, arms, seeds, budgets, guard, emit, starts=starts)


if __name__ == "__main__":
    main()
