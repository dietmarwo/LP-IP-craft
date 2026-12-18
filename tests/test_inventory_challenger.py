"""Regression checks for the inventory benchmark's semantic restrictions."""

import importlib
from pathlib import Path
import random
import time

import lp_ip_craft as lp


def _modules(monkeypatch):
    path = Path(__file__).resolve().parents[1] / "benchmarks" / "neighbourhood"
    monkeypatch.syspath_prepend(str(path))
    return importlib.import_module("generators"), importlib.import_module("inventory_challenger")


def test_inventory_checks_balance_terminal_and_setup(monkeypatch):
    gen, inv = _modules(monkeypatch)
    case = gen.lot_sizing(523, 6, 9)
    assert inv.validate(case, case.start) == lp.evaluate(case.model, case.start).objective
    point = list(case.start)
    p, s, _ = next(cell for row in case.metadata.cells for cell in row if point[cell[0]] > 0)
    point[s] = 0
    assert inv.validate(case, point) is None
    point[s] = 1
    point[p] += 1
    assert inv.validate(case, point) is None
    point = list(case.start)
    point[case.metadata.cells[0][-1][2]] = 1
    assert inv.validate(case, point) is None


def test_inventory_reopens_only_target_cells(monkeypatch):
    gen, inv = _modules(monkeypatch)
    case = gen.lot_sizing(524, 6, 10)
    all_fixed = set()
    setup_cols = {s for row in case.metadata.cells for _, s, _ in row}
    for variant in inv.VARIANTS:
        moves = list(inv.neighborhoods(case, case.start, variant, random.Random(1), 0, time.monotonic() + 1))
        assert moves
        for _, active, forced in moves:
            assert set(active) < setup_cols
            for row in case.metadata.cells:
                for p, s, i in row:
                    if s in active:
                        assert p not in forced and i not in forced
                    else:
                        assert forced[p] == case.start[p] and forced[i] == case.start[i]
        if variant == "L1":
            assert set(moves[0][1]) & set(moves[1][1])
        if variant == "L1_FIXED":
            assert not set(moves[0][1]) & set(moves[1][1])
        if variant == "L3":
            assert {label for label, *_ in moves} == {"L3_ITEM", "L3_PERIOD"}
        all_fixed.update(col for _, _, fixed in moves for col in fixed)
    assert len(all_fixed) == 120
    assert not list(inv.neighborhoods(case, case.start, "L1", random.Random(1), 0, time.monotonic() - 1))


def test_overlapping_windows_keep_a_full_feasible_continuation(monkeypatch):
    import pytest
    from lp_ip_craft.decomposition import HighsBackend

    pytest.importorskip("highspy")
    gen, inv = _modules(monkeypatch)
    case = gen.lot_sizing(91629681, 10, 10)
    start = case.start
    initial_cost = inv.validate(case, start)
    point = start
    deadline = time.monotonic() + 3
    moves = inv.neighborhoods(case, point, "L1", random.Random(1), 0, deadline)
    backend = HighsBackend(case.model, mip=True)
    # Reuse the process-wide HiGHS scheduler initialized by the test suite.
    # Pilot timings use a separate one-thread process per arm.
    try:
        for _, active, forced in moves:
            fixed = {col: point[col] for col in forced}
            fixed.update({col: round(point[col]) for col, kind in enumerate(case.model.kinds)
                          if kind == "binary" and col not in active})
            backend.set_column_bounds(range(case.model.n), case.model.lower, case.model.upper)
            backend.set_column_bounds(list(fixed), list(fixed.values()), list(fixed.values()))
            outcome = backend.solve(0.3, start=point)
            assert outcome.x is not None
            evaluated = lp.evaluate(case.model, outcome.x)
            assert evaluated.feasible_candidate
            assert inv.validate(case, outcome.x) == pytest.approx(evaluated.objective)
            assert all(outcome.x[col] == pytest.approx(value) for col, value in fixed.items())
            point = outcome.x
        assert inv.validate(case, point) <= initial_cost
    finally:
        backend.close()
