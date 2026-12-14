"""Controlled construction and repair experiments, one component at a time.

    taskset -c 3 python phase2.py run --output /tmp/phase2.jsonl
    python phase2.py summarize /tmp/phase2.jsonl

Experiments (development fixtures unless stated):

restarts     Construction rules at 1, 8, 16, 32 and 64 restarts with fixed
             work and no time limit: native automatic, typed savings, JSON
             singleton savings, typed cheapest and scarcity, and the
             constructor of the earlier finalist (trial 19).
rescale      Costs times 0.1, 1 and 10 on identical supports. Counts the
             pairs whose selected cover changes against the unscaled run.
singletons   Matched variants that add or remove all singleton columns while
             keeping the planted multi-row cover. Development and original
             holdout. Reports trial 19 and construct-8 against construct-64
             on each variant.
neighborhood Repair from the checked construct-64 cover of each pair, charged
             its wall time, at 25 and 100 ms: removal order, size, backend,
             residual cap, exchange, alternating orders and an adaptive size
             controller in Python.
regression   overlapping-holdout-08, seed 7 (609 versus 736): every
             construction rule at one restart and the repair arms.
"""

from __future__ import annotations

import argparse
import json
import random
import statistics
from pathlib import Path

from analyze import full_singleton, read_jsonl
from fixtures import PAIRED_SEEDS, Case, check_cover, fixtures
from incumbent import Stage, adaptive_repair, calibrate_guard, run_pipeline, typed_repair
from selection import BASELINE_OPTIONS

HERE = Path(__file__).resolve().parent
RESTARTS = (1, 8, 16, 32, 64)
FIXED_WORK = 20_000_000


def policy(name):
    return json.loads((HERE / "policies" / f"{name}.json").read_text())


def construct_only(source, restarts):
    source = json.loads(json.dumps(source))
    source["steps"] = [step for step in source["steps"] if step["op"] == "construct"]
    source["steps"][0]["restarts"] = restarts
    return source


def feasible(fold):
    return [case for case in fixtures(fold) if case.planted is not None]


def solve(lp, case, seed, *, snapshot=None, **kwargs):
    limits = kwargs.pop("limits", None) or lp.PartitionLimits(time_limit_seconds=None, max_work=FIXED_WORK)
    result = lp.solve_partition(snapshot or case.snapshot(lp), seed=seed, limits=limits, **kwargs)
    return result


def restarts_experiment(lp, emit):
    trial = policy("trial-19")
    savings = policy("savings")
    for case in feasible("development"):
        singleton = full_singleton(case)
        snapshot = case.snapshot(lp)
        for seed in PAIRED_SEEDS:
            for restarts in RESTARTS:
                arms = {
                    "automatic": {"limits": lp.PartitionLimits(
                        time_limit_seconds=None, max_work=FIXED_WORK,
                        construction_restarts=restarts, improvement_iterations=0)},
                    "typed-cheapest": {"operations": [lp.PartitionConstruct("cheapest", restarts, 3)]},
                    "typed-scarcity": {"operations": [lp.PartitionConstruct("scarcity", restarts, 3)]},
                    "trial-19-constructor": {"heuristic": lp.compile_heuristic(construct_only(trial, restarts))},
                }
                if singleton:
                    arms["typed-savings"] = {"operations": [lp.PartitionConstruct("savings", restarts, 3)]}
                    arms["json-savings"] = {"heuristic": lp.compile_heuristic(construct_only(savings, restarts))}
                for arm, kwargs in arms.items():
                    result = solve(lp, case, seed, snapshot=snapshot, **kwargs)
                    cost = None if result.selected_ids is None else check_cover(case, result.selected_ids)
                    emit({
                        "kind": "restarts", "case": case.name, "family": case.family, "seed": seed,
                        "singleton": singleton, "arm": arm, "restarts": restarts, "objective": cost,
                        "elapsed_seconds": result.elapsed_seconds, "work": result.diagnostics.work,
                        "first_cost": result.trace[0].objective if result.trace else None,
                    })


def scaled_snapshot(lp, case, factor):
    snapshot = case.snapshot(lp)
    return lp.PartitionSnapshot(
        model_id=case.name, revision=0, row_ids=case.row_ids, column_ids=case.column_ids,
        indptr=snapshot.indptr, indices=snapshot.indices, costs=[factor * cost for cost in case.costs],
    )


def rescale_experiment(lp, emit):
    trial = lp.compile_heuristic(construct_only(policy("trial-19"), 8))
    arms = {
        "construct-64": {"limits": lp.PartitionLimits(time_limit_seconds=None, **BASELINE_OPTIONS["construct-64"])},
        "typed-cheapest": {"operations": [lp.PartitionConstruct("cheapest", 8, 3)]},
        "typed-scarcity": {"operations": [lp.PartitionConstruct("scarcity", 8, 3)]},
        "trial-19-constructor": {"heuristic": trial},
    }
    for case in feasible("development"):
        for seed in PAIRED_SEEDS:
            for arm, kwargs in arms.items():
                covers = {}
                for factor in (0.1, 1.0, 10.0):
                    result = solve(lp, case, seed, snapshot=scaled_snapshot(lp, case, factor), **kwargs)
                    covers[factor] = None if result.selected_ids is None else sorted(result.selected_ids)
                emit({
                    "kind": "rescale", "case": case.name, "seed": seed, "arm": arm,
                    "changed_at_0.1": covers[0.1] != covers[1.0], "changed_at_10": covers[10.0] != covers[1.0],
                    "unscaled_cost": None if covers[1.0] is None else check_cover(case, covers[1.0]),
                    "cost_at_0.1": None if covers[0.1] is None else check_cover(case, covers[0.1]),
                    "cost_at_10": None if covers[10.0] is None else check_cover(case, covers[10.0]),
                })


def toggle_singletons(case):
    """Remove every singleton column, or add one per row, keeping the planted cover."""
    columns, costs = list(case.columns), list(case.costs)
    planted = set(case.planted)
    ids = case.column_ids
    if full_singleton(case):
        keep = [index for index, support in enumerate(columns) if len(support) > 1]
        mapping = {ids[old]: 2003 + 17 * new for new, old in enumerate(keep)}
        if not planted <= mapping.keys():
            return None
        variant = Case(
            case.name + "-no-singletons", case.family, case.fold, case.rows,
            tuple(columns[index] for index in keep), tuple(costs[index] for index in keep),
            tuple(sorted(mapping[old] for old in planted)),
        )
    else:
        rng = random.Random(f"{case.name}-singletons")
        present = {support[0] for support in columns if len(support) == 1}
        extra = [((row,), rng.randint(10, 20)) for row in range(case.rows) if row not in present]
        variant = Case(
            case.name + "-with-singletons", case.family, case.fold, case.rows,
            tuple(columns) + tuple(support for support, _ in extra), tuple(costs) + tuple(c for _, c in extra),
            case.planted,
        )
    check_cover(variant, variant.planted)
    return variant


def singleton_experiment(lp, emit):
    trial = lp.compile_heuristic(policy("trial-19"))
    for case in feasible("development") + feasible("holdout"):
        variant = toggle_singletons(case)
        if variant is None:
            continue
        for item, label in ((case, "original"), (variant, "toggled")):
            snapshot = item.snapshot(lp)
            for seed in PAIRED_SEEDS:
                costs = {}
                for arm, kwargs in (
                    ("construct-64", {"limits": lp.PartitionLimits(time_limit_seconds=None, **BASELINE_OPTIONS["construct-64"])}),
                    ("construct-8", {"limits": lp.PartitionLimits(time_limit_seconds=None, **BASELINE_OPTIONS["construct-8"])}),
                    ("trial-19", {"heuristic": trial}),
                ):
                    result = solve(lp, item, seed, snapshot=snapshot, **kwargs)
                    costs[arm] = None if result.selected_ids is None else check_cover(item, result.selected_ids)
                emit({
                    "kind": "singletons", "case": case.name, "variant": label, "family": case.family,
                    "fold": case.fold, "seed": seed, "every_row_singleton": full_singleton(item),
                    "rows": item.rows, "columns": len(item.columns), **{f"cost_{k}": v for k, v in costs.items()},
                })


def neighborhood_arms(lp):
    loop = {"needs_start": True, "cycles": 64, "patience": 2}
    arms = {}
    for order in ("random", "highest_cost", "overlap"):
        for size in (3, 5, 6, 8, 12):
            arms[f"{order}-{size}"] = [Stage(order, operations=typed_repair(lp, order=order, columns=size), **loop)]
    for size in (5, 8):
        arms[f"random-{size}-mip"] = [Stage("mip", operations=typed_repair(
            lp, columns=size, method="residual_mip", max_columns=350), **loop)]
    for cap in (100, 200, 500):
        arms[f"random-6-cap{cap}"] = [Stage("cap", operations=typed_repair(lp, columns=6, max_columns=cap), **loop)]
    exchange = []
    for _ in range(16):
        exchange += [lp.PartitionExchange(max_columns=350), lp.PartitionAccept()]
    arms["exchange"] = [Stage("exchange", operations=tuple(exchange), **loop)]
    alternate = []
    for index in range(16):
        order = ("random", "highest_cost")[index % 2]
        alternate += list(typed_repair(lp, iterations=1, order=order, columns=6))
    arms["alternate-random-highest"] = [Stage("alternate", operations=tuple(alternate), **loop)]
    arms["direct-improve"] = [Stage(
        "direct-improve", options={"construction_restarts": 0, "improvement_iterations": 4096},
        needs_start=True, max_residual_calls=4096,
    )]
    return arms


def neighborhood_experiment(lp, emit, guard):
    arms = neighborhood_arms(lp)
    names = list(arms) + ["adaptive"]
    cases = feasible("development")
    for budget in (0.025, 0.1):
        for index, case in enumerate(cases):
            for seed_index, seed in enumerate(PAIRED_SEEDS):
                base = run_pipeline(lp, case, [Stage("construct-64", options=BASELINE_OPTIONS["construct-64"])],
                                    seed, budget=budget, guard=guard)
                if base["selected_ids"] is None:
                    continue
                offset = (index + seed_index) % len(names)
                for name in names[offset:] + names[:offset]:
                    if name == "adaptive":
                        outcome = adaptive_repair(lp, case, seed, budget=budget, guard=guard,
                                                  start=base["selected_ids"], start_seconds=base["wall_seconds"])
                    else:
                        outcome = run_pipeline(lp, case, arms[name], seed, budget=budget, guard=guard,
                                               start=base["selected_ids"], start_seconds=base["wall_seconds"])
                        events = [e for e in outcome["events"] if "stop_reason" in e]
                        outcome["calls"] = len(events)
                        outcome["truncated_repairs"] = sum(e["truncated_repairs"] for e in events)
                        outcome["repair_calls"] = sum(e["repair_calls"] for e in events)
                    emit({
                        "kind": "neighborhood", "case": case.name, "family": case.family, "seed": seed,
                        "budget_seconds": budget, "singleton": full_singleton(case), "arm": name,
                        "start_cost": base["objective"], "start_wall_seconds": base["wall_seconds"],
                        **{key: outcome[key] for key in (
                            "objective", "wall_seconds", "late_seconds", "calls", "truncated_repairs",
                            "repair_calls")},
                    })
        print(f"neighborhood {budget} done", flush=True)


def persistent_experiment(lp, emit, guard):
    """Repair arms that keep cycling until the guard binds, against the
    native improvement phase, from the same charged construct-64 cover."""
    until = {"needs_start": True, "cycles": 4096, "patience": 4096}
    arms = {
        "direct-improve": [Stage(
            "direct-improve", options={"construction_restarts": 0, "improvement_iterations": 4096},
            needs_start=True, max_residual_calls=4096,
        )],
        "random-6-until-guard": [Stage("r6", operations=typed_repair(lp, columns=6), **until)],
        "random-8-mip-until-guard": [Stage("r8m", operations=typed_repair(
            lp, columns=8, method="residual_mip"), **until)],
        "random-12-until-guard": [Stage("r12", operations=typed_repair(lp, columns=12), **until)],
        "mip-then-direct": [
            Stage("r8m", operations=typed_repair(lp, columns=8, method="residual_mip"),
                  needs_start=True, cycles=4096, patience=2),
            Stage("direct-improve", options={"construction_restarts": 0, "improvement_iterations": 4096},
                  needs_start=True, max_residual_calls=4096),
        ],
    }
    names = list(arms) + ["adaptive-until-guard"]
    cases = feasible("development")
    for budget in (0.025, 0.1, 0.25):
        for index, case in enumerate(cases):
            for seed_index, seed in enumerate(PAIRED_SEEDS):
                base = run_pipeline(lp, case, [Stage("construct-64", options=BASELINE_OPTIONS["construct-64"])],
                                    seed, budget=budget, guard=guard)
                offset = (index + seed_index) % len(names)
                for name in names[offset:] + names[:offset]:
                    if name == "adaptive-until-guard":
                        outcome = adaptive_repair(
                            lp, case, seed, budget=budget, guard=guard, start=base["selected_ids"],
                            start_seconds=base["wall_seconds"], iterations=4, patience=4096)
                    else:
                        outcome = run_pipeline(lp, case, arms[name], seed, budget=budget, guard=guard,
                                               start=base["selected_ids"], start_seconds=base["wall_seconds"])
                        events = [e for e in outcome["events"] if "stop_reason" in e]
                        outcome["calls"] = len(events)
                        outcome["truncated_repairs"] = sum(e["truncated_repairs"] for e in events)
                        outcome["repair_calls"] = sum(e["repair_calls"] for e in events)
                    emit({
                        "kind": "neighborhood", "experiment": "persistent", "case": case.name,
                        "family": case.family, "seed": seed, "budget_seconds": budget,
                        "singleton": full_singleton(case), "arm": name, "start_cost": base["objective"],
                        "start_wall_seconds": base["wall_seconds"],
                        **{key: outcome[key] for key in (
                            "objective", "wall_seconds", "late_seconds", "calls", "truncated_repairs",
                            "repair_calls")},
                    })
        print(f"persistent {budget} done", flush=True)


def regression_experiment(lp, emit):
    case = next(case for case in fixtures("holdout") if case.name == "overlapping-holdout-08")
    snapshot = case.snapshot(lp)
    seed = 7
    trial = policy("trial-19")
    for restarts in (1, 8, 64):
        rows = {}
        rows["automatic"] = solve(lp, case, seed, snapshot=snapshot, limits=lp.PartitionLimits(
            time_limit_seconds=None, construction_restarts=restarts, improvement_iterations=0))
        rows["trial-19-constructor"] = solve(lp, case, seed, snapshot=snapshot, heuristic=lp.compile_heuristic(
            construct_only(trial, restarts)))
        for scoring in ("savings", "cheapest", "scarcity"):
            rows[f"typed-{scoring}"] = solve(lp, case, seed, snapshot=snapshot,
                                             operations=[lp.PartitionConstruct(scoring, restarts, 3)])
        rows["json-savings"] = solve(lp, case, seed, snapshot=snapshot, heuristic=lp.compile_heuristic(
            construct_only(policy("savings"), restarts)))
        covers = {name: set(result.selected_ids) for name, result in rows.items()}
        for name, result in rows.items():
            emit({
                "kind": "regression", "case": case.name, "seed": seed, "restarts": restarts, "arm": name,
                "objective": check_cover(case, result.selected_ids), "first_cost": result.trace[0].objective,
                "columns_not_in_automatic": sorted(covers[name] - covers["automatic"]),
                "automatic_columns_missing": sorted(covers["automatic"] - covers[name]),
            })


def run(lp, args, emit):
    from qualify import metadata

    emit(metadata(lp))
    chosen = args.only or ["restarts", "rescale", "singletons", "regression", "neighborhood", "persistent"]
    if "restarts" in chosen:
        restarts_experiment(lp, emit)
        print("restarts done", flush=True)
    if "rescale" in chosen:
        rescale_experiment(lp, emit)
        print("rescale done", flush=True)
    if "singletons" in chosen:
        singleton_experiment(lp, emit)
        print("singletons done", flush=True)
    if "regression" in chosen:
        regression_experiment(lp, emit)
    if "neighborhood" in chosen or "persistent" in chosen:
        guard, calibration = calibrate_guard(lp, feasible("development"), PAIRED_SEEDS)
        emit({"kind": "guard", "reserve_seconds": guard.reserve_seconds,
              "min_stage_seconds": guard.min_stage_seconds, **calibration})
    if "neighborhood" in chosen:
        neighborhood_experiment(lp, emit, guard)
    if "persistent" in chosen:
        persistent_experiment(lp, emit, guard)


def relative(after, before):
    return (after - before) / max(1, abs(before))


def summarize(path):
    rows = read_jsonl(path)
    out = []
    # Restarts: mean cost relative to automatic construct-64 of the same pair.
    restart_rows = [row for row in rows if row.get("kind") == "restarts"]
    if restart_rows:
        reference = {(r["case"], r["seed"]): r["objective"] for r in restart_rows
                     if r["arm"] == "automatic" and r["restarts"] == 64}
        out.append("\n### Construction, fixed work: mean cost versus automatic construct-64 (milliseconds in brackets)\n")
        for singleton in (True, False):
            subset = [r for r in restart_rows if r["singleton"] == singleton]
            arms = sorted({r["arm"] for r in subset})
            out.append(f"\nEvery row has a singleton: {singleton} ({len({r['case'] for r in subset})} matrices)\n")
            out.append("| Arm | " + " | ".join(f"{n} restarts" for n in RESTARTS) + " |")
            out.append("|---|" + "---:|" * len(RESTARTS))
            for arm in arms:
                cells = []
                for restarts in RESTARTS:
                    chosen = [r for r in subset if r["arm"] == arm and r["restarts"] == restarts]
                    if not chosen:
                        cells.append("—")
                        continue
                    found = [r for r in chosen if r["objective"] is not None]
                    gap = statistics.mean(relative(r["objective"], reference[(r["case"], r["seed"])]) for r in found)
                    ms = statistics.median(1000 * r["elapsed_seconds"] for r in chosen)
                    missing = len(chosen) - len(found)
                    cells.append(f"{100 * gap:+.2f}% ({ms:.2f})" + (f", {missing} no cover" if missing else ""))
                out.append(f"| {arm} | " + " | ".join(cells) + " |")
    rescale_rows = [row for row in rows if row.get("kind") == "rescale"]
    if rescale_rows:
        out.append("\n### Cost rescaling: pairs whose cover changes\n")
        out.append("| Arm | Pairs | Changed at ×0.1 | Changed at ×10 |")
        out.append("|---|---:|---:|---:|")
        for arm in sorted({r["arm"] for r in rescale_rows}):
            chosen = [r for r in rescale_rows if r["arm"] == arm]
            out.append(f"| {arm} | {len(chosen)} | {sum(r['changed_at_0.1'] for r in chosen)} "
                       f"| {sum(r['changed_at_10'] for r in chosen)} |")
    single = [row for row in rows if row.get("kind") == "singletons"]
    if single:
        out.append("\n### Matched singleton variants: mean cost versus construct-64 on the same variant\n")
        out.append("| Source matrices | Variant | Every row singleton | Pairs | construct-8 | trial-19 | trial-19 worse / equal / better |")
        out.append("|---|---|---|---:|---:|---:|---:|")
        for source in (True, False):
            for variant in ("original", "toggled"):
                chosen = [r for r in single if r["variant"] == variant and (
                    r["every_row_singleton"] == source if variant == "original" else r["every_row_singleton"] != source)]
                if not chosen:
                    continue
                c8 = [relative(r["cost_construct-8"], r["cost_construct-64"]) for r in chosen]
                t19 = [relative(r["cost_trial-19"], r["cost_construct-64"]) for r in chosen]
                out.append(
                    f"| {'all-singleton' if source else 'lacking'} | {variant} | {chosen[0]['every_row_singleton']} "
                    f"| {len(chosen)} | {100 * statistics.mean(c8):+.2f}% | {100 * statistics.mean(t19):+.2f}% "
                    f"| {sum(t > 0 for t in t19)} / {sum(t == 0 for t in t19)} / {sum(t < 0 for t in t19)} |")
    hood = [row for row in rows if row.get("kind") == "neighborhood"]
    for experiment in ("screen", "persistent"):
        for budget in sorted({r["budget_seconds"] for r in hood}):
                chosen = [r for r in hood if r["budget_seconds"] == budget and r.get("experiment", "screen") == experiment]
                if not chosen:
                    continue
                title = "Repair screen" if experiment == "screen" else "Repair until the guard"
                out.append(f"\n### {title} from the construct-64 cover at {1000 * budget:.0f} ms total\n")
                out.append("| Arm | Pairs | Improved | Mean | Singleton mean | Other mean | Late >1 ms | Median wall | Calls | Truncated | Cost decrease per ms |")
                out.append("|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|")
                stats = []
                for arm in sorted({r["arm"] for r in chosen}):
                    part = [r for r in chosen if r["arm"] == arm]
                    gains = [relative(r["objective"], r["start_cost"]) for r in part]
                    single_gain = [relative(r["objective"], r["start_cost"]) for r in part if r["singleton"]]
                    other_gain = [relative(r["objective"], r["start_cost"]) for r in part if not r["singleton"]]
                    spent = sum(max(1e-9, r["wall_seconds"] - r["start_wall_seconds"]) for r in part)
                    decrease = sum(r["start_cost"] - r["objective"] for r in part)
                    stats.append((statistics.mean(gains), arm, part, gains, single_gain, other_gain, spent, decrease))
                for mean, arm, part, gains, single_gain, other_gain, spent, decrease in sorted(stats):
                    out.append(
                        f"| {arm} | {len(part)} | {sum(g < 0 for g in gains)} | {100 * mean:+.3f}% "
                        f"| {100 * statistics.mean(single_gain):+.3f}% | {100 * statistics.mean(other_gain):+.3f}% "
                        f"| {sum(r['late_seconds'] > 0.001 for r in part)} "
                        f"| {statistics.median(1000 * r['wall_seconds'] for r in part):.2f} ms "
                        f"| {sum(r['calls'] for r in part)} | {sum(r['truncated_repairs'] for r in part)} "
                        f"| {decrease / (1000 * spent):.2f} |")
    regression = [row for row in rows if row.get("kind") == "regression"]
    if regression:
        out.append("\n### overlapping-holdout-08, seed 7\n")
        out.append("| Restarts | Arm | First cover | Final | Columns outside the automatic cover |")
        out.append("|---:|---|---:|---:|---:|")
        for r in regression:
            out.append(f"| {r['restarts']} | {r['arm']} | {r['first_cost']:.0f} | {r['objective']} "
                       f"| {len(r['columns_not_in_automatic'])} |")
    return "\n".join(out)


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    sub = parser.add_subparsers(dest="mode", required=True)
    go = sub.add_parser("run")
    go.add_argument("--output", type=Path, required=True)
    go.add_argument("--only", nargs="+", choices=("restarts", "rescale", "singletons", "regression", "neighborhood", "persistent"))
    show = sub.add_parser("summarize")
    show.add_argument("path", type=Path)
    args = parser.parse_args()
    if args.mode == "run":
        import lp_ip_craft as lp

        with args.output.open("x", encoding="utf-8") as stream:
            def emit(record):
                print(json.dumps(record, allow_nan=False), file=stream, flush=True)

            run(lp, args, emit)
    else:
        print(summarize(args.path))


if __name__ == "__main__":
    main()
