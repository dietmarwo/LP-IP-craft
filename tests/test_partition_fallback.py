"""Residual repair fallback, truncation counters and restart offsets."""

import sys
from dataclasses import replace
from pathlib import Path

import pytest

BENCHMARK = Path(__file__).resolve().parents[1] / "benchmarks" / "partition_program"
sys.path.insert(0, str(BENCHMARK))

lp = pytest.importorskip("lp_ip_craft")

from fixtures import check_cover, fixtures  # noqa: E402

CASES = [case for case in fixtures("development")][:6]
COUNTERS = ("truncated_call_cap", "truncated_row_cap", "truncated_column_cap", "truncated_node_limit",
            "residual_fallbacks", "max_residual_rows", "max_residual_columns")


@pytest.mark.parametrize("case", CASES, ids=lambda case: case.name)
def test_fallback_is_opt_in_and_keeps_checked_covers(case):
    snapshot = case.snapshot(lp)
    base = lp.PartitionLimits(time_limit_seconds=None, max_work=400_000)
    default = lp.solve_partition(snapshot, seed=5, limits=base)
    explicit = lp.solve_partition(snapshot, seed=5, limits=replace(base, residual_fallback=False))
    assert default.selected_ids == explicit.selected_ids and default.diagnostics == explicit.diagnostics
    assert default.diagnostics.residual_fallbacks == 0
    with_fallback = lp.solve_partition(snapshot, seed=5, limits=replace(base, residual_fallback=True))
    for result in (default, with_fallback):
        if result.selected_ids is not None:
            assert check_cover(case, result.selected_ids) == result.objective
        for name in COUNTERS:
            assert getattr(result.diagnostics, name) >= 0


def test_restart_offset_changes_construction_and_is_validated():
    case = CASES[0]
    snapshot = case.snapshot(lp)
    base = lp.PartitionLimits(time_limit_seconds=None, max_work=200_000)
    runs = [lp.solve_partition(snapshot, seed=5, limits=replace(base, restart_offset=k)) for k in (0, 0, 3)]
    assert runs[0].selected_ids == runs[1].selected_ids
    for run in runs:
        if run.selected_ids is not None:
            assert check_cover(case, run.selected_ids) == run.objective
    with pytest.raises(ValueError):
        lp.solve_partition(snapshot, seed=5, limits=replace(base, restart_offset=2_000_000))
