"""Persistent continuous LP sessions and related scenario streams."""

from __future__ import annotations

from collections.abc import Iterable, Mapping
from dataclasses import dataclass
from math import inf
from typing import Literal

from . import Cancellation, LpResiduals, Model, NativeOptions, Options, SolveResult
from . import _backend_settings, _result_from_raw
from ._native import LpSessionNative, solve_session_streams_native


@dataclass(frozen=True)
class RowBounds:
    """Replace the bounds of a row at its original zero-based position."""

    row: int
    lower: float
    upper: float


@dataclass(frozen=True)
class VariableBounds:
    """Replace the bounds of a column identified by its stable ID."""

    id: int
    lower: float
    upper: float


@dataclass(frozen=True)
class Objective:
    """Replace the objective coefficient of a column."""

    id: int
    cost: float


@dataclass(frozen=True)
class ObjectiveOffset:
    offset: float


@dataclass(frozen=True)
class SessionColumn:
    """Append a new column with zero lower bound and sorted row positions."""

    id: int
    rows: Iterable[int]
    values: Iterable[float]
    cost: float
    upper: float = inf


@dataclass(frozen=True)
class AppendColumns:
    columns: Iterable[SessionColumn]


@dataclass(frozen=True)
class DisableColumn:
    """Fix a retired column to zero until compaction."""

    id: int


@dataclass(frozen=True)
class SessionRow:
    """A row to append: ``lower <= sum(values[k] * x[columns[k]]) <= upper``.

    ``columns`` are stable column IDs. ``id`` is a new stable row ID; the
    original rows have IDs equal to their positions.
    """

    id: int
    columns: Iterable[int]
    values: Iterable[float]
    lower: float = -inf
    upper: float = inf


@dataclass(frozen=True)
class AppendRows:
    """Append rows such as cuts (since 0.37.0). The next solve starts from the
    retained basis with the new rows' slacks basic."""

    rows: Iterable[SessionRow]


@dataclass(frozen=True)
class DisableRow:
    """Relax a row to a free row until compaction (since 0.37.0)."""

    id: int


SessionEdit = (
    RowBounds | VariableBounds | Objective | ObjectiveOffset | AppendColumns | DisableColumn
    | AppendRows | DisableRow
)
BasisReuse = Literal["none", "factors", "refactorized", "rebuilt", "basis"]


@dataclass(frozen=True)
class SessionLimits:
    time_limit_seconds: float | None = None
    iteration_limit: int | None = None


@dataclass(frozen=True)
class SessionStats:
    solves: int
    rebuilds: int
    refactors: int
    pivots: int
    warm_pivots: int
    recoveries: int
    factor_reuses: int


@dataclass(frozen=True)
class SessionResult:
    """Original-space solve output and retained-state diagnostics for one revision."""

    revision: int
    result: SolveResult
    reuse: BasisReuse
    residuals: LpResiduals | None
    stats: SessionStats
    #: Infeasible LP: verified Farkas row prices in row order (see the guide).
    dual_ray: tuple[float, ...] | None = None
    #: Positive margin min of y^T (s - A x) over the bounds, for ``dual_ray``.
    farkas_margin: float | None = None
    #: Unbounded LP: a verified improving recession direction.
    primal_ray: tuple[float, ...] | None = None


@dataclass(frozen=True)
class Compaction:
    """Translation from former column and row positions to compacted ones."""

    revision: int
    old_to_new: tuple[int | None, ...]
    row_old_to_new: tuple[int | None, ...] = ()


def _encode_edits(edits: Iterable[SessionEdit]) -> list[tuple]:
    def encode(edit: SessionEdit) -> tuple:
        match edit:
            case RowBounds(row, lower, upper):
                return ("row_bounds", row, lower, upper)
            case VariableBounds(id, lower, upper):
                return ("variable_bounds", id, lower, upper)
            case Objective(id, cost):
                return ("objective", id, cost)
            case ObjectiveOffset(offset):
                return ("objective_offset", offset)
            case AppendColumns(columns):
                return ("append", [
                    (c.id, c.rows, c.values, c.cost, c.upper) for c in columns
                ])
            case DisableColumn(id):
                return ("disable", id)
            case AppendRows(rows):
                return ("append_rows", [
                    (r.id, list(r.columns), list(r.values), float(r.lower), float(r.upper))
                    for r in rows
                ])
            case DisableRow(id):
                return ("disable_row", id)
        raise TypeError(f"unsupported session edit {type(edit).__name__}")

    return [encode(edit) for edit in edits]


def _limits(limits: SessionLimits | None) -> tuple[float | None, int | None]:
    limits = limits if limits is not None else SessionLimits()
    return limits.time_limit_seconds, limits.iteration_limit


def _session_result(raw: dict) -> SessionResult:
    residuals = raw["residuals"]
    return SessionResult(
        revision=raw["revision"],
        result=_result_from_raw(raw["result"]),
        reuse=raw["reuse"],
        residuals=None if residuals is None else LpResiduals(**residuals),
        stats=SessionStats(**raw["stats"]),
        dual_ray=None if raw.get("dual_ray") is None else tuple(raw["dual_ray"]),
        farkas_margin=raw.get("farkas_margin"),
        primal_ray=None if raw.get("primal_ray") is None else tuple(raw["primal_ray"]),
    )


class LpSession:
    """Single-owner continuous LP with opt-in reuse between related solves.

    Start at revision zero with column IDs equal to their original positions.
    Apply a batch of edits against the current revision before solving. A
    failed edit leaves the revision and model intact. Native solves release the
    interpreter. Overlapping operations on the same session raise RuntimeError.
    """

    __slots__ = ("_native",)

    def __init__(
        self,
        model: Model,
        *,
        options: Options | None = None,
        native_options: NativeOptions | str | Mapping[str, object] | None = None,
    ) -> None:
        options = options if options is not None else Options()
        self._native = LpSessionNative(
            model,
            options.feasibility_tolerance,
            options.integrality_tolerance,
            options.threads,
            _backend_settings(native_options),
        )

    def __enter__(self) -> LpSession:
        if self.closed:
            raise RuntimeError("LP session is closed")
        return self

    def __exit__(self, exc_type: object, exc_value: object, traceback: object) -> None:
        self.close()

    @property
    def closed(self) -> bool:
        return self._native.closed

    @property
    def revision(self) -> int:
        return self._native.revision

    @property
    def column_ids(self) -> tuple[int, ...]:
        return tuple(self._native.column_ids)

    @property
    def row_ids(self) -> tuple[int, ...]:
        """Stable row IDs in current row order (since 0.37.0)."""
        return tuple(self._native.row_ids)

    @property
    def model(self) -> Model:
        """An immutable snapshot in current row and column order."""
        return self._native.model

    def apply(self, edits: Iterable[SessionEdit], expected_revision: int) -> int:
        """Validate and apply a batch atomically, returning the new revision."""
        return self._native.apply(_encode_edits(edits), expected_revision)

    def solve(
        self,
        limits: SessionLimits | None = None,
        cancel: Cancellation | None = None,
    ) -> SessionResult:
        """Solve the current revision with optional per-call limits."""
        return _session_result(self._native.solve(
            _limits(limits), cancel if cancel is not None else Cancellation()
        ))

    def stats(self) -> SessionStats:
        return SessionStats(**self._native.stats())

    def reset(self) -> None:
        """Discard retained numerical state for the current revision."""
        self._native.reset()

    def compact(self, expected_revision: int) -> Compaction:
        """Remove disabled columns and rows, returning the position translations."""
        raw = self._native.compact(expected_revision)
        return Compaction(raw["revision"], tuple(raw["old_to_new"]), tuple(raw["row_old_to_new"]))

    def close(self) -> None:
        """Release retained state. Repeated calls are safe."""
        self._native.close()


def _check_workers(workers: int) -> None:
    if isinstance(workers, bool) or not isinstance(workers, int):
        raise TypeError("workers must be an integer")
    if not 1 <= workers <= 16:
        raise ValueError("workers must be in 1..16")


def solve_session_streams(
    model: Model,
    streams: Iterable[Iterable[Iterable[SessionEdit]]],
    *,
    workers: int = 1,
    limits: SessionLimits | None = None,
    options: Options | None = None,
    native_options: NativeOptions | str | Mapping[str, object] | None = None,
    cancel: Cancellation | None = None,
) -> list[list[SessionResult | Exception]]:
    """Run ordered edit streams with a private session per stream.

    Each stream starts from the same model. Its edit batches apply in order
    and a solve follows each batch. Results preserve stream and revision order.
    A failed revision yields an exception value. Limits apply per solve and
    cancellation is shared across all streams.
    """
    _check_workers(workers)
    options = options if options is not None else Options()
    raw = solve_session_streams_native(
        model,
        [[_encode_edits(edits) for edits in stream] for stream in streams],
        workers,
        _limits(limits),
        options.feasibility_tolerance,
        options.integrality_tolerance,
        options.threads,
        cancel if cancel is not None else Cancellation(),
        _backend_settings(native_options),
    )
    return [
        [r if isinstance(r, Exception) else _session_result(r) for r in stream]
        for stream in raw
    ]


def solve_session_batch(
    model: Model,
    scenarios: Iterable[Iterable[SessionEdit]],
    *,
    workers: int = 1,
    limits: SessionLimits | None = None,
    options: Options | None = None,
    native_options: NativeOptions | str | Mapping[str, object] | None = None,
    cancel: Cancellation | None = None,
) -> list[SessionResult | Exception]:
    """Solve related scenarios in consecutive blocks with one session per block.

    Every scenario must set all values that vary across the batch. Results
    preserve input order and each block's revision numbers start at one. Use
    an explicit stream for a sequence of incremental or structural edits.
    """
    _check_workers(workers)
    edits = list(scenarios)
    groups = min(len(edits), workers)
    streams = [
        edits[i * len(edits) // groups : (i + 1) * len(edits) // groups]
        for i in range(groups)
    ]
    results = solve_session_streams(
        model, streams, workers=workers, limits=limits, options=options,
        native_options=native_options, cancel=cancel,
    )
    return [result for stream in results for result in stream]
