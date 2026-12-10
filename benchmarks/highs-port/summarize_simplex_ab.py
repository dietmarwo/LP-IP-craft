#!/usr/bin/env python3
"""Summarize paired simplex A/B records and emit auditable per-model data."""
import argparse
import csv
import json
import math
from pathlib import Path
from statistics import median

def shifted_geomean(values):
    return math.expm1(sum(math.log1p(value) for value in values) / len(values)) if values else None


def optional_median(values):
    return median(values) if values else None


def records(paths):
    result = {}
    for path in paths:
        if not path.is_dir():
            continue
        for filename in path.glob("*.json"):
            row = json.loads(filename.read_text())
            if "engine" in row:
                key = row["model"], row["repeat"], row["engine"]
                if key in result:
                    raise ValueError(f"duplicate arm record {key}")
                result[key] = row
    return result


def per_lp(row, kind):
    calls = int(row["lp"][f"{kind}.calls"])
    return float(row["lp"][f"{kind}.seconds"]) * 1000. / calls if calls else None


def root(row):
    return (row["trace"]["root"] or {}).get("conservative_bound")


def progress_at(row, when):
    if row["seconds"] <= when and row["bound_valid"]:
        return row["bound"]
    trace = row["trace"]
    terminal = trace["terminal"]
    if terminal is None:
        return None
    shift = row["input_seconds"] + row["backend_seconds"] - terminal["elapsed_seconds"]
    matches = [sample["bound"] for sample in trace["clock"]
               if sample["bound"] is not None and shift + sample["elapsed_seconds"] <= when]
    return matches[-1] if matches else None


def compare_bounds(a, b, sign, tolerance, reference):
    if a is None or b is None:
        return "unpaired"
    delta = (b - a) * sign
    if abs(delta) <= tolerance:
        return "tied"
    return reference if delta > 0. else "native"


def summarize(items):
    references = {engine for _, _, engine in items if engine != "native"}
    if len(references) > 1:
        raise ValueError(f"separate results for different reference engines: {sorted(references)}")
    reference = next(iter(references), "highs-rust")
    engines = ("native", reference)
    pairs = {}
    for model, repeat, _ in items:
        if (model, repeat, "native") in items and (model, repeat, reference) in items:
            pairs[model, repeat] = [items[model, repeat, engine] for engine in engines]
    paired = []
    for (model, repeat), (native, highs) in sorted(pairs.items()):
        for key in ("model_sha256", "cpu", "cap", "pivot_cap", "node_cap", "target", "sense"):
            if native.get(key) != highs.get(key):
                raise ValueError(f"mismatched {key}: {model}, repeat {repeat}")
        if native["lp"]["reference_calls"] != "0":
            raise ValueError("the control used the reference backend")
        skipped = int(highs["lp"]["all.calls"]) - int(highs["lp"]["reference_calls"])
        if skipped and (skipped != 1 or highs["status"] not in {"time_limit", "iteration_limit"}):
            raise ValueError(f"call count mismatch: {model}, repeat {repeat}, {skipped}")
        sign = 1 if native["sense"] == "minimize" else -1
        tolerance = max(native["tolerance"], 1e-9 * (1. + abs(native["target"])))
        warm = [per_lp(row, "warm_nodes") for row in (native, highs)]
        all_lp = [per_lp(row, "all") for row in (native, highs)]
        flat = {
            "model": model, "repeat": repeat,
            "cpu": native["cpu"][0], "target": native["target"],
            "root_winner": compare_bounds(root(native), root(highs), sign, tolerance, reference),
            "terminal_bound_winner": compare_bounds(native["bound"] if native["bound_valid"] else None,
                                                    highs["bound"] if highs["bound_valid"] else None,
                                                    sign, tolerance, reference),
            "warm_ms_ratio_highs_over_native": warm[1] / warm[0] if all(warm) else None,
            "all_lp_ms_ratio_highs_over_native": all_lp[1] / all_lp[0] if all(all_lp) else None,
        }
        for when in (10., 30., 60.):
            finite = [progress_at(row, when) for row in (native, highs)]
            flat[f"bound_winner_{int(when)}s"] = compare_bounds(*finite, sign, tolerance, reference)
            for engine, bound in zip(engines, finite):
                flat[f"{engine}_bound_at_{int(when)}s"] = bound
        for engine, row, warm_ms in zip(engines, (native, highs), warm):
            data = {
                "proof": row["proof"], "feasible": row["feasible"], "status": row["status"],
                "wall": row["seconds"], "charged_wall": row["seconds"] if row["proof"] else row["cap"],
                "nodes": row["nodes"], "pivots": row["pivots"],
                "bound": row["bound"], "bound_valid": row["bound_valid"],
                "root": root(row), "root_pivots": (row["trace"]["root"] or {}).get("lp_pivots"),
                "objective": row["evaluation"]["objective"] if row["feasible"] else None,
                "all_lp_seconds": float(row["lp"]["all.seconds"]),
                "all_lp_calls": int(row["lp"]["all.calls"]),
                "total_metered_pivots": int(row["lp"]["shared_pivots"]),
                "warm_calls": int(row["lp"]["warm_nodes.calls"]),
                "warm_seconds": float(row["lp"]["warm_nodes.seconds"]),
                "warm_pivots": int(row["lp"]["warm_nodes.pivots"]),
                "warm_ms": warm_ms,
                "reference_calls": int(row["lp"]["reference_calls"]),
                "reference_reuses": int(row["lp"]["reference_reuses"]),
                "matrix_loads": int(row["lp"]["matrix_loads"]),
                "failure": row["failure"],
            }
            flat.update({f"{engine}_{key}": value for key, value in data.items()})
        paired.append(flat)

    both = [row for row in paired if row["native_proof"] and row[f"{reference}_proof"]]
    warm = [row for row in paired if row["warm_ms_ratio_highs_over_native"] is not None]
    lp = [row for row in paired if row["all_lp_ms_ratio_highs_over_native"] is not None]
    def winners(key):
        return {v: sum(row[key] == v for row in paired) for v in ("native", "highs-rust", "tied", "unpaired")}

    info = {
        "records": len(items), "pairs": len(paired), "common_proofs": len(both),
        "warm_pairs": len(warm),
        "median_warm_ms_ratio_highs_over_native": optional_median(
            [row["warm_ms_ratio_highs_over_native"] for row in warm]),
        "median_common_proof_wall_ratio_highs_over_native": optional_median(
            [row[f"{reference}_wall"] / row["native_wall"] for row in both]),
        "median_all_lp_ms_ratio_highs_over_native": optional_median(
            [row["all_lp_ms_ratio_highs_over_native"] for row in lp]),
        "root_bounds": winners("root_winner"),
        "terminal_bounds": winners("terminal_bound_winner"),
        "checkpoint_bounds": {when: winners(f"bound_winner_{when}s") for when in (10, 30, 60)},
    }
    for engine, other in [engines, tuple(reversed(engines))]:
        info[engine] = {
            "verified": sum(row[f"{engine}_proof"] for row in paired),
            "feasible": sum(row[f"{engine}_feasible"] for row in paired),
            "only": [f'{row["model"]}#{row["repeat"]}' for row in paired
                     if row[f"{engine}_proof"] and not row[f"{other}_proof"]],
            "shifted_geomean_wall": shifted_geomean([row[f"{engine}_charged_wall"] for row in paired]),
            "median_warm_ms_on_common_warm": optional_median([row[f"{engine}_warm_ms"] for row in warm]),
            "status": {status: sum(row[f"{engine}_status"] == status for row in paired)
                       for status in sorted({row[f"{engine}_status"] for row in paired})},
        }
    return info, paired


def main():
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument("--out", type=Path, required=True)
    p.add_argument("runs", type=Path, nargs="+")
    args = p.parse_args()
    stats, paired = summarize(records(args.runs))
    args.out.mkdir(parents=True, exist_ok=True)
    (args.out / "summary.json").write_text(json.dumps(stats, allow_nan=False, indent=2) + "\n")
    if paired:
        with (args.out / "paired.csv").open("w", newline="") as file:
            writer = csv.DictWriter(file, fieldnames=list(paired[0]))
            writer.writeheader()
            writer.writerows(paired)
    print(json.dumps(stats, indent=2))


if __name__ == "__main__":
    main()
