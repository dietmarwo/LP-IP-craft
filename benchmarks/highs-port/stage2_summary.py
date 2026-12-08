#!/usr/bin/env python3
"""Summarize Stage 2 root progress in common original objective coordinates."""
import argparse
import json
import math
from pathlib import Path
import re
from statistics import median

from stage2 import MODELS, TOLERANCE, dump


def native_record(report):
    options = report["backend"]["effective_options"]
    root_work = {key.removeprefix("diagnostics.root_incumbent_"): json.loads(value)
                 if key not in ("diagnostics.root_incumbent_stop",) else value
                 for key, value in options.items() if key.startswith("diagnostics.root_incumbent_")}
    evaluation = report.get("evaluation")
    return dict(status=report["status"], bound=report["best_bound"], work=root_work,
                nodes=report["nodes"], pivots=report["iterations"], seconds=report["seconds"],
                root_probe_fixed=int(options.get("diagnostics.root_probe_fixed", 0)),
                reduced_cost_fixings=int(options.get("diagnostics.reduced_cost_fixings", 0)),
                effective_decompose=options.get("decompose"), candidate=None if evaluation is None else
                {key: evaluation[key] for key in ("objective", "primal_violation",
                                                  "integrality_violation", "feasible_candidate")})


def reference_record(prefix):
    rows = []
    for line in prefix.with_suffix(".events").read_text().splitlines():
        parts = line.split(",")
        if parts[0] != "state":
            continue
        _, stage, restarts, offset, lower, upper, cutoff, objective, pivots, cuts, *_ = parts
        offset = float(offset)
        rows.append(dict(stage=stage, restarts=int(restarts), offset=offset,
                         bound=finite(float(lower) + offset), incumbent=finite(float(upper) + offset),
                         cutoff=finite(float(cutoff) + offset), lp=finite(float(objective) + offset),
                         pivots=int(pivots), cuts=int(cuts)))
    log = prefix.with_suffix(".log").read_text().rsplit("Solving report", 1)[-1]
    def field(label):
        found = re.search(rf"^  {label}[ \t]+([^\n]+)", log, re.M)
        return found.group(1).strip() if found else None
    def numeric(label):
        text = field(label)
        return None if text is None else finite(float(text.split()[0]))
    return dict(status=field("Status"), bound=numeric("Dual bound"), candidate=numeric("Primal bound"),
                nodes=numeric("Nodes"), pivots=numeric("LP iterations"), seconds=numeric("Timing"),
                presolve_seconds=timing_phase(log, "Presolve"),
                root_states=[row for row in rows if row["stage"] in
                             ("root_enter", "lp_solved", "restart_pre", "root_exit", "neighbourhood_exit")])


def timing_phase(log, label):
    found = re.search(rf"^\s+(\d+(?:\.\d+)?) \({label}\)", log, re.M)
    return None if found is None else float(found.group(1))


def finite(value):
    return value if math.isfinite(value) else None


def closure(anchor, optimum, native, reference, tolerance):
    values = [anchor, optimum, native, reference]
    if any(value is None for value in values) or optimum - anchor <= tolerance:
        return dict(outcome="undefined")
    denominator = optimum - anchor
    nc = 100 * (native - anchor) / denominator
    hc = 100 * (reference - anchor) / denominator
    return dict(native_percent=nc, reference_percent=hc, deficit_percentage_points=hc - nc,
                outcome="within_ten_points" if hc - nc <= 10 else "over_ten_points",
                fraction_of_reference_gain=(native - anchor) / (reference - anchor)
                if reference - anchor > tolerance else None)


def read(path):
    return json.loads(path.read_text())


def main():
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument("--evidence", type=Path, required=True)
    p.add_argument("--native-prefix", default="runtime")
    p.add_argument("--out", type=Path, required=True)
    args = p.parse_args()
    root = args.evidence
    inputs = read(root / "inputs.json")
    reference = root / "reference"
    witnesses = [MODELS[0], MODELS[1], *MODELS[4:]]
    pairs = {}
    for model in witnesses:
        start = "warm" if model in MODELS[:2] else "cold"
        native_data = root / f"{args.native_prefix}-{model}-enabled-with-conflicts-1-nodes-1.json"
        baseline_data = root / f"{args.native_prefix}-{model}-default-1-nodes-1.json"
        reference_data = (root / "reference-headline" / f"{model}-warm-control-1"
                          if start == "warm" else reference / f"{model}-cold")
        record = read(native_data)
        control = read(baseline_data)
        hi = reference_record(reference_data)
        nat = native_record(record)
        base = native_record(control)
        if (record["model_sha256"] != inputs[model]["model_sha256"] or
                record["start_sha256"] != inputs[model].get("start_vector_sha256")):
            raise ValueError(f"unmatched input on {model}")
        if nat["effective_decompose"] != "false" or record["affinity"] != [8]:
            raise ValueError(f"native work was not a single retained root on {model}")
        if (record["affinity"] != control["affinity"] or
                record["model_sha256"] != control["model_sha256"] or
                record["start_sha256"] != control["start_sha256"] or
                record["native_sha256"] != control["native_sha256"] or
                any(record["options"][key] != control["options"][key] for key in
                    ("time_limit_seconds", "node_limit", "iteration_limit", "root_only", "decompose")) or
                base["effective_decompose"] != nat["effective_decompose"]):
            raise ValueError(f"unmatched native arms on {model}")
        common = read(root / f"independent-original-{model}.json")
        anchor = common.get("lp_objective")
        exact_anchor = common.get("exact_oriented_lower")
        if exact_anchor is None and start == "warm":
            exact_anchor = read(root / f"independent-objective-cap-{model}.json")["whole_bound_if_exclusion_cap_valid"]
        if hi["status"] == "Time limit reached" or nat["status"] == "time_limit":
            progress = dict(outcome="time_capped")
        else:
            progress = closure(anchor, inputs[model]["published_optimum"], nat["bound"], hi["bound"], TOLERANCE[model])
        baseline_progress = closure(anchor, inputs[model]["published_optimum"], base["bound"], hi["bound"], TOLERANCE[model])
        pairs[model] = dict(start=start, tolerance=TOLERANCE[model], initial_original_lp=anchor,
                            exact_initial_lower=exact_anchor, native=nat, reference=hi, native_default=base,
                            native_default_closure=baseline_progress,
                            optimum=inputs[model]["published_optimum"], **progress)
    repeats = {}
    for path in root.glob(f"{args.native_prefix}-*.json"):
        if path == args.out or path.name.startswith(f"{args.native_prefix}-live-"):
            continue
        record = read(path)
        key = (record["model"], record["arm"], record["policy"],
               record["options"].get("root_only", False), record["start_sha256"] is not None)
        repeats.setdefault(key, []).append(native_record(record))
    native_repeat_summary = []
    for key, rows in sorted(repeats.items()):
        native_repeat_summary.append(dict(model=key[0], arm=key[1], policy=key[2], root_only=key[3],
                                          with_start=key[4], repeats=len(rows), median_seconds=median(x["seconds"] for x in rows),
                                          bound=[x["bound"] for x in rows], nodes=[x["nodes"] for x in rows],
                                          pivots=[x["pivots"] for x in rows],
                                          status=[x["status"] for x in rows], details=rows))
    reference_repeats = {}
    for events in sorted((root / "reference-headline").glob("*.events")):
        arm, _ = events.stem.rsplit("-", 1)
        reference_repeats.setdefault(arm, []).append(reference_record(events.with_suffix("")))
    report = dict(method="100 * (terminal root bound - common original LP) / (published optimum - common original LP)",
                  criterion="HiGHS closure minus native closure <= 10 percentage points",
                  within_ten_points=sum(pair["outcome"] == "within_ten_points" for pair in pairs.values()),
                  cases=len(pairs), pairs=pairs, native_repeats=native_repeat_summary,
                  reference_repeats=reference_repeats)
    dump(args.out, report)


if __name__ == "__main__":
    main()
