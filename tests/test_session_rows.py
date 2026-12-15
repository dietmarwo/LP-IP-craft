"""Appended rows, retired rows, row compaction and checked rays in sessions."""

import math
import random

import pytest

import lp_ip_craft as lp


def box_lp(n=2):
    return lp.Model(sense="minimize", objective=[-1.0, -1.0], lower=[0.0] * 2, upper=[10.0] * 2,
                    kinds=["continuous"] * 2, row_lower=[-math.inf], row_upper=[8.0],
                    indptr=[0, 2], indices=[0, 1], values=[1.0, 2.0])


def test_appended_cut_starts_from_the_retained_basis():
    with lp.LpSession(box_lp()) as session:
        first = session.solve()
        assert first.result.evaluation.objective == pytest.approx(-8.0)
        session.apply([lp.AppendRows([lp.SessionRow(100, [0], [1.0], upper=3.0)])], first.revision)
        second = session.solve()
        assert second.reuse == "basis"
        assert second.result.evaluation.objective == pytest.approx(-5.5)
        assert session.row_ids == (0, 100)
        assert len(second.result.duals.row_duals) == 2


def test_infeasible_rows_give_a_checked_farkas_ray_and_rows_can_be_retired():
    with lp.LpSession(box_lp()) as session:
        session.solve()
        session.apply([lp.AppendRows([lp.SessionRow(7, [0, 1], [1.0, 1.0], lower=20.0)])], session.revision)
        out = session.solve()
        assert out.result.status == "infeasible"
        assert out.dual_ray is not None and out.farkas_margin > 0
        # The certificate in the module's convention: min y^T (s - A x) > 0.
        y = out.dual_ray
        model = session.model
        a_rows = [(model.indices[model.indptr[r]:model.indptr[r + 1]],
                   model.values[model.indptr[r]:model.indptr[r + 1]]) for r in range(model.m)]
        s_term = sum(yr * (model.row_lower[r] if yr > 0 else model.row_upper[r]) for r, yr in enumerate(y) if yr)
        x_term = 0.0
        for j in range(model.n):
            g = -sum(y[r] * vals[list(cols).index(j)] for r, (cols, vals) in enumerate(a_rows) if j in cols)
            x_term += g * (model.lower[j] if g > 0 else model.upper[j])
        assert s_term + x_term > 0
        session.apply([lp.DisableRow(7)], session.revision)
        assert session.solve().result.status == "optimal"
        compaction = session.compact(session.revision)
        assert compaction.row_old_to_new == (0, None)
        assert session.row_ids == (0,)


def test_unbounded_session_reports_a_primal_ray():
    model = lp.Model(sense="minimize", objective=[-1.0, 0.0], lower=[0.0, 0.0], upper=[math.inf, 1.0],
                     kinds=["continuous"] * 2, row_lower=[-math.inf], row_upper=[1.0],
                     indptr=[0, 1], indices=[1], values=[1.0])
    with lp.LpSession(model) as session:
        out = session.solve()
        assert out.result.status == "unbounded"
        assert out.primal_ray is not None and out.primal_ray[0] > 0


def test_invalid_row_edits_leave_the_session_unchanged():
    with lp.LpSession(box_lp()) as session:
        revision = session.revision
        for edit in (
            lp.AppendRows([lp.SessionRow(0, [0], [1.0], upper=1.0)]),       # ID of an original row
            lp.AppendRows([lp.SessionRow(5, [9], [1.0], upper=1.0)]),       # unknown column
            lp.AppendRows([lp.SessionRow(5, [0, 0], [1.0, 1.0], upper=1.0)]),  # repeated column
            lp.AppendRows([lp.SessionRow(5, [0], [math.nan], upper=1.0)]),
            lp.AppendRows([lp.SessionRow(5, [0], [1.0], lower=2.0, upper=1.0)]),
            lp.DisableRow(42),
        ):
            with pytest.raises(ValueError):
                session.apply([edit], revision)
        assert session.revision == revision and session.row_ids == (0,)


@pytest.mark.parametrize("seed", range(12))
def test_random_cut_sequences_match_highspy(seed):
    highspy = pytest.importorskip("highspy")
    rng = random.Random(seed)
    n, m = 6, 4
    objective = [rng.uniform(-3, 1) for _ in range(n)]
    rows = [sorted(rng.sample(range(n), rng.randint(2, n))) for _ in range(m)]
    values = [[rng.uniform(0.2, 3) for _ in r] for r in rows]
    upper = [rng.uniform(5, 15) for _ in range(m)]
    model = lp.Model(sense="minimize", objective=objective, lower=[0.0] * n, upper=[4.0] * n,
                     kinds=["continuous"] * n, row_lower=[-math.inf] * m, row_upper=upper,
                     indptr=[0] + list(__import__("itertools").accumulate(len(r) for r in rows)),
                     indices=[j for r in rows for j in r], values=[v for vs in values for v in vs])
    h = highspy.Highs()
    h.setOptionValue("output_flag", False)
    h.passModel(_highs_lp(highspy, model))
    with lp.LpSession(model) as session:
        next_id = m
        for step in range(8):
            out = session.solve()
            h.run()
            status = h.getModelStatus()
            if out.result.status == "optimal":
                assert status == highspy.HighsModelStatus.kOptimal
                assert out.result.evaluation.objective == pytest.approx(h.getInfo().objective_function_value, abs=1e-6)
            else:
                assert out.result.status == "infeasible"
                assert status == highspy.HighsModelStatus.kInfeasible
                break
            cols = sorted(rng.sample(range(n), rng.randint(1, n)))
            vals = [rng.uniform(0.1, 2.0) for _ in cols]
            rhs = rng.uniform(0.5, 6.0)
            if rng.random() < 0.25 and session.row_ids[-1] >= m:
                session.apply([lp.DisableRow(session.row_ids[-1])], session.revision)
                h.changeRowBounds(len(session.row_ids) - 1, -highspy.kHighsInf, highspy.kHighsInf)
                continue
            session.apply([lp.AppendRows([lp.SessionRow(next_id, cols, vals, upper=rhs)])], session.revision)
            h.addRow(-highspy.kHighsInf, rhs, len(cols), cols, vals)
            next_id += 1


def _highs_lp(highspy, model):
    lp_ = highspy.HighsLp()
    lp_.num_col_ = model.n
    lp_.num_row_ = model.m
    lp_.col_cost_ = list(model.objective)
    lp_.col_lower_ = list(model.lower)
    lp_.col_upper_ = list(model.upper)
    lp_.row_lower_ = [-highspy.kHighsInf if math.isinf(v) else v for v in model.row_lower]
    lp_.row_upper_ = [highspy.kHighsInf if math.isinf(v) else v for v in model.row_upper]
    lp_.a_matrix_.format_ = highspy.MatrixFormat.kRowwise
    lp_.a_matrix_.start_ = list(model.indptr)
    lp_.a_matrix_.index_ = list(model.indices)
    lp_.a_matrix_.value_ = list(model.values)
    return lp_
