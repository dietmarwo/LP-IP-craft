"""Check serial open MIP decisions against independent rational vertices."""
from fractions import Fraction
from itertools import combinations, product
from math import inf
import pickle
from random import Random

from lp_ip_craft import Model, NativeOptions, evaluate, solve


def exact_optimum(rows, lower, upper, costs):
    bounds = []
    for b1, b2 in product(range(2), repeat=2):
        limits = [(-1, 0, 0), (0, -1, 0)]
        for (a, b, u, v), lo, hi in zip(rows, lower, upper, strict=True):
            shift = a * b1 + b * b2
            if lo is not None:
                limits.append((-u, -v, shift - lo))
            if hi is not None:
                limits.append((u, v, hi - shift))
        for (a, b, c), (d, e, f) in combinations(limits, 2):
            det = a * e - b * d
            if det:
                u, v = Fraction(c * e - b * f, det), Fraction(a * f - c * d, det)
                if all(a * u + b * v <= rhs for a, b, rhs in limits):
                    bounds.append(Fraction(7, 2) + sum(
                        c * z for c, z in zip(costs, (b1, b2, u, v), strict=True)))
    return min(bounds)


def fixture(seed):
    rng = Random(seed)
    rows = [
        (3, rng.randrange(5), rng.randrange(1, 6), rng.randrange(1, 6)),
        (rng.randrange(3), 5, rng.randrange(1, 6), rng.randrange(1, 6)),
        (2, -1, 2, -1),
    ]
    lower, upper = [rng.randrange(1, 7), rng.randrange(1, 7), -2], [None, None, 6]
    costs = (rng.randrange(1, 7), rng.randrange(1, 7), 2, 3)
    # Substitute v=-y so that both open endpoint directions are exercised.
    sign = 1 if seed % 2 == 0 else -1
    model = Model(
        objective=[sign * c for c in (*costs[:3], -costs[3])],
        objective_offset=sign * 3.5, sense="minimize" if sign == 1 else "maximize",
        lower=[0, 0, 0, -inf], upper=[1, 1, inf, 0],
        row_lower=[-inf if x is None else x for x in lower],
        row_upper=[inf if x is None else x for x in upper],
        kinds=["binary", "binary", "continuous", "continuous"],
        indptr=[0, 4, 8, 12], indices=[0, 1, 2, 3] * 3,
        values=[c for a, b, u, v in rows for c in (a, b, u, -v)],
    )
    return model, sign, exact_optimum(rows, lower, upper, costs)


def test_open_tree_and_probes_against_rational_vertices():
    for seed in range(24):
        model, sign, exact = fixture(seed)
        model = pickle.loads(pickle.dumps(model))
        for cap in (1, 2, 100):
            r = solve(model, backend="native", backend_options=NativeOptions(
                one_sided_mip=True, presolve=False, node_limit=cap,
                reliability_branching=True, branch_probe_proofs=True,
            ))
            if r.best_bound is not None:
                assert Fraction(sign * r.best_bound) <= exact, (seed, cap, r.best_bound, exact)
            if r.candidate is not None:
                assert evaluate(model, r.candidate).feasible_candidate
            if cap == 100:
                assert r.status == "optimal", (seed, r.message)
                assert abs(sign * r.evaluation.objective - float(exact)) <= 1e-7


def test_tolerance_only_start_cannot_trigger_a_gap_stop():
    model = Model(
        objective=[0., 1.], kinds=["binary", "continuous"],
        lower=[0., 0.], upper=[1., inf], row_lower=[0.5, 5e-8], row_upper=[inf, inf],
        indptr=[0, 1, 2], indices=[0, 1], values=[1., 1.],
    )
    start = [1., 0.]
    assert evaluate(model, start).feasible_candidate
    r = solve(model, backend="native", start=start, backend_options=NativeOptions(
        one_sided_mip=True, presolve=False, node_limit=1, incumbent_heuristic=False,
        mip_absolute_gap=1.,
    ))
    assert r.status == "node_limit"
    assert r.best_bound <= 5e-8


def test_helpful_open_integer_uses_a_checked_dominance_cap():
    model = Model(
        objective=[1., 2.], kinds=["integer", "integer"],
        lower=[0.5, 0.], upper=[inf, 2.],
        row_lower=[7.5], row_upper=[inf],
        indptr=[0, 2], indices=[0, 1], values=[2., 1.],
    )
    options = NativeOptions(one_sided_mip=True, root_propagation=False, singleton_presolve=False)
    for start in (None, [100., 0.]):
        result = solve(model, backend="native", start=start, backend_options=options)
        assert result.status == "optimal"
        assert result.backend.effective_options["diagnostics.monotone_open_integer_caps"] == "1"
        assert result.candidate == [4., 0.]
        assert evaluate(model, result.candidate).feasible_candidate
        assert result.best_bound == 4.


def test_automatic_admission_uses_one_sided_only_after_finite_box_rejection():
    open_model, sign, optimum = fixture(7)
    result = solve(open_model, backend="native", backend_options=NativeOptions(
        presolve=False))
    assert result.status == "optimal"
    assert result.backend.effective_options["diagnostics.one_sided_admission_fallback"] == "true"
    assert evaluate(open_model, result.candidate).feasible_candidate
    assert abs(sign * result.evaluation.objective - float(optimum)) <= 1e-7

    finite = Model(objective=[-1., 1.], kinds=["binary", "binary"],
                   lower=[0., 0.], upper=[1., 1.], row_lower=[0.5], row_upper=[inf],
                   indptr=[0, 2], indices=[0, 1], values=[1., 1.])
    baseline = solve(finite, backend="native", backend_options=NativeOptions(one_sided_mip_fallback=False))
    retried = solve(finite, backend="native")
    assert "diagnostics.one_sided_admission_fallback" not in retried.backend.effective_options
    assert (retried.status, retried.nodes, retried.iterations, retried.candidate, retried.best_bound) == (
        baseline.status, baseline.nodes, baseline.iterations, baseline.candidate, baseline.best_bound)
