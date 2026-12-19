import pytest

from lp_ip_craft import perishable


def _item(**overrides):
    return {
        "initial": [0, 0], "pack": 1, "volume": 1, "supplier": 0,
        "lead": 0, "minimum": 1, "regular": 4, "express": 9,
        "hold": 1, "expire": 5, "lost": 5, **overrides,
    }


def _instance(days, items, demand, **overrides):
    return {
        "days": days, "items": items, "demand": demand,
        "regular_capacity": [2] * days, "express_capacity": [2] * days,
        "cold_capacity": 3, "express_days": 1, "express_fee": 2,
        "suppliers": [{"fee": 0, "threshold": 0, "rebate": 0}], **overrides,
    }


def test_age_buckets_fefo_and_terminal_expiry():
    data = _instance(2, [_item(initial=[2, 1])], [[1], [3], [0], [0], [0], [0]])
    solution = perishable.solve(data, time_limit=0)
    assert solution == {"regular": [[0], [0], [0]], "express": [[0], [0], [0]],
                        "objective_value": 22}
    assert perishable.evaluate(data, solution) == 22
    with pytest.raises(ValueError, match="objective_value"):
        perishable.evaluate(data, {**solution, "objective_value": 21})


def test_lead_time_and_branch_specific_orders():
    data = _instance(2, [_item(lead=1, lost=12, express=6)],
                     [[0], [0], [1], [1], [2], [2]])
    solution = perishable.solve(data)
    assert solution == {"regular": [[1], [0], [0]], "express": [[0], [0], [1]],
                        "objective_value": 32}
    assert perishable.evaluate(data, solution) == 32
    with pytest.raises(ValueError, match="illegal regular order"):
        perishable.evaluate(data, {"regular": [[0], [1], [0]], "express": [[0], [0], [0]]})


def test_express_quota_is_pathwise():
    data = _instance(2, [_item()], [[0]] * 6)
    regular = [[0], [0], [0]]
    feasible = {"regular": regular, "express": [[0], [1], [1]]}
    assert perishable.evaluate(data, feasible) == 68
    with pytest.raises(ValueError, match="quota"):
        perishable.evaluate(data, {"regular": regular, "express": [[1], [1], [0]]})


def test_arriving_stock_must_fit_on_every_branch():
    data = _instance(2, [_item(lead=1, initial=[0, 2])],
                     [[0], [2], [0], [0], [0], [0]])
    with pytest.raises(ValueError, match="cold capacity"):
        perishable.evaluate(data, {"regular": [[2], [0], [0]], "express": [[0], [0], [0]]})


def test_supplier_neighbourhood_crosses_rebate_threshold(monkeypatch):
    # Each individual order raises cost. Ordering both items shares the fee
    # and qualifies for a rebate on both packs.
    data = _instance(1, [_item(), _item()], [[1, 1], [1, 1]],
                     suppliers=[{"fee": 7, "threshold": 2, "rebate": 3}])
    assert perishable.solve(data)["objective_value"] == 18
    monkeypatch.setattr(perishable, "_exact", lambda *args: None)
    solution = perishable.solve(data)
    assert solution == {"regular": [[1, 1]], "express": [[0, 0]], "objective_value": 18}
    assert perishable.evaluate(data, solution) == 18


@pytest.mark.parametrize("quantity", [-1, 1.0, True])
def test_order_counts_must_be_nonnegative_integers(quantity):
    data = _instance(1, [_item()], [[0], [0]])
    with pytest.raises(ValueError, match="integer"):
        perishable.evaluate(data, {"regular": [[quantity]], "express": [[0]]})
