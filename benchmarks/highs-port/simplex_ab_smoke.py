#!/usr/bin/env python3
"""Check the comparison binding with analytically known LPs and MIPs."""
import os
import random

import lp_ip_craft as lp


def run(model, target=None, status="optimal", cap=300_000):
    results = []
    for engine in ("native", "highs-rust"):
        os.environ["LPIP_SIMPLEX_AB"] = engine
        result = lp.solve(
            model, backend="native", options=lp.Options(threads=1),
            backend_options=lp.NativeOptions(
                decompose=False, presolve=False, redundant_rows=False,
                component_threads=1, tree_threads=1,
                iteration_limit=cap, time_limit_seconds=2.,
            ),
        )
        options = result.backend.effective_options
        prefix = "diagnostics.simplex_ab."
        assert options[prefix + "engine"] == engine
        assert int(options[prefix + "all.pivots"]) == int(options[prefix + "shared_pivots"]) <= cap
        assert result.status == status, (engine, result.status, result.message)
        if target is not None:
            assert abs(result.evaluation.objective - target) <= 1e-7
            assert abs(result.best_bound - target) <= 1e-7
            assert result.evaluation.feasible_candidate
        results.append(int(options[prefix + "reference_calls"]))
    assert results[0] == 0
    return results[1]


def main():
    rng = random.Random(919)
    reference_calls = 0
    for _ in range(48):
        # With positive weights and distinct costs, the LP optimum fills the
        # knapsack in cost-per-unit order. Negative lower bounds and a free
        # objective offset exercise the basis and dual sign conversion.
        n = 5
        weight = rng.sample(range(1, 21), n)
        gain = [w * k for k, w in enumerate(weight, 1)]
        low = [rng.randint(-2, 0) for _ in weight]
        high = [rng.randint(1, 5) for _ in weight]
        cap = rng.randint(1, 50) + .25
        remaining = cap - sum(w * x for w, x in zip(weight, low))
        point = list(low)
        for j in reversed(range(n)):
            change = min(high[j] - low[j], remaining / weight[j])
            point[j] += change
            remaining -= change * weight[j]
        orientation = rng.choice((-1, 1))
        expected = 7. + orientation * sum(c * x for c, x in zip(gain, point))
        model = lp.Model(
            objective=[orientation * c for c in gain], objective_offset=7.,
            sense="maximize" if orientation > 0 else "minimize", lower=low, upper=high,
            row_lower=[float("-inf")], row_upper=[cap], indptr=[0, n],
            indices=list(range(n)), values=weight,
        )
        reference_calls += run(model, expected)
    for _ in range(32):
        n = 8
        weight = rng.sample(range(1, 21), n)
        gains = rng.sample(range(1, 35), n)
        cap = rng.randint(7, 50)
        expected = max(sum(gains[j] for j in range(n) if mask >> j & 1)
                       for mask in range(1 << n)
                       if sum(weight[j] for j in range(n) if mask >> j & 1) <= cap)
        model = lp.Model(
            objective=gains, sense="maximize", kinds=["binary"] * n,
            lower=[0.] * n, upper=[1.] * n, row_lower=[float("-inf")], row_upper=[cap],
            indptr=[0, n], indices=list(range(n)), values=weight,
        )
        reference_calls += run(model, expected)
    infeasible = lp.Model(
        objective=[1., 1.], lower=[0., 0.], upper=[3., 3.],
        row_lower=[2., float("-inf")], row_upper=[float("inf"), 1.],
        indptr=[0, 2, 4], indices=[0, 1, 0, 1], values=[1., 1., 1., 1.],
    )
    reference_calls += run(infeasible, status="infeasible")
    assert reference_calls >= 48, reference_calls
    print(f"81 analytically checked pairs, {reference_calls} reference LP calls")


if __name__ == "__main__":
    main()
