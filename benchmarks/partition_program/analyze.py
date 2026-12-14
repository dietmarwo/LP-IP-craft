"""Audit archived exact-cover runs: compact archives, reselect winners and pair arms.

Pure Python; it needs neither the solver nor the optional tuners.

    python analyze.py compact RAW.jsonl OUT.jsonl.gz
    python analyze.py reselect archive/tuning-2026-12-14.jsonl.gz --expect construct-64
    python analyze.py paired archive/holdout-2026-12-14.jsonl.gz --baseline construct-64 --arm tuned

`compact` keeps the fields that the audit needs, including selected IDs and
trace objectives, and records the SHA-256 of the raw file. `reselect` checks
every archived cover again against the regenerated fixtures and applies the
selection rule in `selection.py` with the direct controls as candidates.
`paired` compares two arms on common covers and splits the result by whether
every row of the matrix has a singleton column.
"""

from __future__ import annotations

import argparse
import gzip
import hashlib
import json
import statistics
import sys
from collections import defaultdict
from pathlib import Path

from fixtures import check_cover, crew_transfer, fixtures
from selection import BASELINE_OPTIONS, Candidate, select

ROW_FIELDS = (
    "kind", "phase", "trial", "arm", "case", "family", "fold", "case_hash", "seed",
    "repetition", "budget_seconds", "wall_seconds", "objective", "reference",
    "reference_cost", "status", "stop_reason", "selected_ids", "policy_hash", "start_cost",
    "checker", "error", "hard_timeout",
)
DIAGNOSTIC_FIELDS = ("work", "truncated_repairs", "accepted_improvements", "repair_calls")
TRIAL_FIELDS = (
    "kind", "index", "proposal", "params", "source", "source_hash", "program_hash",
    "score", "rejection", "reused",
)


def read_jsonl(path):
    path = Path(path)
    opener = gzip.open if path.suffix == ".gz" else open
    with opener(path, "rt", encoding="utf-8") as stream:
        return [json.loads(line) for line in stream if line.strip()]


def compact_row(row):
    kind = row.get("kind")
    if kind == "partition":
        out = {key: row[key] for key in ROW_FIELDS if key in row}
        out["trace"] = [event["objective"] for event in row.get("trace", [])]
        out.update({key: row["diagnostics"][key] for key in DIAGNOSTIC_FIELDS if key in row.get("diagnostics", {})})
        return out
    if kind == "trial":
        return {key: row[key] for key in TRIAL_FIELDS if key in row}
    if kind in ("metadata", "frozen_finalist", "holdout_metadata", "optimizer_source"):
        return row
    return None


def compact(source, target):
    digest = hashlib.sha256(Path(source).read_bytes()).hexdigest()
    rows = [compact_row(row) for row in read_jsonl(source)]
    header = {"kind": "archive_source", "file": Path(source).name, "sha256": digest}
    payload = "".join(
        json.dumps(row, separators=(",", ":"), allow_nan=False) + "\n"
        for row in [header, *rows] if row is not None
    )
    # A fixed mtime keeps the archive byte-for-byte reproducible.
    with open(target, "wb") as raw, gzip.GzipFile(fileobj=raw, mode="wb", mtime=0) as stream:
        stream.write(payload.encode())
    return header


def known_cases():
    return {case.name: case for case in (*fixtures(), *crew_transfer())}


def recheck(rows, cases):
    """Mark each row valid or invalid against the regenerated original matrix."""
    checked = []
    for row in rows:
        row = dict(row)
        ids = row.get("selected_ids")
        if ids is None:
            row["checker"] = "invalid" if row["objective"] is not None else "none"
        else:
            try:
                cost = check_cover(cases[row["case"]], ids)
            except (KeyError, ValueError) as error:
                row["checker"] = "invalid"
                row["checker_error"] = str(error)
            else:
                row["checker"] = "valid" if cost == row["objective"] else "invalid"
        checked.append(row)
    return checked


def tuning_candidates(rows, cases):
    """Rebuild the direct controls and every JSON trial of a tuning log."""
    by_arm = defaultdict(list)
    for row in rows:
        if row.get("kind") != "partition":
            continue
        if row.get("phase") == "development-baseline":
            by_arm[("direct", row["arm"])].append(row)
        elif row.get("phase") == "development-tuning":
            by_arm[("policy", row["trial"])].append(row)
    candidates = []
    for (kind, name), records in sorted(by_arm.items(), key=lambda item: str(item[0])):
        if kind == "direct":
            candidates.append(Candidate(
                name, "direct", tuple(recheck(records, cases)), options=BASELINE_OPTIONS.get(name, {}),
            ))
    for trial in rows:
        if trial.get("kind") != "trial" or "reused" in trial:
            continue
        name = f"trial-{trial['index']}"
        records = by_arm.get(("policy", trial["index"]), [])
        candidates.append(Candidate(
            name, "policy", tuple(recheck(records, cases)), source=trial.get("source"),
            source_hash=trial.get("source_hash"), program_hash=trial.get("program_hash"),
            rejection=trial.get("rejection"),
            params=None if trial.get("params") is None else tuple(trial["params"]),
        ))
    return candidates


def reselect(rows):
    cases = known_cases()
    development = [case for case in cases.values() if case.fold == "development"]
    metadata = next((row for row in rows if row.get("kind") == "metadata"), {})
    seeds = tuple(metadata.get("seed_values", (7, 41, 109)))
    pairs = [(case.name, seed) for case in development for seed in seeds]
    return select(
        tuning_candidates(rows, cases), pairs=pairs,
        case_hashes={case.name: case.digest() for case in development},
    )


def full_singleton(case):
    return {support[0] for support in case.columns if len(support) == 1} == set(range(case.rows))


def paired(rows, baseline, arm, *, cases=None):
    """Paired relative cost changes of `arm` against `baseline`, split by singleton support."""
    cases = known_cases() if cases is None else cases
    by_key = {}
    for row in rows:
        if row.get("kind") == "partition":
            key = (row["arm"], row["case"], row["seed"], row.get("repetition", 0))
            if key in by_key:
                raise ValueError(f"duplicate archived pair {key}")
            by_key[key] = row
    groups = {"every_row_singleton": [], "some_rows_lack_one": [], "all": []}
    missing = {"baseline_only": 0, "arm_only": 0, "neither": 0}
    for (name, case, seed, repetition), row in sorted(by_key.items()):
        if name != arm:
            continue
        other = by_key.get((baseline, case, seed, repetition))
        if other is None:
            raise ValueError(f"{baseline} lacks the pair {case}/{seed}")
        before, after = other["objective"], row["objective"]
        if before is None or after is None:
            label = "neither" if before is None and after is None else (
                "baseline_only" if after is None else "arm_only"
            )
            missing[label] += 1
            continue
        for label, checked in ((baseline, other), (arm, row)):
            if check_cover(cases[case], checked["selected_ids"]) != checked["objective"]:
                raise ValueError(f"{label} objective on {case}/{seed} fails the check")
        change = (after - before) / max(1, abs(before))
        truncations = row.get("truncated_repairs", row.get("diagnostics", {}).get("truncated_repairs", 0))
        group = "every_row_singleton" if full_singleton(cases[case]) else "some_rows_lack_one"
        for name_ in (group, "all"):
            groups[name_].append((change, truncations))
    report = {"baseline": baseline, "arm": arm, "missing_covers": missing}
    for name, items in groups.items():
        changes = [change for change, _ in items]
        report[name] = {
            "runs": len(items),
            "better": sum(change < 0 for change in changes),
            "equal": sum(change == 0 for change in changes),
            "worse": sum(change > 0 for change in changes),
            "median_change": statistics.median(changes) if changes else None,
            "mean_change": statistics.mean(changes) if changes else None,
            "worst_increase": max(changes, default=None),
            "truncated_repairs": sum(count for _, count in items),
        }
    return report


def format_paired(report):
    lines = [
        f"{report['arm']} versus {report['baseline']} (positive = higher cost)",
        "| Subset | Runs | Better / equal / worse | Median | Mean | Worst increase | Truncated repairs |",
        "|---|---:|---:|---:|---:|---:|---:|",
    ]
    for name in ("every_row_singleton", "some_rows_lack_one", "all"):
        row = report[name]
        if not row["runs"]:
            continue
        lines.append(
            f"| {name} | {row['runs']} | {row['better']} / {row['equal']} / {row['worse']} "
            f"| {100 * row['median_change']:+.2f}% | {100 * row['mean_change']:+.2f}% "
            f"| {100 * row['worst_increase']:+.2f}% | {row['truncated_repairs']} |"
        )
    return "\n".join(lines)


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    sub = parser.add_subparsers(dest="mode", required=True)
    shrink = sub.add_parser("compact")
    shrink.add_argument("source", type=Path)
    shrink.add_argument("target", type=Path)
    again = sub.add_parser("reselect")
    again.add_argument("archive", type=Path)
    again.add_argument("--expect", help="exit 1 unless this candidate is selected")
    pair = sub.add_parser("paired")
    pair.add_argument("archive", type=Path)
    pair.add_argument("--baseline", required=True)
    pair.add_argument("--arm", required=True)
    pair.add_argument("--json", action="store_true")
    args = parser.parse_args()
    if args.mode == "compact":
        if args.target.exists():
            parser.error(f"{args.target} exists")
        print(json.dumps(compact(args.source, args.target)))
    elif args.mode == "reselect":
        decision = reselect(read_jsonl(args.archive))
        print(json.dumps({key: decision[key] for key in ("rule", "selected", "best_direct", "best_json")}, indent=1))
        print(json.dumps({"ranking": decision["ranking"][:6], "disqualified": decision["disqualified"]}, indent=1))
        if args.expect is not None and decision["selected"]["name"] != args.expect:
            sys.exit(f"selected {decision['selected']['name']}, expected {args.expect}")
    else:
        report = paired(read_jsonl(args.archive), args.baseline, args.arm)
        print(json.dumps(report, indent=1) if args.json else format_paired(report))


if __name__ == "__main__":
    main()
