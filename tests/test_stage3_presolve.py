import math

import pytest

import lp_ip_craft as lp


def gate_model(sense, gate_coefficient=1.0):
    # Gate x <= y and demand x + z >= 1. A fixed column contributes
    # to the original objective. Canonical gate postsolve sets x = y.
    direction = 1.0 if sense == "minimize" else -1.0
    return lp.Model(
        sense=sense,
        objective=[direction, 0.0, 3.0 * direction, 2.0],
        objective_offset=100.0,
        lower=[0.0, 0.0, 0.0, 2.0],
        upper=[1.0, 1.0, 1.0, 2.0],
        kinds=["integer"] * 4,
        indptr=[0, 2, 4],
        indices=[0, 1, 1, 2],
        values=[-gate_coefficient, gate_coefficient, 1.0, 1.0],
        row_lower=[-math.inf, 1.0],
        row_upper=[0.0, math.inf],
    )


@pytest.mark.parametrize(("sense", "objective"), [("minimize", 105.0), ("maximize", 103.0)])
def test_stage3_lifts_gate_and_fixed_columns_to_checked_original_objective(sense, objective):
    model = gate_model(sense)
    result = lp.solve(
        model,
        backend="native",
        backend_options=lp.NativeOptions(stage3_presolve="full"),
    )
    assert result.status == "optimal"
    assert result.candidate == [1.0, 1.0, 0.0, 2.0]
    assert lp.evaluate(model, result.candidate).objective == objective
    assert result.evaluation.feasible_candidate
    outward = -math.inf if sense == "minimize" else math.inf
    assert result.best_bound in (objective, math.nextafter(objective, outward))
    assert result.duals is None
    metadata = result.backend.effective_options
    assert metadata["stage3_presolve"] == "full"
    assert metadata["diagnostics.stage3_gate_columns_aliased"] == "1"
    assert metadata["diagnostics.stage3_fixed_columns_removed"] == "1"


def test_tolerance_feasible_gate_can_block_aliasing():
    model = gate_model("minimize", gate_coefficient=1e-9)
    start = [0.0, 1.0, 0.0, 2.0]
    assert lp.evaluate(model, start).feasible_candidate
    result = lp.solve(
        model,
        backend="native",
        start=start,
        backend_options={"stage3_presolve": "fold"},
    )
    metadata = result.backend.effective_options
    assert metadata["diagnostics.stage3_gate_columns_aliased"] == "0"
    assert result.evaluation.feasible_candidate


@pytest.mark.parametrize("switch", ["presolve", "mip_presolve"])
def test_stage3_obeys_both_presolve_switches(switch):
    result = lp.solve(
        gate_model("minimize"),
        backend="native",
        backend_options={"stage3_presolve": "full", switch: False},
    )
    assert result.status == "optimal"
    metadata = result.backend.effective_options
    assert metadata["stage3_presolve"] == "off"
    assert "diagnostics.stage3_gate_columns_aliased" not in metadata
    assert "diagnostics.mip_presolve_probe_clique_trials" not in metadata


@pytest.mark.parametrize(
    ("limit", "status"),
    [
        ("node_limit", "node_limit"),
        ("iteration_limit", "iteration_limit"),
        ("time_limit_seconds", "time_limit"),
    ],
)
def test_stage3_preserves_checked_warm_start_at_zero_limit(limit, status):
    model = gate_model("minimize")
    start = [1.0, 0.0, 1.0, 2.0]
    result = lp.solve(
        model,
        backend="native",
        start=start,
        backend_options={"stage3_presolve": "full", limit: 0},
    )
    assert result.status == status
    assert result.candidate == start
    assert result.nodes == result.iterations == 0
    assert lp.evaluate(model, result.candidate).feasible_candidate


def test_stage3_preserves_checked_warm_start_when_cancelled():
    model = gate_model("minimize")
    start = [1.0, 0.0, 1.0, 2.0]
    cancellation = lp.Cancellation()
    cancellation.cancel()
    result = lp.solve(
        model,
        backend="native",
        start=start,
        cancellation=cancellation,
        backend_options={"stage3_presolve": "full"},
    )
    assert result.status == "cancelled"
    assert result.candidate == start
    assert result.nodes == result.iterations == 0


def test_stage3_runs_in_native_batch_and_rejects_unknown_name():
    model = gate_model("minimize")
    [result] = lp.solve_batch([model], backend_options={"stage3_presolve": "probe"})
    assert result.status == "optimal"
    assert result.backend.effective_options["stage3_presolve"] == "probe"
    with pytest.raises(ValueError, match="stage3_presolve"):
        lp.solve(model, backend="native", backend_options={"stage3_presolve": "unsafe"})
