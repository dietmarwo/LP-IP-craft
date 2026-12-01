"""Interchangeable variable blocks, their linking coefficients and supplied starts."""

import lp_ip_craft as lp


def blocks(changed=False):
    # 16 units, each with a+b=1. Demand couples the a columns.
    n = 16
    columns = list(range(0, 2 * n, 2))
    values = [1.0] * n
    if changed:
        values[0] = 2.0
    indptr = [0, n]
    for i in range(n):
        columns.extend((2 * i, 2 * i + 1))
        values.extend((1.0, 1.0))
        indptr.append(len(values))
    return lp.Model(
        objective=[1.0, 0.0] * n,
        lower=[0.0] * (2 * n),
        upper=[1.0] * (2 * n),
        kinds=["binary"] * (2 * n),
        row_lower=[5.0] + [1.0] * n,
        row_upper=[float("inf")] + [1.0] * n,
        indptr=indptr,
        indices=columns,
        values=values,
    )


def test_interchangeable_blocks_preserve_cost_and_separate_a_near_match():
    for changed, expect_rows, optimum in [(False, 30, 5.0), (True, 28, 4.0)]:
        m = blocks(changed)
        res = lp.solve(
            m,
            backend="native",
            backend_options=lp.NativeOptions(block_symmetry_bits=2, decompose=False),
        )
        assert res.status == "optimal" and res.evaluation.objective == optimum
        assert lp.evaluate(m, res.candidate).feasible_candidate
        assert (
            int(dict(res.backend.effective_options)["diagnostics.block_symmetry_rows"])
            == expect_rows
        )


def test_block_symmetry_preserves_supplied_unsorted_start():
    m = blocks()
    x = [0.0, 1.0] * 11 + [1.0, 0.0] * 5
    res = lp.solve(
        m,
        backend="native",
        start=x,
        backend_options=lp.NativeOptions(block_symmetry_bits=2, decompose=False),
    )
    assert res.status == "optimal" and res.evaluation.objective == 5.0
    assert (
        int(dict(res.backend.effective_options)["diagnostics.block_symmetry_rows"]) == 0
    )
