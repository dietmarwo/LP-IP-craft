"""Winner selection for exact-cover tuning and the archived 14 December runs.

Pure Python: the benchmark selection module and the fixture generator only.
"""

import sys
from pathlib import Path

import pytest

BENCHMARK = Path(__file__).resolve().parents[1] / "benchmarks" / "partition_program"
sys.path.insert(0, str(BENCHMARK))

import analyze  # noqa: E402
from selection import Candidate, select, source_digest  # noqa: E402

ARCHIVE = BENCHMARK / "archive"
PAIRS = [(f"case-{index}", seed) for index in range(3) for seed in (7, 41)]
SOURCE = {"schema": "lp-ip-craft/heuristic/1", "target": "exact_cover", "requires": [], "steps": []}


def rows(costs, *, reference=100, wall=0.01, budget=0.025, **extra):
    out = []
    for (case, seed), cost in zip(PAIRS, costs):
        out.append({
            "case": case, "seed": seed, "objective": cost, "reference_cost": reference,
            "wall_seconds": wall, "budget_seconds": budget,
            "trace": [] if cost is None else [cost], **extra,
        })
    return tuple(out)


def direct(name, costs, **extra):
    return Candidate(name, "direct", rows(costs, **extra), options={})


def policy(name, costs, *, source=SOURCE, **extra):
    return Candidate(
        name, "policy", rows(costs, **extra), source=source,
        source_hash=source_digest(source), program_hash="p-" + name,
    )


def test_direct_control_wins_when_no_policy_is_better():
    decision = select(
        [direct("construct-64", [100] * 6), policy("trial-0", [101] * 6)], pairs=PAIRS,
    )
    assert decision["selected"]["name"] == "construct-64"
    assert decision["selected"]["kind"] == "direct"
    assert "source" not in decision["selected"]
    assert decision["best_json"]["name"] == "trial-0"


def test_json_policy_wins_only_with_a_lower_score():
    decision = select(
        [direct("construct-64", [100] * 6), policy("trial-0", [100] * 5 + [99])], pairs=PAIRS,
    )
    assert decision["selected"]["name"] == "trial-0"
    assert decision["selected"]["source_hash"] == source_digest(SOURCE)


def test_exact_tie_prefers_the_direct_control():
    decision = select(
        [policy("trial-0", [100] * 6, wall=0.001), direct("construct-64", [100] * 6, wall=0.02)],
        pairs=PAIRS,
    )
    assert decision["selected"]["name"] == "construct-64"
    assert decision["best_json"]["name"] == "trial-0"


def test_a_missing_cover_outweighs_any_cost_gain():
    decision = select(
        [direct("construct-64", [100] * 6), policy("trial-0", [50] * 5 + [None])], pairs=PAIRS,
    )
    assert decision["selected"]["name"] == "construct-64"


def test_failed_compilation_is_disqualified_not_fatal():
    rejected = Candidate("trial-1", "policy", source=SOURCE, source_hash=source_digest(SOURCE),
                         rejection="$.steps: expected nonempty operation array")
    decision = select([direct("construct-64", [100] * 6), rejected], pairs=PAIRS)
    assert decision["selected"]["name"] == "construct-64"
    assert decision["best_json"] is None
    assert decision["disqualified"][0]["name"] == "trial-1"


def test_hard_timeout_disqualifies_a_cheaper_policy():
    decision = select(
        [direct("construct-64", [100] * 6), policy("trial-0", [90] * 6, wall=0.040)], pairs=PAIRS,
    )
    assert decision["selected"]["name"] == "construct-64"
    assert "hard timeout" in decision["disqualified"][0]["problems"][0]


def test_cheaper_invalid_cover_is_disqualified():
    candidate = policy("trial-0", [10] * 6, checker="invalid")
    decision = select([direct("construct-64", [100] * 6), candidate], pairs=PAIRS)
    assert decision["selected"]["name"] == "construct-64"
    assert "independent check" in decision["disqualified"][0]["problems"][0]


@pytest.mark.parametrize("mutate, problem", [
    (lambda records: records + records[:1], "duplicate pairs"),
    (lambda records: records[1:], "incomplete result set"),
    (lambda records: tuple({**row, "trace": [row["objective"] - 1]} for row in records),
     "trace ends at a different objective"),
    (lambda records: tuple({**row, "trace": [row["objective"], row["objective"] + 5]} for row in records),
     "trace objectives do not decrease"),
    (lambda records: tuple({**row, "start_cost": row["objective"] - 1} for row in records),
     "lost the checked start"),
    (lambda records: tuple({**row, "error": "boom"} for row in records), "unhandled error"),
])
def test_untrustworthy_records_are_rejected(mutate, problem):
    base = policy("trial-0", [90] * 6)
    bad = Candidate("trial-0", "policy", mutate(base.records), source=SOURCE,
                    source_hash=source_digest(SOURCE), program_hash="p")
    decision = select([direct("construct-64", [100] * 6), bad], pairs=PAIRS)
    assert decision["selected"]["name"] == "construct-64"
    assert any(problem in text for text in decision["disqualified"][0]["problems"])


def test_changed_fixture_and_source_hashes_are_rejected():
    hashes = {case: "h" for case, _ in PAIRS}
    changed = policy("trial-0", [90] * 6, case_hash="other")
    tampered = Candidate("trial-1", "policy", rows([90] * 6, case_hash="h"), source=SOURCE,
                         source_hash="0" * 64, program_hash="p")
    decision = select(
        [direct("construct-64", [100] * 6, case_hash="h"), changed, tampered],
        pairs=PAIRS, case_hashes=hashes,
    )
    assert decision["selected"]["name"] == "construct-64"
    problems = {entry["name"]: entry["problems"] for entry in decision["disqualified"]}
    assert "fixture hash changed" in problems["trial-0"][0]
    assert problems["trial-1"] == ["policy source hash mismatch"]


def test_selection_needs_an_eligible_direct_control():
    with pytest.raises(RuntimeError):
        select([policy("trial-0", [90] * 6)], pairs=PAIRS)


def test_archived_development_scores_select_direct_construction():
    decision = analyze.reselect(analyze.read_jsonl(ARCHIVE / "tuning-2026-12-14.jsonl.gz"))
    assert decision["selected"]["name"] == "construct-64"
    assert decision["selected"]["score"] == pytest.approx(0.450415, abs=5e-7)
    assert decision["best_json"]["name"] == "trial-19"
    assert decision["best_json"]["score"] == pytest.approx(0.455925, abs=5e-7)
    assert decision["best_json"]["source_hash"] == (
        "df4822ff762d110de2998d48ea0d1f4be8297ce2bb9bba8813e89271e5ad67f2"
    )
    assert len(decision["ranking"]) + len(decision["disqualified"]) == 28


def test_archived_holdout_reproduces_the_singleton_breakdown():
    report = analyze.paired(
        analyze.read_jsonl(ARCHIVE / "holdout-2026-12-14.jsonl.gz"), "construct-64", "tuned",
    )
    expected = {
        "every_row_singleton": (36, 0, 9, 27, 0.0879, 0.0783, 0.2085, 73),
        "some_rows_lack_one": (45, 2, 28, 15, 0.0, 0.0139, 0.1197, 0),
        "all": (81, 2, 37, 42, 0.0073, 0.0425, 0.2085, 73),
    }
    for name, (runs, better, equal, worse, median, mean, worst, truncated) in expected.items():
        row = report[name]
        assert (row["runs"], row["better"], row["equal"], row["worse"]) == (runs, better, equal, worse)
        assert row["median_change"] == pytest.approx(median, abs=5e-5)
        assert row["mean_change"] == pytest.approx(mean, abs=5e-5)
        assert row["worst_increase"] == pytest.approx(worst, abs=5e-5)
        assert row["truncated_repairs"] == truncated
    assert report["missing_covers"] == {"baseline_only": 0, "arm_only": 0, "neither": 9}


def test_manifest_regenerates_and_splits_are_disjoint():
    import json

    import manifest

    path = BENCHMARK / "manifest-2026-12-14.json"
    data = json.loads(path.read_text())
    report = manifest.audit(data)
    assert report["entries"] == report["unique_structures"] == 180
    assert report["seed_ranges_disjoint"]
    assert report["overlap_with_original_fixtures"] == 0
    for key, cell in report["balance"].items():
        assert cell["singletons"] * 2 == cell["count"], key
    assert len(manifest.load(path, split="validation")) == 36


def test_archived_sealed_test_reproduces_the_qualification():
    import phase3

    rows = analyze.read_jsonl(ARCHIVE / "test-2026-12-14.jsonl.gz")
    template_rows = [row for row in rows if row.get("kind") == "template"]
    cases = {case.name: case for case in __import__("manifest").load(
        BENCHMARK / "manifest-2026-12-14.json", split="test")}
    for row in template_rows:
        assert analyze.check_cover(cases[row["case"]], row["selected_ids"]) == row["objective"]
    report = phase3.report(ARCHIVE / "test-2026-12-14.jsonl.gz", "c64+direct")
    assert report["invalid"] == 0 and report["lost_start"] == 0
    primary = next(
        entry for entry in report["groups"]
        if entry["arm"] == "c64+adaptive" and entry["budget"] == 0.1 and not entry["supplied_start"]
    )
    assert primary["family_mean_pct"] == pytest.approx(-0.251, abs=5e-4)
    assert primary["bootstrap_95_pct"][1] < 0
    assert primary["late_over_1ms"] == 0
