"""Session replay against cold native and an independent HiGHS LP oracle."""

from fractions import Fraction
from math import inf

import pytest
import lp_ip_craft as lp

from benchmarks.lp_session.backends import edit_session, run_block
from benchmarks.lp_session.oracle import Answer, Prepared, compare, objectives_agree
from benchmarks.lp_session.traces import Column, Edit, Snapshot, golden_trace, growing_trace, scenario_trace


def check_exact(prepared, result, optimum):
    answer = Answer.native(result)
    checked = compare(prepared, answer, session=True, exact_bounds=True)
    assert not checked["failures"], checked
    assert answer.status == "optimal"
    assert objectives_agree(checked["objective"], float(optimum))
    if result.best_bound is not None:
        if prepared.snapshot.sense == "minimize":
            assert Fraction(result.best_bound) <= optimum
        else:
            assert Fraction(result.best_bound) >= optimum


def test_golden_append_disable_compact_and_factor_reuse():
    trace = golden_trace()
    snapshot = trace.initial
    with lp.LpSession(Prepared(snapshot).native(lp)) as session:
        first = session.solve()
        check_exact(Prepared(snapshot), first.result, Fraction(8))
        previous_refactors = first.stats.refactors
        session.apply([], expected_revision=session.revision)
        repeated = session.solve()
        assert repeated.reuse == "factors"
        assert repeated.stats.refactors == previous_refactors
        check_exact(Prepared(snapshot), repeated.result, Fraction(8))
        for edit, optimum in zip(trace.edits, (7, 8, 8), strict=True):
            snapshot = snapshot.apply(edit)
            edit_session(lp, session, edit, snapshot)
            solved = session.solve()
            assert solved.revision == session.revision
            check_exact(Prepared(snapshot), solved.result, Fraction(optimum))


@pytest.mark.parametrize("sense", ["minimize", "maximize"])
def test_fractional_master_original_sign_and_safe_bound(sense):
    sign = 1 if sense == "minimize" else -1
    snapshot = Snapshot.from_columns(
        ((1.0, 1.0),) * 3,
        tuple(Column(j, tuple((i, 1.0) for i in rows), sign * cost)
              for j, (rows, cost) in enumerate((((0, 1), 1), ((0, 2), 1), ((1, 2), 1),
                                                ((0,), 2), ((1,), 2), ((2,), 2)))),
        sense=sense, offset=0.25,
    )
    prepared = Prepared(snapshot)
    with lp.LpSession(prepared.native(lp)) as session:
        solved = session.solve()
        check_exact(prepared, solved.result, Fraction(sign * 6 + 1, 4))
        assert solved.result.candidate[:3] == pytest.approx([0.5, 0.5, 0.5])
        assert solved.result.duals.row_duals == pytest.approx([sign * 0.5] * 3)


def test_append_with_widely_separated_costs():
    snapshot = golden_trace().initial
    joint = snapshot.matrix[2]
    cheap = Fraction(1, 4096)
    revised = Edit(append=(Column(100, joint, float(cheap)), Column(300, joint, 2.0 ** 24)))
    with lp.LpSession(Prepared(snapshot).native(lp)) as session:
        check_exact(Prepared(snapshot), session.solve().result, Fraction(8))
        snapshot = snapshot.apply(revised)
        edit_session(lp, session, revised, snapshot)
        check_exact(Prepared(snapshot), session.solve().result, cheap)


def test_unbounded_revision_hides_old_prices_and_recovers():
    snapshot = Snapshot.from_columns((), (Column(0, (), -2.0, 4.0),))
    with lp.LpSession(Prepared(snapshot).native(lp)) as session:
        bounded = session.solve().result
        assert bounded.best_bound is not None
        check_exact(Prepared(snapshot), bounded, Fraction(-8))
        for edit in (Edit(bounds=((0, (0.0, inf)),)), Edit(costs=((0, 1.0),))):
            snapshot = snapshot.apply(edit)
            edit_session(lp, session, edit, snapshot)
            result = session.solve().result
            if edit.bounds:
                assert result.status == "unbounded"
                assert not compare(Prepared(snapshot), Answer.native(result), session=True)["failures"]
            else:
                check_exact(Prepared(snapshot), result, Fraction(0))


def replay(trace):
    _, reference = run_block(trace.initial, trace.edits, "highs-cold", "aligned")
    for arm in ("native-cold", "native-session", "highs-session"):
        _, results = run_block(trace.initial, trace.edits, arm, "aligned", exact_bounds=arm == "native-session")
        previous = None
        for i, (observed, expected) in enumerate(zip(results, reference, strict=True)):
            info = (trace.name, trace.seed, trace.digest, i, arm, observed, expected)
            status = "infeasible" if trace.name == "scenario-interruptions" and i % 10 == 1 else "optimal"
            assert expected["status"] == status, info
            assert not expected["failures"], info
            assert not observed["failures"], info
            assert observed["status"] == expected["status"], info
            if expected["status"] == "optimal":
                assert objectives_agree(observed["objective"], expected["objective"]), info
                if trace.name == "growing" and observed["edit"] == "append" and previous is not None:
                    assert observed["objective"] <= previous + 1e-7, info
            previous = observed.get("objective")


@pytest.fixture(scope="module")
def isolated_highs_scheduler():
    highspy = pytest.importorskip("highspy")
    # The oracle requests one thread, while other test modules use HiGHS's
    # default thread count. HiGHS caches the first count in a global scheduler.
    highspy.Highs.resetGlobalScheduler(True)
    yield
    highspy.Highs.resetGlobalScheduler(True)


@pytest.mark.parametrize("family", ["bounded", "degenerate", "scaled", "interruptions", "maximize"])
def test_fixed_matrix_highs_replay(family, isolated_highs_scheduler):
    trace = scenario_trace(901, 206, family=family, rows=9, extras=33)
    if family == "interruptions":
        _, reference = run_block(trace.initial, trace.edits, "highs-cold", "aligned")
        assert {row["status"] for row in reference} == {"infeasible", "optimal"}
    replay(trace)


@pytest.mark.parametrize("first_seed", range(2000, 2050, 10))
def test_growing_matrix_highs_replay(first_seed, isolated_highs_scheduler):
    for seed in range(first_seed, first_seed + 10):
        trace = growing_trace(seed, 20, rows=10, extras=25)
        cuts = [i for i, edit in enumerate(trace.edits) if edit.compact]
        assert len(cuts) == 2, (seed, cuts)
        replay(trace)
