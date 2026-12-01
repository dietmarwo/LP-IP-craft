"""Opt-in balance-chain cuts, mixed lattice pruning and component visiting."""
import math

import pytest
from lp_ip_craft import Model, NativeOptions, solve


def chain():
    """2 x0 + 2 x1 - s = 3 with s fixed at 0 and x_i <= y_i: both binaries."""
    return Model(
        objective=[0., 0., 1., 1., 0.],
        lower=[0.] * 5,
        upper=[1., 1., 1., 1., 0.],
        row_lower=[-6., -math.inf, -math.inf],
        row_upper=[-6., 0., 0.],
        indptr=[0, 3, 5, 7],
        indices=[0, 1, 4, 0, 2, 1, 3],
        values=[-4., -4., 2., 3., -3., 2., -2.],
        kinds=["continuous", "continuous", "binary", "binary", "continuous"],
        sense="minimize",
    )


@pytest.mark.parametrize("mode", ["off", "disjoint", "all", "presolved", "objective", "bound"])
@pytest.mark.parametrize("pruning", [False, True])
def test_every_mode_returns_the_stock_optimum(mode, pruning):
    r = solve(chain(), backend="native", backend_options=NativeOptions(
        balance_chain_cuts=mode, mixed_lattice_pruning=pruning))
    assert r.status == "optimal" and r.evaluation.feasible_candidate
    assert r.evaluation.objective == 2.
    assert r.best_bound <= 2. + 1e-9
    options = dict(r.backend.effective_options)
    assert options.get("balance_chain_cuts", "off") == mode
    assert options.get("mixed_lattice_pruning", "false") == str(pruning).lower()


def test_bound_mode_closes_on_a_scheduled_witness():
    r = solve(chain(), backend="native", backend_options=NativeOptions(
        balance_chain_cuts="bound", balance_chain_heuristic=True))
    options = dict(r.backend.effective_options)
    assert r.status == "optimal" and r.best_bound == 2. and r.nodes == 0
    assert options["algorithm"] == "native_balance_chain_bound"
    assert options["diagnostics.balance_chain_count"] == "2"


def test_component_progress_modes():
    for mode in ["off", "small_first", "dominant"]:
        r = solve(chain(), backend="native", backend_options=NativeOptions(
            component_progress=mode, decomposition_min_variables=1))
        assert r.status == "optimal" and r.evaluation.objective == 2.


@pytest.mark.parametrize("key,value", [
    ("balance_chain_cuts", "everything"),
    ("component_progress", "recover"),
])
def test_unknown_modes_are_rejected(key, value):
    with pytest.raises(ValueError, match=key):
        solve(chain(), backend="native", backend_options=NativeOptions(**{key: value}))
