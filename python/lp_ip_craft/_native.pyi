from typing import Any, Iterable, Literal, Optional, Sequence

class EvaluationError(RuntimeError):
    """Floating-point evaluation failed, for example a row activity overflowed."""

class BackendError(RuntimeError):
    """A native backend failed to set up or run the model."""

class Model:
    """A validated LP or mixed-integer LP; immutable and picklable.

    ``A`` is given in canonical zero-based CSR form: ``indptr`` has ``m + 1``
    entries from 0 to ``nnz``; each row's ``indices`` are strictly increasing
    and below ``n``. ``m`` is ``len(row_lower)``. ``kinds`` defaults to all
    ``"continuous"``.
    """

    def __init__(
        self,
        *,
        objective: Iterable[float],
        lower: Iterable[float],
        upper: Iterable[float],
        row_lower: Iterable[float],
        row_upper: Iterable[float],
        indptr: Iterable[int],
        indices: Iterable[int],
        values: Iterable[float],
        kinds: Optional[Iterable[Literal["continuous", "integer", "binary"]]] = None,
        sense: Literal["minimize", "maximize"] = "minimize",
        objective_offset: float = 0.0,
    ) -> None: ...
    @property
    def n(self) -> int: ...
    @property
    def m(self) -> int: ...
    @property
    def nnz(self) -> int: ...
    @property
    def is_mip(self) -> bool: ...
    @property
    def sense(self) -> Literal["minimize", "maximize"]: ...
    @property
    def objective(self) -> list[float]: ...
    @property
    def objective_offset(self) -> float: ...
    @property
    def lower(self) -> list[float]: ...
    @property
    def upper(self) -> list[float]: ...
    @property
    def kinds(self) -> list[Literal["continuous", "integer", "binary"]]: ...
    @property
    def row_lower(self) -> list[float]: ...
    @property
    def row_upper(self) -> list[float]: ...
    @property
    def indptr(self) -> list[int]: ...
    @property
    def indices(self) -> list[int]: ...
    @property
    def values(self) -> list[float]: ...

class Cancellation:
    """Cooperative cancellation flag; checked at the solver's checkpoints."""

    def __init__(self) -> None: ...
    def cancel(self) -> None: ...
    @property
    def cancelled(self) -> bool: ...

def backends() -> list[str]: ...
def solve_native(
    model: Model,
    start: Optional[Iterable[float]],
    feasibility_tolerance: float,
    integrality_tolerance: float,
    threads: int,
    cancellation: Cancellation,
    backend: str,
    backend_options: Optional[dict[str, Any]],
) -> dict[str, Any]: ...
def evaluate(
    model: Model,
    x: Iterable[float],
    feasibility_tolerance: float,
    integrality_tolerance: float,
) -> dict[str, Any]: ...
def lp_residuals(
    model: Model,
    x: Iterable[float],
    row_duals: Iterable[float],
    reduced_costs: Iterable[float],
) -> dict[str, float]: ...
def safe_dual_bound(
    model: Model,
    row_duals: Iterable[float],
) -> dict[str, Any]: ...

def solve_batch_native(models: list[Model], workers: int, feasibility_tolerance: float, integrality_tolerance: float, threads: int, cancellation: Cancellation, backend_options: Optional[dict[str, Any]]) -> list[Any]: ...

def solve_rcpsp(
    durations: Sequence[int],
    demands: Sequence[Sequence[int]],
    capacities: Sequence[int],
    arcs: Sequence[tuple[int, int]],
    *,
    start: Optional[Sequence[int]] = None,
    time_limit_seconds: Optional[float] = None,
    node_limit: int = 100_000,
    trials: int = 256,
    heuristic: str = "justify",
    propagation: str = "energetic",
    branching: str = "conflict",
    descending: bool = False,
    seed: int = 0,
    disjunctive_pairs: bool = True,
    unary_edges: bool = False,
) -> dict[str, Any]: ...

class LpSessionNative:
    def __init__(
        self,
        model: Model,
        feasibility_tolerance: float,
        integrality_tolerance: float,
        threads: int,
        settings: dict[str, object] | None,
    ) -> None: ...
    @property
    def closed(self) -> bool: ...
    @property
    def revision(self) -> int: ...
    @property
    def column_ids(self) -> list[int]: ...
    @property
    def model(self) -> Model: ...
    def close(self) -> None: ...
    def apply(self, edits: list[tuple], expected_revision: int) -> int: ...
    def solve(self, limits: tuple[float | None, int | None], cancellation: Cancellation) -> dict[str, Any]: ...
    def stats(self) -> dict[str, int]: ...
    def reset(self) -> None: ...
    def compact(self, expected_revision: int) -> dict[str, Any]: ...

def solve_session_streams_native(
    model: Model,
    streams: list[list[list[tuple]]],
    workers: int,
    limits: tuple[float | None, int | None],
    feasibility_tolerance: float,
    integrality_tolerance: float,
    threads: int,
    cancellation: Cancellation,
    settings: dict[str, object] | None,
) -> list[list[dict[str, Any] | Exception]]: ...

class PartitionSnapshot:
    """Immutable column-oriented snapshot of a binary exact-cover model."""

    def __init__(
        self,
        model_id: str,
        revision: int,
        row_ids: Iterable[int],
        column_ids: Iterable[int],
        indptr: Iterable[int],
        indices: Iterable[int],
        costs: Iterable[float],
        incumbent_ids: Iterable[int] | None = None,
    ) -> None: ...
    @staticmethod
    def from_model(
        model: Model,
        *,
        model_id: str,
        revision: int = 0,
        row_ids: Iterable[int] | None = None,
        column_ids: Iterable[int] | None = None,
        incumbent_ids: Iterable[int] | None = None,
    ) -> PartitionSnapshot: ...
    @property
    def model_id(self) -> str: ...
    @property
    def revision(self) -> int: ...
    @property
    def row_ids(self) -> tuple[int, ...]: ...
    @property
    def column_ids(self) -> tuple[int, ...]: ...
    @property
    def indptr(self) -> tuple[int, ...]: ...
    @property
    def indices(self) -> tuple[int, ...]: ...
    @property
    def costs(self) -> tuple[float, ...]: ...
    @property
    def incumbent_ids(self) -> tuple[int, ...] | None: ...

class HeuristicProgramError(ValueError):
    path: str
    expected: str
    reason: str

class HeuristicProgram:
    @property
    def hash(self) -> str: ...
    @property
    def required_capabilities(self) -> tuple[str, ...]: ...
    @property
    def max_operation_visits(self) -> int: ...

HEURISTIC_MAX_JSON_DEPTH: int
HEURISTIC_MAX_SOURCE_BYTES: int
HEURISTIC_SCHEMA_JSON: str
PARTITION_MAX_DIRECT_OPERATIONS: int

def compile_heuristic_native(source: str, target: str, cache: bool) -> HeuristicProgram: ...
def heuristic_registry_native() -> list[dict[str, Any]]: ...
def solve_partition_native(
    snapshot: PartitionSnapshot,
    start: Iterable[int] | None,
    features: object | None,
    limits: object | None,
    seed: int,
    program: HeuristicProgram | None,
    operations: list[tuple] | None,
    execution: str,
    cancel: Cancellation | None,
) -> dict[str, Any]: ...
