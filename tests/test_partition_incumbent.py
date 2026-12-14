"""A checked start survives every failure of a later repair stage."""

import json
import sys
from pathlib import Path

import pytest

BENCHMARK = Path(__file__).resolve().parents[1] / "benchmarks" / "partition_program"
sys.path.insert(0, str(BENCHMARK))

lp = pytest.importorskip("lp_ip_craft")

from fixtures import check_cover, fixtures  # noqa: E402
from incumbent import REPAIR_CONTROL, Guard, Stage, run_pipeline, typed_repair  # noqa: E402
from selection import source_digest  # noqa: E402

CASE = next(case for case in fixtures("development") if case.name == "overlapping-development-06")
START = CASE.planted
START_COST = check_cover(CASE, START)
GUARD = Guard(reserve_seconds=0.0005, min_stage_seconds=0.0001)
LOOP = {"needs_start": True, "cycles": 4}


def survive(stages, *, budget=1.0, cancel=None, work=20_000_000, guard=GUARD):
    outcome = run_pipeline(
        lp, CASE, stages, 7, budget=budget, guard=guard, start=START, cancel=cancel, work=work,
    )
    assert outcome["checker"] == "valid"
    assert outcome["objective"] <= START_COST
    assert check_cover(CASE, outcome["selected_ids"]) == outcome["objective"]
    return outcome


def test_parser_rejection_keeps_the_start():
    broken = dict(REPAIR_CONTROL, steps=[])
    outcome = survive([Stage("broken", source=broken, **LOOP)])
    assert outcome["objective"] == START_COST
    assert outcome["events"][0]["outcome"] == "rejected"


def test_missing_lp_features_keep_the_start():
    priced = json.loads((BENCHMARK / "policies" / "priced.json").read_text())
    outcome = survive([Stage("priced", program=lp.compile_heuristic(priced), **LOOP)])
    assert outcome["objective"] == START_COST
    assert outcome["events"][0]["outcome"] == "error"


def test_cancellation_keeps_the_start():
    token = lp.Cancellation()
    token.cancel()
    outcome = survive([Stage("json", program=lp.compile_heuristic(REPAIR_CONTROL), **LOOP)], cancel=token)
    assert outcome["objective"] == START_COST
    assert outcome["events"][0]["stop_reason"] == "cancelled"


def test_failed_repairs_keep_the_start():
    stage = Stage("typed", operations=typed_repair(lp), options={"residual_node_limit": 0}, **LOOP)
    outcome = survive([stage])
    assert outcome["objective"] == START_COST
    assert outcome["events"][0]["truncated_repairs"] > 0


@pytest.mark.parametrize("budget, work", [(0.0, 20_000_000), (1.0, 1)])
def test_exhausted_budget_keeps_the_start(budget, work):
    outcome = survive(
        [Stage("json", program=lp.compile_heuristic(REPAIR_CONTROL), **LOOP)], budget=budget, work=work,
    )
    assert outcome["objective"] == START_COST
    assert outcome["events"][0]["outcome"] in ("guard", "kept")


def test_a_repair_stage_without_a_start_is_refused():
    outcome = run_pipeline(
        lp, CASE, [Stage("json", program=lp.compile_heuristic(REPAIR_CONTROL), **LOOP)], 7,
        budget=1.0, guard=GUARD,
    )
    assert outcome["objective"] is None
    assert outcome["events"][0]["outcome"] == "no_incumbent"


def test_typed_and_json_repairs_make_identical_decisions():
    program = lp.compile_heuristic(REPAIR_CONTROL)
    limits = lp.PartitionLimits(time_limit_seconds=None, max_work=500_000)
    snapshot = CASE.snapshot(lp)
    left = lp.solve_partition(snapshot, seed=41, start=START, limits=limits, operations=typed_repair(lp))
    right = lp.solve_partition(snapshot, seed=41, start=START, limits=limits, heuristic=program)
    assert left.selected_ids == right.selected_ids
    events = lambda result: [(e.operation, e.objective, e.work) for e in result.trace]  # noqa: E731
    assert events(left) == events(right)
    assert left.diagnostics == right.diagnostics
    assert left.objective < START_COST


def test_frozen_trial_19_policy_is_unchanged():
    source = json.loads((BENCHMARK / "policies" / "trial-19.json").read_text())
    assert source_digest(source) == "df4822ff762d110de2998d48ea0d1f4be8297ce2bb9bba8813e89271e5ad67f2"
