"""Audit a two-solver campaign against its frozen input and replay schedules."""
import argparse
from collections import Counter, defaultdict
from hashlib import sha256
import json
from pathlib import Path

from freeze import hashes
from model import build, check, minimum_fuel_start, point_for_choices
from selftest import exact_failure_rows
from summarize import read_runs, summarize


def audit(corpus, runs, group, size, repeat):
    manifest = json.loads((corpus / "manifest.json").read_text())
    expected = {
        case for case, entry in manifest.items()
        if entry["group"] == group and case.startswith(size + "-")
    }
    raw = read_runs(runs)
    by_case = defaultdict(list)
    for result in raw:
        by_case[result["case"]].append(result)
    assert by_case.keys() == expected
    replayed = 0
    watchdog = Counter()
    for case, rows in sorted(by_case.items()):
        entry = manifest[case]
        source = (corpus / f"{case}.json").read_bytes()
        assert sha256(source).hexdigest() == entry["input"], case
        instance = json.loads(source)
        matrix = build(instance, "pruned")
        start = minimum_fuel_start(instance, matrix) if size == "cluster44" else None
        matrix_id, start_id = hashes(matrix, start)
        expected_runs = Counter(
            (arm, k) for arm in ("candidate", "highs") for k in range(1, repeat + 1)
        )
        assert Counter((r["arm"], r["repetition"]) for r in rows) == expected_runs
        for record in rows:
            assert record["sha256"] == entry["input"] and record["matrix"] == matrix_id
            assert record["start"] == start_id and record["seconds_limit"] == 15.
            assert not (record["historical"] or record["thresholds"] or record["integer_days"])
            if record["status"] == "worker_timeout":
                watchdog[record["arm"]] += 1
            if record["result"] is None:
                continue
            point = point_for_choices(instance, matrix, record["result"]["choices"])
            replay = check(instance, matrix, point, float(matrix.c @ point))
            assert replay["valid"] and abs(record["score"] - replay["score_kg"]) <= 1e-5
            assert not exact_failure_rows(matrix, point), (case, record["arm"])
            replayed += 1
        assert matrix_id == entry["matrix"]
        if size == "cluster44":
            assert start_id == entry["start"]
    summary = summarize(raw)[size]
    candidate, reference = (summary["arms"][arm] for arm in ("candidate", "highs"))
    paired = summary["candidate_vs_highs"]
    gates = {
        "optimal_coverage": candidate["optimal_repetitions"] >= reference["optimal_repetitions"],
        "case_coverage": candidate["majority_optimal"] >= reference["majority_optimal"],
        "penalized_mean": candidate["penalized_time"] <= reference["penalized_time"],
        "timing_sample": paired["joint_cases"] >= 10,
        "median_ratio": paired.get("median_ratio", float("inf")) <= 1.,
        "p90_ratio": paired.get("p90_ratio", float("inf")) <= 1.5,
    }
    return dict(summary=summary, observations=len(raw), exact_replays=replayed,
                worker_timeouts=dict(watchdog), gates=gates)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("corpus", type=Path)
    parser.add_argument("runs", type=Path)
    parser.add_argument("--group", default="blind")
    parser.add_argument("--size", default="cluster44")
    parser.add_argument("--repeat", type=int, default=5)
    args = parser.parse_args()
    print(json.dumps(audit(args.corpus, args.runs, args.group, args.size, args.repeat),
                     indent=2, allow_nan=False))
