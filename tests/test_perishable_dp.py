from copy import deepcopy
from itertools import product
from random import Random
from time import monotonic

import pytest

from lp_ip_craft import _native, perishable, perishable_dp
from test_perishable import _replay


def _item(**overrides):
    return {
        "initial": [0, 0], "pack": 1, "volume": 1, "supplier": 0,
        "lead": 1, "minimum": 1, "regular": 4, "express": 7,
        "hold": 1, "expire": 3, "lost": 20, **overrides,
    }


def _instance(days, items, demand, **overrides):
    return {
        "days": days, "items": items, "demand": demand,
        "regular_capacity": [2] * days, "express_capacity": [1] * days,
        "cold_capacity": 3, "express_days": 1, "express_fee": 2,
        "suppliers": [{"fee": 0, "threshold": 0, "rebate": 0}], **overrides,
    }


def _zero(instance):
    return {mode: [[0] * len(instance["items"]) for _ in range((1 << instance["days"]) - 1)]
            for mode in ("regular", "express")}


def _oracle(instance, start, item_index):
    """Enumerate the coordinate's orders, checking feasibility by full replay."""
    item = instance["items"][item_index]
    pack_volume = item["pack"] * item["volume"]
    choices = []
    for node in range(len(start["regular"])):
        day = (node + 1).bit_length() - 1
        regular = [0]
        if day + item["lead"] < instance["days"]:
            regular.extend(range(max(1, item["minimum"]),
                                 instance["regular_capacity"][day] // pack_volume + 1))
        express = range(instance["express_capacity"][day] // pack_volume + 1)
        choices.append(tuple(product(regular, express)))

    candidate = {mode: [list(row) for row in start[mode]] for mode in ("regular", "express")}
    best = perishable.evaluate(instance, start)
    for node_choices in product(*choices):
        for node, (regular, express) in enumerate(node_choices):
            candidate["regular"][node][item_index] = regular
            candidate["express"][node][item_index] = express
        try:
            checked = perishable.evaluate(instance, candidate)
        except ValueError:
            continue
        independent = _replay(instance, candidate)
        assert checked == independent
        best = min(best, independent)
    return best


def _lead_one():
    return _instance(
        2, [_item(initial=[1, 1], volume=2, minimum=2)],
        [[1], [2], [1], [2], [3], [3]],
        regular_capacity=[6, 0], express_capacity=[0, 4], cold_capacity=6,
    )


def _lead_two():
    return _instance(
        3, [_item(lead=2)], [[0]] * 6 + [[1], [2], [1], [1], [2], [2], [0], [1]],
        regular_capacity=[1, 0, 0], express_capacity=[0, 0, 1], cold_capacity=2,
    )


def _rebate():
    return _instance(
        2, [_item(regular=1, hold=0, expire=0)], [[0]] * 6,
        regular_capacity=[4, 0], express_capacity=[0, 0], cold_capacity=4,
        suppliers=[{"fee": 1, "threshold": 2, "rebate": 3}],
    )


def _coordinates(stats):
    return [entry for sweep in stats["rounds"] for entry in sweep["coordinates"]]


@pytest.mark.parametrize("make_instance, regular, express", [
    (_lead_one, [2, 0, 0], [0, 0, 1]),
    (_lead_two, [1, 0, 0, 0, 0, 0, 0], [0, 0, 0, 0, 0, 1, 0]),
    (_rebate, [4, 0, 0], [0, 0, 0]),
])
def test_native_coordinate_matches_exhaustive_oracle(monkeypatch, make_instance, regular, express):
    data = make_instance()
    start = _zero(data)
    native = _native.perishable_item_dp
    native_calls = []

    def record_native(*args):
        outcome = native(*args)
        native_calls.append(outcome)
        return outcome

    monkeypatch.setattr(_native, "perishable_item_dp", record_native)
    best, stats = perishable_dp.improve(data, start, time_limit=2)

    assert native_calls
    assert perishable.evaluate(data, best) == _oracle(data, start, 0)
    assert best["regular"] == [[q] for q in regular]
    assert best["express"] == [[q] for q in express]
    assert stats["status"] == "coordinate_optimum"
    assert stats["accepted"] == 1
    assert all(entry["status"] == "complete" and entry["states"] > 0
               for entry in _coordinates(stats))


def test_pathwise_quota_counts_fixed_express_and_shares_its_fee():
    data = _instance(
        2, [_item(pack=2), _item(lead=0)],
        [[2, 0], [2, 0], [2, 0], [2, 0], [4, 1], [4, 1]],
        regular_capacity=[0, 0], express_capacity=[2, 3], cold_capacity=4, express_fee=5,
    )
    start = _zero(data)
    start["express"][2][1] = 1
    best, stats = perishable_dp.improve(data, start, time_limit=2)

    assert best["express"] == [[0, 0], [1, 0], [1, 1]]
    assert perishable.evaluate(data, best) == _oracle(data, start, 0)
    assert any(entry["item"] == 0 and entry["status"] == "complete"
               for entry in _coordinates(stats))
    with pytest.raises(ValueError, match="quota"):
        perishable.evaluate(data, {"regular": start["regular"], "express": [[1, 0], [0, 0], [0, 1]]})


def test_pending_deliveries_use_residual_cold_capacity_and_shared_supplier_rebate():
    data = _instance(
        2, [_item(regular=5), _item(initial=[0], lead=0, regular=1, express=1, lost=50)],
        [[0, 1], [0, 1], [2, 0], [2, 0], [2, 1], [2, 1]],
        regular_capacity=[4, 0], express_capacity=[0, 3], cold_capacity=3,
        suppliers=[{"fee": 8, "threshold": 3, "rebate": 4}],
    )
    start = _zero(data)
    start["regular"][0][1] = start["express"][2][1] = 1
    best, stats = perishable_dp.improve(data, start, time_limit=2)

    assert best["regular"] == [[2, 1], [0, 0], [0, 0]]
    assert best["express"] == start["express"]
    assert perishable.evaluate(data, best) == _oracle(data, start, 0)
    assert stats["accepted"] == 1
    with pytest.raises(ValueError, match="cold capacity"):
        perishable.evaluate(data, {**start, "regular": [[3, 1], [0, 0], [0, 0]]})


def test_callbacks_receive_strictly_better_checked_copies():
    data = _instance(2, [_item(), _item()], [[1, 1]] * 6, express_capacity=[2, 2])
    start = {mode: tuple(tuple(row) for row in matrix) for mode, matrix in _zero(data).items()}
    start_snapshot = deepcopy(start)
    data_snapshot = deepcopy(data)
    costs = []

    def record(plan):
        costs.append(perishable.evaluate(data, plan))
        plan["regular"][0][0] = 999
        plan["express"][0][1] = 999

    best, stats = perishable_dp.improve(data, start, time_limit=2, seed=23, on_incumbent=record)
    assert data == data_snapshot
    assert start == start_snapshot
    assert costs[0] == perishable.evaluate(data, start)
    assert costs[-1] == perishable.evaluate(data, best)
    assert all(a > b for a, b in zip(costs, costs[1:]))
    assert len(costs) == stats["accepted"] + 1 >= 3
    assert sum(sweep["gain"] for sweep in stats["rounds"]) == costs[0] - costs[-1]
    assert perishable_dp.improve(data, start, time_limit=2, seed=23) == (best, stats)


def test_equal_cost_changes_are_not_published():
    data = _instance(1, [_item(express=0, lost=0)], [[1], [1]], express_fee=0)
    start = {"regular": [[0]], "express": [[1]]}
    callbacks = []
    best, stats = perishable_dp.improve(data, start, time_limit=2, on_incumbent=callbacks.append)
    assert best == {**start, "objective_value": 0}
    assert callbacks == [best]
    assert stats["accepted"] == 0


@pytest.mark.parametrize("options, status", [
    ({"max_states": 0}, "state_limit"),
    ({"max_states": 1}, "state_limit"),
    ({"item_seconds": 0}, "item_wall_limit"),
])
def test_coordinate_limits_keep_checked_start(options, status):
    data = _lead_one()
    start = _zero(data)
    best, stats = perishable_dp.improve(data, start, time_limit=2, **options)
    assert best == {**start, "objective_value": perishable.evaluate(data, start)}
    assert stats["accepted"] == 0
    assert stats["status"] == "no_gain_with_limits"
    entries = _coordinates(stats)
    assert {entry["status"] for entry in entries} == {status}
    assert all(entry["states"] <= options.get("max_states", 0) for entry in entries)


def test_interrupted_coordinate_can_publish_a_checked_improvement():
    data = _lead_one()
    start = _zero(data)
    callbacks = []
    best, stats = perishable_dp.improve(
        data, start, time_limit=2, max_states=3, on_incumbent=callbacks.append,
    )
    assert perishable.evaluate(data, callbacks[0]) == perishable.evaluate(data, start)
    assert perishable.evaluate(data, best) < callbacks[0]["objective_value"]
    assert callbacks == [{**start, "objective_value": perishable.evaluate(data, start)}, best]
    entries = _coordinates(stats)
    assert stats["accepted"] == 1
    assert entries[0]["status"] == "state_limit"
    assert entries[0]["states"] == 3
    assert entries[0]["gain"] == callbacks[0]["objective_value"] - best["objective_value"]


@pytest.mark.parametrize("invalid_orders", [False, True])
def test_native_candidate_is_replayed_before_acceptance(monkeypatch, invalid_orders):
    data = _lead_one()
    start = _zero(data)
    native = _native.perishable_item_dp

    def wrong_result(*args):
        code, cost, states, orders = native(*args)
        assert code == 0
        if invalid_orders:
            orders[0] = 100
        return code, cost - 1, states, orders

    monkeypatch.setattr(_native, "perishable_item_dp", wrong_result)
    callbacks = []
    best, stats = perishable_dp.improve(data, start, time_limit=2, on_incumbent=callbacks.append)
    assert best == {**start, "objective_value": perishable.evaluate(data, start)}
    assert callbacks == [best]
    assert stats["accepted"] == 0
    assert {entry["status"] for entry in _coordinates(stats)} == {"verification_failed"}


def test_zero_case_limit_checks_start_and_never_calls_native(monkeypatch):
    data = _lead_one()
    start = _zero(data)
    callbacks = []

    def unexpected(*args):
        pytest.fail("Native search ran with zero case budget")

    monkeypatch.setattr(_native, "perishable_item_dp", unexpected)
    best, stats = perishable_dp.improve(data, start, time_limit=0, on_incumbent=callbacks.append)
    assert best == {**start, "objective_value": perishable.evaluate(data, start)}
    assert callbacks == [best]
    assert stats["status"] == "case_wall_limit"
    assert stats["rounds"] == []
    best["regular"][0][0] = 999
    assert start["regular"][0][0] == callbacks[0]["regular"][0][0] == 0
    with pytest.raises(ValueError, match="order capacity"):
        perishable_dp.improve(data, {**start, "regular": [[4], [0], [0]]}, time_limit=0)
    with pytest.raises(ValueError, match="objective_value"):
        perishable_dp.improve(data, {**start, "objective_value": -1}, time_limit=0)


def test_missing_native_keeps_checked_start(monkeypatch):
    data = _lead_one()
    start = _zero(data)
    monkeypatch.delattr(_native, "perishable_item_dp")
    best, stats = perishable_dp.improve(data, start, time_limit=2)
    assert best == {**start, "objective_value": perishable.evaluate(data, start)}
    assert stats == {"accepted": 0, "status": "native_unavailable", "rounds": []}


@pytest.mark.parametrize("item", [_item(lead=0), _item(lost=2**100), _item(initial=[0] * 9)])
def test_unsupported_coordinate_keeps_exact_checked_start(item):
    data = _instance(2, [item], [[1]] * 6)
    start = _zero(data)
    best, stats = perishable_dp.improve(data, start, time_limit=2)
    assert best == {**start, "objective_value": 8 * item["lost"]}
    assert stats["status"] == "unsupported"
    assert stats["accepted"] == 0


def _random_case(rng):
    days = rng.choice([1, 2, 2, 3, 3])
    count = rng.randint(1, 3)
    suppliers = [{"fee": rng.randint(0, 6), "threshold": rng.randint(0, 4),
                  "rebate": rng.randint(0, 5)} for _ in range(rng.randint(1, 2))]
    shared = rng.random() < 0.5
    items = [_item(initial=[rng.choice([0, 0, 1, 2]) for _ in range(rng.randint(1, 3))],
                   pack=rng.choice([1, 1, 2, 3]), volume=rng.choice([1, 1, 2]),
                   supplier=0 if shared else rng.randrange(len(suppliers)),
                   lead=rng.choice([1, 1, 2, 3, 4]), minimum=rng.randint(0, 3),
                   regular=rng.randint(0, 6), express=rng.randint(0, 8), hold=rng.randint(0, 2),
                   expire=rng.randint(0, 4), lost=rng.randint(0, 15))
             for _ in range(count)]
    demand = [[rng.choice([0, 1, 1, 2, 3]) for _ in range(count)]
              for _ in range(2 * ((1 << days) - 1))]
    data = _instance(days, items, demand, cold_capacity=rng.randint(2, 10),
                     regular_capacity=[rng.randint(0, 5) for _ in range(days)],
                     express_capacity=[rng.randint(0, 5) for _ in range(days)],
                     express_days=rng.randint(0, days), express_fee=rng.randint(0, 6),
                     suppliers=suppliers)
    try:
        perishable.evaluate(data, _zero(data))
    except ValueError:
        return None, None
    start = _zero(data)
    for _ in range(30):
        mode = rng.choice(("regular", "regular", "express"))
        node, i = rng.randrange(len(start[mode])), rng.randrange(count)
        old = start[mode][node][i]
        start[mode][node][i] += rng.randint(1, 2)
        try:
            perishable.evaluate(data, start)
        except ValueError:
            start[mode][node][i] = old
    return data, start


def _coordinate_choices(data, index):
    item = data["items"][index]
    pack_volume = item["pack"] * item["volume"]
    choices = []
    for node in range((1 << data["days"]) - 1):
        day = (node + 1).bit_length() - 1
        regular = [0]
        if day + item["lead"] < data["days"]:
            limit = min(data["regular_capacity"][day], data["cold_capacity"]) // pack_volume
            regular.extend(range(max(1, item["minimum"]), limit + 1))
        limit = min(data["express_capacity"][day], data["cold_capacity"]) // pack_volume
        choices.append([(r, e) for r in regular for e in range(limit + 1)])
    return choices


def test_random_tiny_sweeps_end_at_exhaustive_coordinate_optima():
    """Each item of a coordinate optimum is optimal with the others fixed."""
    rng = Random(20261220)
    checked = 0
    while checked < 300:
        data, start = _random_case(rng)
        if data is None:
            continue
        choices = [_coordinate_choices(data, i) for i in range(len(data["items"]))]
        sizes = [1] * len(choices)
        for size_index, rows in enumerate(choices):
            for row in rows:
                sizes[size_index] *= len(row)
        if max(sizes) > 600:
            continue
        checked += 1
        start_cost = perishable.evaluate(data, start)
        best, stats = perishable_dp.improve(data, start, time_limit=30)
        cost = perishable.evaluate(data, best)
        assert cost == best["objective_value"] <= start_cost
        assert stats["status"] == "coordinate_optimum", (data, start, stats)
        assert sum(sweep["gain"] for sweep in stats["rounds"]) == start_cost - cost
        for index, rows in enumerate(choices):
            candidate = {mode: [list(row) for row in best[mode]] for mode in ("regular", "express")}
            for orders in product(*rows):
                for node, (regular, express) in enumerate(orders):
                    candidate["regular"][node][index] = regular
                    candidate["express"][node][index] = express
                try:
                    other = perishable.evaluate(data, candidate)
                except ValueError:
                    continue
                assert other >= cost, (data, start, index, candidate)


def test_equal_cost_native_alternative_is_not_accepted(monkeypatch):
    # Express at the root costs nothing extra and sells nothing.
    data = _instance(1, [_item(express=0, lost=0, hold=0, expire=0)], [[0], [0]], express_fee=0)
    start = {"regular": [[0]], "express": [[0]]}
    native = _native.perishable_item_dp

    def alternative(*args):
        code, cost, states, orders = native(*args)
        assert code == 0 and orders == [0, 0]
        return code, cost, states, [0, 1]

    monkeypatch.setattr(_native, "perishable_item_dp", alternative)
    callbacks = []
    best, stats = perishable_dp.improve(data, start, time_limit=2, on_incumbent=callbacks.append)
    assert perishable.evaluate(data, {"regular": [[0]], "express": [[1]]}) == 0
    assert best == {**start, "objective_value": 0}
    assert callbacks == [best]
    assert stats["accepted"] == 0
    assert stats["status"] == "coordinate_optimum"


def test_native_search_stops_at_its_millisecond_limit():
    rng = Random(7)
    days, config, prices = 10, [], []
    for node in range((1 << days) - 1):
        day = (node + 1).bit_length() - 1
        regular_cap = 12 if day + 2 < days else 0
        config += [1 << (days - day), 200, rng.randint(0, 25), rng.randint(0, 25),
                   regular_cap, 6, 0, 0, 0, 0]
        prices += [3 * q for q in range(regular_cap + 1)]
    settings = [1, 850_000, 5, 2, 1, 0, days, 5, 3, 20, 1, 1]
    started = monotonic()
    code, cost, states, orders = _native.perishable_item_dp(settings, config, prices, [3, 0, 0, 0, 0])
    assert monotonic() - started < 0.5
    assert code == 2
    assert 0 < states < 850_000
    assert cost is None and orders == []


def test_improvement_found_at_case_deadline_is_replayed_in_reserve(monkeypatch):
    data = _lead_one()
    start = _zero(data)
    clock = [0.0]
    monkeypatch.setattr(perishable_dp, "monotonic", lambda: clock[0])
    native = _native.perishable_item_dp

    def search_until_limit(settings, *args):
        code, cost, states, orders = native(settings, *args)
        assert code == 0
        clock[0] += settings[0] / 1000
        return 2, cost, states, orders

    monkeypatch.setattr(_native, "perishable_item_dp", search_until_limit)
    best, stats = perishable_dp.improve(data, start, time_limit=1.0)
    assert perishable.evaluate(data, best) < perishable.evaluate(data, start)
    assert stats["accepted"] == 1
    assert _coordinates(stats)[0]["status"] == "item_wall_limit"
    assert stats["status"] == "case_wall_limit"
