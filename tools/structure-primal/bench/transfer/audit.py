#!/usr/bin/env python3
"""Recheck transfer inputs, score worker publications offline, and verify trial summaries."""

import argparse
import csv
import json
from pathlib import Path

from campaign import PATH_FIELDS, check_hashes, planned_trials
from evaluation import (
    CSV_FIELDS, SCHEMA, Model, check_prior, decode, observe, require, score, write_trials,
)


def audit_trial(output, spec, case, model):
    directory = output / "trials" / spec["trial_id"]
    record = decode((directory / "record.json").read_bytes())
    require(all(record.get(key) == value for key, value in spec.items()), "record differs from fixed schedule")
    require(set(record["files_sha256"]) == {"parent.jsonl", "worker.jsonl", "stderr.txt"}, "unexpected trace file set")
    check_hashes(directory, record["files_sha256"])
    clock, cutoff, end = [record[k] for k in ("clock_ns", "cutoff_ns", "end_ns")]
    require(0 < clock <= end and cutoff == clock + spec["budget_ms"] * 1_000_000, "invalid dispatch clock")
    killed = record["hard_cutoff_ns"]
    require(killed is None or cutoff <= killed <= end, "hard cutoff outside recorded deadline interval")
    prior_file = output / case[spec["prior_key"]] if spec["prior_key"] else None
    parent = [decode(line) for line in (directory / "parent.jsonl").read_bytes().splitlines()]
    prior = None
    if prior_file is not None:
        prior = parent.pop(0)
        require(clock <= prior["finished_ns"] <= end, "prior check outside dispatch clock")
        require(prior == check_prior(model, prior_file, clock, cutoff, prior["finished_ns"]),
                "prior observation differs under offline check")
    worker = (directory / "worker.jsonl").read_bytes().split(b"\n")
    tail = worker.pop()
    require(len(tail) == record["worker_tail_bytes"], "worker tail changed")
    require(len(worker) == len(parent), "bookkeeping lost a complete event")
    previous_observed = prior["finished_ns"] if prior else clock
    previous_finished = previous_observed
    events = []
    candidates = {}
    for number, (raw, stored) in enumerate(zip(worker, parent, strict=True), 1):
        observed, finished = stored["observed_ns"], stored.get("finished_ns")
        require(previous_observed <= observed <= end, "receipt clock moved backwards or fell outside dispatch")
        if finished is not None:
            require(max(previous_finished, observed) <= finished <= end, "invalid check completion clock")
            previous_finished = finished
        recreated, event = observe(model, spec, raw, number, observed, clock, cutoff, prior, finished)
        require(stored == recreated, f"observation {number} differs under offline check")
        if event is not None:
            events.append(event)
            if stored.get("state") in ("checked", "late_receipt", "check_deadline"):
                candidate = stored["candidate_id"]
                vector = stored["vector_sha256"]
                require(candidate not in candidates or candidates[candidate] == vector,
                        f"candidate ID {candidate} changed vectors")
                candidates[candidate] = vector
        previous_observed = observed
    require(sum(entry["event"] == "protocol_error" for entry in parent) == record["protocol_errors"],
            "protocol error totals differ")
    require(sum(event["event"] == "final" for event in events) <= 1, "worker emitted multiple final statuses")
    summary = score(record, case, model, prior, parent, events)
    require(summary == record["summary"], "trial summary differs under offline scoring")
    return summary


def audit_csv(path, expected):
    with path.open(newline="") as stream:
        reader = csv.DictReader(stream)
        require(reader.fieldnames == list(CSV_FIELDS), "trial CSV columns differ")
        actual = list(reader)
    wanted = [{key: "" if row[key] is None else str(row[key]) for key in CSV_FIELDS} for row in expected]
    require(actual == wanted, "trial CSV differs from audited rows")


def audit_run(output, allow_incomplete, rebuild_summary):
    config = decode((output / "manifest.json").read_bytes())
    require(config.get("schema") == SCHEMA, "unknown run manifest schema")
    check_hashes(output, config["files_sha256"])
    cases = config["cases"]
    for case in cases.values():
        check_hashes(output, {case[key]: case[digest] for key, digest in PATH_FIELDS.items() if case.get(key)})
    identity = config["identity"]
    schedule = identity["schedule"]
    unavailable = {f"{spec['backend']}:{spec['arm']}": spec["unavailable_reason"]
                   for spec in schedule if "unavailable_reason" in spec}
    require(schedule == planned_trials(identity["cohort"], cases, identity["options"], identity["case_profiles"],
                                        unavailable, identity["cpus"], identity["order_seed"]),
            "stored schedule differs from frozen randomized order")
    skipped = [spec for spec in schedule if "unavailable_reason" in spec]
    active = [spec for spec in schedule if "unavailable_reason" not in spec]
    with (output / "unavailable.csv").open(newline="") as stream:
        unavailable_csv = csv.DictReader(stream)
        expected = [{name: str(spec[name]) for name in unavailable_csv.fieldnames} for spec in skipped]
        require(list(unavailable_csv) == expected, "unavailable CSV differs from declared comparisons")
    missing = []
    rows = []
    current_case = None
    known = {spec["trial_id"] for spec in active}
    for directory in (output / "trials").iterdir():
        if not directory.name.startswith("."):
            require(directory.name in known, f"unscheduled trial directory {directory.name}")
    for spec in active:
        if not (output / "trials" / spec["trial_id"] / "record.json").exists():
            missing.append(spec["trial_id"])
            continue
        if current_case != spec["case_id"]:
            current_case = spec["case_id"]
            model = Model(output, cases[current_case])
        try:
            rows.append(audit_trial(output, spec, cases[current_case], model))
        except (ValueError, KeyError, OSError, TypeError, IndexError) as error:
            raise ValueError(f"{spec['trial_id']}: {error}") from error
    require(allow_incomplete or not missing, f"run is incomplete: {len(missing)} of {len(active)} accepted schedules missing")
    if rebuild_summary:
        write_trials(output, active)
    audit_csv(output / "trials.csv", rows)
    return {"audited": len(rows), "missing": len(missing), "predeclared_unavailable": len(skipped),
            "runtime_unavailable": sum(not row["eligible"] for row in rows),
            "eligible": sum(row["eligible"] for row in rows), "dispatch_hits": sum(row["dispatch_hit"] for row in rows),
            "timeouts": sum(row["timed_out"] for row in rows),
            "invalid_publications": sum(row["invalid_publications"] for row in rows),
            "protocol_errors": sum(row["protocol_errors"] for row in rows),
            "lost_priors": sum(row["prior_verified"] and not row["prior_retained"] for row in rows),
            "failed_workers": sum(row["status"] in ("launch_error", "worker_error", "missing_final") for row in rows)}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--run", required=True, type=Path)
    parser.add_argument("--allow-incomplete", action="store_true")
    parser.add_argument("--rebuild-summary", action="store_true", help="regenerate trials.csv from audited complete records")
    args = parser.parse_args()
    try:
        report = audit_run(args.run.resolve(), args.allow_incomplete, args.rebuild_summary)
    except (ValueError, KeyError, OSError, TypeError, IndexError) as error:
        parser.error(str(error))
    print(json.dumps(report, indent=2))
    if any(report[key] for key in ("invalid_publications", "protocol_errors", "lost_priors")):
        raise SystemExit(1)


if __name__ == "__main__":
    main()
