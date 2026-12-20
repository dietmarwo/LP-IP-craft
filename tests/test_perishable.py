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


def test_starting_plan_is_copied_and_checked_with_no_search_time():
    data = _instance(1, [_item()], [[2], [2]])
    start = {"regular": ((1,),), "express": [[0]], "note": "from another solver"}
    solution = perishable.solve(data, time_limit=0, starting_plan=start)
    assert solution == {"regular": [[1]], "express": [[0]], "objective_value": 18}
    solution["express"][0][0] = 1
    assert start["express"] == [[0]]


@pytest.mark.parametrize("start, message", [
    ([], "must be a mapping"),
    ({"regular": [], "express": [[0]]}, "regular must contain"),
    ({"regular": [[True]], "express": [[0]]}, "must be an integer"),
    ({"regular": [[3]], "express": [[0]]}, "order capacity"),
    ({"regular": [[1]], "express": [[0]], "objective_value": 17}, "objective_value"),
])
def test_invalid_starting_plan_raises_even_with_no_search_time(start, message):
    data = _instance(1, [_item()], [[2], [2]])
    with pytest.raises(ValueError, match=message):
        perishable.solve(data, time_limit=0, starting_plan=start)


def test_search_can_improve_a_starting_plan(monkeypatch):
    data = _instance(1, [_item()], [[2], [2]])
    start = {"regular": [[1]], "express": [[0]]}
    monkeypatch.setattr(perishable, "_exact", lambda *args: None)
    solution = perishable.solve(data, starting_plan=start)
    assert solution == {"regular": [[2]], "express": [[0]], "objective_value": 16}
    assert perishable.evaluate(data, solution) == 16
    assert start == {"regular": [[1]], "express": [[0]]}


def test_incumbent_callback_observes_strictly_better_checked_copies():
    data = _instance(1, [_item()], [[2], [2]])
    start = {"regular": [[1]], "express": [[0]]}
    costs = []

    def record(plan):
        costs.append(perishable.evaluate(data, plan))
        plan["regular"][0][0] = 999

    solution = perishable.solve(data, starting_plan=start, on_incumbent=record)
    assert costs == [18, 16]
    assert solution["regular"] == [[2]]
    assert perishable.evaluate(data, solution) == 16


def test_lp_start_repairs_rounded_supplier_and_resolves_fixed_indicators():
    from types import SimpleNamespace

    data = _instance(1, [_item(lost=12), _item(lost=12)], [[2, 2], [2, 2]],
                     regular_capacity=[3],
                     suppliers=[{"fee": 7, "threshold": 2, "rebate": 3}])
    fixed = {"supplier": [[1]], "express": [0]}

    class Model:
        def solve(self, seconds, *, method, certify, fixed_indicators=None):
            assert seconds > 0
            assert method == "ipm"
            assert not certify
            if fixed_indicators is not None:
                assert fixed_indicators == fixed
            return SimpleNamespace(
                status="optimal", highs_seconds=0.0, highs_limit=seconds, express=[[0.0, 0.0]],
                express_indicators=[0.0],
                regular=[[0.6, 0.6]] if fixed_indicators is None else [[2.0, 1.0]],
                supplier_indicators=[[0.2 if fixed_indicators is None else 1.0]],
            )

        def indicators(self, plan):
            assert plan["regular"] == [[1, 1]]
            assert plan["objective_value"] == _replay(data, plan)
            return fixed

    costs = []
    out = perishable.lp_start(data, model=Model(),
                              on_incumbent=lambda plan: costs.append(_replay(data, plan)))
    assert out.plan["regular"] == [[2, 1]]
    assert [step.stage for step in out.solves] == ["relaxation", "fixed_indicators"]
    assert all(step.status == "optimal" and step.overrun_seconds >= 0 for step in out.solves)
    assert all(step.backend_limit_seconds == step.requested_seconds for step in out.solves)
    assert out.build_seconds == 0
    assert costs == [96, 66, 44]
    assert out.plan["objective_value"] == costs[-1] == perishable.evaluate(data, out.plan)
    assert perishable.solve(data, time_limit=0, starting_plan=out.plan) == out.plan


def test_lp_start_keeps_a_checked_plan_on_backend_failure():
    data = _instance(1, [_item()], [[2], [2]])
    starting_plan = {"regular": [[1]], "express": [[0]]}

    class Model:
        def solve(self, *_args, **_kwargs):
            raise RuntimeError("backend failed")

    out = perishable.lp_start(data, model=Model(), starting_plan=starting_plan)
    assert out.plan == {**starting_plan, "objective_value": 18}
    assert out.solves[0].status == "error"
    assert out.solves[0].error == "backend failed"
    assert out.solves[0].backend_seconds is None
    assert perishable.lp_start(data, time_limit=0, model=Model(), starting_plan=starting_plan).plan == out.plan


def test_lp_start_keeps_the_fallback_when_the_lp_cannot_represent_the_instance():
    # A valid instance whose path-weighted fee exceeds the exact binary64
    # integer range: evaluate and solve accept it, the LP build refuses it.
    data = _instance(2, [_item()], [[1]] * 6, express_fee=2**52)
    out = perishable.lp_start(data, 1.0)
    assert out.plan == perishable.solve(data, time_limit=0)
    assert out.solves == () and "binary64" in out.build_error


def test_subtree_mip_keeps_checked_gain_and_rejects_fractional_orders(monkeypatch):
    import sys
    from types import ModuleType, SimpleNamespace

    data = _instance(2, [_item(lost=12)], [[2]] * 6)
    start = perishable.solve(data, time_limit=0)

    class Subtree:
        def __init__(self, root, plan):
            self.root, self.plan = root, plan

        def solve(self, seconds, *, integer, starting_plan, certify):
            assert 0 < seconds <= 2 / 5
            assert integer and not certify
            assert starting_plan["regular"] == [[0]]
            return SimpleNamespace(status="time_limit", highs_limit=seconds, highs_seconds=0.,
                                   regular=[[2. if self.root == 2 else 1.5]], express=[[0.]])

        def lift(self, local):
            lifted = {name: [row.copy() for row in self.plan[name]] for name in local}
            for name in local:
                lifted[name][self.root] = local[name][0]
            lifted["objective_value"] = perishable.evaluate(data, lifted)
            return lifted

    module = ModuleType("lp_ip_craft.perishable_lp")
    module.build_subtree = lambda _data, root, plan: (Subtree(root, plan),
                                                      {"regular": [[0]], "express": [[0]]})
    monkeypatch.setitem(sys.modules, module.__name__, module)
    costs = []
    result = perishable.lp_fix_and_optimize(
        data, start, time_limit=2, subtree_days=1,
        on_incumbent=lambda plan: costs.append(_replay(data, plan)),
    )
    assert [step.root for step in result.solves] == [2, 1]
    assert [step.improved for step in result.solves] == [True, False]
    assert "fractional" in result.solves[-1].error
    assert result.plan["regular"] == [[0], [0], [2]]
    assert costs == [192, 160]
    assert perishable.evaluate(data, result.plan) == costs[-1]
    assert start["regular"] == [[0], [0], [0]]


def test_search_failure_keeps_starting_plan_after_partial_edits(monkeypatch):
    data = _instance(1, [_item()], [[2], [2]])
    start = {"regular": [[1]], "express": [[0]], "objective_value": 18}
    monkeypatch.setattr(perishable, "_exact", lambda *args: None)
    attempted = []

    def fail(plan, *_):
        attempted.append(True)
        plan.orders[0][0][0] = 99
        raise RuntimeError("optional improvement failed")

    monkeypatch.setattr(perishable, "_improve", fail)
    solution = perishable.solve(data, starting_plan=start)
    assert attempted == [True]
    assert solution == start
    assert perishable.evaluate(data, solution) == 18


def test_search_failure_keeps_most_recent_checked_improvement(monkeypatch):
    data = _instance(1, [_item()], [[2], [2]])
    monkeypatch.setattr(perishable, "_exact", lambda *args: None)
    attempted = []

    def fail_on_restart(plan, random, variant):
        attempted.append(variant)
        if variant:
            plan.orders[0][0][0] = 99
            raise RuntimeError("optional restart failed")
        plan.orders[0][0][0] = 2
        plan.objective = 16

    monkeypatch.setattr(perishable, "_improve", fail_on_restart)
    solution = perishable.solve(data)
    assert attempted == [0, 1]
    assert solution == {"regular": [[2]], "express": [[0]], "objective_value": 16}
    assert perishable.evaluate(data, solution) == 16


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


def test_regular_minimum_and_order_capacities_are_checked():
    data = _instance(2, [_item(minimum=2)], [[0]] * 6, regular_capacity=[2, 1],
                     express_capacity=[1, 1], cold_capacity=9)
    zero = [[0], [0], [0]]
    with pytest.raises(ValueError, match="illegal regular order"):
        perishable.evaluate(data, {"regular": [[1], [0], [0]], "express": zero})
    with pytest.raises(ValueError, match="order capacity"):
        perishable.evaluate(data, {"regular": [[3], [0], [0]], "express": zero})
    with pytest.raises(ValueError, match="order capacity"):
        perishable.evaluate(data, {"regular": zero, "express": [[2], [0], [0]]})
    assert perishable.evaluate(data, {"regular": [[2], [0], [0]], "express": zero}) > 0


def test_rebate_needs_the_supplier_threshold():
    # One pack: fee only. Two packs of two items: fee minus a rebate on both.
    data = _instance(1, [_item(), _item()], [[0, 0], [0, 0]], cold_capacity=9,
                     suppliers=[{"fee": 7, "threshold": 2, "rebate": 3}])
    one = perishable.evaluate(data, {"regular": [[1, 0]], "express": [[0, 0]]})
    two = perishable.evaluate(data, {"regular": [[1, 1]], "express": [[0, 0]]})
    # Each leaf: purchase 4 (+4), fee 7, rebate -6 on two packs; one unit
    # (two units) held and expired at 1 + 5 per unit.
    assert one == 2 * (4 + 7 + 6)
    assert two == 2 * (8 + 7 - 6 + 12)


def _replay(data, plan):
    """Independent path-by-path replay with absolute expiry days."""
    days, items = data["days"], data["items"]
    total = 0
    for leaf in range(1 << days):
        lots = [{age: units for age, units in enumerate(it["initial"])} for it in items]
        arriving, node, express_days = {}, 0, 0
        for day in range(days):
            regular, express = plan["regular"][node], plan["express"][node]
            packs = {}
            for j, it in enumerate(items):
                total += regular[j] * it["regular"] + express[j] * it["express"]
                if regular[j]:
                    key = (day + it["lead"], j)
                    arriving[key] = arriving.get(key, 0) + regular[j] * it["pack"]
                    packs[it["supplier"]] = packs.get(it["supplier"], 0) + regular[j]
            for s, count in packs.items():
                terms = data["suppliers"][s]
                total += terms["fee"] - (count * terms["rebate"] if count >= terms["threshold"] else 0)
            if any(express):
                total += data["express_fee"]
                express_days += 1
            assert express_days <= data["express_days"]
            bit = (leaf >> (days - 1 - day)) & 1
            for j, it in enumerate(items):
                fresh = arriving.pop((day, j), 0) + express[j] * it["pack"]
                end = day + len(it["initial"]) - 1
                lots[j][end] = lots[j].get(end, 0) + fresh
            assert sum(sum(l.values()) * it["volume"] for l, it in zip(lots, items)) <= data["cold_capacity"]
            for j, it in enumerate(items):
                need = data["demand"][2 * node + bit][j]
                for end in sorted(lots[j]):
                    sold = min(need, lots[j][end])
                    need -= sold
                    lots[j][end] -= sold
                total += need * it["lost"] + lots[j].pop(day, 0) * it["expire"]
                left = sum(lots[j].values())
                total += left * (it["hold"] + (it["expire"] if day == days - 1 else 0))
            node = 2 * node + bit + 1
    return total


@pytest.mark.parametrize("seed", range(12))
def test_solve_matches_an_independent_replay(seed):
    import random

    rng = random.Random(seed)
    days, width = rng.randint(1, 4), rng.randint(1, 3)
    items = [_item(initial=[rng.randint(0, 1) for _ in range(rng.randint(1, 3))],
                   pack=rng.randint(1, 2), lead=rng.randint(0, 2), minimum=rng.randint(0, 2),
                   regular=rng.randint(1, 5), express=rng.randint(5, 9),
                   supplier=rng.randint(0, 1), lost=rng.randint(3, 12))
             for _ in range(width)]
    demand = [[rng.randint(0, 3) for _ in range(width)] for _ in range(2 * ((1 << days) - 1))]
    data = _instance(days, items, demand, cold_capacity=12,
                     regular_capacity=[rng.randint(2, 8) for _ in range(days)],
                     express_capacity=[rng.randint(0, 3) for _ in range(days)],
                     suppliers=[{"fee": rng.randint(0, 6), "threshold": rng.randint(1, 4),
                                 "rebate": rng.randint(0, 2)} for _ in range(2)])
    zero = [[0] * width for _ in range((1 << days) - 1)]
    baseline = perishable.evaluate(data, {"regular": zero, "express": zero})
    assert baseline == _replay(data, {"regular": zero, "express": zero})
    plan = perishable.solve(data, time_limit=0.2, seed=seed)
    assert perishable.evaluate(data, plan) == plan["objective_value"] == _replay(data, plan)
    assert plan["objective_value"] <= baseline


@pytest.mark.parametrize("seed", range(10, 18))
def test_real_search_never_returns_worse_than_a_checked_start(seed):
    # Restarts from the zero policy are often worse than a good start; the
    # solver must only replace the start by a checked, strictly better plan.
    import copy
    import random

    rng = random.Random(seed)
    days, width = rng.randint(3, 5), rng.randint(2, 3)
    items = [_item(initial=[rng.randint(0, 1) for _ in range(rng.randint(1, 3))],
                   pack=rng.randint(1, 2), lead=rng.randint(0, 2), minimum=rng.randint(0, 2),
                   regular=rng.randint(1, 5), express=rng.randint(5, 9),
                   supplier=rng.randint(0, 1), lost=rng.randint(3, 12))
             for _ in range(width)]
    demand = [[rng.randint(0, 3) for _ in range(width)] for _ in range(2 * ((1 << days) - 1))]
    data = _instance(days, items, demand, cold_capacity=12,
                     regular_capacity=[rng.randint(2, 8) for _ in range(days)],
                     express_capacity=[rng.randint(0, 3) for _ in range(days)],
                     suppliers=[{"fee": rng.randint(0, 6), "threshold": rng.randint(1, 4),
                                 "rebate": rng.randint(0, 2)} for _ in range(2)])
    start = perishable.solve(data, time_limit=0.2, seed=seed + 100)
    before = copy.deepcopy((data, start))
    plan = perishable.solve(data, time_limit=0.2, seed=seed, starting_plan=start)
    assert (data, start) == before
    assert perishable.evaluate(data, plan) == plan["objective_value"] <= start["objective_value"]


@pytest.mark.parametrize("change, message", [
    (lambda d: d.pop("days"), "missing days"),
    (lambda d: d["items"][0].pop("lost"), "missing lost"),
    (lambda d: d.__setitem__("demand", 3), "demand must be a sequence"),
])
def test_malformed_instances_raise_value_error(change, message):
    data = _instance(1, [_item()], [[0], [0]])
    change(data)
    with pytest.raises(ValueError, match=message):
        perishable.solve(data, time_limit=0)
