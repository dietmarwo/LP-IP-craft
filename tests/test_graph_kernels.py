"""Generated tests for the opt-in graph kernels."""

import itertools
import random

import pytest

import lp_ip_craft as lp


def random_edges(n, density, seed):
    rng = random.Random(seed)
    return [(i, j) for i in range(n) for j in range(i) if rng.random() < density]


def chromatic_number(n, edges):
    adjacent = [set() for _ in range(n)]
    for i, j in edges:
        adjacent[max(i, j)].add(min(i, j))
    colour = [-1] * n

    def visit(v, used, k):
        if v == n:
            return True
        blocked = {colour[u] for u in adjacent[v]}
        for c in range(min(k, used + 1)):
            if c not in blocked:
                colour[v] = c
                if visit(v + 1, max(used, c + 1), k):
                    return True
        return False

    return next(k for k in range(1, n + 1) if visit(0, 0, k))


@pytest.mark.parametrize("n", [1, 5, 9, 14, 20])
@pytest.mark.parametrize("density", [0.15, 0.5, 0.85])
def test_colouring_matches_enumeration(n, density):
    edges = random_edges(n, density, n)
    model = lp.AssignmentModel(n, n, open_costs=[1] * n, conflicts=edges)
    result = lp.solve_assignment(model, mode="colouring_tabu")
    assert result.diagnostics["mode"] == "colouring_tabu"
    assert result.objective == model.check(result.assignment) == chromatic_number(n, edges)
    assert result.stop_reason == "proved"


@pytest.mark.parametrize("mode", ["colouring_tabu", "colouring"])
def test_colouring_planted_clique(mode):
    n, k = 70, 5
    edges = [(i, j) for i in range(n) for j in range(i) if i % k != j % k]
    model = lp.AssignmentModel(n, list(range(100, 100 + k)), open_costs=[1] * k, conflicts=edges)
    result = lp.solve_assignment(model, mode=mode)
    assert result.objective == model.check(result.assignment) == k
    assert result.diagnostics["lower_bound"] == k
    assert result.stop_reason == "proved"


def test_tabucol_improves_a_dsatur_start():
    n, k = 50, 4
    rng = random.Random(0)
    edges = [
        (i, j) for i, j in itertools.combinations(range(n), 2)
        if i % k != j % k and (j < k or rng.random() < 0.2)
    ]
    model = lp.AssignmentModel(n, n, open_costs=[1] * n, conflicts=edges)
    limits = lp.AssignmentLimits(time_limit_seconds=None, max_work=50_000)
    result = lp.solve_assignment(model, mode="colouring_tabu", limits=limits)
    assert result.trace[0].source == "dsatur" and result.trace[0].objective == 5
    assert result.diagnostics["iterations"] > 0
    assert result.objective == model.check(result.assignment) == k


def test_memetic_colouring_holds_feasible_start():
    edges = random_edges(125, 0.5, 12)
    model = lp.AssignmentModel(125, 125, open_costs=[1] * 125, conflicts=edges)
    limits = lp.AssignmentLimits(max_work=50_000, time_limit_seconds=None)
    tabu = lp.solve_assignment(model, mode="colouring_tabu", limits=limits)
    result = lp.solve_assignment(model, mode="colouring", limits=limits, start=tabu.assignment)
    assert model.check(result.assignment) == result.objective <= tabu.objective
    assert result.stop_reason != "proved"


def test_sparse_colouring_implicit_eligibility():
    n = 10_000
    edges = itertools.chain([(0, 1), (1, 2), (0, 2)], ((i - 1, i) for i in range(3, n)))
    model = lp.AssignmentModel(n, n, open_costs=[1] * n, conflicts=edges)
    result = lp.solve_assignment(model, mode="colouring")
    assert result.objective == model.check(result.assignment) == 3
    assert result.diagnostics["lower_bound"] == 3
    assert result.stop_reason == "proved"


@pytest.mark.parametrize("reverse_order", [False, True])
def test_sparse_colouring_clique_bound_uses_recent_colours(reverse_order):
    n, k = 8_300, 6
    edges = [
        *itertools.combinations(range(k), 2),
        *itertools.product(range(k, k + 20), range(k + 20, k + 40)),
    ]
    if reverse_order:
        edges = [(n - 1 - b, n - 1 - a) for a, b in reversed(edges)]
    model = lp.AssignmentModel(n, n, open_costs=[1] * n, conflicts=edges)
    limits = lp.AssignmentLimits(time_limit_seconds=None, max_work=30_000)
    result = lp.solve_assignment(model, mode="colouring", limits=limits)
    assert model.check(result.assignment) == result.objective == k
    assert result.diagnostics["lower_bound"] == k
    assert result.stop_reason == "proved"


def test_sparse_colouring_does_not_infer_a_clique_from_used_colours():
    n = 8_300
    edges = [(0, 1), (1, 2), (2, 3), (3, 4), (0, 4)]
    model = lp.AssignmentModel(n, n, open_costs=[1] * n, conflicts=edges)
    limits = lp.AssignmentLimits(time_limit_seconds=None, max_work=30_000)
    result = lp.solve_assignment(model, mode="colouring", limits=limits)
    assert model.check(result.assignment) == result.objective == 3
    assert result.diagnostics["lower_bound"] == 2
    assert result.stop_reason == "work_limit"


def test_colouring_rejects_non_graph_assignment():
    model = lp.AssignmentModel(3, 3, open_costs=[1] * 3, costs=[[1] * 3] * 3)
    with pytest.raises(ValueError, match="colouring"):
        lp.solve_assignment(model, mode="colouring")


@pytest.mark.parametrize("n", [10, 40, 125, 500, 2000])
def test_sparse_clique_matches_bitset(n):
    edges = random_edges(n, min(10 / n, 0.7), n)
    costs = [1] * n
    regular = lp.SelectionModel(costs, sense="maximize", clique_edges=edges)
    sparse = lp.SelectionModel(costs, sense="maximize", clique_edges=edges, clique_mode="sparse")
    bitset_result = lp.solve_selection(regular, limits=lp.SelectionLimits(time_limit_seconds=10))
    sparse_result = lp.solve_selection(sparse)
    assert bitset_result.stop_reason == sparse_result.stop_reason == "proved"
    assert sparse_result.objective == sparse.check(sparse_result.selected_ids) == bitset_result.objective


def test_sparse_clique_large_and_exact_with_fixed_vertices():
    n = 100_000
    clique = list(itertools.combinations(range(8), 2))
    edges = itertools.chain(clique, ((u, u + 1) for u in range(7, n - 1)))
    model = lp.SelectionModel(
        [1] * n, sense="maximize", clique_edges=edges, clique_mode="sparse",
        fixed={0: 1, 5: 0},
    )
    result = lp.solve_selection(model)
    assert result.objective == model.check(result.selected_ids) == result.bound == 7
    assert result.stop_reason == "proved"


def test_sparse_local_improvement_searches_neighbours_on_large_graphs():
    n = 2_001
    edges = list(itertools.combinations(range(4), 2)) + [(i, i + 4) for i in range(4)]
    model = lp.SelectionModel(
        [2] * 4 + [3] * 4 + [0] * (n - 8),
        sense="maximize", clique_edges=edges, clique_mode="sparse",
    )
    result = lp.solve_selection(model, limits=lp.SelectionLimits(clique_exact=False))
    assert result.objective == model.check(result.selected_ids) == 8
    assert result.stop_reason != "proved"


@pytest.mark.parametrize("seed", range(6))
def test_sparse_vertex_weights_match_enumeration(seed):
    rng = random.Random(seed)
    costs = [rng.randrange(20) / 3 for _ in range(14)]
    edges = random_edges(len(costs), 0.5, seed)
    model = lp.SelectionModel(costs, sense="maximize", clique_edges=edges, clique_mode="sparse")
    expected = max(sum(costs[v] for v in group) for group in cliques(len(costs), edges))
    result = lp.solve_selection(model)
    assert result.stop_reason == "proved"
    assert result.objective == model.check(result.selected_ids) == result.bound
    assert result.objective == pytest.approx(expected)


def cliques(n, edges):
    adjacency = {tuple(sorted(edge)) for edge in edges}
    return (
        group for k in range(n + 1) for group in itertools.combinations(range(n), k)
        if all(e in adjacency for e in itertools.combinations(group, 2))
    )


@pytest.mark.parametrize("seed", range(6))
def test_heuristic_edge_weights_against_enumeration(seed):
    rng = random.Random(seed)
    n = 9
    edges = random_edges(n, 0.65, seed)
    costs = [rng.randrange(6) for _ in range(n)]
    quadratic = [(i, j, rng.randrange(-8, 14)) for i, j in edges]
    quadratic += [(0, 0, -10), (0, 1, 2)]
    expected = max(
        sum(costs[v] for v in group) + sum(q for i, j, q in quadratic if i in group and j in group)
        for group in cliques(n, edges)
    )
    model = lp.SelectionModel(
        costs, sense="maximize", clique_edges=edges, clique_mode="sparse", quadratic=quadratic,
    )
    result = lp.solve_selection(model, limits=lp.SelectionLimits(time_limit_seconds=None))
    assert result.stop_reason != "proved"
    assert result.bound is None
    assert result.objective == model.check(result.selected_ids) == expected


def test_colouring_start_meets_bound_before_dsatur_runs_out_of_work():
    # A triangle needs nine units for the three greedy clique searches.
    model = lp.AssignmentModel(3, 3, open_costs=[1] * 3, conflicts=[(0, 1), (0, 2), (1, 2)])
    limits = lp.AssignmentLimits(time_limit_seconds=None, max_work=10)
    result = lp.solve_assignment(model, start=[0, 1, 2], limits=limits, mode="colouring")
    assert result.diagnostics["lower_bound"] == model.check(result.assignment) == 3
    assert result.stop_reason == "proved"
    cold = lp.solve_assignment(model, limits=limits, mode="colouring")
    assert cold.assignment is None
    assert cold.stop_reason == "work_limit"


@pytest.mark.parametrize("quadratic", [[], [(0, 1, 1.0)]])
def test_sparse_natural_finish_is_distinct_from_exhausting_work(quadratic):
    model = lp.SelectionModel(
        [1, 2, 3], sense="maximize", clique_edges=[(0, 1), (1, 2)],
        clique_mode="sparse", quadratic=quadratic,
    )
    for work, reason in [(10, "work_limit"), (1_000_000, "completed")]:
        limits = lp.SelectionLimits(max_work=work, time_limit_seconds=None, clique_exact=False)
        result = lp.solve_selection(model, start=[1, 2], limits=limits)
        assert result.stop_reason == reason
        assert result.bound is None
        assert model.check(result.selected_ids) == result.objective == 5
