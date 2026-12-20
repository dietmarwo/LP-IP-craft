"""Smoke-test an installed lp-ip-craft wheel or source distribution."""
import os
import tempfile
from importlib.metadata import version


def main() -> None:
    import time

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

    # Since 0.37.0: the selection and assignment kernels and a session row append.
    from lp_ip_craft import (
        AppendRows, AssignmentLimits, AssignmentModel, Row, SelectionLimits, SelectionModel, SessionRow,
        solve_assignment, solve_selection,
    )

    knapsack = SelectionModel([6, 5, 4], sense="maximize", rows=[Row([0, 1, 2], [4, 3, 2], upper=5)],
                              conflicts=[(1, 2)])
    picked = solve_selection(knapsack, limits=SelectionLimits(time_limit_seconds=None, max_work=100_000))
    # 4 + 3 and 4 + 2 exceed 5 and items 1 and 2 conflict: item 0 alone is optimal.
    assert picked.objective == 6.0 and list(picked.selected_ids) == [0], picked
    packing = AssignmentModel(4, 4, weights=[[3], [3], [2], [2]], capacities=[[5]] * 4, open_costs=[1] * 4,
                              conflicts=[(2, 3)])
    packed = solve_assignment(packing, limits=AssignmentLimits(time_limit_seconds=None, max_work=1_000_000))
    assert packed.objective == 2.0 and packed.stop_reason == "proved", packed
    box = Model(sense="minimize", objective=[-1.0, -1.0], lower=[0.0, 0.0], upper=[10.0, 10.0],
                kinds=["continuous"] * 2, row_lower=[float("-inf")], row_upper=[8.0],
                indptr=[0, 2], indices=[0, 1], values=[1.0, 2.0])
    with LpSession(box) as session:
        first = session.solve()
        session.apply([AppendRows([SessionRow(100, [0], [1.0], upper=3.0)])], first.revision)
        cut = session.solve()
        assert abs(cut.result.evaluation.objective + 5.5) < 1e-7 and cut.reuse == "basis", cut
    summary += f", selection={picked.objective}, bins={packed.objective}, cut={cut.result.evaluation.objective}"

    # Since 0.38.0: a checked native neighbourhood improvement.
    from lp_ip_craft import evaluate, neighbourhood

    mip = Model(sense="maximize", objective=[2.0, 1.0], objective_offset=5.0,
                lower=[0.0, 0.0], upper=[1.0, 1.0], kinds=["binary", "binary"],
                row_lower=[0.0], row_upper=[1.0], indptr=[0, 2], indices=[0, 1], values=[1.0, 1.0])
    improved = neighbourhood.fix_and_optimize(
        mip, neighbourhood.Blocks(mip, [(0, 1)]), start=(0, 1), backend="native",
        deadline=time.monotonic() + 2.0, slice_nodes=32,
    )
    assert improved.status == "feasible" and improved.objective == 7.0, improved
    assert improved.x is not None and evaluate(mip, improved.x).feasible_candidate, improved
    summary += f", neighbourhood={improved.objective}"

    # Since 0.39.0: graph colouring and a sparse clique.
    cycle = [(0, 1), (1, 2), (2, 3), (3, 4), (0, 4)]
    coloured = solve_assignment(AssignmentModel(5, 5, open_costs=[1] * 5, conflicts=cycle), mode="colouring",
                                limits=AssignmentLimits(time_limit_seconds=None, max_work=1_000_000))
    # An odd cycle needs three colours; up to 20 vertices the mode proves it by enumeration.
    assert coloured.objective == 3.0 and coloured.stop_reason == "proved", coloured
    triangle = SelectionModel([1, 1, 1, 1], sense="maximize", clique_edges=[(0, 1), (0, 2), (1, 2), (2, 3)],
                              clique_mode="sparse")
    clique = solve_selection(triangle, limits=SelectionLimits(time_limit_seconds=None, max_work=100_000))
    assert clique.objective == 3.0 and sorted(clique.selected_ids) == [0, 1, 2], clique
    summary += f", colours={coloured.objective}, clique={clique.objective}"

    # Since 0.40.0: close the costly site of a feasible two-site plan.
    inf = float("inf")
    sites = Model(sense="minimize", objective=[10.0, 2.0, 0.0, 0.0], objective_offset=7.0,
                  lower=[0.0] * 4, upper=[1.0] * 4, kinds=["binary", "binary", "continuous", "continuous"],
                  row_lower=[-inf, -inf, 1.0], row_upper=[0.0, 0.0, 1.0],
                  indptr=[0, 2, 4, 6], indices=[0, 2, 1, 3, 2, 3], values=[-1.0, 1.0, -1.0, 1.0, 1.0, 1.0])
    repaired = neighbourhood.repair_backbone(
        sites, neighbourhood.Blocks(sites, [(0,), (1,)]), start=(1, 0, 1, 0), backend="native",
        deadline=time.monotonic() + 5.0, radius=1,
    )
    # Site 0 alone cannot close; with its neighbour released, site 1 serves the demand for 7 + 2.
    assert repaired.status == "feasible" and repaired.objective == 9.0, repaired
    assert repaired.x is not None and evaluate(sites, repaired.x).feasible_candidate, repaired
    summary += f", backbone={repaired.objective}"

    # Since 0.41.0: one-day perishable tree. Two regular packs cross the rebate threshold.
    from lp_ip_craft import perishable

    tree = {
        "days": 1, "cold_capacity": 3, "regular_capacity": [2], "express_capacity": [1],
        "express_days": 1, "express_fee": 2, "suppliers": [{"fee": 1, "threshold": 2, "rebate": 1}],
        "items": [{"initial": [0, 0], "pack": 1, "volume": 1, "supplier": 0, "lead": 0, "minimum": 1,
                   "regular": 3, "express": 5, "hold": 1, "expire": 2, "lost": 10}],
        "demand": [[1], [2]],
    }
    # No order loses 1 + 2 units at 10. Two packs cost 2 * (3 - 1) + 1 on each of the two paths;
    # the low-demand path holds one unit (1) and then discards it (2).
    assert perishable.evaluate(tree, {"regular": [[0]], "express": [[0]], "objective_value": 30}) == 30
    policy = perishable.solve(tree, time_limit=1.0, seed=0)
    assert policy["objective_value"] == 13 and perishable.evaluate(tree, policy) == 13, policy
    summary += f", perishable={policy['objective_value']}"

    # Since 0.42.0: a starting plan is never made worse, and the LP module imports without highspy.
    start = {"regular": [[1]], "express": [[0]]}
    started = perishable.solve(tree, time_limit=1.0, seed=0, starting_plan=start)
    assert started["objective_value"] <= perishable.evaluate(tree, start), started
    assert perishable.evaluate(tree, started) == started["objective_value"], started
    from lp_ip_craft import perishable_lp

    try:
        import highspy  # noqa: F401
    except ImportError:
        pass
    else:
        relaxation = perishable_lp.build(tree).solve(5.0)
        assert relaxation.bound is not None and relaxation.bound <= 13 + 1e-6, relaxation
        summary += f", perishable_lp_bound={relaxation.bound:.6g}"

    # Since 0.43.0: ordered native batch replay and the experimental joint quantity search.
    from lp_ip_craft import _native, perishable_quantity

    assert hasattr(_native, "_PerishableBatch"), "the wheel lacks the native inventory replay"
    start_cost = perishable.evaluate(tree, start)
    assert perishable.evaluate_batch(tree, [policy, start, policy], workers=2) == [13, start_cost, 13]
    improved = perishable_quantity.improve(tree, start, time_limit=None, max_iterations=4)
    assert perishable.evaluate(tree, improved) == improved["objective_value"] <= start_cost, improved
    summary += f", perishable_batch=3, perishable_quantity={improved['objective_value']}"
    # A single advance order covers all four day-two outcomes.
    from lp_ip_craft import perishable_dp
    advance = dict(tree, days=2, regular_capacity=[1, 0], express_capacity=[0, 0],
                   items=[dict(tree["items"][0], lead=1)], demand=[[0], [0]] + [[1]] * 4)
    empty = {"regular": [[0], [0], [0]], "express": [[0], [0], [0]]}
    repaired_plan, details = perishable_dp.improve(advance, empty, time_limit=2.0)
    assert callable(_native.perishable_item_dp)
    assert perishable.evaluate(advance, empty) == 40
    assert perishable.evaluate(advance, repaired_plan) == 16, details
    assert repaired_plan["regular"] == [[1], [0], [0]]
    summary += f", advance_order={repaired_plan['objective_value']}"
    print(f"lp-ip-craft {installed}: {summary}")


if __name__ == "__main__":
    main()
