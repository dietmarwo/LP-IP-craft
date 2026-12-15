"""Residual repair fallback (WP2C): paired runs with and without it.

    taskset -c 1 python fallback.py run --manifest manifest-2026-12-14.json --output /tmp/fallback.jsonl
    python fallback.py summarize /tmp/fallback.jsonl

Each arm constructs with construct-8 and then repeats destroy/repair/accept
under one deadline, the phase-1 `c8+json` template. `json` destroys 6
columns as `REPAIR_CONTROL`; `json20` destroys 20, which produces larger
residual problems. The `+fallback` arms set `PartitionLimits.residual_fallback`
so a truncated exact enumeration (or more than 64 residual rows) also runs
the native residual MIP and keeps the cheaper repair. The paired arms share
case, seed, budget and guard. The development fixtures only calibrate the
guard. Cases: the 30 holdout fixtures with the paired seeds and the 90
training matrices of the 14 December manifest with its training seeds. The
sealed test split is not used.

Result of 14 December 2026 (`archive/fallback-2026-12-14.jsonl.gz`, 0.37.0
candidate, one pinned core): against `c8+json`, `c8+json20+fallback` is
0.87% cheaper at 25 ms (185 better, 48 worse of 351 pairs) and 1.77% at
100 ms (227 / 18); `c8+json20` alone is 0.29% / 0.35% cheaper with as many
losses as wins; `c8+json+fallback` is neutral (+0.09% / -0.04%). No arm lost
a cover or ran late. The default stays `residual_fallback=False`: it changes
nothing for 6-column neighbourhoods and keeps frozen policies reproducible.
"""

from __future__ import annotations

import argparse
import copy
import json
import statistics
from collections import defaultdict
from pathlib import Path

from fixtures import PAIRED_SEEDS, fixtures
from incumbent import REPAIR_CONTROL, Stage, calibrate_guard, run_pipeline
from manifest import EVALUATION_SEEDS, load
from selection import BASELINE_OPTIONS

BUDGETS = (0.025, 0.1)


def control(columns):
    source = copy.deepcopy(REPAIR_CONTROL)
    source["steps"][0]["body"][0]["columns"] = columns
    return source


def arms(lp):
    c8 = BASELINE_OPTIONS["construct-8"]
    loop = {"needs_start": True, "cycles": 64, "patience": 2}
    out = {}
    for name, columns in (("json", 6), ("json20", 20)):
        program = lp.compile_heuristic(control(columns))
        for fallback in (False, True):
            label = f"c8+{name}" + ("+fallback" if fallback else "")
            out[label] = [
                Stage("construct-8", options=c8),
                Stage(name, program=program, options={"residual_fallback": fallback}, **loop),
            ]
    return out


def run(args):
    import lp_ip_craft as lp

    guard, calibration = calibrate_guard(lp, list(fixtures("development")), PAIRED_SEEDS)
    groups = [
        ("holdout", list(fixtures("holdout")), PAIRED_SEEDS),
        ("train-2026-12-14", load(args.manifest, split="train"), EVALUATION_SEEDS["train"]),
    ]
    table = arms(lp)
    with args.output.open("x") as handle:
        handle.write(json.dumps({"kind": "header", "version": lp.__version__, "guard": calibration}) + "\n")
        for group, cases, seeds in groups:
            for case in cases:
                for seed in seeds:
                    for budget in BUDGETS:
                        names = list(table)
                        # Rotate the arm order to spread warm-up effects.
                        shift = (seed + int(budget * 1000)) % len(names)
                        for name in names[shift:] + names[:shift]:
                            outcome = run_pipeline(lp, case, table[name], seed, budget=budget, guard=guard)
                            events = outcome.pop("events")
                            outcome.pop("selected_ids")
                            record = {
                                "kind": "run", "group": group, "case": case.name, "seed": seed,
                                "budget": budget, "arm": name, **outcome,
                                "residual_fallbacks": sum(e.get("residual_fallbacks", 0) for e in events),
                                "truncated_node_limit": sum(e.get("truncated_node_limit", 0) for e in events),
                                "truncated_row_cap": sum(e.get("truncated_row_cap", 0) for e in events),
                                "max_residual_rows": max([e.get("max_residual_rows", 0) for e in events] or [0]),
                                "repair_calls": sum(e.get("repair_calls", 0) for e in events),
                            }
                            handle.write(json.dumps(record) + "\n")
                handle.flush()


def summarize(path):
    rows = [json.loads(line) for line in Path(path).read_text().splitlines()]
    runs = [row for row in rows if row["kind"] == "run"]
    by_key = {(r["group"], r["case"], r["seed"], r["budget"], r["arm"]): r for r in runs}
    lines = []
    for base in ("c8+json", "c8+json20"):
        other = base + "+fallback"
        for budget in BUDGETS:
            stats = defaultdict(list)
            for (group, case, seed, b, arm), r in by_key.items():
                if arm != base or b != budget:
                    continue
                f = by_key[(group, case, seed, b, other)]
                stats["fallbacks"].append(f["residual_fallbacks"])
                stats["truncated"].append(r["truncated_node_limit"] + r["truncated_row_cap"])
                stats["calls_off"].append(r["repair_calls"])
                stats["calls_on"].append(f["repair_calls"])
                if r["objective"] is None or f["objective"] is None:
                    stats["missing"].append((r["objective"] is None) - (f["objective"] is None))
                    continue
                delta = (f["objective"] - r["objective"]) / max(1.0, abs(r["objective"]))
                stats["delta"].append(delta)
                stats["better"].append(f["objective"] < r["objective"])
                stats["worse"].append(f["objective"] > r["objective"])
            lines.append({
                "pair": f"{other} vs {base}", "budget_ms": round(budget * 1000),
                "pairs": len(stats["delta"]),
                "mean_relative_delta": statistics.fmean(stats["delta"]),
                "fallback_better": sum(stats["better"]), "fallback_worse": sum(stats["worse"]),
                "cover_lost_minus_gained": sum(stats["missing"]),
                "runs_with_fallback": sum(1 for v in stats["fallbacks"] if v),
                "fallback_calls": sum(stats["fallbacks"]),
                "truncated_repairs_off": sum(stats["truncated"]),
                "repair_calls_off": sum(stats["calls_off"]), "repair_calls_on": sum(stats["calls_on"]),
            })
    return lines


def main():
    parser = argparse.ArgumentParser()
    sub = parser.add_subparsers(dest="command", required=True)
    go = sub.add_parser("run")
    go.add_argument("--manifest", type=Path, required=True)
    go.add_argument("--output", type=Path, required=True)
    show = sub.add_parser("summarize")
    show.add_argument("path", type=Path)
    args = parser.parse_args()
    if args.command == "run":
        run(args)
    else:
        for line in summarize(args.path):
            print(json.dumps(line))


if __name__ == "__main__":
    main()
