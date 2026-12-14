"""Smoke-test an installed lp-ip-craft wheel or source distribution."""
import os
import tempfile
from importlib.metadata import version


def main() -> None:
    # Run outside the checkout, so the test cannot import the source tree.
    os.chdir(tempfile.mkdtemp(prefix="lp-ip-craft-smoke-"))
    import lp_ip_craft

    installed = version("lp-ip-craft")
    expected = os.environ.get("EXPECTED_VERSION")
    if expected is not None:
        assert installed == expected, (installed, expected)
    assert lp_ip_craft.__version__ == installed, (lp_ip_craft.__version__, installed)

    from lp_ip_craft import Model, NativeOptions, solve

    model = Model(objective=[3.0, 2.0], sense="maximize",
                  lower=[0.0, 0.0], upper=[10.0, 10.0],
                  row_lower=[float("-inf"), float("-inf")], row_upper=[4.0, 5.0],
                  indptr=[0, 2, 4], indices=[0, 1, 0, 1], values=[1.0, 1.0, 2.0, 1.0])
    result = solve(model, backend="native", backend_options=NativeOptions())
    assert result.status == "optimal", result.status
    assert abs(result.evaluation.objective - 9.0) < 1e-7, result.evaluation.objective
    summary = f"objective={result.evaluation.objective}"

    # Since 0.36.0: a session edit, a direct exact cover and a compiled policy.
    from lp_ip_craft import (
        AppendColumns, LpSession, PartitionSnapshot, SessionColumn, compile_heuristic, solve_partition,
    )

    lp_model = Model(sense="minimize", objective=[4.0, 5.0, 8.0],
                     lower=[0.0] * 3, upper=[float("inf")] * 3, kinds=["continuous"] * 3,
                     row_lower=[1.0, 1.0], row_upper=[1.0, 1.0],
                     indptr=[0, 2, 4], indices=[0, 2, 1, 2], values=[1.0] * 4)
    with LpSession(lp_model) as session:
        first = session.solve()
        assert first.result.status == "optimal", first.result.status
        assert abs(first.result.evaluation.objective - 8.0) < 1e-7, first.result.evaluation.objective
        session.apply([AppendColumns([SessionColumn(42, [0, 1], [1.0, 1.0], 7.0)])], first.revision)
        second = session.solve()
        assert abs(second.result.evaluation.objective - 7.0) < 1e-7, second.result.evaluation.objective
    snapshot = PartitionSnapshot("smoke", 0, [10, 20], [100, 101, 102],
                                 [0, 1, 2, 4], [0, 1, 0, 1], [4.0, 5.0, 8.0], [100, 101])
    direct = solve_partition(snapshot, seed=1)
    assert direct.objective == 8.0 and list(direct.selected_ids) == [102], direct
    program = compile_heuristic({
        "schema": "lp-ip-craft/heuristic/1", "target": "exact_cover", "requires": [],
        # Cost minus 5 per covered row prefers the joint column (8 - 10 < 4 - 5).
        "steps": [{"op": "construct", "row": "fewest_candidates",
                   "minimize": ["sub", ["feature", "cost"], ["mul", 5, ["feature", "coverage_size"]]],
                   "restarts": 1, "choice": {"top_k": 1}}],
    })
    compiled = solve_partition(snapshot, seed=1, heuristic=program)
    assert compiled.objective == 8.0 and list(compiled.selected_ids) == [102], compiled
    assert compiled.diagnostics.start_accepted and compiled.diagnostics.start_improved, compiled
    summary += f", session={second.result.evaluation.objective}, cover={compiled.objective}"
    print(f"lp-ip-craft {installed}: {summary}")


if __name__ == "__main__":
    main()
