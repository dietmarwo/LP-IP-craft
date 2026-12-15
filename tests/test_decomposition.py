"""Decomposition helpers on cases with known answers."""

import math
import random

import pytest

import lp_ip_craft as lp
from lp_ip_craft import decomposition as dec

INF = math.inf


BACKENDS = ["native", pytest.param("highspy", marks=pytest.mark.skipif(
    __import__("importlib").util.find_spec("highspy") is None, reason="highspy is not installed"))]


def newsvendor(penalty=3.0, demands=(2.0, 5.0, 8.0), probabilities=(0.3, 0.4, 0.3), unmet=True,
               backend="native"):
    """First stage x in [0, 10] at cost 1; recourse serves y <= x and pays
    ``penalty`` per unit of unmet demand u."""
    first = lp.Model(sense="minimize", objective=[1.0], lower=[0.0], upper=[10.0], kinds=["continuous"],
                     row_lower=[], row_upper=[], indptr=[0], indices=[], values=[])
    if unmet:
        recourse = lp.Model(sense="minimize", objective=[0.0, penalty], lower=[0.0, 0.0], upper=[INF, INF],
                            kinds=["continuous"] * 2, row_lower=[-INF, 0.0], row_upper=[0.0, INF],
                            indptr=[0, 1, 3], indices=[0, 0, 1], values=[1.0, 1.0, 1.0])
    else:
        recourse = lp.Model(sense="minimize", objective=[0.0], lower=[0.0], upper=[INF],
                            kinds=["continuous"], row_lower=[-INF, 0.0], row_upper=[0.0, INF],
                            indptr=[0, 1, 2], indices=[0, 0], values=[1.0, 1.0])
    scenarios = [
        dec.Scenario(p, technology=([0, 1, 1], [0], [-1.0]), row_lower=[-INF, d], row_upper=[0.0, INF])
        for p, d in zip(probabilities, demands)
    ]
    return first, dec.ScenarioRecourse(recourse, scenarios, 1, backend=backend)


@pytest.mark.parametrize("backend", BACKENDS)
def test_recourse_values_and_subgradients(backend):
    _, recourse = newsvendor(backend=backend)
    out = recourse.evaluate([4.0])
    assert out.feasible
    assert out.values == pytest.approx((0.0, 3.0, 12.0))
    assert out.value == pytest.approx(0.4 * 3 + 0.3 * 12)
    assert [g[0] for g in out.subgradients] == pytest.approx([0.0, -3.0, -3.0])
    assert recourse.evaluate_cold([4.0]) == pytest.approx(out.value)
    recourse.close()


@pytest.mark.parametrize("backend", BACKENDS)
@pytest.mark.parametrize("multi_cut", [True, False])
def test_benders_matches_the_extensive_form(multi_cut, backend):
    first, recourse = newsvendor(backend=backend)
    extensive = lp.solve(dec.extensive_form(first, recourse), backend="native")
    result = dec.benders(first, recourse, theta_lower=0.0, multi_cut=multi_cut, backend=backend)
    assert result.stop_reason == "optimal"
    assert result.upper_bound == pytest.approx(extensive.evaluation.objective, abs=1e-7)
    assert result.lower_bound == pytest.approx(result.upper_bound, abs=1e-6)
    # Newsvendor: critical ratio (3 - 1) / 3 puts x at the 0.7 quantile.
    assert result.x[0] == pytest.approx(5.0)
    recourse.close()


@pytest.mark.parametrize("backend", BACKENDS)
def test_benders_adds_farkas_feasibility_cuts(backend):
    first, recourse = newsvendor(unmet=False, backend=backend)
    result = dec.benders(first, recourse, theta_lower=0.0, backend=backend)
    assert result.feasibility_cuts >= 1
    assert result.stop_reason == "optimal"
    assert result.x[0] == pytest.approx(8.0)
    assert result.upper_bound == pytest.approx(8.0)
    recourse.close()


def test_benders_with_an_integer_master_solver():
    first, recourse = newsvendor(demands=(2.5, 5.5, 7.5))
    first = lp.Model(sense="minimize", objective=[1.0], lower=[0.0], upper=[10.0], kinds=["integer"],
                     row_lower=[], row_upper=[], indptr=[0], indices=[], values=[])

    def master(model):
        result = lp.solve(model, backend="native")
        return result.candidate, result.evaluation.objective, result.status == "optimal"

    result = dec.benders(first, recourse, theta_lower=0.0, master_solver=master)
    best = min(
        x + recourse.evaluate_cold([float(x)]) for x in range(11)
    )
    assert result.upper_bound == pytest.approx(best)
    assert float(result.x[0]).is_integer()
    recourse.close()


def test_budget_counterpart_matches_enumerated_worst_case():
    rng = random.Random(3)
    for trial in range(20):
        n = 5
        nominal = [rng.uniform(1, 5) for _ in range(n)]
        deviations = [rng.uniform(0, 2) for _ in range(n)]
        gamma = rng.randint(0, n)
        value = [rng.uniform(1, 4) for _ in range(n)]
        model = lp.Model(sense="maximize", objective=value, lower=[0.0] * n, upper=[1.0] * n,
                         kinds=["continuous"] * n, row_lower=[-INF], row_upper=[6.0],
                         indptr=[0, n], indices=list(range(n)), values=nominal)
        counterpart, mapping = dec.budget_counterpart(model, {0: (deviations, gamma)})
        result = lp.solve(counterpart, backend="native")
        assert result.status == "optimal"
        x = result.candidate[:n]
        worst = dec.worst_case_activity(range(n), nominal, deviations, gamma, x)
        assert worst <= 6.0 + 1e-6
        assert worst == pytest.approx(dec.enumerate_budget_worst_case(nominal, deviations, gamma, x))
        assert mapping.original_columns == n and 0 in mapping.z


def test_adversarial_loop_finds_a_robust_point():
    # Choose x in [0, 10] maximizing x subject to x * a <= 6 for every a in {1, 1.5, 2, 3}.
    family = [1.0, 1.5, 2.0, 3.0]

    def master(scenarios):
        return min([10.0] + [6.0 / a for a in scenarios])

    def worst(x):
        a = max(family)
        return a, max(0.0, a * x - 6.0)

    result = dec.adversarial_loop(master, worst)
    assert result.stop_reason == "robust" and result.x == pytest.approx(2.0)
    assert result.iterations == 2


def test_follower_check_requires_optimality():
    follower = lp.Model(sense="maximize", objective=[1.0, 2.0], lower=[0.0, 0.0], upper=[3.0, 3.0],
                        kinds=["continuous"] * 2, row_lower=[-INF], row_upper=[4.0],
                        indptr=[0, 2], indices=[0, 1], values=[1.0, 1.0])
    assert dec.follower_check(follower, [1.0, 3.0]).optimal
    plausible = dec.follower_check(follower, [3.0, 1.0])
    assert plausible.feasible and not plausible.optimal and plausible.gap == pytest.approx(2.0)
    assert not dec.follower_check(follower, [3.0, 3.0]).feasible


def test_invalid_inputs_are_rejected():
    _, recourse = newsvendor()
    with pytest.raises(ValueError):
        recourse.evaluate([1.0, 2.0])
    with pytest.raises(ValueError):
        dec.ScenarioRecourse(recourse.recourse, [dec.Scenario(0.5)], 1)
    with pytest.raises(ValueError):
        dec.worst_case_activity([0], [1.0], [1.0], 1.5, [1.0])
    recourse.close()


@pytest.mark.parametrize("seed", range(8))
def test_random_two_stage_programs_agree_with_the_extensive_form(seed):
    rng = random.Random(seed)
    n1, n2, m, scenarios = 3, 4, 3, 5
    first = lp.Model(sense="minimize", objective=[rng.uniform(0.5, 2) for _ in range(n1)], lower=[0.0] * n1,
                     upper=[5.0] * n1, kinds=["continuous"] * n1, row_lower=[], row_upper=[], indptr=[0],
                     indices=[], values=[])
    # Recourse: cover demand d with first-stage capacity plus expensive slack.
    indptr, indices, values = [0], [], []
    for r in range(m):
        cols = sorted(rng.sample(range(n2 - 1), 2)) + [n2 - 1]
        indices += cols
        values += [rng.uniform(0.5, 2) for _ in cols[:-1]] + [1.0]
        indptr.append(len(indices))
    recourse_model = lp.Model(sense="minimize", objective=[rng.uniform(0.1, 1) for _ in range(n2 - 1)] + [10.0],
                              lower=[0.0] * n2, upper=[INF] * (n2 - 1) + [INF], kinds=["continuous"] * n2,
                              row_lower=[0.0] * m, row_upper=[INF] * m, indptr=indptr, indices=indices,
                              values=values)
    items = []
    for _ in range(scenarios):
        tech_ptr, tech_idx, tech_val = [0], [], []
        for r in range(m):
            j = rng.randrange(n1)
            tech_idx.append(j)
            tech_val.append(rng.uniform(0.5, 1.5))
            tech_ptr.append(len(tech_idx))
        items.append(dec.Scenario(1 / scenarios, technology=(tech_ptr, tech_idx, tech_val),
                                  row_lower=[rng.uniform(1, 8) for _ in range(m)], row_upper=[INF] * m))
    recourse = dec.ScenarioRecourse(recourse_model, items, n1)
    extensive = lp.solve(dec.extensive_form(first, recourse), backend="native")
    result = dec.benders(first, recourse, theta_lower=0.0, max_iterations=300)
    assert result.stop_reason == "optimal"
    assert result.upper_bound == pytest.approx(extensive.evaluation.objective, rel=1e-6, abs=1e-6)
    recourse.close()
