"""Summarize P1.2 receipts and gate a frozen confirmatory comparison."""

import argparse
import collections
import json
import math
from pathlib import Path
import random
import statistics

from campaign import pair_key, timely, validate_manifest, validate_receipt


def summarize(rows, candidate, baseline, split, budget, minimum, public_stratum, manifest=None):
    expected = validate_manifest(manifest) if manifest is not None else {}
    if manifest is not None and (split != "confirmation" or budget != manifest["budget"]
                                 or minimum != manifest["minimum"]
                                 or public_stratum != manifest["public_stratum"]
                                 or candidate not in set(manifest["arms"]) - {"H0", "H1"}
                                 or baseline not in {"H0", "H1"}):
        raise ValueError("analysis settings differ from frozen manifest")
    pairs = collections.defaultdict(dict)
    for row in rows:
        if manifest is not None:
            validate_receipt(manifest, row, expected)
        if row["split"] != split or row["budget"] != budget or row["arm"] not in (baseline, candidate):
            continue
        key = (row["family"], *pair_key(row))
        if row["arm"] in pairs[key]:
            raise ValueError(f"multiple receipts for {key}, {row['arm']}; select one frozen run directory")
        pairs[key][row["arm"]] = row

    groups = collections.defaultdict(list)
    outcomes = collections.Counter()
    raw = []
    witnesses = []
    operational = []
    def valid(row):
        if not row or row.get("late") or row.get("failure") or row["objective"] is None:
            return False
        if manifest is None and "cold_limit" not in row:
            return True
        return (timely(row) and row.get("domain_objective") is not None
                and math.isfinite(row["objective"]) and math.isfinite(row["domain_objective"])
                and math.isclose(row["objective"], row["domain_objective"], rel_tol=1e-9, abs_tol=1e-6))

    for key in expected:
        pairs.setdefault((manifest["family"], *key), {})

    for key, pair in sorted(pairs.items()):
        ref, trial = pair.get(baseline), pair.get(candidate)
        record = dict(key=key, baseline=ref and ref["objective"], candidate=trial and trial["objective"])
        if valid(ref) and valid(trial):
            if ref["input_sha256"] != trial["input_sha256"]:
                raise ValueError(f"paired input digests differ: {key}")
            difference = ref["objective"] - trial["objective"]
            gain = 100 * difference / max(1., abs(ref["objective"]))
            groups[key[1]].append(gain)
            outcomes["win" if gain > 1e-7 else "loss" if gain < -1e-7 else "tie"] += 1
            record.update(gain_pct=gain, objective_difference=difference)
        elif not (ref and trial):
            outcomes["missing_row"] += 1
        elif valid(ref):
            outcomes["lost_witness"] += 1
        elif valid(trial):
            outcomes["recovered_witness"] += 1
        else:
            outcomes["neither_valid"] += 1
        if any(item and (item.get("late") or item.get("failure")
                         or ("cold_limit" in item and not timely(item)))
               for item in (ref, trial)):
            outcomes["late_or_failed"] += 1
        witnesses.append(int(bool(valid(trial))) - int(bool(valid(ref))))
        costs = [row["objective"] for row in (trial, ref) if valid(row)]
        reference = min(costs, default=0.)
        # Normalize positive minimization costs by the better checked result.
        # Failed or missing runs get zero. For nonpositive costs, the
        # witness metric still applies and the normalized score is omitted.
        if reference > 0 or not costs:
            ref_score = reference / ref["objective"] if valid(ref) else 0.
            trial_score = reference / trial["objective"] if valid(trial) else 0.
            operational.append(trial_score - ref_score)
            record.update(baseline_score=ref_score, candidate_score=trial_score)
        raw.append(record)

    sample = [gain for group in groups.values() for gain in group]
    mean = statistics.mean(sample) if sample else None
    median = statistics.median(sample) if sample else None
    without_best = (sum(sample) - max(sample)) / (len(sample) - 1) if len(sample) > 1 else None
    by_stratum = {key: dict(count=len(value), mean_pct=statistics.mean(value)) for key, value in groups.items()}
    interval = None
    if sample:
        rng = random.Random(91732)
        draws = sorted(sum(sum(rng.choices(group, k=len(group))) for group in groups.values()) / len(sample)
                       for _ in range(10_000))
        interval = [draws[250], draws[9750]]
    qualified = (manifest is not None and len(groups) == 3
                 and len(sample) == len(expected)
                 and min(map(len, groups.values()), default=0) >= minimum
                 and not outcomes["late_or_failed"]
                 and mean is not None and mean >= .3 and median >= 0
                 and interval[0] > 0 and without_best > 0
                 and by_stratum.get(public_stratum, {}).get("mean_pct", 0) > 0
                 and all(value["mean_pct"] >= -.2 for value in by_stratum.values()))
    return dict(candidate=candidate, baseline=baseline, outcomes=dict(outcomes), by_stratum=by_stratum,
                mean_pct=mean, median_pct=median, interval_95_pct=interval, without_best_pct=without_best,
                candidate_witness_rate_delta=statistics.mean(witnesses) if witnesses else None,
                candidate_operational_score_delta=statistics.mean(operational) if operational else None,
                frozen_confirmation=manifest is not None,
                cold_unmeasured_rows=sum("cold_limit" not in row for pair in pairs.values()
                                         for row in pair.values()),
                objective_gate_passed=qualified, pairs=raw)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--in", dest="folder", type=Path, required=True)
    parser.add_argument("--candidate", required=True)
    parser.add_argument("--baselines", nargs="+", default=["H0", "H1"])
    parser.add_argument("--budget", type=float, required=True)
    parser.add_argument("--split", default="development")
    parser.add_argument("--manifest", type=Path)
    parser.add_argument("--public-stratum", default="public")
    parser.add_argument("--minimum", type=int, choices=(8, 32), default=32,
                        help="pre-registered minimum confirmation sample per stratum")
    args = parser.parse_args()
    rows = [json.loads(file.read_text()) for file in sorted(args.folder.glob("*.json"))
            if args.manifest or not file.name.endswith(".failed.json")]
    if (args.split == "confirmation") != (args.manifest is not None):
        parser.error("confirmation requires a frozen manifest")
    if args.manifest and set(args.baselines) != {"H0", "H1"}:
        parser.error("confirmation requires both H0 and H1")
    manifest = json.loads(args.manifest.read_text()) if args.manifest else None
    if len({row["family"] for row in rows}) > 1:
        parser.error("use one family per analysis")
    print(json.dumps({
        control: summarize(rows, args.candidate, control, args.split, args.budget,
                           args.minimum, args.public_stratum, manifest)
        for control in args.baselines
    }, indent=2, allow_nan=False))


if __name__ == "__main__":
    main()
