"""Checked local search for binary selections and item-to-bin assignments.

Both kernels take an immutable model, validated once and reusable across
calls, and return the best checked answer found within a time and work
limit. Calls chain: pass a result back as ``start`` to continue with a fresh
seed. A result without an answer never proves infeasibility.
"""

from __future__ import annotations

import math
from collections.abc import Iterable, Mapping, Sequence
from array import array
from dataclasses import dataclass, field
from typing import Literal

from ._native import (
    Cancellation,
    Model,
    assignment_model_native,
    check_assignment_native,
    selection_model_native,
    solve_assignment_native,
    solve_selection_native,
)

Sense = Literal["minimize", "maximize"]
StopReason = Literal["proved", "completed", "time_limit", "work_limit", "cancelled"]


def _flat(values) -> list:
    if hasattr(values, "tolist"):
        values = values.tolist()
    out = []
    for row in values:
        if hasattr(row, "tolist"):
            row = row.tolist()
        if isinstance(row, (list, tuple)):
            out.extend(row)
        else:
            out.append(row)
    return out


def _sense(sense: str) -> bool:
    if sense not in ("minimize", "maximize"):
        raise ValueError("sense must be 'minimize' or 'maximize'")
    return sense == "maximize"


@dataclass(frozen=True)
class Row:
    """A linear row ``lower <= sum(values[k] * x[indices[k]]) <= upper``."""

    indices: Sequence[int]
    values: Sequence[float]
    lower: float = -math.inf
    upper: float = math.inf


def _graph_endpoints(edges: Iterable[tuple[int, int]], *, compact: bool):
    if compact:
        first, second = array("I"), array("I")
        for i, j in edges:
            try:
                first.append(i)
                second.append(j)
            except (OverflowError, TypeError) as exc:
                raise ValueError("edges require nonnegative integer endpoint positions") from exc
        return first, second
    edges = list(edges)
    return [edge[0] for edge in edges], [edge[1] for edge in edges]


class SelectionModel:
    """Binary decisions with linear rows, conflicts and quadratic terms.

    ``rows`` take any finite coefficients (knapsack, cover, cardinality,
    multiple choice, linking rows). ``conflicts`` are pairs that may not both
    be selected. ``quadratic`` adds ``q * x_i * x_j`` to the objective.
    ``clique_edges`` switches to clique mode: the selection must be a clique
    of that graph, the objective maximizes nonnegative vertex weights, and an
    exact branch and bound can prove optimality. ``clique_mode="sparse"``
    uses adjacency lists and supports heuristic quadratic edge objectives.
    Positions index variables;
    ``ids`` label them in results (default: positions).
    """

    def __init__(
        self,
        costs: Sequence[float],
        *,
        sense: Sense = "minimize",
        rows: Iterable[Row] = (),
        conflicts: Iterable[tuple[int, int]] = (),
        clique_edges: Iterable[tuple[int, int]] | None = None,
        clique_mode: Literal["bitset", "sparse"] = "bitset",
        quadratic: Iterable[tuple[int, int, float]] = (),
        fixed: Sequence[int | None] | Mapping[int, int] | None = None,
        ids: Sequence[int] | None = None,
        model_id: str = "selection",
    ) -> None:
        costs = [float(c) for c in _flat(costs)]
        n = len(costs)
        self.ids = tuple(range(n)) if ids is None else tuple(int(i) for i in ids)
        row_ptr, row_index, row_value, row_lower, row_upper = [0], [], [], [], []
        for row in rows:
            merged: dict[int, float] = {}
            for j, a in zip(row.indices, row.values, strict=True):
                merged[int(j)] = merged.get(int(j), 0.0) + float(a)
            for j in sorted(merged):
                if merged[j] != 0.0:
                    row_index.append(j)
                    row_value.append(merged[j])
            row_ptr.append(len(row_index))
            row_lower.append(float(row.lower))
            row_upper.append(float(row.upper))
        clique = clique_edges is not None
        edge_i, edge_j = _graph_endpoints(
            clique_edges if clique else conflicts, compact=clique_mode == "sparse",
        )
        quad = list(quadratic)
        if fixed is None:
            fixed_list: list[int] = []
        elif isinstance(fixed, Mapping):
            fixed_list = [-1] * n
            for j, v in fixed.items():
                fixed_list[int(j)] = int(v)
        else:
            fixed_list = [-1 if v is None else int(v) for v in fixed]
        self.sense = sense
        self._native = selection_model_native(
            model_id, _sense(sense), self.ids, costs, row_ptr, row_index, row_value,
            row_lower, row_upper, edge_i, edge_j, clique,
            [q[0] for q in quad], [q[1] for q in quad], [q[2] for q in quad], fixed_list, clique_mode,
        )
        self.model_id = model_id

    @classmethod
    def from_model(cls, model: Model, *, ids: Sequence[int] | None = None,
                   model_id: str = "selection") -> SelectionModel:
        """Recognize a binary :class:`Model` (CSR rows) as a selection model.

        Every variable must be binary or integer with bounds 0 and 1, and the
        objective offset must be zero. Rows of the form ``x_i + x_j <= 1``
        become conflicts. Raises ValueError otherwise.
        """
        kinds, lower, upper = model.kinds, model.lower, model.upper
        for j, (kind, lo, up) in enumerate(zip(kinds, lower, upper)):
            if kind == "continuous" or lo < 0 or up > 1 or lo > 0 and up < 1:
                raise ValueError(f"variable {j} is not binary")
        if model.objective_offset != 0.0:
            raise ValueError("the objective offset must be zero")
        indptr, indices, values = model.indptr, model.indices, model.values
        rows, conflicts = [], []
        for r in range(model.m):
            cols = indices[indptr[r]:indptr[r + 1]]
            vals = values[indptr[r]:indptr[r + 1]]
            lo, up = model.row_lower[r], model.row_upper[r]
            if len(cols) == 2 and vals[0] == vals[1] == 1.0 and up == 1.0 and lo <= 0.0:
                conflicts.append((cols[0], cols[1]))
            else:
                rows.append(Row(cols, vals, lo, up))
        fixed = [1 if lo == 1 else 0 if up == 0 else None for lo, up in zip(lower, upper)]
        return cls(model.objective, sense=model.sense, rows=rows, conflicts=conflicts,
                   fixed=fixed, ids=ids, model_id=model_id)

    @property
    def variables(self) -> int:
        return self._native.variables

    @property
    def integral(self) -> bool:
        return self._native.integral

    @property
    def clique(self) -> bool:
        return self._native.clique

    def check(self, selected_ids: Iterable[int]) -> float:
        """Independent check; returns the objective or raises ValueError."""
        return self._native.check(list(selected_ids))


@dataclass(frozen=True)
class SelectionLimits:
    time_limit_seconds: float | None = 1.0
    max_work: int = 2_000_000_000
    trace_limit: int = 128
    exact_repair_size: int = 14
    clique_exact: bool = True


@dataclass(frozen=True)
class KernelImprovement:
    source: str
    objective: float
    work: int
    elapsed_seconds: float


@dataclass(frozen=True)
class SelectionResult:
    model_id: str
    status: Literal["feasible", "no_incumbent"]
    selected_ids: tuple[int, ...] | None
    objective: float | None
    bound: float | None
    first_solution_seconds: float | None
    elapsed_seconds: float
    stop_reason: StopReason
    trace: tuple[KernelImprovement, ...]
    diagnostics: dict = field(default_factory=dict)


def solve_selection(
    model: SelectionModel,
    *,
    start: Iterable[int] | None = None,
    seed: int = 0,
    limits: SelectionLimits | None = None,
    cancel: Cancellation | None = None,
) -> SelectionResult:
    """Search for a checked selection. ``start`` lists selected IDs.

    A feasible start is never lost; an infeasible start seeds the search
    and is reported in ``diagnostics['start_violation']``. ``stop_reason``
    ``"proved"`` means the result is optimal (clique mode) or every variable
    is fixed. ``bound`` is a proven bound in clique mode.
    """
    limits = limits or SelectionLimits()
    raw = solve_selection_native(
        model._native, None if start is None else list(start), seed, limits.time_limit_seconds,
        limits.max_work, limits.trace_limit, limits.exact_repair_size, limits.clique_exact, cancel,
    )
    selected = raw["selected_ids"]
    return SelectionResult(
        model_id=raw["model_id"],
        status="feasible" if selected is not None else "no_incumbent",
        selected_ids=None if selected is None else tuple(selected),
        objective=raw["objective"],
        bound=raw["bound"],
        first_solution_seconds=raw["first_solution_seconds"],
        elapsed_seconds=raw["elapsed_seconds"],
        stop_reason=raw["stop_reason"],
        trace=tuple(KernelImprovement(*entry) for entry in raw["trace"]),
        diagnostics=raw["diagnostics"],
    )


class AssignmentModel:
    """Items assigned to bins, with capacities, conflicts and opening costs.

    Give ``costs`` as an items x bins matrix when every bin is eligible, or
    ``eligible`` as one mapping ``{bin: cost}`` per item. ``weights`` is
    items x dimensions and ``capacities`` bins x dimensions (``math.inf`` for
    none); ``min_loads`` adds lower limits. ``optional`` items may stay
    unassigned at ``unassigned_costs``. ``open_costs`` charge every bin that
    holds an item, and ``open_bins=(lo, hi)`` bounds their number.
    ``conflicts`` are item pairs that may not share a bin; ``classes`` and
    ``max_classes`` limit distinct classes per bin. ``pair_weights`` (a list
    of ``(i, j, w)``) or ``pair_matrix`` (a symmetric items x items matrix)
    add ``w`` for every pair of items sharing a bin, and ``product=(A, B)`` adds
    ``(sum_i A[i][b_i]) * (sum_i B[i][b_i])``.
    """

    def __init__(
        self,
        items: int | Sequence[int],
        bins: int | Sequence[int],
        *,
        sense: Sense = "minimize",
        costs=None,
        eligible: Sequence[Mapping[int, float]] | None = None,
        weights=None,
        capacities=None,
        min_loads=None,
        optional: Sequence[bool] | None = None,
        unassigned_costs: Sequence[float] | None = None,
        open_costs: Sequence[float] | None = None,
        open_bins: tuple[int, int] | None = None,
        conflicts: Iterable[tuple[int, int]] = (),
        classes: Sequence[int] | None = None,
        max_classes: Sequence[int] | None = None,
        pair_weights: Iterable[tuple[int, int, float]] | None = None,
        pair_matrix=None,
        product=None,
        model_id: str = "assignment",
    ) -> None:
        item_ids = list(range(items)) if isinstance(items, int) else [int(i) for i in items]
        bin_ids = list(range(bins)) if isinstance(bins, int) else [int(b) for b in bins]
        n, m = len(item_ids), len(bin_ids)
        item_ptr, pair_bin, pair_cost = [], [], []
        if eligible is not None:
            if costs is not None:
                raise ValueError("use either costs or eligible")
            item_ptr = [0]
            for entry in eligible:
                for b in sorted(entry):
                    pair_bin.append(int(b))
                    pair_cost.append(float(entry[b]))
                item_ptr.append(len(pair_bin))
        dense_cost = [] if costs is None else [float(c) for c in _flat(costs)]
        if weights is None:
            dims, flat_w, flat_c = 0, [], []
        else:
            flat_w = [float(w) for w in _flat(weights)]
            dims = len(flat_w) // n if n else 0
            if capacities is None:
                raise ValueError("weights need capacities")
            flat_c = [float(c) for c in _flat(capacities)]
        flat_lo = [] if min_loads is None else [float(c) for c in _flat(min_loads)]
        lo, hi = (0, m) if open_bins is None else open_bins
        conflict_u, conflict_v = _graph_endpoints(conflicts, compact=n * m > 20_000_000)
        pair_i, pair_j, pair_w = [], [], []
        for i, j, w in pair_weights or ():
            pair_i.append(int(i))
            pair_j.append(int(j))
            pair_w.append(float(w))
        dense_pairs = [] if pair_matrix is None else [float(w) for w in _flat(pair_matrix)]
        product_a, product_b = ([], []) if product is None else (
            [float(v) for v in _flat(product[0])], [float(v) for v in _flat(product[1])])
        fields = dict(
            model_id=model_id, maximize=_sense(sense), item_ids=item_ids, bin_ids=bin_ids,
            item_ptr=item_ptr, pair_bin=pair_bin, pair_cost=pair_cost, dense_cost=dense_cost,
            dimensions=dims, weights=flat_w, capacity=flat_c, min_load=flat_lo,
            optional=[] if optional is None else [bool(o) for o in optional],
            unassigned_cost=[] if unassigned_costs is None else [float(c) for c in unassigned_costs],
            open_cost=[] if open_costs is None else [float(c) for c in open_costs],
            min_open=int(lo), max_open=int(hi),
            conflict_u=conflict_u, conflict_v=conflict_v,
            classes=[] if classes is None else [int(c) for c in classes],
            max_classes=[] if max_classes is None else [int(c) for c in max_classes],
            pair_i=pair_i, pair_j=pair_j, pair_w=pair_w, dense_pair_weights=dense_pairs,
            product_a=product_a, product_b=product_b,
        )
        self._native = assignment_model_native(_Fields(fields))
        self.item_ids = tuple(item_ids)
        self.bin_ids = tuple(bin_ids)
        self.sense = sense
        self.model_id = model_id

    @property
    def items(self) -> int:
        return self._native.items

    @property
    def bins(self) -> int:
        return self._native.bins

    @property
    def integral(self) -> bool:
        return self._native.integral

    def check(self, assignment: Sequence[int | None]) -> float:
        """Independent check of one bin ID (or None) per item."""
        return check_assignment_native(self._native, list(assignment))


class _Fields:
    """Attribute view of a dict for the native extractor."""

    def __init__(self, values: dict) -> None:
        self.__dict__.update(values)


@dataclass(frozen=True)
class AssignmentLimits:
    time_limit_seconds: float | None = 1.0
    max_work: int = 2_000_000_000
    trace_limit: int = 128


@dataclass(frozen=True)
class AssignmentResult:
    model_id: str
    status: Literal["feasible", "no_incumbent"]
    assignment: tuple[int | None, ...] | None
    objective: float | None
    first_solution_seconds: float | None
    elapsed_seconds: float
    stop_reason: StopReason
    trace: tuple[KernelImprovement, ...]
    diagnostics: dict = field(default_factory=dict)

    def bins(self) -> dict[int, list[int]]:
        """Bin ID -> item positions, for the bins that hold an item."""
        out: dict[int, list[int]] = {}
        for i, b in enumerate(self.assignment or ()):
            if b is not None:
                out.setdefault(b, []).append(i)
        return out


def solve_assignment(
    model: AssignmentModel,
    *,
    start: Sequence[int | None] | None = None,
    seed: int = 0,
    limits: AssignmentLimits | None = None,
    cancel: Cancellation | None = None,
    mode: Literal["auto", "colouring", "colouring_tabu"] = "auto",
) -> AssignmentResult:
    """Search for a checked assignment. ``start`` holds a bin ID or None per item.

    ``diagnostics['mode']`` names the search: ``open_set`` (uncapacitated
    location), ``bin_count`` (minimize the number of bins: packing,
    colouring) or ``general``. Opt into ``mode="colouring"`` for pure
    conflict graphs with unit opening costs. ``mode="colouring_tabu"``
    disables crossover. In these modes and in ``bin_count``,
    ``stop_reason="proved"`` means the bin count met a lower bound.
    """
    limits = limits or AssignmentLimits()
    raw = solve_assignment_native(
        model._native, None if start is None else list(start), seed,
        limits.time_limit_seconds, limits.max_work, limits.trace_limit, cancel, mode,
    )
    assignment = raw["assignment"]
    return AssignmentResult(
        model_id=raw["model_id"],
        status="feasible" if assignment is not None else "no_incumbent",
        assignment=None if assignment is None else tuple(assignment),
        objective=raw["objective"],
        first_solution_seconds=raw["first_solution_seconds"],
        elapsed_seconds=raw["elapsed_seconds"],
        stop_reason=raw["stop_reason"],
        trace=tuple(KernelImprovement(*entry) for entry in raw["trace"]),
        diagnostics=raw["diagnostics"],
    )


@dataclass(frozen=True)
class StructureReport:
    """Which of the binary kernels accept a model, and why not."""

    variables: int
    rows: int
    nonzeros: int
    binary: bool
    row_kinds: dict[str, int]
    partition: str
    selection: str
    assignment_groups: int
    notes: tuple[str, ...]

    @property
    def partition_ok(self) -> bool:
        return self.partition == "yes"

    @property
    def selection_ok(self) -> bool:
        return self.selection == "yes"


def analyze_binary(model: Model) -> StructureReport:
    """One pass over the rows; no search. Never approximates a constraint."""
    n, m = model.n, model.m
    kinds, lower, upper = model.kinds, model.lower, model.upper
    binary = all(k != "continuous" and lo >= 0 and up <= 1 for k, lo, up in zip(kinds, lower, upper))
    indptr, indices, values = model.indptr, model.indices, model.values
    row_kinds = dict.fromkeys(
        ("conflict", "set_partition", "set_packing", "set_cover", "cardinality", "knapsack", "general"), 0)
    unit_equalities = 0
    covered: set[int] = set()
    disjoint = True
    for r in range(m):
        cols = indices[indptr[r]:indptr[r + 1]]
        vals = values[indptr[r]:indptr[r + 1]]
        lo, up = model.row_lower[r], model.row_upper[r]
        unit = all(v == 1.0 for v in vals)
        if unit and len(cols) == 2 and up == 1.0 and lo <= 0.0:
            row_kinds["conflict"] += 1
        elif unit and lo == up == 1.0:
            row_kinds["set_partition"] += 1
            unit_equalities += 1
            disjoint = disjoint and covered.isdisjoint(cols)
            covered.update(cols)
        elif unit and up == 1.0:
            row_kinds["set_packing"] += 1
        elif unit and lo >= 1.0 and math.isinf(up):
            row_kinds["set_cover"] += 1
        elif unit and lo == up:
            row_kinds["cardinality"] += 1
        elif all(v >= 0 for v in vals) and math.isinf(lo) and up >= 0:
            row_kinds["knapsack"] += 1
        else:
            row_kinds["general"] += 1
    notes = []
    if not binary:
        partition = selection = "no: some variable is not binary"
    else:
        selection = "yes" if model.objective_offset == 0.0 else "no: nonzero objective offset"
        if m and row_kinds["set_partition"] == m and model.sense == "minimize" and \
                all(v == 1.0 for v in values):
            partition = "yes"
        else:
            partition = "no: needs only unit equality rows at one and minimization"
    groups = unit_equalities if disjoint and unit_equalities else 0
    if groups and groups < m:
        notes.append(
            f"{groups} disjoint exactly-one rows look like an assignment; pass items, bins, "
            "capacities and conflicts to AssignmentModel explicitly")
    if row_kinds["conflict"]:
        notes.append("x_i + x_j <= 1 rows become conflicts in SelectionModel.from_model")
    return StructureReport(n, m, model.nnz, binary, row_kinds, partition, selection, groups, tuple(notes))
