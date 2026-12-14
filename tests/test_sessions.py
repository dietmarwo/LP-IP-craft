from math import inf
import pickle

import pytest

import lp_ip_craft as lp


def demand_model() -> lp.Model:
    return lp.Model(
        objective=[1.0, 3.0],
        lower=[0.0, 0.0],
        upper=[10.0, 10.0],
        row_lower=[2.0],
        row_upper=[2.0],
        indptr=[0, 2],
        indices=[0, 1],
        values=[1.0, 1.0],
    )


def test_session_edits_retain_factors_and_roll_back_atomically():
    with lp.LpSession(demand_model()) as session:
        first = session.solve()
        assert first.revision == 0
        assert first.result.status == "optimal"
        assert first.result.evaluation.objective == pytest.approx(2.0)
        assert first.residuals.duality_gap < 1e-7

        with pytest.raises(ValueError):
            session.apply([lp.RowBounds(0, 3.0, 3.0), lp.Objective(123, 1.0)], 0)
        assert session.revision == 0
        assert session.model.row_lower == [2.0]
        assert session.apply([lp.RowBounds(0, 4.0, 4.0)], 0) == 1
        with pytest.raises(ValueError):
            session.apply([lp.RowBounds(0, 3.0, 3.0)], 0)
        warm = session.solve()
        assert warm.revision == 1
        assert warm.reuse == "factors"
        assert warm.result.evaluation.objective == pytest.approx(4.0)
        assert warm.stats.factor_reuses >= 1

        session.apply([lp.VariableBounds(0, 0.0, 2.0), lp.ObjectiveOffset(0.5)], 1)
        changed = session.solve()
        assert changed.result.evaluation.objective == pytest.approx(8.5)
        session.reset()
        assert session.revision == 2
        assert session.solve().reuse == "rebuilt"
        with pytest.raises(TypeError):
            pickle.dumps(session)

    assert session.closed
    session.close()
    with pytest.raises(RuntimeError, match="closed"):
        session.solve()


def test_session_append_compact_and_cancellation():
    with lp.LpSession(demand_model()) as session:
        session.solve()
        session.apply([lp.AppendColumns([lp.SessionColumn(100, [0], [1.0], 0.25, inf)])], 0)
        assert session.column_ids == (0, 1, 100)
        improved = session.solve()
        assert improved.result.evaluation.objective == pytest.approx(0.5)
        session.apply([lp.DisableColumn(0)], 1)
        translation = session.compact(2)
        assert translation.old_to_new == (None, 0, 1)
        assert session.column_ids == (1, 100)
        assert session.revision == translation.revision

        cancel = lp.Cancellation()
        cancel.cancel()
        stopped = session.solve(cancel=cancel)
        assert stopped.revision == translation.revision
        assert stopped.result.status == "cancelled"
        assert stopped.result.duals is None
        assert stopped.result.candidate is None
        checked = session.solve()
        assert checked.result.evaluation.objective == pytest.approx(0.5)


def test_session_streams_return_input_order_and_per_edit_errors():
    def edits(demand):
        return [lp.RowBounds(0, demand, demand)]

    streams = [
        [edits(4.0), [lp.Objective(88, 1)], edits(3.0)],
        [edits(1.0), [lp.Objective(0, 0.5)]],
    ]
    first, second = lp.solve_session_streams(demand_model(), streams, workers=2)
    assert isinstance(first[1], ValueError)
    first = [first[0], first[2]]
    assert [r.revision for r in first] == [1, 2]
    assert [r.result.evaluation.objective for r in first] == pytest.approx([4, 3])
    assert [r.result.evaluation.objective for r in second] == pytest.approx([1, 0.5])
    flat = lp.solve_session_batch(demand_model(), [edits(i) for i in (4.0, 2.0, 6.0)], workers=2)
    assert [r.result.evaluation.objective for r in flat] == pytest.approx([4, 2, 6])
