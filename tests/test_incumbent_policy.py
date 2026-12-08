import math
from fractions import Fraction

import pytest

import lp_ip_craft as lp


POLICY = "incumbent_policy"
DIAGNOSTICS = "diagnostics.incumbent."


def max_offset_model():
    return lp.Model(
        sense="maximize",
        objective=[10.0, 9.0, 8.0, 7.0],
        objective_offset=100.0,
        lower=[0.0] * 4,
        upper=[1.0] * 4,
        kinds=["binary"] * 4,
        indptr=[0, 4],
        indices=[0, 1, 2, 3],
        values=[1.0] * 4,
        row_lower=[-math.inf],
        row_upper=[2.5],
    )


def test_policy_decodes_in_serial_batch_and_named_profile():
    model = max_offset_model()
    default = lp.solve(model, backend="native")
    assert default.backend.effective_options[POLICY] == "certified"
    [profile] = lp.solve_batch(
        [model], backend_options={"profile": "foundation", POLICY: "numerical"}
    )
    assert profile.backend.effective_options[POLICY] == "numerical"
    assert profile.status == "optimal"
    assert profile.evaluation.objective == 119.0


@pytest.mark.parametrize("invalid", ["automatic", "", None, False])
def test_policy_rejects_invalid_values(invalid):
    error = ValueError if isinstance(invalid, str) else TypeError
    with pytest.raises(error, match=POLICY):
        lp.solve(max_offset_model(), backend="native", backend_options={POLICY: invalid})


def test_original_sense_and_offset_and_separation_from_certified_bound():
    result = lp.solve(
        max_offset_model(),
        backend="native",
        start=[1.0, 1.0, 0.0, 0.0],
        backend_options=lp.NativeOptions(
            incumbent_policy="numerical", objective_lattice=False
        ),
    )
    assert result.status == "optimal"
    assert result.evaluation.feasible_candidate
    assert result.evaluation.objective == 119.0
    cutoff = float(result.backend.effective_options[DIAGNOSTICS + "numerical_cutoff"])
    assert math.isfinite(cutoff)
    assert 119.0 < cutoff <= 119.0 + 2e-7
    if result.best_bound is not None:
        assert result.best_bound >= 119.0
        assert result.best_bound != cutoff


def test_loose_user_gap_retains_gap_status_and_original_bound():
    result = lp.solve(
        max_offset_model(),
        backend="native",
        start=[1.0, 1.0, 0.0, 0.0],
        backend_options=lp.NativeOptions(
            incumbent_policy="numerical", mip_absolute_gap=10.0, objective_lattice=False
        ),
    )
    assert result.status == "gap_limit"
    assert result.evaluation.feasible_candidate
    assert result.evaluation.objective == 119.0
    assert result.best_bound > result.evaluation.objective
    assert 0 < result.gap.absolute <= 10.0


def test_nearly_integral_start_cannot_prune_using_infeasible_snapped_point():
    model = lp.Model(
        sense="minimize",
        objective=[2e8],
        lower=[0.0],
        upper=[1.0],
        kinds=["binary"],
        indptr=[0, 1],
        indices=[0],
        values=[1e8],
        row_lower=[5.0],
        row_upper=[math.inf],
    )
    result = lp.solve(
        model,
        backend="native",
        start=[5e-8],
        backend_options=lp.NativeOptions(incumbent_policy="numerical"),
    )
    assert result.status == "optimal"
    assert result.candidate == [1.0]
    assert result.evaluation.feasible_candidate
    assert result.evaluation.objective == 2e8
    if result.best_bound is not None:
        assert result.best_bound <= 2e8


def test_tolerance_feasible_start_with_amplified_objective_cannot_supply_cutoff():
    model = lp.Model(
        sense="maximize",
        objective=[1.0, 1e8],
        lower=[0.0, 0.0],
        upper=[1.0, 1.0],
        kinds=["binary", "continuous"],
        indptr=[0, 1],
        indices=[1],
        values=[1.0],
        row_lower=[-math.inf],
        row_upper=[0.5],
    )
    start = [1.0, 0.5 + 5e-8]
    result = lp.solve(
        model,
        backend="native",
        start=start,
        backend_options=lp.NativeOptions(
            incumbent_policy="numerical", presolve=False, objective_lattice=False
        ),
    )
    # The continuous row residual is smaller than the feasibility tolerance,
    # and its objective effect is five units.
    optimum = 50_000_001.0
    assert result.status in {"optimal", "numerical_failure", "unknown"}
    if result.status == "optimal":
        assert result.evaluation.feasible_candidate
        assert abs(result.evaluation.objective - optimum) <= 1e-6
    if result.best_bound is not None:
        assert result.best_bound >= optimum
    cutoff = result.backend.effective_options.get(DIAGNOSTICS + "numerical_cutoff", "none")
    if cutoff != "none":
        assert float(cutoff) <= optimum + 1e-6


def test_projected_start_cannot_contribute_infeasible_original_cutoff():
    model = lp.Model(
        sense="maximize",
        objective=[10.0, -2.0],
        lower=[0.0, 0.0],
        upper=[1.0, 1.0],
        kinds=["binary", "continuous"],
        indptr=[0, 2],
        indices=[0, 1],
        values=[-1.0, 1.0],
        row_lower=[0.0],
        row_upper=[0.0],
    )
    # Projecting away y would hide the violation of y = x at this start.
    result = lp.solve(
        model,
        backend="native",
        start=[1.0, 0.0],
        backend_options=lp.NativeOptions(
            incumbent_policy="numerical", objective_lattice=False
        ),
    )
    assert result.status == "optimal"
    assert result.candidate == [1.0, 1.0]
    assert result.evaluation.objective == 8.0
    cutoff = result.backend.effective_options.get(DIAGNOSTICS + "numerical_cutoff", "none")
    if cutoff != "none":
        assert 8.0 < float(cutoff) <= 8.0 + 2e-7


def test_incomplete_relaxation_keeps_incumbent_without_claiming_optimality():
    model = lp.Model(
        sense="maximize",
        objective=[3.0, 2.0, 1.0] * 5,
        objective_offset=100.0,
        lower=[0.0] * 15,
        upper=[1.0] * 15,
        kinds=["binary"] * 15,
        indptr=list(range(0, 16, 3)),
        indices=list(range(15)),
        values=[1.0] * 15,
        row_lower=[-math.inf] * 5,
        row_upper=[1.5] * 5,
    )
    result = lp.solve(
        model,
        backend="native",
        start=[0.0] * 15,
        backend_options=lp.NativeOptions(
            incumbent_policy="numerical",
            presolve=False,
            objective_lattice=False,
            iteration_limit=1,
        ),
    )
    assert result.status == "iteration_limit"
    assert result.evaluation.feasible_candidate
    assert result.evaluation.objective >= 100.0
    if result.best_bound is not None:
        assert result.best_bound >= 115.0


def test_numerical_mixed_incumbent_does_not_publish_its_cutoff_as_best_bound():
    model = lp.Model(
        sense="maximize",
        objective=[1.0, 1.0],
        objective_offset=16.0,
        lower=[0.0, 0.0],
        upper=[1.0, 1.0],
        kinds=["binary", "continuous"],
        indptr=[0, 1],
        indices=[1],
        values=[3.0],
        row_lower=[1.0],
        row_upper=[1.0],
    )
    result = lp.solve(
        model,
        backend="native",
        start=[1.0, 1.0 / 3.0],
        backend_options=lp.NativeOptions(
            incumbent_policy="numerical",
            presolve=False,
            objective_lattice=False,
        ),
    )
    assert result.status == "optimal"
    assert result.evaluation.feasible_candidate
    assert result.evaluation.objective == pytest.approx(16.0 + 4.0 / 3.0)
    diagnostics = result.backend.effective_options
    certified = float(diagnostics[DIAGNOSTICS + "certified_cutoff"])
    cutoff = float(diagnostics[DIAGNOSTICS + "numerical_cutoff"])
    assert Fraction(certified) <= Fraction(52, 3)
    assert cutoff > result.evaluation.objective
    if result.best_bound is not None:
        assert Fraction(result.best_bound) >= Fraction(52, 3)
        assert result.best_bound != cutoff
