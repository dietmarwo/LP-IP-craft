"""Selection and assignment kernels against enumeration and their checkers."""

import itertools
import math
import random

import pytest

import lp_ip_craft as lp


def enumerate_selection(n, costs, rows, conflicts, maximize, quadratic=()):
    best = None
    for bits in itertools.product((0, 1), repeat=n):
        if any(bits[i] and bits[j] for i, j in conflicts):
            continue
        ok = all(
            row.lower - 1e-9 <= sum(a * bits[j] for j, a in zip(row.indices, row.values)) <= row.upper + 1e-9
            for row in rows
        )
        if not ok:
            continue
        value = sum(c * b for c, b in zip(costs, bits)) + sum(q * bits[i] * bits[j] for i, j, q in quadratic)
        if best is None or (value > best if maximize else value < best):
            best = value
    return best


@pytest.mark.parametrize("seed", range(40))
def test_selection_matches_enumeration(seed):
    rng = random.Random(seed)
    n = rng.randint(3, 11)
    costs = [rng.randint(-5, 12) for _ in range(n)]
    rows = []
    for _ in range(rng.randint(0, 3)):
        cols = sorted(rng.sample(range(n), rng.randint(1, n)))
        vals = [rng.randint(-2, 6) for _ in cols]
        rhs = rng.randint(0, 10)
        rows.append(rng.choice([lp.Row(cols, vals, upper=rhs), lp.Row(cols, vals, lower=rhs - 6),
                                lp.Row(cols, vals, lower=rhs - 3, upper=rhs + 2)]))
    conflicts = {tuple(sorted(rng.sample(range(n), 2))) for _ in range(rng.randint(0, n))}
    quadratic = [(*sorted(rng.sample(range(n), 2)), rng.randint(-4, 4)) for _ in range(rng.randint(0, 3))]
    maximize = seed % 2 == 0
    model = lp.SelectionModel(costs, sense="maximize" if maximize else "minimize", rows=rows,
                              conflicts=conflicts, quadratic=quadratic, ids=[10 + 3 * i for i in range(n)])
    expected = enumerate_selection(n, costs, rows, conflicts, maximize, quadratic)
    result = lp.solve_selection(model, seed=seed, limits=lp.SelectionLimits(time_limit_seconds=None, max_work=300_000))
    if expected is None:
        assert result.status == "no_incumbent"
        return
    assert result.status == "feasible"
    assert model.check(result.selected_ids) == result.objective
    assert result.objective == expected


def test_clique_mode_proves_and_reports_the_bound():
    rng = random.Random(4)
    n = 18
    edges = [(i, j) for i in range(n) for j in range(i + 1, n) if rng.random() < 0.6]
    weights = [rng.randint(1, 5) for _ in range(n)]
    model = lp.SelectionModel(weights, sense="maximize", clique_edges=edges)
    result = lp.solve_selection(model, limits=lp.SelectionLimits(time_limit_seconds=10.0))
    assert result.stop_reason == "proved"
    assert result.bound == result.objective
    adjacency = {frozenset(e) for e in edges}
    best = 0
    for mask in range(1 << n):
        members = [v for v in range(n) if mask >> v & 1]
        if all(frozenset((a, b)) in adjacency for a, b in itertools.combinations(members, 2)):
            best = max(best, sum(weights[v] for v in members))
    assert result.objective == best
    chosen = result.selected_ids
    assert all(frozenset((a, b)) in adjacency for a, b in itertools.combinations(chosen, 2))


def test_fractional_bitset_clique_enters_exact_search():
    rng = random.Random(8)
    n = 13
    edges = {e for e in itertools.combinations(range(n), 2) if rng.random() < 0.5}
    weights = [rng.randrange(28) / 3 for _ in range(n)]
    optimum = max(
        math.fsum(weights[v] for v in group)
        for size in range(n + 1)
        for group in itertools.combinations(range(n), size)
        if all(e in edges for e in itertools.combinations(group, 2))
    )
    model = lp.SelectionModel(weights, sense="maximize", clique_edges=edges)
    result = lp.solve_selection(
        model, limits=lp.SelectionLimits(time_limit_seconds=None, max_work=10_000),
    )
    assert result.stop_reason == "proved"
    assert result.diagnostics["clique_nodes"] > 0
    assert model.check(result.selected_ids) == result.objective == result.bound == optimum


def test_selection_start_survives_and_reports_infeasible_starts():
    model = lp.SelectionModel([5, 4, 3], sense="maximize", rows=[lp.Row([0, 1, 2], [3, 2, 2], upper=4)],
                              conflicts=[(1, 2)], ids=[1, 2, 3])
    kept = lp.solve_selection(model, start=[2], limits=lp.SelectionLimits(time_limit_seconds=None, max_work=0))
    assert kept.diagnostics["start_feasible"] and kept.objective >= 4
    bad = lp.solve_selection(model, start=[2, 3], limits=lp.SelectionLimits(time_limit_seconds=None, max_work=0))
    assert not bad.diagnostics["start_feasible"] and bad.diagnostics["start_violation"]
    with pytest.raises(ValueError):
        model.check([2, 3])


def test_from_model_turns_pair_rows_into_conflicts():
    model = lp.Model(sense="maximize", objective=[3, 2, 2], lower=[0] * 3, upper=[1] * 3, kinds=["binary"] * 3,
                     row_lower=[-math.inf, -math.inf], row_upper=[1, 4], indptr=[0, 2, 5],
                     indices=[0, 1, 0, 1, 2], values=[1, 1, 2, 2, 3])
    selection = lp.SelectionModel.from_model(model)
    result = lp.solve_selection(selection, limits=lp.SelectionLimits(time_limit_seconds=None, max_work=50_000))
    # {0, 2} and {1, 2} weigh 5 > 4, and 0 and 1 conflict: the optimum is {0}.
    assert result.objective == 3.0
    report = lp.analyze_binary(model)
    assert report.selection_ok and not report.partition_ok
    assert report.row_kinds["conflict"] == 1 and report.row_kinds["knapsack"] == 1


@pytest.mark.parametrize("seed", range(30))
def test_assignment_matches_enumeration(seed):
    rng = random.Random(1000 + seed)
    n, m = rng.randint(2, 5), rng.randint(1, 3)
    kwargs = {}
    if rng.random() < 0.6:
        kwargs["weights"] = [[rng.randint(0, 5)] for _ in range(n)]
        kwargs["capacities"] = [[rng.randint(3, 9)] for _ in range(m)]
    if rng.random() < 0.5:
        kwargs["costs"] = [[rng.randint(-3, 8) for _ in range(m)] for _ in range(n)]
    if rng.random() < 0.4:
        kwargs["optional"] = [rng.random() < 0.5 for _ in range(n)]
    if rng.random() < 0.5:
        kwargs["open_costs"] = [rng.randint(0, 6) for _ in range(m)]
    if rng.random() < 0.5:
        kwargs["conflicts"] = [tuple(rng.sample(range(n), 2)) for _ in range(rng.randint(1, n))]
    if rng.random() < 0.4:
        kwargs["pair_weights"] = [(*rng.sample(range(n), 2), rng.randint(-5, 5)) for _ in range(3)]
    sense = "maximize" if seed % 3 == 0 else "minimize"
    model = lp.AssignmentModel(n, [100 + b for b in range(m)], sense=sense, **kwargs)
    best = None
    for choice in itertools.product([None, *(100 + b for b in range(m))], repeat=n):
        try:
            value = model.check(list(choice))
        except ValueError:
            continue
        if best is None or (value > best if sense == "maximize" else value < best):
            best = value
    expected = best
    result = lp.solve_assignment(model, seed=seed, limits=lp.AssignmentLimits(time_limit_seconds=None, max_work=300_000))
    if expected is None:
        assert result.status == "no_incumbent"
        return
    assert model.check(list(result.assignment)) == result.objective
    assert result.objective == expected


def test_assignment_modes_and_product_objective():
    # Graph colouring of a 5-cycle: three colours.
    cycle = lp.AssignmentModel(5, 5, open_costs=[1] * 5, conflicts=[(i, (i + 1) % 5) for i in range(5)])
    result = lp.solve_assignment(cycle, limits=lp.AssignmentLimits(time_limit_seconds=None, max_work=2_000_000))
    assert result.diagnostics["mode"] == "bin_count" and result.objective == 3.0
    # A permutation with a product objective (sum A)(sum B) + sum C.
    rng = random.Random(9)
    n = 5
    a = [[rng.randint(1, 9) for _ in range(n)] for _ in range(n)]
    b = [[rng.randint(1, 9) for _ in range(n)] for _ in range(n)]
    c = [[rng.randint(0, 9) for _ in range(n)] for _ in range(n)]
    model = lp.AssignmentModel(n, n, costs=c, weights=[[1]] * n, capacities=[[1]] * n, product=(a, b))
    best = min(
        sum(a[i][p[i]] for i in range(n)) * sum(b[i][p[i]] for i in range(n)) + sum(c[i][p[i]] for i in range(n))
        for p in itertools.permutations(range(n))
    )
    result = lp.solve_assignment(model, limits=lp.AssignmentLimits(time_limit_seconds=None, max_work=1_000_000))
    assert result.objective == best
    # Groups with minimum and maximum sizes and dense same-bin weights.
    weights = [[0 if i == j else abs(i - j) for j in range(6)] for i in range(6)]
    groups = lp.AssignmentModel(6, 2, sense="maximize", weights=[[1]] * 6, capacities=[[3], [3]],
                                min_loads=[[3], [3]], pair_matrix=weights)
    result = lp.solve_assignment(groups, limits=lp.AssignmentLimits(time_limit_seconds=None, max_work=500_000))
    sizes = sorted(len(v) for v in result.bins().values())
    assert sizes == [3, 3] and groups.check(list(result.assignment)) == result.objective


def test_assignment_rejects_bad_input_and_keeps_a_feasible_start():
    with pytest.raises(ValueError):
        lp.AssignmentModel(2, [7, 7])
    with pytest.raises(ValueError):
        lp.AssignmentModel(2, 2, pair_matrix=[[0, 1], [2, 0]])
    model = lp.AssignmentModel(2, [7, 8], costs=[[1, 5], [5, 1]])
    kept = lp.solve_assignment(model, start=[8, 7], limits=lp.AssignmentLimits(time_limit_seconds=None, max_work=0))
    assert kept.diagnostics["start_feasible"] and kept.objective <= 10


def test_knapsack_with_conflicts_beats_the_ratio_greedy():
    # Regression: the search used to stall below a plain profit/weight greedy.
    rng = random.Random(77)
    n = 300
    w = [rng.randint(10, 100) for _ in range(n)]
    p = [max(1, x + rng.randint(-10, 10)) for x in w]
    edges = sorted({tuple(sorted(rng.sample(range(n), 2))) for _ in range(900)})
    capacity = sum(w) // 10
    adjacent = {i: set() for i in range(n)}
    for a, b in edges:
        adjacent[a].add(b)
        adjacent[b].add(a)
    chosen, load = set(), 0
    for i in sorted(range(n), key=lambda i: -p[i] / w[i]):
        if load + w[i] <= capacity and not adjacent[i] & chosen:
            chosen.add(i)
            load += w[i]
    greedy = sum(p[i] for i in chosen)
    model = lp.SelectionModel(p, sense="maximize", rows=[lp.Row(range(n), w, upper=capacity)], conflicts=edges)
    result = lp.solve_selection(model, seed=1, limits=lp.SelectionLimits(time_limit_seconds=None, max_work=3_000_000))
    assert result.objective >= greedy
    assert result.diagnostics["perturbations"] > 10
