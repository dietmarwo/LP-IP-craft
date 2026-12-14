from collections import UserDict
from concurrent.futures import ThreadPoolExecutor
import json

import pytest

import lp_ip_craft as lp


def policy(feature="cost", requires=()):
    return {
        "schema": "lp-ip-craft/heuristic/1",
        "target": "exact_cover",
        "requires": list(requires),
        "steps": [{
            "op": "construct", "row": "fewest_candidates",
            "minimize": ["feature", feature], "restarts": 3, "choice": {"top_k": 2},
        }],
    }


def snapshot(revision=0):
    return lp.PartitionSnapshot("routing", revision, [5, 6], [10, 11, 12],
                                [0, 1, 2, 4], [0, 1, 0, 1], [5.0, 5.0, 3.0])


def limits():
    return lp.PartitionLimits(time_limit_seconds=None)


def test_compiler_accepts_mappings_and_text_and_exposes_registry():
    example = policy()
    a = lp.compile_heuristic(UserDict(example))
    b = lp.compile_heuristic(json.dumps(example, sort_keys=True))
    c = lp.compile_heuristic(example, cache=False)
    assert a.hash == b.hash == c.hash
    assert len(a.hash) == 64
    assert a.required_capabilities == ()
    assert a.max_operation_visits == 1
    assert "construct" in {operation.id for operation in lp.heuristic_registry()}
    assert "properties" in lp.heuristic_schema()
    with pytest.raises(AttributeError):
        a.hash = "changed"


@pytest.mark.parametrize("source", [
    '{"schema":"one","schema":"two"}',
    {"schema": float("nan")},
    {8: "wrong key type"},
    "{" + (" " * 65_536) + "}",
])
def test_compiler_reports_structured_errors(source):
    with pytest.raises(lp.HeuristicProgramError) as error:
        lp.compile_heuristic(source)
    assert error.value.path.startswith("$")
    assert error.value.expected
    assert error.value.reason


def test_program_reference_bytecode_and_concurrent_rebinding():
    program = lp.compile_heuristic(policy())

    def run(revision):
        return lp.solve_partition(
            snapshot(revision), heuristic=program, limits=limits(), seed=13,
            execution="reference" if revision % 2 else "bytecode",
        )

    with ThreadPoolExecutor(max_workers=4) as pool:
        results = list(pool.map(run, range(100)))
    assert [r.revision for r in results] == list(range(100))
    assert {r.selected_ids for r in results} == {(12,)}
    assert {r.objective for r in results} == {3.0}
    assert len({r.diagnostics.trace_hash for r in results}) == 1
    assert len({r.diagnostics.work for r in results}) == 1
    with pytest.raises(lp.HeuristicProgramError, match="target"):
        lp.compile_heuristic(policy(), target="generic_mip")


def test_typed_direct_operations_match_compiled_operations():
    source = policy()
    source["steps"].extend([
        {"op": "destroy", "order": "overlap", "columns": 1},
        {"op": "repair", "method": "exact_cover", "max_columns": 12},
        {"op": "accept", "rule": "strict_improvement"},
    ])
    operations = [
        lp.PartitionConstruct("cheapest", 3, 2),
        lp.PartitionDestroy("overlap", 1),
        lp.PartitionRepair("exact_cover", 12),
        lp.PartitionAccept(),
    ]
    model = snapshot()
    options = dict(start=[10, 11], limits=limits(), seed=3)
    compiled = lp.solve_partition(model, heuristic=lp.compile_heuristic(source), **options)
    direct = lp.solve_partition(model, operations=operations, **options)
    assert direct.selected_ids == compiled.selected_ids == (12,)
    assert direct.diagnostics.trace_hash == compiled.diagnostics.trace_hash
    assert direct.diagnostics.work == compiled.diagnostics.work
    with pytest.raises(ValueError):
        lp.solve_partition(model, operations=[lp.PartitionRepair("exact_cover", 12)])
    with pytest.raises(ValueError, match="lp_primal"):
        lp.solve_partition(model, operations=[
            lp.PartitionDestroy("lp_disagreement", 1),
            lp.PartitionRepair("exact_cover", 12),
            lp.PartitionAccept(),
        ])


def test_features_require_revision_and_correct_order():
    model = snapshot(2)
    program = lp.compile_heuristic(policy("reduced_cost", ("row_duals",)))
    assert program.required_capabilities == ("row_duals",)
    with pytest.raises(lp.HeuristicProgramError, match="row_duals"):
        lp.solve_partition(model, heuristic=program)
    with pytest.raises(ValueError, match="feature_revision"):
        lp.solve_partition(model, prices=[1, 1])
    with pytest.raises(ValueError):
        lp.solve_partition(model, prices=[1, 1], feature_revision=("routing", 1), heuristic=program)
    with pytest.raises(ValueError):
        lp.solve_partition(model, features=lp.PartitionFeatures(
            "routing", 2, [6, 5], [10, 11, 12], [1, 1],
        ), heuristic=program)
    result = lp.solve_partition(
        model, prices=[2, 2], feature_revision=("routing", 2), heuristic=program,
    )
    assert result.status == "feasible"
    assert result.selected_ids == (12,)


def test_direct_snapshot_conversion_and_cancelled_start():
    data = dict(
        objective=[5, 5, 3], lower=[0, 0, 0], upper=[1, 1, 1],
        row_lower=[1, 1], row_upper=[1, 1], indptr=[0, 2, 4],
        indices=[0, 2, 1, 2], values=[1, 1, 1, 1], kinds=["binary"] * 3,
    )
    model = lp.PartitionSnapshot.from_model(lp.Model(**data), model_id="converted", revision=2)
    assert model.indptr == (0, 1, 2, 4)
    assert model.indices == (0, 1, 0, 1)
    assert lp.solve_partition(model).objective == 3
    with pytest.raises(ValueError):
        lp.PartitionSnapshot.from_model(
            lp.Model(**{**data, "values": [1, 1, 1, 0.9999999999]}), model_id="invalid"
        )
    cancel = lp.Cancellation()
    cancel.cancel()
    result = lp.solve_partition(model, start=[0, 1], cancel=cancel)
    assert result.stop_reason == "cancelled"
    assert result.selected_ids == (0, 1)
    assert result.objective == 10
    assert result.diagnostics.start_accepted
