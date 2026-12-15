"""Bounded exact-cover heuristics and immutable compiled policies."""

from __future__ import annotations

from collections.abc import Iterable, Mapping
from dataclasses import dataclass
from io import StringIO
import json
from typing import Literal

from ._native import (
    Cancellation,
    HEURISTIC_MAX_JSON_DEPTH,
    HEURISTIC_MAX_SOURCE_BYTES,
    HEURISTIC_SCHEMA_JSON,
    HeuristicProgram,
    HeuristicProgramError,
    PARTITION_MAX_DIRECT_OPERATIONS,
    PartitionSnapshot,
    compile_heuristic_native,
    heuristic_registry_native,
    solve_partition_native,
)


@dataclass(frozen=True)
class PartitionFeatures:
    """LP features in original snapshot order for the nonnegative relaxation."""

    model_id: str
    revision: int
    row_ids: Iterable[int]
    column_ids: Iterable[int]
    row_duals: Iterable[float] | None = None
    lp_primal: Iterable[float] | None = None
    convention: Literal["nonnegative"] = "nonnegative"


@dataclass(frozen=True)
class PartitionLimits:
    """Host budgets for preprocessing, construction and improvement."""

    time_limit_seconds: float | None = 1.0
    max_work: int = 20_000_000
    max_residual_calls: int = 24
    max_residual_columns: int = 500
    max_residual_rows: int = 256
    residual_node_limit: int = 4096
    residual_iteration_limit: int = 4096
    construction_restarts: int = 8
    backtrack_limit: int = 128
    improvement_iterations: int = 20
    trace_limit: int = 128
    #: Re-solve an exact-cover repair that hit its node limit with the
    #: bounded residual MIP and keep the better repair (since 0.37.0).
    residual_fallback: bool = False
    #: Index of the first construction restart; a continuation call skips
    #: the deterministic early restarts (since 0.37.0).
    restart_offset: int = 0


@dataclass(frozen=True)
class PartitionImprovement:
    operation: str
    objective: float
    work: int
    elapsed_seconds: float


@dataclass(frozen=True)
class PartitionDiagnostics:
    work: int
    operations: int
    construction_attempts: int
    backtracks: int
    repair_calls: int
    residual_nodes: int
    residual_iterations: int
    truncated_repairs: int
    truncated_call_cap: int
    truncated_row_cap: int
    truncated_column_cap: int
    truncated_node_limit: int
    residual_fallbacks: int
    max_residual_rows: int
    max_residual_columns: int
    rollbacks: int
    checked_candidates: int
    accepted_improvements: int
    duplicate_columns: int
    forced_columns: int
    components: int
    uncovered_row: int | None
    start_evaluated: bool
    start_accepted: bool
    start_improved: bool
    trace_hash: int


PartitionStatus = Literal["feasible", "no_incumbent"]
PartitionStopReason = Literal["completed", "cancelled", "time_limit", "work_limit", "numerical_failure"]


@dataclass(frozen=True)
class PartitionResult:
    """A checked cover and diagnostics for exactly one snapshot."""

    model_id: str
    revision: int
    status: PartitionStatus
    selected_ids: tuple[int, ...] | None
    objective: float | None
    first_solution_seconds: float | None
    elapsed_seconds: float
    stop_reason: PartitionStopReason
    trace: tuple[PartitionImprovement, ...]
    diagnostics: PartitionDiagnostics


PartitionScoring = Literal["automatic", "cheapest", "savings", "dual_guided", "scarcity"]


@dataclass(frozen=True)
class PartitionConstruct:
    """Construct covers using a native scoring rule."""

    scoring: PartitionScoring = "automatic"
    restarts: int = 8
    top_k: int = 3


@dataclass(frozen=True)
class PartitionDestroy:
    order: Literal["highest_cost", "random", "overlap", "lp_disagreement"]
    columns: int


@dataclass(frozen=True)
class PartitionRepair:
    method: Literal["exact_cover", "residual_mip"]
    max_columns: int


@dataclass(frozen=True)
class PartitionExchange:
    max_columns: int


@dataclass(frozen=True)
class PartitionAccept:
    """Independently check an improvement before committing it."""


PartitionOperation = (
    PartitionConstruct | PartitionDestroy | PartitionRepair | PartitionExchange | PartitionAccept
)


@dataclass(frozen=True)
class HeuristicOperation:
    """An operation in the versioned heuristic language registry."""

    id: str
    operands: tuple[tuple[str, str], ...]
    required_capabilities: tuple[str, ...]
    from_state: str
    to_state: str
    work: str
    cancellation_points: str


def heuristic_registry() -> tuple[HeuristicOperation, ...]:
    """Return metadata from the native operation registry."""
    return tuple(HeuristicOperation(**operation) for operation in heuristic_registry_native())


def heuristic_schema() -> dict[str, object]:
    """Return the JSON Schema for heuristic source documents."""
    return json.loads(HEURISTIC_SCHEMA_JSON)


def _source_error(path: str, expected: str, reason: str) -> HeuristicProgramError:
    error = HeuristicProgramError(f"{path}: expected {expected} ({reason})")
    error.path, error.expected, error.reason = path, expected, reason
    return error


def _mapping_source(source: Mapping[str, object]) -> str:
    """Encode the mapping while enforcing the JSON size and nesting caps."""
    out = StringIO()
    size = 0

    def too_large() -> HeuristicProgramError:
        return _source_error("$", "JSON no larger than 64 KiB", "source size limit exceeded")

    def write(chunk: str, path: str = "$") -> None:
        nonlocal size
        try:
            size += len(chunk.encode())
        except UnicodeEncodeError as error:
            raise _source_error(path, "valid UTF-8 JSON", str(error)) from error
        if size > HEURISTIC_MAX_SOURCE_BYTES:
            raise too_large()
        out.write(chunk)

    def scalar(value: object, path: str) -> None:
        if isinstance(value, str) and len(value) > HEURISTIC_MAX_SOURCE_BYTES - size:
            raise too_large()
        if isinstance(value, int) and value.bit_length() > 1024:
            raise _source_error(path, "finite number", "integer exceeds binary64 range")
        try:
            encoded = json.dumps(value, allow_nan=False, ensure_ascii=False)
        except (TypeError, ValueError) as error:
            raise _source_error(path, "finite JSON scalar", str(error)) from error
        write(encoded, path)

    def visit(value: object, path: str, depth: int) -> None:
        if depth > HEURISTIC_MAX_JSON_DEPTH:
            raise _source_error(path, f"JSON depth at most {HEURISTIC_MAX_JSON_DEPTH}",
                                "input nesting limit exceeded")
        if isinstance(value, Mapping):
            write("{")
            for index, (key, member) in enumerate(value.items()):
                if not isinstance(key, str):
                    raise _source_error(path, "string object key", type(key).__name__)
                if index:
                    write(",")
                scalar(key, path)
                write(":")
                visit(member, f"{path}.{key}", depth + 1)
            write("}")
        elif isinstance(value, (list, tuple)):
            write("[")
            for index, member in enumerate(value):
                if index:
                    write(",")
                visit(member, f"{path}[{index}]", depth + 1)
            write("]")
        else:
            scalar(value, path)

    visit(source, "$", 0)
    return out.getvalue()


def compile_heuristic(
    source: str | Mapping[str, object],
    *,
    target: Literal["exact_cover"] = "exact_cover",
    cache: bool = True,
) -> HeuristicProgram:
    """Compile JSON source into an immutable, shareable exact-cover program.

    Validated programs use a bounded process-local cache. Set `cache=False`
    to bypass it. Program errors include a JSON path, expected input and reason.
    """
    if isinstance(source, Mapping):
        source = _mapping_source(source)
    if not isinstance(source, str):
        raise TypeError("source must be JSON text or a mapping")
    if len(source) > HEURISTIC_MAX_SOURCE_BYTES:
        raise _source_error("$", "JSON no larger than 64 KiB", "source size limit exceeded")
    try:
        return compile_heuristic_native(source, target, cache)
    except UnicodeEncodeError as error:
        raise _source_error("$", "valid UTF-8 JSON", str(error)) from error


def _encode_operations(operations: Iterable[PartitionOperation]) -> list[tuple]:
    def encode(operation: PartitionOperation) -> tuple:
        match operation:
            case PartitionConstruct(scoring, restarts, top_k):
                return ("construct", scoring, restarts, top_k)
            case PartitionDestroy(order, columns):
                return ("destroy", order, columns)
            case PartitionRepair(method, max_columns):
                return ("repair", method, max_columns)
            case PartitionExchange(max_columns):
                return ("exchange", max_columns)
            case PartitionAccept():
                return ("accept",)
        raise TypeError(f"unsupported partition operation {type(operation).__name__}")

    encoded = []
    for index, operation in enumerate(operations):
        if index >= PARTITION_MAX_DIRECT_OPERATIONS:
            raise ValueError("direct operation sequence exceeds the host cap")
        encoded.append(encode(operation))
    return encoded


def solve_partition(
    snapshot: PartitionSnapshot,
    *,
    start: Iterable[int] | None = None,
    prices: Iterable[float] | None = None,
    lp_primal: Iterable[float] | None = None,
    feature_revision: tuple[str, int] | None = None,
    features: PartitionFeatures | None = None,
    limits: PartitionLimits | None = None,
    seed: int = 0,
    heuristic: HeuristicProgram | None = None,
    operations: Iterable[PartitionOperation] | None = None,
    execution: Literal["reference", "bytecode"] = "bytecode",
    cancel: Cancellation | None = None,
) -> PartitionResult:
    """Search for a checked cover of a unit binary partitioning snapshot.

    Pass complete starts by stable column ID. Pass LP features with their
    snapshot identity and ordering. The `prices` and `lp_primal` shortcut
    accepts vectors already in snapshot order and requires `feature_revision`.
    Use `operations` to run a typed sequence of native operations, or
    `heuristic` for a compiled policy. The default runs the built-in native
    search. Each call has private search state and releases the interpreter
    during native execution.
    """
    if heuristic is not None and operations is not None:
        raise ValueError("use either heuristic or operations")
    raw_features = prices is not None or lp_primal is not None
    if features is not None and (raw_features or feature_revision is not None):
        raise ValueError("use either features or the prices/lp_primal shortcut")
    if raw_features:
        if feature_revision is None:
            raise ValueError("prices or lp_primal require feature_revision")
        model_id, revision = feature_revision
        features = PartitionFeatures(
            model_id, revision, snapshot.row_ids, snapshot.column_ids, prices, lp_primal
        )
    elif feature_revision is not None:
        raise ValueError("feature_revision requires prices or lp_primal")

    raw = solve_partition_native(
        snapshot, start, features, limits, seed, heuristic,
        None if operations is None else _encode_operations(operations), execution, cancel,
    )
    selected = raw["selected_ids"]
    return PartitionResult(
        model_id=raw["model_id"],
        revision=raw["revision"],
        status=raw["status"],
        selected_ids=None if selected is None else tuple(selected),
        objective=raw["objective"],
        first_solution_seconds=raw["first_solution_seconds"],
        elapsed_seconds=raw["elapsed_seconds"],
        stop_reason=raw["stop_reason"],
        trace=tuple(PartitionImprovement(**entry) for entry in raw["trace"]),
        diagnostics=PartitionDiagnostics(**raw["diagnostics"]),
    )
