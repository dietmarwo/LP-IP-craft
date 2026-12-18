"""Domain feasibility and topological-block controls on generated networks."""

import random
import sys
import time
from pathlib import Path

import lp_ip_craft as lp
import pytest

benchmarks = Path(__file__).resolve().parents[1] / "benchmarks" / "neighbourhood"
sys.path.insert(0, str(benchmarks))
try:
    from generators import network_design
    from network_challenger import VARIANTS, neighborhoods, validate
finally:
    sys.path.remove(str(benchmarks))


@pytest.mark.parametrize("stratum", ["source", "sparse", "dense", "tight_cut"])
def test_independent_cost_and_illegal_closure(stratum):
    case = network_design(151, 12, 5, stratum=stratum)
    point = list(case.start)
    checked = lp.evaluate(case.model, point)
    assert checked.feasible_candidate and validate(case, point) == checked.objective
    data = case.metadata
    for opening, flow in zip(data["opening"], data["flow"]):
        if any(point[col] > 0 for col in flow):
            point[opening] = 0
            assert validate(case, point) is None
            assert not lp.evaluate(case.model, point).feasible_candidate
            break


def test_same_size_random_control_and_binary_semantics():
    case = network_design(157, 10, 4)
    rng = random.Random(148)
    stop = time.monotonic() + 2
    blocks = {variant: [active for _, active in neighborhoods(
        case, case.start, variant, rng, 0, stop)] for variant in VARIANTS}
    assert all(blocks.values())
    assert list(map(len, blocks["N1"])) == list(map(len, blocks["N1_RANDOM"]))
    assert all(active <= set(case.metadata["opening"]) for groups in blocks.values() for active in groups)


def test_domain_cost_detects_mutated_model_coefficients():
    from dataclasses import replace

    case = network_design(151, 12, 5)
    original = case.model
    costs = list(original.objective)
    for col in case.metadata["opening"]:
        if case.start[col]:
            costs[col] += 100
            break
    changed = lp.Model(
        objective=costs, lower=original.lower, upper=original.upper, kinds=original.kinds,
        indptr=original.indptr, indices=original.indices, values=original.values,
        row_lower=original.row_lower, row_upper=original.row_upper,
        sense=original.sense, objective_offset=original.objective_offset,
    )
    mutated = replace(case, model=changed)
    assert validate(mutated, case.start) == validate(case, case.start)
    assert lp.evaluate(mutated.model, case.start).objective != validate(mutated, case.start)
