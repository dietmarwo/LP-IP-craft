"""An LP revision must never silently supply features to a different cover."""
from pathlib import Path
import re

import pytest

import lp_ip_craft as lp


def test_session_and_program_guide():
    # Keep the runnable walkthrough in step with both Python APIs.
    document = Path(__file__).resolve().parents[1] / "docs/sessions-and-policies.md"
    snippets = re.findall(r"~~~python\n(.*?)\n~~~", document.read_text(encoding="utf8"), re.S)
    assert len(snippets) == 4
    scope = {}
    for snippet in snippets:
        exec(compile(snippet, str(document), "exec"), scope)


def test_priced_program_survives_column_changes_but_features_do_not():
    model = lp.Model(
        sense="minimize", objective=[4.0, 5.0, 8.0], lower=[0.0] * 3,
        upper=[float("inf")] * 3, kinds=["continuous"] * 3,
        row_lower=[1.0, 1.0], row_upper=[1.0, 1.0],
        indptr=[0, 2, 4], indices=[0, 2, 1, 2], values=[1.0] * 4,
    )
    program = lp.compile_heuristic({
        "target": "exact_cover", "schema": "lp-ip-craft/heuristic/1",
        "requires": ["row_duals", "lp_primal"],
        "steps": [{
            "op": "construct", "row": "fewest_candidates", "restarts": 1,
            "choice": {"top_k": 1},
            "minimize": ["sub", ["feature", "reduced_cost"], ["feature", "lp_value"]]
        }],
    })
    stale = None
    with lp.LpSession(model) as session:
        for step, expected in enumerate((8.0, 7.0, 8.0)):
            if step == 1:
                column = lp.SessionColumn(137, [0, 1], [1., 1.], 7.)
                session.apply([lp.AppendColumns([column])], session.revision)
            if step == 2:
                session.apply([lp.DisableColumn(137)], session.revision)
                session.compact(session.revision)
            result = session.solve()
            assert result.result.status == "optimal"
            ids = session.column_ids
            wide = len(ids) == 4
            pool = lp.PartitionSnapshot(
                "join", result.revision, [12, 14], ids,
                [0, 1, 2, 4, 6] if wide else [0, 1, 2, 4],
                [0, 1, 0, 1, 0, 1] if wide else [0, 1, 0, 1],
                [4., 5., 8., 7.] if wide else [4., 5., 8.], [0, 1],
            )
            if stale is not None:
                with pytest.raises(ValueError):
                    lp.solve_partition(pool, features=stale, heuristic=program)
            features = lp.PartitionFeatures(
                "join", result.revision, [12, 14], ids,
                result.result.duals.row_duals, result.result.candidate,
            )
            answers = [
                lp.solve_partition(pool, features=features, heuristic=program, execution=engine)
                for engine in ("reference", "bytecode")
            ]
            assert all(r.objective == expected for r in answers)
            assert answers[0].diagnostics.trace_hash == answers[1].diagnostics.trace_hash
            if stale is None:
                stale = features
