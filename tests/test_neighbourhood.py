"""Checked neighbourhoods, persistent bound edits and the small-instance gates."""

import importlib.util
import math
import random
import sys
import time
from pathlib import Path

import lp_ip_craft as lp
import pytest
from lp_ip_craft import neighbourhood as nb
from lp_ip_craft.decomposition import BackendSolution, HighsBackend, _backend

HIGHSPY = pytest.mark.skipif(importlib.util.find_spec("highspy") is None, reason="highspy is not installed")
BACKENDS = ["native", pytest.param("highspy", marks=HIGHSPY)]
GENERATORS = Path(__file__).resolve().parents[1] / "benchmarks" / "neighbourhood"
sys.path.insert(0, str(GENERATORS))
try:
    from generators import facility_location, lot_sizing, network_design
finally:
    sys.path.remove(str(GENERATORS))


def model_from_rows(cost, kinds, rows, *, lower=None, upper=None, sense="maximize", offset=0):
    ptr, columns, values = [0], [], []
    for row, _, _ in rows:
        for col, coef in sorted(row.items()):
            columns.append(col)
            values.append(coef)
        ptr.append(len(columns))
    return lp.Model(
        objective=cost, objective_offset=offset, sense=sense, kinds=kinds,
        lower=[0] * len(cost) if lower is None else lower,
        upper=[1] * len(cost) if upper is None else upper,
        row_lower=[row[1] for row in rows], row_upper=[row[2] for row in rows],
        indptr=ptr, indices=columns, values=values,
    )


def test_blocks_check_integer_disjoint_indices_and_suggest_from_balance_rows():
    model = model_from_rows([1, -1, 2, 0], ["binary", "binary", "integer", "continuous"],
                            [({0: 1, 1: -1, 3: -1}, 0, 0),
                             ({1: 1, 2: -1}, -math.inf, 3)])
    assert nb.Blocks(model, [[2], [0, 1]]).groups == ((2,), (0, 1))
    assert nb.suggest_blocks(model).groups == ((0, 1), (2,))
    for invalid in [[[0, 0]], [[0], [0]], [[3]], [[4]], [[-1]], [[]]]:
        with pytest.raises(ValueError):
            nb.Blocks(model, invalid)
    with pytest.raises(TypeError):
        nb.Blocks(model, [[1.5]])


@pytest.mark.parametrize("backend", BACKENDS)
def test_one_thousand_neighbourhood_bound_edits_match_rebuilding(backend):
    rng = random.Random(9588)
    kinds = ["binary", "binary", "integer", "continuous"]
    rows = [({0: 1, 1: 1, 2: 1, 3: 1}, -math.inf, 5)]
    upper = [1, 1, 3, 2]
    start = (0, 1, 2, 0.5)
    model = model_from_rows([2, 1, 4, 0.75], kinds, rows, upper=upper, offset=5)
    original = lp.evaluate(model, start).objective
    with nb._Editor(model, backend) as editor:
        for _ in range(1000):
            active = {col for col in range(3) if rng.randrange(2)}
            editor.neighbourhood(active, start)
            lo = [start[col] if col in editor.fixed else 0 for col in range(4)]
            hi = [start[col] if col in editor.fixed else upper[col] for col in range(4)]
            rebuilt = model_from_rows(model.objective, kinds, rows, lower=lo, upper=hi, offset=5)
            cold = _backend(backend, rebuilt, mip=True)
            try:
                expected = cold.solve(start=start, cutoff=original)
                got = editor.backend.solve(start=start, cutoff=original)
            finally:
                cold.close()
            assert got.status == expected.status == "optimal"
            assert got.objective == pytest.approx(expected.objective)
            assert lp.evaluate(rebuilt, got.x).feasible_candidate
            if backend == "highspy":
                hs_lp = editor.backend.h.getLp()
                assert list(hs_lp.col_lower_) == lo and list(hs_lp.col_upper_) == hi
            else:
                assert editor.backend._lower == lo and editor.backend._upper == hi
        editor.change()
        assert editor.backend.solve().objective == pytest.approx(20.0)
    assert model.upper == upper


@HIGHSPY
@pytest.mark.parametrize("factory, dims", [(lot_sizing, (3, 4)), (facility_location, (6, 8))])
def test_fix_and_optimize_at_least_95_percent_tiny_optima(factory, dims):
    exact = 0
    for seed in random.Random(367291).sample(range(1_000_000), 20):
        case = factory(seed, *dims)
        control = HighsBackend(case.model, mip=True)
        try:
            optimum = control.solve()
        finally:
            control.close()
        assert optimum.status == "optimal"
        reported = []

        def publish(x, objective, model=case.model, objectives=reported):
            check = lp.evaluate(model, x)
            assert check.feasible_candidate and check.objective == objective
            objectives.append(objective)

        best = nb.fix_and_optimize(case.model, case.blocks, start=case.start,
                                   deadline=time.monotonic() + 5, seed=seed, slice_nodes=128,
                                   max_slices=48, neighbourhoods=("single", "adjacent", "random"),
                                   on_incumbent=publish)
        assert best.status == "feasible"
        assert lp.evaluate(case.model, best.x).feasible_candidate
        assert best.objective <= lp.evaluate(case.model, case.start).objective
        assert reported == sorted(set(reported), reverse=True)
        exact += best.objective == pytest.approx(optimum.objective)
    assert exact >= 19, f"{exact}/20 tiny instances reached the full optimum"


@pytest.mark.parametrize("backend", BACKENDS)
def test_200_neighbourhood_calls_reserve_deadline(backend):
    case = facility_location(195320, 5, 6)
    for _ in range(200):
        deadline = time.monotonic() + 0.26
        result = nb.fix_and_optimize(case.model, case.blocks, start=case.start, deadline=deadline,
                                     backend=backend, slice_seconds=0.005)
        assert time.monotonic() <= deadline
        assert result.status == "feasible"
        assert lp.evaluate(case.model, result.x).feasible_candidate


@pytest.mark.parametrize("backend", BACKENDS)
def test_relax_and_fix_infeasible_later_window_and_start_fallback(backend):
    trap = model_from_rows([1, 0], ["binary", "binary"],
                           [({0: 0.5, 1: -1}, -math.inf, 0),
                            ({1: 1}, -math.inf, 0.5)])
    blocks = nb.Blocks(trap, [(0,), (1,)])
    result = nb.relax_and_fix(trap, blocks, window=1, overlap=0, backend=backend,
                              deadline=time.monotonic() + 2)
    assert (result.x, result.objective, result.status, result.stop_reason) == (
        None, None, "no_incumbent", "infeasible_window")
    assert len(result.trace) == 2
    floor = (0.0, 0.0)
    kept = nb.relax_and_fix(trap, blocks, window=1, overlap=0, backend=backend, start=floor,
                            deadline=time.monotonic() + 2)
    assert kept.x == floor
    assert kept.status == "feasible"


@pytest.mark.parametrize("backend", BACKENDS)
def test_rins_reoptimizes_lp_disagreements_and_checks_original_model(backend):
    model = model_from_rows([1, 1], ["binary", "binary"],
                            [({0: 2, 1: 2}, -math.inf, 3)], offset=10)
    result = nb.fix_and_optimize(model, nb.Blocks(model, ()), start=(0, 0),
                                 neighbourhoods=("rins",), deadline=time.monotonic() + 2,
                                 backend=backend, slice_nodes=64)
    assert result.objective == 11
    assert lp.evaluate(model, result.x).feasible_candidate
    assert [(row.kind, row.size) for row in result.trace] == [("rins_lp", 2), ("rins", 2)]


@pytest.mark.parametrize("backend", BACKENDS)
def test_kernel_search_tiny_generated_multidimensional_knapsacks(backend):
    rng = random.Random(485)
    for _ in range(20):
        weights = [rng.choices(range(2, 10), k=8) for _dimension in range(3)]
        profit = rng.choices(range(1, 20), k=8)
        upper = [sum(row) // 2 for row in weights]
        model = model_from_rows(profit, ["binary"] * 8,
                                [(dict(enumerate(row)), -math.inf, cap)
                                 for row, cap in zip(weights, upper)])
        full = lp.solve(model, backend="native")
        assert full.status == "optimal"
        result = nb.kernel_search(model, deadline=time.monotonic() + 2, backend=backend,
                                  bucket_size=8, slice_nodes=128, start=(0,) * 8)
        assert result.objective == pytest.approx(full.evaluation.objective)
        assert lp.evaluate(model, result.x).feasible_candidate


@pytest.mark.parametrize("factory, dims", [
    (lot_sizing, (10, 10)), (network_design, (20, 8)), (facility_location, (50, 75)),
])
def test_generated_cases_have_checked_constructive_starts(factory, dims):
    for seed in (1293595, 1358841, 1900031):
        case = factory(seed, *dims)
        assert lp.evaluate(case.model, case.start).feasible_candidate
        assert sum(map(len, case.blocks.groups)) == sum(k != "continuous" for k in case.model.kinds)


def test_invalid_solver_return_never_replaces_start():
    model = model_from_rows([1], ["binary"], [])
    checked_calls = []
    published = []

    class BadBackend:
        def __init__(self, model):
            self.model = model

        def solve(self, seconds, *, start, cutoff, node_limit):
            checked_calls.append((seconds, start, cutoff, node_limit))
            return BackendSolution("optimal", 1e20, (2,))

        def close(self):
            pass

    result = nb.fix_and_optimize(model, nb.Blocks(model, [[0]]), start=[0.0],
                                 neighbourhoods=("single",), backend=BadBackend,
                                 deadline=time.monotonic() + 1, slice_nodes=10,
                                 on_incumbent=lambda *args: published.append(args))
    assert result.x == (0.0,)
    assert result.objective == 0.0
    assert not published
    assert len(checked_calls) == 1
    seconds, start, cutoff, nodes = checked_calls[0]
    assert 0 < seconds < 0.81 and start == (0.0,) and cutoff == 0.0 and nodes == 10


def test_reserve_keeps_start_without_building_backend():
    model = model_from_rows([1], ["binary"], [])

    def backend(_model):
        pytest.fail("backend must not be constructed after the search deadline")

    out = nb.fix_and_optimize(model, nb.Blocks(model, [[0]]), start=[1],
                              backend=backend, deadline=time.monotonic() + 0.19)
    assert (out.status, out.stop_reason, out.x, out.trace) == ("feasible", "deadline", (1,), ())


@pytest.mark.parametrize("backend", BACKENDS)
@pytest.mark.parametrize("sense,sign", [("minimize", 1), ("maximize", -1)])
def test_backbone_progressive_reopening(backend, sense, sign):
    # A single unit of demand. Closing the expensive site alone is infeasible.
    model = model_from_rows([10*sign, 2*sign, 0, 0], ["binary"]*2 + ["continuous"]*2,
                            [({0: -1, 2: 1}, -math.inf, 0), ({1: -1, 3: 1}, -math.inf, 0),
                             ({2: 1, 3: 1}, 1, 1)], sense=sense, offset=7)
    blocks = nb.Blocks(model, [[0], [1]])
    start = (1, 0, 1, 0)
    args = dict(start=start, backend=backend, deadline=time.monotonic()+8)
    narrow = nb.repair_backbone(model, blocks, radius=0, **args)
    assert narrow.x == start
    early = nb.repair_backbone(model, blocks, radius=1, max_stale_slices=1, **args)
    assert early.x == start
    assert early.stop_reason == "diminishing_returns"
    assert len(early.trace) == 1 and not early.trace[0].improved
    published = []
    answer = nb.repair_backbone(model, blocks, radius=1, on_incumbent=lambda x, v: published.append(v), **args)
    assert answer.x == (0, 1, 0, 1)
    assert published == [7 + 2 * sign]
    assert [s.size for s in answer.trace if s.kind == "close"][:2] == [0, 1]
    assert lp.evaluate(model, answer.x).feasible_candidate


def test_backbone_preserves_floor_and_rejects_invalid_model_use():
    model = model_from_rows([1, 2], ["binary", "integer"], [({0: 1, 1: 1}, 1, 1)])
    groups = nb.Blocks(model, [[0]])
    result = nb.repair_backbone(model, groups, start=(1, 0), deadline=0)
    for bad, error in ((0, ValueError), (-1, ValueError), (1.25, TypeError), (True, TypeError)):
        with pytest.raises(error):
            nb.repair_backbone(model, groups, start=(1, 0), deadline=0, max_stale_slices=bad)
    assert result.x == (1, 0) and result.stop_reason == "deadline" and not result.trace
    assert nb.repair_backbone(model, groups, start=[0, 0], deadline=0).stop_reason == "invalid_start"
    with pytest.raises(ValueError, match="binary"):
        nb.repair_backbone(model, nb.Blocks(model, [[1]]), start=(1, 0), deadline=0)
    with pytest.raises(ValueError, match="radius"):
        nb.repair_backbone(model, groups, start=(1, 0), radius=-1, deadline=0)


@pytest.mark.parametrize("make,args", [(facility_location, (8, 12)), (network_design, (6, 4)),
                                       (lot_sizing, (3, 5))])
@HIGHSPY
def test_backbone_keeps_original_cost_and_feasibility(make, args):
    case = make(41, *args)
    out = nb.repair_backbone(case.model, case.blocks, start=case.start, max_slices=6,
                             deadline=time.monotonic() + 4)
    checked = lp.evaluate(case.model, out.x)
    assert checked.feasible_candidate and checked.objective == out.objective
    assert checked.objective <= lp.evaluate(case.model, case.start).objective
    assert len(out.trace) <= 6
