"""Tune an exact-cover policy on development data and replay a frozen finalist."""

from __future__ import annotations

import argparse
import json
import math
from pathlib import Path

from fixtures import FIXTURE_SEED, PAIRED_SEEDS, fixtures
from qualify import (
    BASELINE_OPTIONS,
    TIMED_BUDGET,
    Arm,
    generated_policy,
    metadata,
    paired_matrix,
    paired_summary,
    source_digest,
    summary,
)

TUNER_SEED = 72341
BOUNDS = ((-1.0, 1.0), (-4.0, 4.0), (3.0, 12.0))
INITIAL = (0.15, -0.5, 5.0)


def score(records):
    """One additional failure always outweighs the entire quality term."""
    penalty = 0.0
    count = 0
    failures = 0
    for row in records:
        reference = row["reference_cost"]
        if reference is None:
            continue
        count += 1
        cost = row["objective"]
        if cost is None:
            failures += 1
            continue
        relative = (cost - reference) / max(1, abs(reference))
        penalty += 0.5 + math.atan(relative) / math.pi
    return failures + penalty / (count + 1)


def write_json(path, obj):
    path.write_text(json.dumps(obj, indent=2, allow_nan=False) + "\n", encoding="utf-8")


def fixtures_digest(cases):
    import hashlib

    return hashlib.sha256("".join(case.digest() for case in cases).encode()).hexdigest()


def search(lp, args, emit):
    cases = list(fixtures("development"))
    controls = [Arm(name, options=options) for name, options in BASELINE_OPTIONS.items()]
    measured = paired_matrix(
        lp, cases, controls, budget=args.budget,
        emit=lambda row: emit({"phase": "development-baseline", **row}),
    )
    baseline = min(measured, key=lambda name: (score(measured[name]), name))
    memo = {}
    attempts = 0
    proposals = 0

    def evaluate(point):
        nonlocal attempts, proposals
        params = [float(value) for value in point]
        proposal = proposals
        proposals += 1
        if attempts >= args.evaluations:
            emit({
                "kind": "unbudgeted_proposal", "proposal": proposal,
                "params": params, "rejection": "evaluation allowance exhausted",
            })
            return 1e6
        index = attempts
        attempts += 1
        entry = {
            "kind": "trial", "index": index, "proposal": proposal, "params": params,
            "optimizer": args.optimizer,
            "optimizer_seed": TUNER_SEED, "paired_seeds": PAIRED_SEEDS,
        }
        if len(params) != len(BOUNDS) or any(
            not (lower <= value <= upper) for value, (lower, upper) in zip(params, BOUNDS)
        ):
            entry.update(rejection="outside bounds", score=1e6)
            emit(entry)
            return entry["score"]
        conflicts, coverage, neighborhood = params
        source = generated_policy(round(conflicts, 4), round(coverage, 4), round(neighborhood))
        digest = source_digest(source)
        entry["source_hash"] = digest
        if digest in memo:
            cached = memo[digest]
            entry.update(reused=cached["index"], score=cached["score"])
            emit(entry)
            return entry["score"]
        try:
            program = lp.compile_heuristic(source)
        except (ValueError, TypeError, NotImplementedError) as error:
            entry.update(rejection=str(error), score=1e6, source=source)
            memo[digest] = entry
            emit(entry)
            return entry["score"]
        arm = Arm(f"trial-{index}", source, program)
        records = paired_matrix(
            lp, cases, [arm], budget=args.budget,
            emit=lambda row: emit({"phase": "development-tuning", "trial": index, **row}),
        )[arm.name]
        entry.update(
            score=score(records), source=source, program_hash=program.hash, **summary(records),
            vs_baseline=paired_summary(measured[baseline], records),
        )
        memo[digest] = entry
        emit(entry)
        return entry["score"]

    evaluate(INITIAL)
    if args.optimizer == "fcmaes":
        from fcmaes import cmaes
        from numpy.random import Generator, PCG64DXSM
        from scipy.optimize import Bounds

        emit({"kind": "optimizer_source", "module": cmaes.__file__})
        cmaes.minimize(
            lambda batch: [evaluate(point) for point in batch],
            bounds=Bounds(*zip(*BOUNDS)), x0=INITIAL, input_sigma=0.22,
            max_evaluations=args.evaluations - 1, popsize=6, workers=1,
            rg=Generator(PCG64DXSM(TUNER_SEED)), serial_fun=False,
        )
    else:
        # Deterministic exploratory grid for environments without the optional tuner.
        points = [
            (conflicts, coverage, neighborhood)
            for conflicts in (-0.5, 0.0, 0.3, 0.8)
            for coverage in (-2.0, -0.5, 1.5)
            for neighborhood in (3, 5, 8, 12)
        ]
        import random

        random.Random(TUNER_SEED).shuffle(points)
        for point in points[:args.evaluations - 1]:
            evaluate(point)
    finalists = [entry for entry in memo.values() if "program_hash" in entry]
    if not finalists:
        raise RuntimeError("all development policies were rejected")
    winner = min(finalists, key=lambda entry: (entry["score"], entry["source_hash"]))
    record = {
        "kind": "frozen_finalist", "optimizer": args.optimizer, "optimizer_seed": TUNER_SEED,
        "attempts": attempts, "proposals": proposals,
        "unique_policies": len(memo), "budget_seconds": args.budget,
        "fixture_seed": FIXTURE_SEED, "development_digest": fixtures_digest(cases),
        "paired_seeds": PAIRED_SEEDS, "baseline": baseline,
        "baseline_options": BASELINE_OPTIONS[baseline], "baseline_score": score(measured[baseline]),
        "generated_policy_hash": source_digest(generated_policy()), "finalist": winner,
    }
    write_json(args.freeze, record)
    emit(record)
    print(json.dumps(record, allow_nan=False))


def replay(lp, args, emit):
    record = json.loads(args.freeze.read_text(encoding="utf-8"))
    if record.get("kind") != "frozen_finalist":
        raise ValueError("frozen finalist file is required")
    source = record["finalist"]["source"]
    if source_digest(source) != record["finalist"]["source_hash"]:
        raise ValueError("frozen finalist source hash mismatch")
    if record["generated_policy_hash"] != source_digest(generated_policy()):
        raise ValueError("generated control differs from the frozen control")
    if record["fixture_seed"] != FIXTURE_SEED or tuple(record["paired_seeds"]) != PAIRED_SEEDS:
        raise ValueError("fixture or runtime seeds differ from the frozen seeds")
    budget = record["budget_seconds"]
    emitted = []
    arms = [Arm(record["baseline"], options=record["baseline_options"])]
    for name, policy in (("generated", generated_policy()), ("tuned", source)):
        arms.append(Arm(name, policy, lp.compile_heuristic(policy)))
    if arms[-1].program.hash != record["finalist"]["program_hash"]:
        raise ValueError("finalist program hash differs from the frozen compile")
    cases = list(fixtures("holdout"))
    emit({"kind": "holdout_metadata", "digest": fixtures_digest(cases), "frozen": record})
    contents = paired_matrix(lp, cases, arms, budget=budget, emit=emit)
    baseline = contents[record["baseline"]]
    for name, records in contents.items():
        summary_record = {
            "kind": "holdout_summary", "arm": name, **summary(records), "score": score(records),
            "vs_frozen_baseline": paired_summary(baseline, records),
        }
        if name == "tuned":
            summary_record["vs_generated"] = paired_summary(contents["generated"], records)
        emit(summary_record)
        emitted.append(summary_record)
    print(json.dumps(emitted, allow_nan=False))
    if args.policy is not None:
        write_json(args.policy, source)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    sub = parser.add_subparsers(dest="mode", required=True)
    develop = sub.add_parser("search")
    develop.add_argument("--output", type=Path, required=True)
    develop.add_argument("--freeze", type=Path, required=True)
    develop.add_argument("--budget", type=float, default=TIMED_BUDGET)
    develop.add_argument("--evaluations", type=int, default=24)
    develop.add_argument("--optimizer", choices=["fcmaes", "grid"], default="fcmaes")
    holdout = sub.add_parser("holdout")
    holdout.add_argument("--output", type=Path, required=True)
    holdout.add_argument("--freeze", type=Path, required=True)
    holdout.add_argument("--policy", type=Path)
    args = parser.parse_args()
    if args.mode == "search" and args.evaluations < 3:
        parser.error("--evaluations must be at least three")
    import lp_ip_craft as lp

    path_mode = "x" if args.mode == "holdout" else "w"
    with args.output.open(path_mode, encoding="utf-8") as stream:
        def emit(obj):
            print(json.dumps(obj, allow_nan=False), file=stream, flush=True)

        emit(metadata(lp))
        if args.mode == "search":
            search(lp, args, emit)
        else:
            replay(lp, args, emit)


if __name__ == "__main__":
    main()
