"""Dual simplex controls, limits and independently checked solutions."""
import math
from concurrent.futures import ThreadPoolExecutor
import pytest
from lp_ip_craft import Model, NativeOptions, Cancellation, solve, lp_residuals


def fixture():
    return Model(objective=[3., 2.], lower=[0., 0.], upper=[math.inf]*2,
                 row_lower=[-math.inf]*2, row_upper=[4., 5.],
                 indptr=[0, 2, 4], indices=[0, 1, 0, 1], values=[1., 1., 2., 1.],
                 sense="maximize")


@pytest.mark.parametrize("interval", [1, 2, 64, 10000])
@pytest.mark.parametrize("presolve", [False, True])
@pytest.mark.parametrize("steepest_edge", [False, True])
def test_solution_and_duals(interval, presolve, steepest_edge):
    m = fixture()
    r = solve(m, backend="native", backend_options=NativeOptions(
        refactor_interval=interval, presolve=presolve, steepest_edge=steepest_edge))
    assert r.status == "optimal" and r.evaluation.objective == pytest.approx(9.)
    k = lp_residuals(m, r.candidate, r.duals)
    assert max(k.primal, k.duality_gap, k.dual_sign, k.stationarity) < 1e-7
    assert r.backend.effective_options["linear_kernel"] == "bounded_dual_revised_simplex+markowitz_lu"


@pytest.mark.parametrize("field,value", [("refactor_interval", 0), ("max_factor_entries", 0)])
def test_option_validation(field, value):
    with pytest.raises(ValueError):
        solve(fixture(), backend="native", backend_options=NativeOptions(**{field: value}))


def test_factor_cap_cancel_and_limits():
    with pytest.raises(NotImplementedError, match="max_factor_entries"):
        solve(fixture(), backend="native", backend_options=NativeOptions(max_factor_entries=1))
    token = Cancellation()
    token.cancel()
    assert solve(fixture(), backend="native", cancellation=token).status == "cancelled"
    assert solve(fixture(), backend="native", backend_options=NativeOptions(
        iteration_limit=0)).status == "iteration_limit"


def test_independent_concurrent_calls():
    m = fixture()
    with ThreadPoolExecutor(4) as pool:
        results = list(pool.map(lambda _: solve(m, backend="native"), range(12)))
    assert all(r.status == "optimal" and r.evaluation.objective == pytest.approx(9.) for r in results)


@pytest.mark.parametrize("coefficient,lower,upper,rhs,cost,sense,point,value", [
    (1., 1., 3., 5., [2., 1.], "minimize", [1., 4.], 6.),
    (-2., -math.inf, math.inf, 1., [2., 3.], "maximize", [1.5, 4.], 15.),
])
def test_lp_singleton_postsolve(coefficient, lower, upper, rhs, cost, sense, point, value):
    model = Model(objective=cost, lower=[lower, 0.], upper=[upper, 8.],
                  row_lower=[rhs, 2.], row_upper=[rhs, 4.],
                  indptr=[0, 2, 3], indices=[0, 1, 1], values=[coefficient, 1., 1.], sense=sense)
    result = solve(model, backend="native", backend_options=NativeOptions(lp_singleton_columns=True))
    effective = result.backend.effective_options
    assert effective["diagnostics.lp_singleton_columns"] == "1"
    assert effective["diagnostics.lp_singleton_fallback"] == "false"
    assert result.status == "optimal" and result.evaluation.objective == pytest.approx(value)
    assert result.candidate == pytest.approx(point)
    residuals = lp_residuals(model, result.candidate, result.duals)
    assert max(residuals.primal, residuals.duality_gap, residuals.dual_sign, residuals.stationarity) < 1e-8


def test_lp_singleton_rejects_inexact_objective_substitution_and_honors_limit():
    model = Model(objective=[1., -1.], lower=[0., 0.], upper=[4., 5.],
                  row_lower=[7., 0.], row_upper=[7., 5.],
                  indptr=[0, 2, 3], indices=[0, 1, 1], values=[3., 1., 1.])
    result = solve(model, backend="native", backend_options=NativeOptions(lp_singleton_columns=True))
    assert result.status == "optimal"
    assert result.backend.effective_options["diagnostics.lp_singleton_columns"] == "0"
    limited = solve(model, backend="native", backend_options=NativeOptions(
        lp_singleton_columns=True, iteration_limit=0))
    assert limited.status == "iteration_limit" and limited.iterations == 0


def test_lp_singleton_keeps_original_unbounded_classification():
    model = Model(objective=[0., -1.], lower=[-math.inf, 0.], upper=[math.inf, math.inf],
                  row_lower=[0., 1.], row_upper=[0., math.inf],
                  indptr=[0, 2, 3], indices=[0, 1, 1], values=[1., -1., 1.])
    result = solve(model, backend="native", backend_options=NativeOptions(lp_singleton_columns=True))
    assert result.status == "unbounded"
    assert result.backend.effective_options["diagnostics.lp_singleton_columns"] == "1"
    assert result.backend.effective_options["diagnostics.lp_singleton_fallback"] == "true"


def test_diagnostics_are_reported():
    r = solve(fixture(), backend="native")
    d = r.backend.effective_options
    for key in ["factor_peak_entries", "refactorizations", "basis_updates", "bound_flips",
                "basis_repairs", "presolve_removed_rows", "presolve_removed_columns",
                "certification_solves", "certified_incumbents", "unverified_infeasible_nodes"]:
        assert int(d[f"diagnostics.{key}"]) >= 0
    assert int(d["diagnostics.refactorizations"]) >= 1


def test_cold_start_perturbation_keeps_original_optimum_and_phase_one():
    m = Model(objective=[1., 1.], lower=[0., 0.], upper=[1., 1.],
              row_lower=[0.5], row_upper=[math.inf],
              indptr=[0, 2], indices=[0, 1], values=[1., 1.])
    r = solve(m, backend="native", backend_options=NativeOptions(
        presolve=False, cold_start_perturbation=True))
    assert r.status == "optimal" and r.evaluation.objective == pytest.approx(0.5)
    assert r.backend.effective_options["diagnostics.cost_perturbations"] == "1"
    assert r.backend.effective_options["diagnostics.phase_one_pivots"] == "0"
    residuals = lp_residuals(m, r.candidate, r.duals)
    assert max(residuals.primal, residuals.duality_gap, residuals.stationarity) < 1e-7

    phase_one_model = fixture()
    phase_one = solve(phase_one_model, backend="native", backend_options=NativeOptions(
        presolve=False, cold_start_perturbation=True))
    assert phase_one.status == "optimal"
    assert phase_one.evaluation.objective == pytest.approx(9.)
    assert int(phase_one.backend.effective_options["diagnostics.phase_one_pivots"]) > 0
    assert phase_one.backend.effective_options["diagnostics.cost_perturbations"] == "0"
