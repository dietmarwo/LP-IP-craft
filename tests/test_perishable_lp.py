from itertools import product
from random import Random

import pytest

from lp_ip_craft import evaluate, perishable, perishable_lp


def _item(**overrides):
    return {"initial": [0, 0], "pack": 1, "volume": 1, "supplier": 0, "lead": 0,
            "minimum": 1, "regular": 3, "express": 5, "hold": 1, "expire": 2, "lost": 8,
            **overrides}


def _tree(days, items, demand, **overrides):
    return {"days": days, "items": items, "demand": demand, "cold_capacity": 3,
            "suppliers": [{"fee": 2, "rebate": 1, "threshold": 2}], "express_fee": 2,
            "express_days": 1, "regular_capacity": [2] * days, "express_capacity": [1] * days,
            **overrides}


@pytest.fixture
def highs():
    backend = pytest.importorskip("highspy")
    backend.Highs.resetGlobalScheduler(True)
    yield
    backend.Highs.resetGlobalScheduler(True)


def test_bound_applies_when_issue_order_is_relaxed(highs):
    item = _item(initial=[1, 1], hold=10, expire=0)
    data = _tree(2, [item], [[1], [1], [0], [0], [0], [0]], regular_capacity=[0, 0],
                 express_capacity=[0, 0])
    plan = {"regular": [[0]] * 3, "express": [[0]] * 3, "objective_value": 40}
    for formulation in ("full", "aggregate"):
        model = perishable_lp.build(data, formulation=formulation)
        point = model.encode(plan)
        checked = evaluate(model.as_model(integer=True), point)
        assert checked.feasible_candidate and checked.objective == 40
        assert model.decode(point) == plan
        result = model.solve(5, method="dual")
        assert result.status == "optimal"
        assert result.bound <= result.objective == 0


def test_exhaustive_tiny_trees_bound_and_cost_embedding(highs):
    rng = Random(2115)
    for case in range(30):
        days = 1 + case % 2
        n = (1 << days) - 1
        item = _item(initial=[rng.randrange(2) for _ in range(1 + case % 3)], lead=case % 3,
                     minimum=case % 3, regular=rng.randrange(6), expire=rng.randrange(5),
                     lost=1 + rng.randrange(9), hold=rng.randrange(3))
        data = _tree(days, [item], [[rng.randrange(5)] for _ in range(2 * n)],
                     suppliers=[{"fee": rng.randrange(5), "rebate": rng.randrange(4),
                                 "threshold": case % 4}], express_days=(case // 2) % 3)
        best_plan = None
        for regular in product(range(3), repeat=n):
            for express in product(range(2), repeat=n):
                plan = {"regular": [[q] for q in regular], "express": [[q] for q in express]}
                try:
                    cost = perishable.evaluate(data, plan)
                except ValueError:
                    continue
                if best_plan is None or cost < best_plan["objective_value"]:
                    best_plan = {**plan, "objective_value": cost}
        for formulation in ("full", "aggregate"):
            model = perishable_lp.build(data, formulation=formulation)
            checked = evaluate(model.as_model(integer=True), model.encode(best_plan))
            assert checked.feasible_candidate and checked.objective == best_plan["objective_value"]
            result = model.solve(5, method="dual")
            assert result.status == "optimal" and result.bound <= best_plan["objective_value"]
            assert result.bound == pytest.approx(result.objective)
        stages = perishable_lp.build_stages(data).solve(5, method="dual")
        assert stages.status == "optimal" and stages.bound <= best_plan["objective_value"]


def test_fixing_activity_and_using_checked_mip_start(highs):
    data = _tree(1, [_item(minimum=2, expire=0, regular=6)], [[2], [2]],
                 express_capacity=[0], suppliers=[{"fee": 3, "rebate": 5, "threshold": 2}])
    model = perishable_lp.build(data)
    plan = {"regular": [[2]], "express": [[0]], "objective_value": 10}
    fixed = model.indicators(plan)
    assert fixed == {"supplier": [[1]], "express": [0]}
    assert model.stage_integer_columns()
    activated = model.solve(5, fixed_indicators=fixed, method="ipm")
    assert activated.status == "optimal"
    assert activated.regular[0, 0] >= 1 - 1e-7
    assert activated.highs_limit > 0
    mip = model.solve(5, integer=True, starting_plan=plan, fixed_indicators=fixed)
    assert mip.status == "optimal" and mip.objective == 10
    assert round(mip.regular[0, 0]) == 2
    inactive = model.solve(5, fixed_indicators={"supplier": [[0]]})
    assert inactive.status == "optimal" and inactive.regular[0, 0] == pytest.approx(0)
    assert model.solve(5, fixed_indicators={"express": [1]}).status == "infeasible"
    timed = model.solve(0, method="dual")
    assert timed.status == "time_limit" and timed.bound <= plan["objective_value"]


def test_linked_subtree_inherits_receipts_stock_and_quota(highs):
    data = _tree(3, [_item(initial=[0, 0, 1], lead=2)], [[0], [1], [0], [2], [2], [1], [2],
                                                           [3], [2], [1], [0], [2], [1], [0]],
                 cold_capacity=4)
    plan = {"regular": [[2]] + [[0]] * 6, "express": [[1]] + [[0]] * 6}
    plan["objective_value"] = perishable.evaluate(data, plan)
    for formulation in ("full", "aggregate"):
        model, initial = perishable_lp.build_subtree(data, 1, plan, formulation=formulation)
        checked = evaluate(model.as_model(integer=True), model.encode(initial))
        assert checked.feasible_candidate and checked.objective == initial["objective_value"]
        assert model.decode(model.encode(initial)) == initial
        assert model.lift(initial) == plan
        result = model.solve(5, method="dual")
        assert result.status == "optimal" and result.bound <= initial["objective_value"]
        assert not result.express.any()
        incompatible = {"regular": [[0]] * 3, "express": [[1], [0], [0]]}
        with pytest.raises(ValueError, match="quota"):
            model.lift(incompatible)


def test_refuses_model_data_that_cannot_use_exact_finite_box():
    data = _tree(1, [_item(volume=0)], [[1], [1]])
    with pytest.raises(ValueError, match="volume"):
        perishable_lp.build(data)
    data = _tree(1, [_item(lost=2**53 + 1)], [[1], [1]])
    with pytest.raises(ValueError, match="binary64"):
        perishable_lp.build(data)


def test_stage_projection_respects_history_dependent_openings(highs):
    items = [_item(initial=[1, 0], lead=1), _item(initial=[0], lead=1)]
    data = _tree(2, items, [[0, 1], [1, 0], [1, 0], [2, 0], [0, 1], [0, 2]])
    plan = {"regular": [[0, 1], [0, 0], [0, 0]],
            "express": [[0, 0], [1, 0], [0, 0]]}
    cost = perishable.evaluate(data, plan)
    stages = perishable_lp.build_stages(data)
    result = stages.solve(5)
    assert result.status == "optimal" and result.bound <= cost
    assert stages.stats.nodes == 2
    assert len(result.regular) == 3
    fixed = stages.solve(5, fixed_indicators=stages.indicators(plan))
    assert fixed.status == "optimal" and fixed.bound <= cost
    assert fixed.express_indicators == pytest.approx([0, .5, .5])
    start = perishable.lp_start(data, 5, model=stages, starting_plan=plan)
    assert perishable.evaluate(data, start.plan) <= cost


def test_stage_projection_per_item_branch_order_and_quota(highs):
    rows = [[1, 0], [0, 1], [3, 1], [0, 1], [2, 2], [1, 0]]
    base = _tree(2, [_item(), _item()], rows)
    # Flipping one pair for one item leaves the projected sufficient statistics unchanged.
    changed = _tree(2, [_item(), _item()], [row.copy() for row in rows])
    changed["demand"][4][1], changed["demand"][5][1] = 0, 2
    a, b = (perishable_lp.build_stages(tree).solve(5) for tree in (base, changed))
    assert a.status == b.status == "optimal"
    assert a.objective == pytest.approx(b.objective)


def test_reported_bound_is_the_certified_value_not_the_solver_objective(highs, monkeypatch):
    from types import SimpleNamespace

    real, certified = perishable_lp.safe_dual_bound, []

    def shifted(model, duals):
        certified.append(real(model, duals).bound - 0.5)
        return SimpleNamespace(bound=certified[-1])

    monkeypatch.setattr(perishable_lp, "safe_dual_bound", shifted)
    data = _tree(2, [_item(initial=[1, 0])], [[1], [2], [0], [1], [2], [1]])
    for model in (perishable_lp.build(data), perishable_lp.build_stages(data)):
        result = model.solve(5, method="dual")
        assert result.status == "optimal"
        assert result.bound == certified[-1] < result.objective
