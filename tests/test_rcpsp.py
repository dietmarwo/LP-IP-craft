"""Integer-time project scheduling (lp_ip_craft.rcpsp)."""
from itertools import product

import pytest
from lp_ip_craft.rcpsp import solve

# Two jobs of durations 2 and 3 share one unit of capacity between a
# zero-duration source and sink.
TWO = ([0, 2, 3, 0], [[0], [1], [1], [0]], [1], [(0, 1), (0, 2), (1, 3), (2, 3)])


def makespan(durations, demands, capacities, arcs, starts):
    """Independent check: precedence and per-period resource use."""
    ends = [s + d for s, d in zip(starts, durations)]
    assert all(ends[i] <= starts[j] for i, j in arcs)
    for r, cap in enumerate(capacities):
        for t in range(max(ends)):
            assert sum(q[r] for s, e, q in zip(starts, ends, demands) if s <= t < e) <= cap
    return max(ends)


def brute_force(durations, demands, capacities, arcs):
    horizon = sum(durations)
    best = horizon
    for starts in product(range(horizon + 1), repeat=len(durations)):
        try:
            best = min(best, makespan(durations, demands, capacities, arcs, starts))
        except AssertionError:
            pass
    return best


def test_readme_example():
    out = solve(*TWO, time_limit_seconds=1.0)
    assert out["status"] == "optimal"
    assert out["makespan"] == out["lower_bound"] == 5
    assert makespan(*TWO, out["starts"]) == 5
    assert out["workload_bound"] == 5 and out["critical_path_length"] == 3


@pytest.mark.parametrize("resources", [{}, dict(disjunctive_pairs=True), dict(unary_edges=True)])
@pytest.mark.parametrize("branching", ["bisect", "earliest", "conflict"])
@pytest.mark.parametrize("propagation", ["precedence", "timetable", "energetic", "energy_filter"])
def test_search_modes_reach_the_brute_force_optimum(branching, propagation, resources):
    # The structural bounds give 6 and the optimum is 7, so the search must
    # refute the deadline 6 (in every mode with the index schedule as start).
    project = ([1, 3, 3, 1], [[1, 0], [2, 0], [1, 2], [2, 1]], [2, 3], [(0, 1)])
    assert brute_force(*project) == 7
    out = solve(*project, heuristic="index", trials=0, branching=branching,
                propagation=propagation, descending=False, **resources)
    assert max(out["critical_path_length"], out["workload_bound"]) == 6
    assert out["status"] == "optimal" and out["makespan"] == out["lower_bound"] == 7
    assert makespan(*project, out["starts"]) == 7
    assert out["infeasible_deadlines"] and max(out["infeasible_deadlines"]) == 6


def test_limits_keep_the_checked_start_and_the_bound():
    out = solve(*TWO, start=[0, 3, 0, 5], node_limit=0, heuristic="index", trials=0)
    assert out["makespan"] == 5 and out["starts"] == [0, 3, 0, 5]
    out = solve(*TWO, time_limit_seconds=0.0)
    assert out["status"] == "time_limit" and out["starts"] is None and out["lower_bound"] == 5


@pytest.mark.parametrize("arguments,keywords", [
    (TWO, dict(start=[0, 0, 1, 4])),                       # overlapping jobs
    (([1, 1], [[0], [0]], [1], [(0, 1), (1, 0)]), {}),     # precedence cycle
    (([1], [[2]], [1], []), {}),                           # demand above capacity
    (TWO, dict(time_limit_seconds=-1.0)),
])
def test_invalid_input_is_rejected(arguments, keywords):
    with pytest.raises(ValueError):
        solve(*arguments, **keywords)


@pytest.mark.parametrize("key", ["heuristic", "propagation", "branching"])
def test_unknown_modes_are_rejected(key):
    with pytest.raises(ValueError, match=key):
        solve(*TWO, **{key: "fastest"})
