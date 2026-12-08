"""Run the pinned native and HiGHS fixture adapters within one wall deadline."""

import argparse
import json
import math
from pathlib import Path
import subprocess
import sys
import tempfile
import time

import replay


def archive_negative_control(reference, changed):
    deltas = replay.compare(reference, changed)
    if (not deltas or any(d["case"] != "accepted-start" or d["sequence"] != 0 for d in deltas)
            or not {"model_sha256", "offset", "objective"}.issubset(d["field"] for d in deltas)):
        raise ValueError(f"executed offset mutation did not fail at accepted-start: {deltas}")
    old = reference["accepted-start"][0]
    new = changed["accepted-start"][0]
    for field in ("offset", "objective"):
        if replay.number(new[field]) - replay.number(old[field]) != 1.0:
            raise ValueError(f"executed offset mutation did not increase {field} by 1")
    return deltas


def verify_original_checks(traces):
    evidence = {}
    for case, feasible, columns, rows in (("accepted-start", True, 0.0, 0.0),
                                          ("rejected-start", False, 1.0, 9.0)):
        native = traces["native"][case][0]
        highs = traces["highs"][case][0]
        evaluation = native["original_evaluation"]
        if evaluation["feasible"] is not feasible or highs["original_feasible"] is not feasible:
            raise ValueError(f"{case}: failed comparison of original-coordinate feasibility")
        for native_key, highs_key, expected in (
            ("column_violation", "max_bound_violation", columns),
            ("row_violation", "max_row_violation", rows),
            ("integrality_violation", "max_integrality_violation", 0.0),
        ):
            if (replay.number(evaluation[native_key]) != expected
                    or replay.number(highs[highs_key]) != expected):
                raise ValueError(f"{case}: failed comparison of {native_key}")
        if feasible:
            if native["certified_point"] != native["candidate"]:
                raise ValueError(f"{case}: expected an exact native witness at the supplied point")
            for label, record in (("native", native), ("highs", highs)):
                if record["new_search_limit"] != record["cutoff"]:
                    raise ValueError(f"{label}:{case}: cutoff differs from published search limit")
        evidence[case] = dict(feasible=feasible, max_bound_violation=columns,
                              max_row_violation=rows, max_integrality_violation=0.0,
                              native_search_limit=native["new_search_limit"],
                              highs_search_limit=highs["new_search_limit"])
    return evidence


def write_report(path, result):
    report = json.dumps(result, indent=2) + "\n"
    with tempfile.NamedTemporaryFile(mode="w", dir=path.parent, delete=False) as handle:
        temporary = Path(handle.name)
        handle.write(report)
    temporary.replace(path)
    return report


def file_evidence(path, relative_to=None):
    label = path.relative_to(relative_to) if relative_to else path
    return dict(path=str(label), sha256=replay.digest(path))


def verify_prune(traces, history, directory):
    archived = traces["native"]["historical-prune"][0]
    live = archived["live_event"]
    raw_path = directory / "native-raw" / "historical-prune.raw.jsonl"
    raw_events = (json.loads(line) for line in raw_path.read_text().splitlines())
    selected = [event for event in raw_events
                if event.get("kind") == "prune" and event.get("node") == history["node"]
                and event.get("path") == history["path"]]
    if len(selected) != 1 or any(live.get(key) != value for key, value in selected[0].items()):
        raise ValueError("normalized historical prune does not match a unique raw event")
    for field in ("decision", "bound", "cutoff", "node_domain"):
        if live[field] != archived[field]:
            raise ValueError(f"live historical prune differs from frozen decision in {field}")
    if live["node"] != history["node"] or live["depth"] != history["depth"]:
        raise ValueError("live historical prune differs from frozen decision in node or depth")
    frozen_path = replay.HERE / "reference" / "fixtures" / "A-historical-nine-row.json"
    frozen = json.loads(frozen_path.read_text())
    for field in ("model", "node_domain", "bound", "cutoff", "ancestry"):
        if live[field] != frozen[field]:
            raise ValueError(f"frozen nine-row witness differs from live capture in {field}")
    native_lp = archived["frozen_active_relaxation"]
    reference = traces["highs"]["historical-prune"][0]
    full_lp, original_lp = reference["full_relaxation_lp"], reference["original_rows_lp"]
    objective = replay.bits(float(history["proof_box_z"]))
    if native_lp["status"] != "optimal" or native_lp["objective"] != objective:
        raise ValueError("native nine-row LP disagrees with archived exact regional result")
    for tag, relaxation in (("nine-row", full_lp), ("original-row", original_lp)):
        if (relaxation["status"] != "Optimal" or relaxation["bound"] != objective
                or relaxation["exact_dual_bound_supports_prune"] is not True):
            raise ValueError(f"HiGHS {tag} LP disagrees with archived exact regional result")
    return dict(live_archive_match=True,
                original_rows_lp_objective=original_lp["bound"],
                nine_row_lp_objective=full_lp["bound"],
                nine_row_exact_dual_lower=full_lp["exact_dual_lower_bound"],
                archived_nine_row_fixture=file_evidence(frozen_path, replay.HERE),
                live_nine_row_snapshot=file_evidence(raw_path, directory),
                active_model_sha256=replay.json_digest(live["model"], sorted_keys=True))


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--native-python", default=sys.executable,
                        help="Python interpreter with the capture-enabled native wheel installed")
    parser.add_argument("--native-cutoff", type=Path, required=True)
    parser.add_argument("--highs-probe", type=Path, required=True)
    parser.add_argument("--out", type=Path, required=True,
                        help="directory for traces and machine-readable results")
    parser.add_argument("--wall-seconds", type=float, default=60.0)
    args = parser.parse_args()
    report_path = args.out / "result.json"
    try:
        args.out.mkdir(parents=True, exist_ok=True)
        report_path.unlink(missing_ok=True)
        if not math.isfinite(args.wall_seconds) or args.wall_seconds <= 0:
            raise ValueError("wall limit must be positive and finite")
        base = replay.HERE
        native = [args.native_python, str(base / "native" / "replay.py"), "--cutoff-replay",
                  str(args.native_cutoff.resolve()), "--capture-dir",
                  str((args.out / "native-raw").resolve())]
        reference = [sys.executable, str(base / "reference" / "capture.py"),
                     "--probe", str(args.highs_probe.resolve())]
        deadline = time.monotonic() + args.wall_seconds
        processes, traces = {}, {}
        for label, command in (("native", native), ("highs", reference),
                               ("highs-offset-mutation", reference + ["--mutate-offset"])):
            path = args.out / f"{label}.jsonl"
            processes[label] = replay.producer(json.dumps(command), path, deadline)
            traces[label] = replay.read_trace(path)

        for label in ("native", "highs"):
            replay.verify_fixture(traces[label], label)
        differences = replay.compare(traces["native"], traces["highs"])
        expected = json.loads((base / "stage0-expected.json").read_text())
        unexpected, missing = replay.reconcile(differences, expected)
        good = not unexpected and not missing
        history = replay.audit_history()
        native_summary_path = args.out / "native-raw" / "solve-summary.json"
        native_summary = json.loads(native_summary_path.read_text())
        extension = native_summary["native_extension"]
        if extension["sha256"] != replay.digest(Path(extension["path"])):
            raise ValueError("native extension fingerprint changed during the replay")
        result = dict(schema=replay.SCHEMA, matched_expectations=good,
                      wall_seconds=args.wall_seconds, processes=processes,
                      executable_sha256=dict(native_cutoff=replay.digest(args.native_cutoff),
                                             highs_probe=replay.digest(args.highs_probe)),
                      native_extension=extension,
                      native_solve_summary=file_evidence(native_summary_path, args.out),
                      differences=differences, unexpected_differences=unexpected,
                      missing_expected_differences=missing,
                      first_unexpected_difference=unexpected[0] if unexpected else None,
                      history=history, prune_validation=verify_prune(traces, history, args.out),
                      original_candidate_checks=verify_original_checks(traces),
                      executed_offset_mutation=archive_negative_control(
                          traces["highs"], traces["highs-offset-mutation"]),
                      recorded_event_mutations=replay.mutation_checks(traces["native"]))
        print(write_report(report_path, result), end="")
        return 0 if good else 1
    except (KeyError, OSError, ValueError, subprocess.SubprocessError) as exc:
        print(f"stage0: {exc}", file=sys.stderr)
        if args.out.is_dir():
            try:
                write_report(report_path, dict(schema=replay.SCHEMA, matched_expectations=False,
                                               error=str(exc)))
            except OSError as report_error:
                print(f"stage0: could not write failure report: {report_error}", file=sys.stderr)
        return 2


if __name__ == "__main__":
    sys.exit(main())
