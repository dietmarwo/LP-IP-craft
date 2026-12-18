"""Facility feasibility checks and exact exchange contracts."""

import random
import sys
import time
from pathlib import Path

import lp_ip_craft as lp
import pytest

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "benchmarks" / "neighbourhood"))
try:
    from facility_challenger import neighborhoods, validate
    from generators import facility_location
finally:
    sys.path.pop(0)


@pytest.mark.parametrize("stratum", ["dispersed", "clustered", "tight"])
def test_facility_domain_validation(stratum):
    case = facility_location(5482, 16, 22, stratum=stratum)
    assert validate(case, case.start) == lp.evaluate(case.model, case.start).objective
    _, flow, _ = next(arc for arc in case.metadata.assignments[0] if case.start[arc[1]] > 0)
    unsatisfied = list(case.start)
    unsatisfied[flow] -= 1
    assert validate(case, unsatisfied) is None
    fractional = list(case.start)
    fractional[case.metadata.opening[0]] = 0.5
    assert validate(case, fractional) is None


def test_forced_exchange_cardinality_and_equal_fractional_blocks():
    case = facility_location(5482, 16, 22)
    point = list(case.start)
    for col in case.metadata.opening[8:]:
        point[col] = 0
    deadline = time.monotonic() + 5
    for variant in ["F1", "F1_NEAREST", "F1_RANDOM", "F2"]:
        proposals = list(neighborhoods(case, point, variant, random.Random(3), 0, deadline))
        labels = {label for label, _, _ in proposals}
        assert labels == ({"F2_1_FOR_2", "F2_2_FOR_1"} if variant == "F2" else {variant})
        for label, active, forced in proposals:
            assert set(active) == set(forced)
            assert all(point[col] == 1 - value for col, value in forced.items())
            assert sum(forced.values()) == (2 if label == "F2_1_FOR_2" else 1)
            assert len(forced) - sum(forced.values()) == (2 if label == "F2_2_FOR_1" else 1)
    fractional = [0.4] * len(case.metadata.opening)
    sizes = []
    for variant in ["F3", "F3_GEO"]:
        sizes.append([len(set(active)) for _, active in neighborhoods(
            case, point, variant, random.Random(3), 0, deadline, prepared=fractional,
        )])
    assert sizes[0] == sizes[1]
    assert all(size == 10 for size in sizes[0])
