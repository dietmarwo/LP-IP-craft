"""Checked large-neighbourhood search for linear mixed-integer models."""

from __future__ import annotations

import math
import operator
import random
import time
from collections.abc import Callable, Iterable
from dataclasses import dataclass
from typing import Literal

from . import DEFAULT_INTEGRALITY_TOLERANCE, EvaluationError, Model, evaluate
from .decomposition import BackendSolution, _backend

__all__ = [
    "Blocks",
    "Result",
    "Slice",
    "fix_and_optimize",
    "kernel_search",
    "relax_and_fix",
    "repair_backbone",
    "suggest_blocks",
]


@dataclass(frozen=True, init=False)
class Blocks:
    """Disjoint ordered groups of integer column indices.

    Integer columns outside these groups stay integral in relax-and-fix and
    stay fixed in block neighbourhoods. RINS can free any integer column.
    """

    groups: tuple[tuple[int, ...], ...]
    _kinds: tuple[str, ...]

    def __init__(self, model: Model, groups: Iterable[Iterable[int]]) -> None:
        kinds = tuple(model.kinds)
        normalized = []
        seen = set()
        for group in groups:
            cols = tuple(operator.index(col) for col in group)
            if not cols:
                raise ValueError("each block must have at least one column")
            for col in cols:
                if not 0 <= col < model.n or kinds[col] == "continuous":
                    raise ValueError(f"column {col} is not an integer column of the model")
                if col in seen:
                    raise ValueError(f"column {col} occurs more than once")
                seen.add(col)
            normalized.append(cols)
        object.__setattr__(self, "groups", tuple(normalized))
        object.__setattr__(self, "_kinds", kinds)


def suggest_blocks(model: Model) -> Blocks:
    """Group uncovered integer columns that co-occur in an equality row.

    Reads balance rows in CSR order and puts remaining integer columns in
    singleton groups. The caller can supply more meaningful ordered groups.
    """
    integers = {col for col, kind in enumerate(model.kinds) if kind != "continuous"}
    groups = []
    ptr, cols = model.indptr, model.indices
    for row, (lo, up) in enumerate(zip(model.row_lower, model.row_upper)):
        if not math.isfinite(lo) or lo != up:
            continue
        group = tuple(col for col in cols[ptr[row]:ptr[row + 1]] if col in integers)
        if len(group) > 1:
            groups.append(group)
            integers.difference_update(group)
    groups.extend((col,) for col in sorted(integers))
    return Blocks(model, groups)


@dataclass(frozen=True)
class Slice:
    """One subproblem solve, including time to check and publish its point."""

    kind: str
    size: int
    seconds: float
    improved: bool


@dataclass(frozen=True)
class Result:
    """Checked incumbent in original units, or no incumbent."""

    x: tuple[float, ...] | None
    objective: float | None
    status: Literal["feasible", "no_incumbent"]
    stop_reason: str
    trace: tuple[Slice, ...]


class _Search:
    def __init__(self, model, start, deadline, reserve, slice_seconds, slice_nodes, max_slices, on_incumbent):
        budget = max(0.0, deadline - time.monotonic())
        self.reserve = max(0.2, 0.05 * budget) if reserve is None else reserve
        if not math.isfinite(deadline) or not math.isfinite(self.reserve) or self.reserve < 0.0:
            raise ValueError("deadline and reserve must be finite and reserve must be nonnegative")
        if not math.isfinite(slice_seconds) or slice_seconds <= 0.0:
            raise ValueError("slice_seconds must be finite and positive")
        if slice_nodes is not None and not 1 <= slice_nodes <= 2_147_483_647:
            raise ValueError("slice_nodes must be in 1..2147483647")
        if max_slices < 0:
            raise ValueError("max_slices must be nonnegative")
        self.model = model
        self.deadline = deadline
        self.slice_seconds = slice_seconds
        self.slice_nodes = None if slice_nodes is None else operator.index(slice_nodes)
        self.max_slices = operator.index(max_slices)
        self.publish = on_incumbent
        self.trace: list[Slice] = []
        self.x: tuple[float, ...] | None = None
        self.objective: float | None = None
        self.stop = "completed"
        if start is not None:
            self.accept(tuple(start), notify=False)
            if self.x is None:
                self.stop = "invalid_start"

    def remaining(self) -> float:
        return self.deadline - time.monotonic() - self.reserve

    def permit(self) -> bool:
        if self.remaining() <= 0.0:
            self.stop = "deadline"
            return False
        if len(self.trace) >= self.max_slices:
            self.stop = "slice_limit"
            return False
        return True

    def accept(self, point, notify=True) -> bool:
        if point is None:
            return False
        try:
            checked = evaluate(self.model, point)
        except (ValueError, EvaluationError):
            return False
        if not checked.feasible_candidate or not math.isfinite(checked.objective):
            return False
        if self.objective is not None:
            gain = self.objective - checked.objective
            if self.model.sense == "maximize":
                gain = -gain
            if gain <= 0.0:
                return False
        self.x, self.objective = tuple(point), checked.objective
        if notify and self.publish is not None:
            self.publish(self.x, self.objective)
        return True

    def solve(self, editor, kind, size, *, start=None, cutoff=None, check=True, windows_left=1):
        if not self.permit():
            return None
        remaining = self.remaining()
        seconds = remaining if self.slice_nodes is not None else min(self.slice_seconds, remaining / windows_left)
        before = time.monotonic()
        out = editor.backend.solve(seconds, start=start, cutoff=cutoff, node_limit=self.slice_nodes)
        improved = check and self.accept(out.x)
        self.trace.append(Slice(kind, size, time.monotonic() - before, improved))
        return out

    def result(self) -> Result:
        status = "feasible" if self.x is not None else "no_incumbent"
        return Result(self.x, self.objective, status, self.stop, tuple(self.trace))


class _Editor:
    """Diff the bound and kind edits against the last slice."""

    def __init__(self, model, backend):
        self.backend = _backend(backend, model, mip=True)
        self.kinds = model.kinds
        self.integers = tuple(col for col, kind in enumerate(self.kinds) if kind != "continuous")
        self.integer_set = set(self.integers)
        self.lower, self.upper = model.lower, model.upper
        self.fixed: dict[int, int] = {}
        self.relaxed: set[int] = set()

    def change(self, fixed=None, relaxed=None):
        fixed = {} if fixed is None else fixed
        relaxed = set() if relaxed is None else relaxed
        bounds = sorted(col for col in self.fixed.keys() | fixed.keys() if self.fixed.get(col) != fixed.get(col))
        if bounds:
            self.backend.set_column_bounds(
                bounds, [fixed.get(col, self.lower[col]) for col in bounds],
                [fixed.get(col, self.upper[col]) for col in bounds],
            )
            self.fixed = fixed
        changed_kinds = sorted(self.relaxed ^ relaxed)
        if changed_kinds:
            self.backend.set_integrality(changed_kinds, [
                "continuous" if col in relaxed else self.kinds[col] for col in changed_kinds
            ])
            self.relaxed = relaxed

    def neighbourhood(self, active, point, defaults=None):
        fixed = {col: round(point[col]) if point is not None else defaults[col]
                 for col in self.integers if col not in active}
        self.change(fixed)

    def __enter__(self):
        return self

    def __exit__(self, *_exc):
        self.backend.close()


def _groups(model: Model, blocks: Blocks) -> tuple[tuple[int, ...], ...]:
    if tuple(model.kinds) != blocks._kinds:
        raise ValueError("the model's column kinds differ from those used to build the blocks")
    return blocks.groups


def relax_and_fix(
    model: Model, blocks: Blocks, *, window: int = 2, overlap: int = 1, deadline: float,
    start: Iterable[float] | None = None, backend="highspy", reserve: float | None = None,
    slice_seconds: float = 1.0, slice_nodes: int | None = None, max_slices: int = 256,
    on_incumbent: Callable[[tuple[float, ...], float], None] | None = None,
) -> Result:
    """Solve overlapping integer windows, relaxing later blocks and fixing earlier ones."""
    search = _Search(model, start, deadline, reserve, slice_seconds, slice_nodes, max_slices, on_incumbent)
    groups = _groups(model, blocks)
    window, overlap = operator.index(window), operator.index(overlap)
    if not 0 <= overlap < window:
        raise ValueError("require 0 <= overlap < window")
    if search.stop == "invalid_start" or not search.permit():
        return search.result()
    stride = window - overlap
    starts = range(0, 1 + max(0, len(groups) - window) + stride - 1, stride)
    fixed = {}
    with _Editor(model, backend) as editor:
        ungrouped = editor.integer_set.difference(col for group in groups for col in group)
        for index, first in enumerate(starts):
            if not search.permit():
                break
            end = first + window
            relaxed = {col for group in groups[end:] for col in group}
            # Install a fresh mapping so the editor can compare it with the previous slice.
            editor.change(fixed, relaxed)
            incumbent = search.x
            if incumbent is not None and any(round(incumbent[col]) != value for col, value in fixed.items()):
                incumbent = None
            out = search.solve(editor, "relax_and_fix", len(editor.integers) - len(relaxed) - len(fixed),
                               start=incumbent, windows_left=len(starts) - index)
            if out is None:
                break
            if out.x is None:
                search.stop = "infeasible_window" if out.status == "infeasible" else "no_window_incumbent"
                break
            if end >= len(groups):
                break
            committed = [col for group in groups[first:first + stride] for col in group]
            if any(abs(out.x[col] - round(out.x[col])) > DEFAULT_INTEGRALITY_TOLERANCE
                   for col in (*committed, *ungrouped)):
                search.stop = "no_window_incumbent"
                break
            fixed = {**fixed, **{col: round(out.x[col]) for col in committed}}
    return search.result()


def _relaxation(search, editor, kind) -> BackendSolution | None:
    editor.change(relaxed=editor.integer_set)
    return search.solve(editor, kind, len(editor.integers), check=False)


def fix_and_optimize(
    model: Model, blocks: Blocks, *, start: Iterable[float], deadline: float, seed: int = 0,
    neighbourhoods: Iterable[str] = ("single", "adjacent", "random", "rins"),
    on_incumbent: Callable[[tuple[float, ...], float], None] | None = None, backend="highspy",
    reserve: float | None = None, slice_seconds: float = 1.0, slice_nodes: int | None = None,
    max_slices: int = 256,
) -> Result:
    """Reoptimize selected integer columns, retaining the best checked start."""
    search = _Search(model, start, deadline, reserve, slice_seconds, slice_nodes, max_slices, on_incumbent)
    groups = _groups(model, blocks)
    kinds = tuple(dict.fromkeys(neighbourhoods))
    if not kinds or set(kinds) - {"single", "adjacent", "random", "rins"}:
        raise ValueError("choose one or more of single, adjacent, random and rins")
    if search.x is None:
        search.stop = "invalid_start"
        return search.result()
    if not search.permit():
        return search.result()

    rng = random.Random(seed)
    order = list(range(len(groups)))
    rng.shuffle(order)
    adjacent = [index for index in order if index + 1 < len(groups)]
    progress = dict.fromkeys(kinds, 0.0)
    attempts = dict.fromkeys(kinds, 0)
    cached_lp = None
    lp_attempted = False
    seen = set()

    with _Editor(model, backend) as editor:
        while search.permit():
            kind = max(kinds, key=lambda key: (1.0 + progress[key]) / (1.0 + attempts[key]))
            step = attempts[kind]
            attempts[kind] += 1
            if kind == "rins":
                if not lp_attempted:
                    out = _relaxation(search, editor, "rins_lp")
                    lp_attempted = True
                    cached_lp = out.x if out is not None and out.status == "optimal" else None
                if cached_lp is None:
                    kinds = tuple(key for key in kinds if key != kind)
                    if not kinds:
                        search.stop = "no_lp_point"
                        break
                    continue
                active = {col for col in editor.integers
                          if abs(cached_lp[col] - search.x[col]) > DEFAULT_INTEGRALITY_TOLERANCE}
            elif kind == "single" and order:
                active = set(groups[order[step % len(order)]])
            elif kind == "adjacent" and adjacent:
                first = adjacent[step % len(adjacent)]
                active = set(groups[first]).union(groups[first + 1])
            elif kind == "random" and order:
                width = len(groups) if len(groups) <= 4 else min(len(groups) - 1, 2 + len(groups) // 3)
                selected = rng.sample(order, 1 + step % width)
                active = {col for index in selected for col in groups[index]}
            else:
                active = set()

            signature = frozenset(active)
            if not active or signature in seen:
                if step >= max(8, 2 * len(groups)) or kind == "rins":
                    kinds = tuple(key for key in kinds if key != kind)
                if not kinds:
                    search.stop = "neighbourhoods_exhausted"
                    break
                continue
            editor.neighbourhood(active, search.x)
            out = search.solve(editor, kind, len(active), start=search.x, cutoff=search.objective)
            if out is None:
                break
            for key in progress:
                progress[key] *= 0.8
            if search.trace[-1].improved:
                progress[kind] += 3.0
                seen.clear()
            if out.status in ("optimal", "infeasible"):
                seen.add(signature)
                if signature == editor.integer_set and out.status == "optimal":
                    search.stop = "neighbourhoods_exhausted"
                    break
    return search.result()


def repair_backbone(
    model: Model, blocks: Blocks, *, start: Iterable[float], deadline: float,
    radius: int = 2, backend="highspy", reserve: float | None = None,
    max_stale_slices: int | None = None,
    slice_seconds: float = 0.25, max_slices: int = 32,
    on_incumbent: Callable[[tuple[float, ...], float], None] | None = None,
) -> Result:
    """Try closing costly sites or arcs and reassign flow under the original rows.

    Order binary blocks geographically, topologically or by period. An initial
    solve keeps the backbone fixed and optimizes continuous recourse. Each
    subsequent closure can reopen neighbours up to `radius` blocks away. When
    no improving closure is found, free the anchor too for a warm exchange.
    With `max_stale_slices=k`, stop with `diminishing_returns` once the last
    `k` slices (the reassignment and each closure radius count) did not improve.
    A restricted failure never proves anything about the original problem.
    """
    groups = _groups(model, blocks)
    radius = operator.index(radius)
    if radius < 0:
        raise ValueError("radius must be nonnegative")
    if max_stale_slices is not None:
        if isinstance(max_stale_slices, bool):
            raise TypeError("max_stale_slices must be an integer")
        max_stale_slices = operator.index(max_stale_slices)
        if max_stale_slices < 1:
            raise ValueError("max_stale_slices must be positive")
    kinds = model.kinds
    owner = {j: i for i, group in enumerate(groups) for j in group}
    if any(kinds[j] != "binary" for j in owner):
        raise ValueError("backbone blocks require binary opening decisions")
    search = _Search(model, start, deadline, reserve, slice_seconds, None, max_slices, on_incumbent)
    if search.x is None:
        search.stop = "invalid_start"
        return search.result()

    def permit():
        if max_stale_slices is not None and len(search.trace) >= max_stale_slices:
            if not any(row.improved for row in search.trace[-max_stale_slices:]):
                search.stop = "diminishing_returns"
                return False
        return search.permit()

    if not permit():
        return search.result()

    sign = 1 if model.sense == "minimize" else -1
    costs, lower = model.objective, model.lower
    targets = sorted((j for j in owner if lower[j] <= 0 and sign * costs[j] > 0),
                     key=lambda j: (-sign * costs[j], j))
    with _Editor(model, backend) as editor:
        if len(editor.integers) < model.n:
            editor.neighbourhood(set(), search.x)
            search.solve(editor, "reassign", 0, start=search.x, cutoff=search.objective)
        for anchor in targets:
            if not permit():
                break
            if round(search.x[anchor]) != 1:
                continue
            center = owner[anchor]
            active = set()
            for distance in range(min(radius, max(center, len(groups) - center - 1)) + 1):
                if not permit():
                    return search.result()
                for i in (center - distance, center + distance):
                    if 0 <= i < len(groups):
                        active.update(groups[i])
                active.discard(anchor)
                fixed = {j: round(search.x[j]) for j in editor.integers if j not in active}
                fixed[anchor] = 0
                editor.change(fixed)
                # The incumbent violates this temporary closure. Use its cost
                # as a cutoff, then restore a compatible start for exchange.
                out = search.solve(editor, "close", len(active), cutoff=search.objective)
                if out is None:
                    return search.result()
                if search.trace[-1].improved:
                    break
            if not permit():
                break
            active.add(anchor)
            editor.neighbourhood(active, search.x)
            search.solve(editor, "exchange", len(active), start=search.x, cutoff=search.objective)
    return search.result()


def kernel_search(
    model: Model, *, deadline: float, start: Iterable[float] | None = None, bucket_size: int = 25,
    on_incumbent: Callable[[tuple[float, ...], float], None] | None = None, backend="highspy",
    reserve: float | None = None, slice_seconds: float = 1.0, slice_nodes: int | None = None,
    max_slices: int = 256,
) -> Result:
    """Search LP-supported integer columns, then add buckets ranked by reduced cost."""
    search = _Search(model, start, deadline, reserve, slice_seconds, slice_nodes, max_slices, on_incumbent)
    bucket_size = operator.index(bucket_size)
    if bucket_size <= 0:
        raise ValueError("bucket_size must be positive")
    if search.stop == "invalid_start" or not search.permit():
        return search.result()
    with _Editor(model, backend) as editor:
        out = _relaxation(search, editor, "kernel_lp")
        if out is None or out.x is None or out.status != "optimal":
            if out is not None:
                search.stop = "no_lp_point"
            return search.result()
        # Fix omitted columns at the feasible integer value nearest zero
        # (including domains with a strictly positive or negative bound).
        defaults = {}
        for col in editor.integers:
            lo, up = editor.lower[col], editor.upper[col]
            value = math.ceil(lo) if lo > 0 else math.floor(up) if up < 0 else 0
            if not lo <= value <= up:
                search.stop = "empty_integer_domain"
                return search.result()
            defaults[col] = value
        kernel = {col for col in editor.integers
                  if abs(out.x[col] - defaults[col]) > DEFAULT_INTEGRALITY_TOLERANCE}
        remaining = sorted(editor.integer_set - kernel, key=lambda col: (
            abs(out.reduced_costs[col]) if out.reduced_costs is not None else 0.0, col,
        ))
        buckets = [remaining[i:i + bucket_size] for i in range(0, len(remaining), bucket_size)]
        for index, bucket in enumerate([[], *buckets]):
            if not search.permit():
                break
            active = kernel.union(bucket)
            if not active and buckets:
                continue
            editor.neighbourhood(active, search.x, defaults)
            out = search.solve(editor, "kernel" if index == 0 else "bucket", len(active),
                               start=search.x, cutoff=search.objective)
            if out is None:
                break
            if search.x is None:
                kernel = active
            elif search.trace[-1].improved:
                kernel.update(col for col in bucket if round(search.x[col]) != defaults[col])
            if active == editor.integer_set and out.status == "optimal":
                break
    return search.result()
