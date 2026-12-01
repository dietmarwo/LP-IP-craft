import math

from test4 import audit
from test4_hull import build, verified_blocks
import test2


def test_group_counts_preserve_a_mixed_dispatch_optimum():
    # Three identical units, each providing up to three units of capacity.
    # A costlier fourth unit must occupy a different signature group.
    spec = {
        "sense": "minimize",
        "objective_offset": 0.0,
        "objective": [2.0, 1.0, 2.0, 1.0, 2.0, 1.0, 9.0, 1.0],
        "kinds": ["binary", "continuous"] * 4,
        "variable_lower": [0.0] * 8,
        "variable_upper": [1.0, 3.0] * 4,
        "row_lower": [None] * 4 + [4.5],
        "row_upper": [0.0] * 4 + [4.5],
        "matrix": {
            "indptr": [0, 2, 4, 6, 8, 12],
            "indices": [0, 1, 2, 3, 4, 5, 6, 7, 1, 3, 5, 7],
            "values": [-3.0, 1.0] * 4 + [1.0] * 4,
        },
    }
    names = {"columns": [f"x{i}" for i in range(8)]}
    mapping = {
        f"x{2 * i + j}": f"{var}[g{i},1]"
        for i in range(4)
        for j, var in enumerate(("ug", "pg"))
    }
    assert sorted(map(len, verified_blocks(spec, names, mapping, True))) == [1, 3]
    for merge in (False, True):
        count_model, lift, stats = build(spec, names, mapping, merge)
        result = test2.lp.solve(test2.model_of(count_model), backend="native")
        assert result.status == "optimal"
        value, violation = audit(spec, lift(result.candidate))
        assert value == 8.5 and violation <= 1e-9
        assert math.isclose(result.best_bound, value, abs_tol=1e-7)
        assert stats["rounded_coefficients"] == 0
