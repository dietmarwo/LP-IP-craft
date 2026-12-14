"""Adapters used by the replay runner and the differential tests."""

from dataclasses import asdict
from itertools import accumulate
from time import perf_counter

from .oracle import Answer, Prepared, compare, open_highs, require_highs_ok, solve_highs
from .traces import Edit


def session_edits(lp, edit):
    edits = [lp.RowBounds(i, *pair) for i, pair in edit.rows]
    edits.extend(lp.VariableBounds(i, *pair) for i, pair in edit.bounds)
    edits.extend(lp.Objective(i, cost) for i, cost in edit.costs)
    edits.extend(lp.DisableColumn(i) for i in edit.disable)
    if edit.append:
        edits.append(lp.AppendColumns([
            lp.SessionColumn(c.id, [i for i, _ in c.support], [v for _, v in c.support],
                             c.cost, upper=c.upper) for c in edit.append
        ]))
    if edit.offset is not None:
        edits.append(lp.ObjectiveOffset(edit.offset))
    return edits


def edit_session(lp, session, edit, snapshot):
    before = session.revision
    if edit.compact:
        old_ids = session.column_ids
        translated = session.compact(expected_revision=before)
        positions = {identifier: j for j, identifier in enumerate(snapshot.ids)}
        expected = tuple(positions.get(identifier) for identifier in old_ids)
        if translated.old_to_new != expected:
            raise AssertionError("session compaction map diverged from the independent replay")
    else:
        session.apply(session_edits(lp, edit), expected_revision=before)
    if session.revision != before + 1:
        raise AssertionError("session did not advance its revision after the edit")
    if tuple(session.column_ids) != snapshot.ids:
        raise AssertionError("session column IDs diverged from the independent replay")


def edit_highs(solver, current, edit):
    if edit.compact:
        remove = [j for j, identifier in enumerate(current.ids) if identifier in current.retired]
        require_highs_ok(solver.deleteCols(len(remove), remove))
        return
    lookup = {identifier: j for j, identifier in enumerate(current.ids)}
    for changes, indices, change in (
        (edit.rows, None, solver.changeRowsBounds),
        (edit.bounds + tuple((i, (0.0, 0.0)) for i in edit.disable), lookup,
         solver.changeColsBounds),
    ):
        if changes:
            positions = [i if indices is None else indices[i] for i, _ in changes]
            lo, hi = zip(*(pair for _, pair in changes))
            require_highs_ok(change(len(positions), positions, lo, hi))
    if edit.costs:
        positions, costs = zip(*((lookup[i], c) for i, c in edit.costs))
        require_highs_ok(solver.changeColsCost(len(positions), positions, costs))
    if edit.append:
        rows = [i for col in edit.append for i, _ in col.support]
        values = [v for col in edit.append for _, v in col.support]
        starts = list(accumulate((len(col.support) for col in edit.append), initial=0))
        require_highs_ok(solver.addCols(len(edit.append), [c.cost for c in edit.append],
                                       [0.0] * len(edit.append), [c.upper for c in edit.append],
                                       len(rows), starts, rows, values))
    if edit.offset is not None:
        require_highs_ok(solver.changeObjectiveOffset(edit.offset))


def run_block(initial, edits, arm, settings, *, exact_bounds=False):
    session = None
    highs = None
    if arm.startswith("native-"):
        import lp_ip_craft as lp

        native = lp.NativeOptions(presolve=settings == "normal" and arm != "native-session",
                                  component_threads=1)
        options = lp.Options(threads=1)
        version = lp.__version__
    else:
        import highspy

        presolve = "choose" if settings == "normal" else "off"
        version = highspy.Highs().version()
    snapshot = initial
    prior_matrix = None
    previous = None
    results = []
    try:
        for edit in [None, *edits]:
            started = perf_counter()
            if edit is not None:
                previous, snapshot = snapshot, snapshot.apply(edit)
            prepared = Prepared(snapshot, prior_matrix)
            prior_matrix = prepared.matrix
            prepare_seconds = perf_counter() - started
            started_backend = perf_counter()
            if arm == "native-cold":
                model = prepared.native(lp)
                setup_seconds = perf_counter() - started_backend
                result = lp.solve(model, backend="native", options=options, backend_options=native)
            elif arm == "native-session":
                if session is None:
                    session = lp.LpSession(prepared.native(lp), options=options, native_options=native)
                else:
                    edit_session(lp, session, edit, snapshot)
                setup_seconds = perf_counter() - started_backend
                session_result = session.solve()
                if session_result.revision != session.revision:
                    raise AssertionError("session result carries the wrong revision")
                result = session_result.result
            else:
                if highs is None or arm == "highs-cold":
                    if highs is not None:
                        highs.clear()
                    highs = open_highs(highspy, prepared, presolve)
                else:
                    edit_highs(highs, previous, edit)
                setup_seconds = perf_counter() - started_backend
                answer = solve_highs(highs)
            solve_seconds = perf_counter() - started_backend - setup_seconds
            if arm.startswith("native-"):
                answer = Answer.native(result)
            row = compare(prepared, answer, session=arm == "native-session", exact_bounds=exact_bounds)
            row.update(edit="initial" if edit is None else edit.kind, columns=len(snapshot.ids),
                       prepare_seconds=prepare_seconds, setup_seconds=setup_seconds,
                       solve_seconds=solve_seconds, update_seconds=perf_counter() - started)
            if arm.startswith("native-"):
                record_native_backend(row, result)
            if arm == "native-session":
                row.update(reuse=session_result.reuse, session_stats=asdict(session_result.stats))
            results.append(row)
    finally:
        if session is not None:
            session.close()
        if highs is not None:
            highs.clear()
    return version, results


def record_native_backend(row, result):
    report = result.backend
    row.update(native_conversion_seconds=report.conversion_seconds,
               native_solve_seconds=report.solve_seconds, native_check_seconds=report.check_seconds)
    for key in ("refactorizations", "factor_peak_entries", "basis_updates", "phase_one_pivots",
                "failure_site", "presolve_removed_rows", "presolve_removed_columns"):
        value = report.effective_options.get(f"diagnostics.{key}")
        if value is not None:
            row[key] = int(value) if value.isdecimal() else value


def run_batch(trace, workers, settings):
    import lp_ip_craft as lp

    models = []
    prepared_models = []
    rows = []
    matrix = None
    for kind, original in trace.revisions():
        started = perf_counter()
        prepared = Prepared(original, matrix)
        matrix = prepared.matrix
        prepare_seconds = perf_counter() - started
        started = perf_counter()
        models.append(prepared.native(lp))
        prepared_models.append(prepared)
        rows.append(dict(edit=kind, columns=len(original.ids), prepare_seconds=prepare_seconds,
                         setup_seconds=perf_counter() - started))
    results = lp.solve_batch(models, workers=workers, options=lp.Options(threads=1),
                             backend_options=lp.NativeOptions(presolve=settings == "normal",
                                                              component_threads=1))
    for prepared, row, result in zip(prepared_models, rows, results, strict=True):
        if isinstance(result, Exception):
            row.update(status="exception", failures=[str(result)], iterations=0)
            continue
        row.update(compare(prepared, Answer.native(result)))
        record_native_backend(row, result)
    return lp.__version__, rows


def run_streams(trace, workers):
    import lp_ip_craft as lp

    revisions = list(trace.revisions())
    n = len(revisions)
    groups = min(workers, n)
    streams = []
    for group in range(groups):
        start = (group * n + groups - 1) // groups
        end = ((group + 1) * n + groups - 1) // groups
        # Every worker starts from the same model. Recreate the start of
        # later chunks with one fixed-structure edit before their first solve.
        baseline = trace.initial
        current = revisions[start][1]
        patch = Edit(
            rows=tuple((i, pair) for i, pair in enumerate(current.rows) if pair != baseline.rows[i]),
            bounds=tuple((i, pair) for i, pair in enumerate(current.bounds) if pair != baseline.bounds[i]),
            costs=tuple((i, cost) for i, cost in enumerate(current.costs) if cost != baseline.costs[i]),
            offset=None if current.offset == baseline.offset else current.offset,
        )
        streams.append([session_edits(lp, edit) for edit in (patch, *trace.edits[start:end - 1])])
    initial = Prepared(trace.initial)
    results = lp.solve_session_streams(initial.native(lp), streams, workers=workers,
                                       options=lp.Options(threads=1),
                                       native_options=lp.NativeOptions(presolve=False, component_threads=1))
    rows = []
    for (kind, snapshot), outcome in zip(revisions, (r for group in results for r in group), strict=True):
        row = dict(edit=kind, columns=len(snapshot.ids))
        if isinstance(outcome, Exception):
            row.update(status="exception", failures=[str(outcome)], iterations=0)
        else:
            prepared = Prepared(snapshot, initial.matrix)
            result = outcome.result
            row.update(compare(prepared, Answer.native(result), session=True))
            row.update(reuse=outcome.reuse, session_stats=asdict(outcome.stats))
            record_native_backend(row, result)
        rows.append(row)
    return lp.__version__, rows
