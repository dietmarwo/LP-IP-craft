import pytest

from lp_ip_craft import perishable, perishable_quantity


def _item(lost, **overrides):
    return {
        "initial": [0], "pack": 1, "volume": 1, "supplier": 0,
        "lead": 0, "minimum": 1, "regular": 1, "express": 1,
        "hold": 0, "expire": 0, "lost": lost, **overrides,
    }


def _instance(days, items, demand, **overrides):
    return {
        "days": days, "items": items, "demand": demand, "regular_capacity": [1] * days,
        "express_capacity": [1] * days, "cold_capacity": 1, "express_days": 1,
        "express_fee": 0, "suppliers": [{"fee": 0, "threshold": 0, "rebate": 0}],
        **overrides,
    }


@pytest.mark.parametrize("mode", ["regular", "express"])
def test_joint_exchange_uses_capacity_freed_by_another_item(mode):
    # Adding the high-value item alone overfills the row. Removing the first
    # item alone eliminates the only activation and increases the cost.
    data = _instance(1, [_item(8), _item(30)], [[1, 1]] * 2)
    start = {"regular": [[0, 0]], "express": [[0, 0]], mode: [[1, 0]]}
    callbacks = []

    def record(plan):
        callbacks.append(perishable.evaluate(data, plan))
        plan[mode][0][0] = 999

    with pytest.raises(ValueError, match="order capacity"):
        perishable.evaluate(data, {**start, mode: [[1, 1]]})
    assert perishable.evaluate(data, {**start, mode: [[0, 0]]}) > perishable.evaluate(data, start)
    result = perishable_quantity.improve(data, start, None, on_incumbent=record)
    assert result[mode] == [[0, 1]]
    assert callbacks == [perishable.evaluate(data, start), perishable.evaluate(data, result)]
    assert callbacks[-1] < callbacks[0]
    assert start[mode] == [[1, 0]]
    assert result == perishable_quantity.improve(data, start, None, workers=2)


def test_cross_window_joint_edit_releases_cold_capacity_on_arrival():
    data = _instance(
        2, [_item(20, lead=1), _item(100), _item(200), _item(25)],
        [[0, 0, 0, 1]] * 2 + [[1, 1, 1, 0]] * 2 + [[0, 0, 0, 0]] * 2,
        regular_capacity=[2, 2], express_capacity=[2, 2], cold_capacity=2,
    )
    start = {
        "regular": [[1, 0, 0, 1], [0, 0, 0, 0], [0, 0, 0, 0]],
        "express": [[0, 0, 0, 0], [0, 0, 1, 0], [0, 0, 0, 0]],
    }
    with pytest.raises(ValueError, match="cold capacity"):
        perishable.evaluate(data, {**start, "express": [[0] * 4, [0, 1, 1, 0], [0] * 4]})
    assert perishable_quantity.improve(data, start, None, window_days=1)["objective_value"] == (
        perishable.evaluate(data, start))
    result = perishable_quantity.improve(data, start, None, max_iterations=1)
    assert result["regular"] == [[0, 0, 0, 1], [0, 0, 0, 0], [0, 0, 0, 0]]
    assert result["express"] == [[0, 0, 0, 0], [0, 1, 1, 0], [0, 0, 0, 0]]
    assert perishable.evaluate(data, result) < perishable.evaluate(data, start)


def test_preserving_activations_is_optional():
    data = _instance(1, [_item(30)], [[1], [1]])
    start = {"regular": [[0]], "express": [[0]]}
    original = perishable.evaluate(data, start)
    assert perishable_quantity.improve(data, start, None)["objective_value"] == original
    result = perishable_quantity.improve(data, start, None, preserve_activations=False)
    assert perishable.evaluate(data, result) == 2


def test_supplier_activation_is_preserved_at_each_node():
    data = _instance(
        1, [_item(2), _item(20, supplier=1), _item(100, supplier=1)], [[1, 1, 1]] * 2,
        regular_capacity=[2], cold_capacity=2, express_days=0,
        suppliers=[{"fee": 0, "threshold": 0, "rebate": 0}] * 2,
    )
    start = {"regular": [[1, 1, 0]], "express": [[0, 0, 0]]}
    fixed = perishable_quantity.improve(data, start, None)
    free = perishable_quantity.improve(data, start, None, preserve_activations=False)
    assert fixed["regular"] == [[1, 0, 1]]
    assert free["regular"] == [[0, 1, 1]]
    assert perishable.evaluate(data, free) < perishable.evaluate(data, fixed)


@pytest.mark.parametrize("native_enabled", [True, False])
def test_python_replay_keeps_exact_large_integer_costs(monkeypatch, native_enabled):
    if not native_enabled:
        monkeypatch.setattr(perishable._native, "_PerishableBatch", None, raising=False)
    data = _instance(1, [_item(8), _item(2**100)], [[1, 1]] * 2)
    start = {"regular": [[1, 0]], "express": [[0, 0]]}
    result = perishable_quantity.improve(data, start, None, workers=2)
    assert result["regular"] == [[0, 1]]
    assert result["objective_value"] == perishable.evaluate(data, result) == 18


def test_budget_zero_returns_checked_copy_and_infeasible_starts_raise(monkeypatch):
    data = _instance(1, [_item(30)], [[1], [1]])
    start = {"regular": ((0,),), "express": ((0,),)}

    def unexpected(*args, **kwargs):
        pytest.fail("No candidate should be evaluated at a zero search budget")

    monkeypatch.setattr(perishable, "_BatchReplay", unexpected)
    for options in ({"time_limit": 0}, {"max_iterations": 0}, {"max_batch_bytes": 0}):
        result = perishable_quantity.improve(data, start, **options)
        assert result == {"regular": [[0]], "express": [[0]], "objective_value": 60}
    with pytest.raises(ValueError, match="order capacity"):
        perishable_quantity.improve(data, {**start, "regular": [[2]]}, 0)


def test_failed_batch_keeps_checked_incumbent(monkeypatch):
    data = _instance(1, [_item(8), _item(30)], [[1, 1]] * 2)
    start = {"regular": [[1, 0]], "express": [[0, 0]]}

    class FailedReplay:
        def __init__(self, problem):
            pass

        def evaluate_replacements(self, orders, candidates, **options):
            raise RuntimeError("optional replay failed")

    monkeypatch.setattr(perishable, "_BatchReplay", FailedReplay)
    result = perishable_quantity.improve(data, start, None)
    assert result == {**start, "objective_value": perishable.evaluate(data, start)}


def test_equal_cost_changes_are_not_accepted():
    free = {"regular": 0, "express": 0}
    data = _instance(1, [_item(0, **free)], [[0], [0]],
                     regular_capacity=[2], cold_capacity=2)
    start = {"regular": [[1]], "express": [[0]]}
    with_two = {**start, "regular": [[2]]}
    assert perishable.evaluate(data, with_two) == perishable.evaluate(data, start) == 0
    callbacks = []
    result = perishable_quantity.improve(data, start, None, on_incumbent=callbacks.append)
    assert result == {**start, "objective_value": 0}
    assert len(callbacks) == 1


def test_batch_costs_are_rechecked_before_acceptance(monkeypatch):
    data = _instance(1, [_item(8), _item(30)], [[1, 1]] * 2)
    start = {"regular": [[1, 0]], "express": [[0, 0]]}
    real = perishable._BatchReplay

    class UnderReportingReplay(real):
        def evaluate_replacements(self, orders, candidates, **options):
            costs = super().evaluate_replacements(orders, candidates, **options)
            return [None if cost is None else cost - 1 for cost in costs]

    assert perishable_quantity.improve(data, start, None)["regular"] != start["regular"]
    monkeypatch.setattr(perishable, "_BatchReplay", UnderReportingReplay)
    result = perishable_quantity.improve(data, start, None)
    assert result == {**start, "objective_value": perishable.evaluate(data, start)}


def test_express_days_are_preserved_by_default():
    data = _instance(1, [_item(0, express=5)], [[0], [0]])
    start = {"regular": [[0]], "express": [[1]]}
    assert perishable_quantity.improve(data, start, None)["express"] == [[1]]
    free = perishable_quantity.improve(data, start, None, preserve_activations=False)
    assert free["express"] == [[0]]
    assert free["objective_value"] < perishable.evaluate(data, start)
