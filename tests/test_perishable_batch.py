import runpy
import sys
from random import Random
from threading import Event, Thread

import pytest

from lp_ip_craft import _native, perishable
from test_perishable import _instance, _item, _replay


def test_generated_batch_matches_independent_paths_and_uses_native(monkeypatch):
    rng = Random(7123)
    days, nodes = 4, 15
    items = [_item(initial=[1], minimum=2),
             _item(initial=[1, 2], pack=2, lead=1, supplier=1),
             _item(initial=[2, 0, 1], lead=2, regular=1)]
    data = _instance(days, items, [[rng.randrange(7) for _ in items] for _ in range(2 * nodes)],
                     cold_capacity=100, regular_capacity=[20] * days,
                     express_capacity=[20] * days, express_days=2,
                     suppliers=[{"fee": 2, "threshold": 2, "rebate": 8},
                                {"fee": 3, "threshold": 3, "rebate": 2}])
    policies = []
    for i in range(24):
        regular, express = [], []
        for node in range(nodes):
            day = (node + 1).bit_length() - 1
            regular.append(tuple(rng.choice((0, 2, 3)) if day + item["lead"] < days else 0
                                 for item in items))
            express.append(tuple(rng.randrange(3) if day % 2 == i % 2 else 0 for _ in items))
        policies.append({"regular": regular, "express": tuple(express), "extra": i})
    expected = [_replay(data, policy) for policy in policies]
    assert len(set(expected)) == len(policies)
    for policy, cost in zip(policies, expected):
        assert perishable.evaluate(data, policy) == cost
        policy["objective_value"] = cost

    def unexpected_python_replay(*_args):
        pytest.fail("a representable, feasible policy used Python replay")

    monkeypatch.setattr(perishable, "_evaluate", unexpected_python_replay)
    for workers in (1, 2, 4, 10**40):
        assert perishable.evaluate_batch(data, iter(policies), workers=workers) == expected


@pytest.mark.parametrize("workers", [0, -1, True, 1.0, None])
def test_batch_rejects_invalid_workers(workers):
    with pytest.raises(ValueError, match="workers must be an integer >= 1"):
        perishable.evaluate_batch(_instance(0, [], []), [], workers=workers)


def test_batch_empty_zero_day_and_zero_width():
    empty = _instance(0, [_item()], [])
    assert perishable.evaluate_batch(empty, []) == []
    assert perishable.evaluate_batch(empty, [{"regular": [], "express": []}]) == [0]
    no_items = _instance(2, [], [[]] * 6)
    policy = {"regular": [[]] * 3, "express": [[]] * 3}
    assert perishable.evaluate_batch(no_items, [policy, policy], workers=4) == [0, 0]


def test_batch_reports_first_invalid_policy_like_scalar():
    data = _instance(1, [_item()], [[0], [0]])
    regular = {"regular": [[1]], "express": [[0]]}
    infeasible = {**regular, "regular": [[3]]}
    malformed = {**regular, "regular": [[True]]}
    wrong_claim = {**regular, "objective_value": "20"}
    for invalid in (infeasible, malformed, wrong_claim):
        with pytest.raises(ValueError) as scalar:
            perishable.evaluate(data, invalid)
        with pytest.raises(ValueError) as batch:
            perishable.evaluate_batch(data, [regular, invalid, {}], workers=2)
        assert str(batch.value) == str(scalar.value)

    replay = perishable._BatchReplay(perishable._Problem(data))
    cost = perishable.evaluate(data, regular)
    assert replay.evaluate([regular, infeasible, malformed, wrong_claim, regular],
                           workers=2, allow_infeasible=True) == [cost, None, None, None, cost]


def test_batch_snapshots_reused_policy_from_iterator():
    data = _instance(1, [_item()], [[0], [0]])
    policy = {"regular": [[0]], "express": [[0]], "objective_value": 0}

    def policies():
        yield policy
        policy["regular"][0][0] = 1
        policy["objective_value"] = perishable.evaluate(data, {"regular": [[1]], "express": [[0]]})
        yield policy

    assert perishable.evaluate_batch(data, policies(), workers=2) == [0, 20]


def test_batch_retains_exact_signed_costs_and_unbounded_integer_fallback():
    u64_max = (1 << 64) - 1
    data = _instance(1, [_item(volume=0, regular=0, expire=0, hold=0)], [[0], [0]],
                     suppliers=[{"fee": 0, "threshold": 2, "rebate": u64_max}])
    quantities = [0, 3, u64_max + 1, 1, u64_max, 2]
    policies = [{"regular": [[q]], "express": [[0]]} for q in quantities]
    expected = [0, -6 * u64_max, -2 * (u64_max + 1) * u64_max,
                0, -2 * u64_max**2, -4 * u64_max]
    assert perishable.evaluate_batch(data, policies, workers=4) == expected
    assert expected == [perishable.evaluate(data, policy) for policy in policies]
    big_data = _instance(1, [_item(lost=u64_max + 1)], [[2], [3]])
    assert perishable.evaluate_batch(big_data, policies[:1]) == [5 * (u64_max + 1)]


def test_sparse_batch_matches_full_policies_and_isolates_bad_edits(monkeypatch):
    data = _instance(2, [_item(volume=0), _item(lead=1)], [[1, 1]] * 6)
    problem = perishable._Problem(data)
    base = perishable._zero(problem)
    candidates = [[], [(0, 0, 1, 1), (1, 2, 0, 2)],
                  [(0, 0, 1, 1), (0, 0, 1, 2)], [(0, 2, 1, 1)],
                  [(2, 0, 0, 1)], [(0, -1, 0, 1)], [(0, 3, 0, 1)],
                  [(0, 1, 2, 1)], [(False, 0, 0, 1)], [(0, 0, 0, -1)],
                  [(0, 0, 0, None)], [(0, 0, 0, 2**64)], [(1, 1, 0, 1)]]
    valid = (0, 1, 2, 11, 12)
    expected = [None] * len(candidates)
    for index in valid:
        orders = perishable._zero(problem)
        for mode, node, item, quantity in candidates[index]:
            orders[mode][node][item] = quantity
        expected[index] = perishable.evaluate(data, {"regular": orders[0], "express": orders[1]})

    seen = []
    scalar = perishable._evaluate

    def record(problem, orders):
        seen.append(orders[0][0][0])
        return scalar(problem, orders)

    monkeypatch.setattr(perishable, "_evaluate", record)
    replay = perishable._BatchReplay(problem)
    for workers in (1, 4):
        assert replay.evaluate_replacements(base, candidates, workers=workers) == expected
    assert seen == [2**64, 2**64]
    assert base == perishable._zero(problem)


def test_sparse_batch_preserves_order_across_native_windows():
    days, nodes = 9, 511
    data = _instance(days, [_item(volume=0)] * 3, [[0, 0, 0]] * (2 * nodes))
    problem = perishable._Problem(data)
    base = perishable._zero(problem)
    changed = perishable._zero(problem)
    changed[0][0][1] = 1
    cost = perishable.evaluate(data, {"regular": changed[0], "express": changed[1]})
    candidates = [[(0, 0, 1, i % 2)] for i in range(180)]
    expected = [cost if i % 2 else 0 for i in range(180)]
    candidates[173] = [(0, nodes, 0, 1)]
    expected[173] = None
    replay = perishable._BatchReplay(problem)
    assert replay.evaluate_replacements(base, candidates, workers=4) == expected

    base[0][0][0] = 2**64
    base_cost = perishable.evaluate(data, {"regular": base[0], "express": base[1]})
    assert replay.evaluate_replacements(base, [[], [(0, 0, 0, 0)]], workers=2) == [base_cost, 0]


def test_native_replay_detaches_python_interpreter():
    days, nodes = 6, 63
    data = _instance(days, [_item(initial=[0] * 1024)], [[0]] * (2 * nodes))
    replay = _native._PerishableBatch(perishable._Problem(data))
    zero = [[0]] * nodes
    policies = [(zero, zero)] * 384
    ready, start, observed = Event(), Event(), Event()

    def observe():
        ready.set()
        start.wait()
        observed.set()

    observer = Thread(target=observe)
    observer.start()
    original = sys.getswitchinterval()
    try:
        assert ready.wait(10)
        sys.setswitchinterval(60)
        start.set()
        assert replay.evaluate(policies, 1) == [(0, False)] * len(policies)
        assert observed.is_set()
    finally:
        sys.setswitchinterval(original)
        start.set()
        observer.join()


def test_standalone_scalar_module_retains_python_fallback():
    module = runpy.run_path(perishable.__file__)
    data = _instance(1, [_item()], [[1], [2]])
    plan = {"regular": [[1]], "express": [[0]]}
    assert module["_native"] is None
    assert module["evaluate_batch"](data, [plan]) == [perishable.evaluate(data, plan)]


def test_python_sparse_replay_rejects_out_of_range_edits(monkeypatch):
    monkeypatch.setattr(_native, "_PerishableBatch", None, raising=False)
    data = _instance(2, [_item()], [[1]] * 6)
    problem = perishable._Problem(data)
    replay = perishable._BatchReplay(problem)
    assert replay.native is None
    base = perishable._zero(problem)
    candidates = [[(0, -1, 0, 1)], [(0, 3, 0, 1)], [(1, 0, -1, 1)], [(2, 0, 0, 1)],
                  [(0, 0, 0, -1)], [(1, 2, 0, 1)]]
    changed = perishable._zero(problem)
    changed[1][2][0] = 1
    expected = perishable.evaluate(data, {"regular": changed[0], "express": changed[1]})
    assert replay.evaluate_replacements(base, candidates) == [None] * 5 + [expected]


def test_native_and_scalar_replay_agree_on_feasibility_of_generated_policies():
    # Native results are trusted for both costs and rejections when infeasible
    # policies are allowed, so every rule must match scalar replay.
    rng = Random(90210)
    checked = rejected = 0
    for _ in range(40):
        days = rng.randint(1, 3)
        nodes = (1 << days) - 1
        items = [_item(initial=[rng.randrange(3) for _ in range(rng.randint(1, 3))],
                       pack=rng.randint(1, 2), volume=rng.randint(0, 2),
                       supplier=rng.randrange(2), lead=rng.randint(0, days),
                       minimum=rng.randint(0, 3), lost=rng.randint(0, 9))
                 for _ in range(rng.randint(1, 3))]
        data = _instance(days, items, [[rng.randrange(4) for _ in items] for _ in range(2 * nodes)],
                         cold_capacity=rng.randint(2, 12),
                         regular_capacity=[rng.randint(2, 8) for _ in range(days)],
                         express_capacity=[rng.randint(1, 6) for _ in range(days)],
                         express_days=rng.randint(0, 2),
                         suppliers=[{"fee": rng.randrange(4), "threshold": rng.randrange(4),
                                     "rebate": rng.randrange(6)} for _ in range(2)])
        policies = [{"regular": [[rng.choice((0, 0, 1, 2, 3)) for _ in items] for _ in range(nodes)],
                     "express": [[rng.choice((0, 0, 0, 1)) for _ in items] for _ in range(nodes)]}
                    for _ in range(12)]
        expected = []
        for policy in policies:
            try:
                expected.append(perishable.evaluate(data, policy))
            except ValueError:
                expected.append(None)
        replay = perishable._BatchReplay(perishable._Problem(data))
        assert replay.native is not None
        assert replay.evaluate(policies, workers=2, allow_infeasible=True) == expected
        checked += len(policies)
        rejected += expected.count(None)
    assert 0 < rejected < checked


def test_native_overflow_retries_in_python_for_every_batch_path():
    u64_max = (1 << 64) - 1
    data = _instance(1, [_item(volume=0, regular=0, expire=0, hold=0)], [[0], [0]],
                     suppliers=[{"fee": 0, "threshold": 2, "rebate": u64_max}])
    policies = [{"regular": [[q]], "express": [[0]]} for q in (u64_max, 2)]
    expected = [perishable.evaluate(data, policy) for policy in policies]
    assert expected[0] < -(1 << 127)
    replay = perishable._BatchReplay(perishable._Problem(data))
    assert replay.native is not None
    assert replay.evaluate(policies, workers=2, allow_infeasible=True) == expected
    base = perishable._zero(replay.problem)
    assert replay.evaluate_replacements(base, [[(0, 0, 0, u64_max)], [(0, 0, 0, 2)]],
                                        workers=2) == expected
