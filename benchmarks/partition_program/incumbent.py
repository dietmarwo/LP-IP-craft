"""Keep a checked incumbent and spend the remaining time on optional repair.

One monotonic deadline covers snapshot conversion, compilation, every solver
call and the independent cover check. The caller holds the best checked cover
throughout. A later stage only replaces it with a strictly cheaper cover that
passes `fixtures.check_cover`, so parser rejection, missing LP features,
cancellation, a failed repair or an exhausted budget leave the start intact.

This module imports only the solver package and the fixtures, so the survival
tests run on every CI platform. The timed experiment lives in `phase1.py`.
"""

from __future__ import annotations

import statistics
from dataclasses import dataclass, field
from time import perf_counter

from fixtures import check_cover

# The first repair control: the neighborhood of the earlier finalist without
# its constructor. It runs only on a checked incumbent.
REPAIR_CONTROL = {
    "schema": "lp-ip-craft/heuristic/1",
    "target": "exact_cover",
    "requires": [],
    "steps": [{
        "op": "repeat",
        "max_iterations": 16,
        "body": [
            {"op": "destroy", "order": "random", "columns": 6},
            {"op": "repair", "method": "exact_cover", "max_columns": 350},
            {"op": "accept", "rule": "strict_improvement"},
        ],
    }],
}
# Later stages and cycles draw fresh random streams.
CYCLE_SEED_STRIDE = 1_000_003
STAGE_SEED_STRIDE = 7_919
DEFAULT_WORK = 20_000_000
# Neighborhood sizes of the adaptive controller; it starts at the second.
SIZES = (3, 5, 8, 12, 20)


def typed_repair(lp, *, iterations=16, order="random", columns=6, method="exact_cover", max_columns=350):
    """The typed operations equivalent to `REPAIR_CONTROL`."""
    operations = []
    for _ in range(iterations):
        operations += [
            lp.PartitionDestroy(order=order, columns=columns),
            lp.PartitionRepair(method=method, max_columns=max_columns),
            lp.PartitionAccept(),
        ]
    return tuple(operations)


@dataclass(frozen=True)
class Guard:
    """Time reserved after the last native call, and the least useful stage.

    `reserve_seconds` covers return, conversion of the result and the
    independent check (development p99) plus scheduler jitter. A stage is
    refused when the time left cannot cover `min_stage_seconds` on top.
    """

    reserve_seconds: float = 0.001
    min_stage_seconds: float = 0.001

    def admits(self, left):
        return left >= self.reserve_seconds + self.min_stage_seconds


@dataclass(frozen=True)
class Stage:
    """One solver call: direct options, typed operations or a JSON program.

    `cycles` repeats the call with a fresh seed while each cycle improves the
    incumbent; `patience` consecutive cycles without improvement stop it.
    """

    name: str
    options: dict = field(default_factory=dict)
    operations: tuple | None = None
    program: object | None = None
    source: dict | None = None
    cache: bool = True
    needs_start: bool = False
    cycles: int = 1
    patience: int = 2
    max_residual_calls: int | None = None
    seed_offset: int = 0


class Incumbent:
    """The best independently checked cover seen so far."""

    def __init__(self, case):
        self.case = case
        self.ids = None
        self.cost = None
        self.first_seconds = None
        self.first_cost = None
        self.history = []
        self.rejected = 0

    def offer(self, ids, seconds, origin):
        if ids is None:
            return False
        try:
            cost = check_cover(self.case, ids)
        except ValueError:
            self.rejected += 1
            return False
        if self.cost is not None and cost >= self.cost:
            return False
        if self.cost is None:
            self.first_seconds, self.first_cost = seconds, cost
        self.ids, self.cost = tuple(ids), cost
        self.history.append((seconds, cost, origin))
        return True

    def cost_at(self, cutoff):
        """Best checked cost that existed at `cutoff` seconds."""
        best = None
        for seconds, cost, _ in self.history:
            if seconds <= cutoff:
                best = cost
        return best


def run_pipeline(
    lp, case, stages, seed, *, budget, guard=Guard(), start=None, start_seconds=0.0,
    start_first_seconds=None, cancel=None, work=DEFAULT_WORK,
):
    """Run `stages` under one deadline and return the checked outcome.

    A precomputed `start` is charged `start_seconds` against the budget, so a
    shared construction can seed several continuations with identical inputs.
    """
    began = perf_counter() - start_seconds
    deadline = began + budget
    incumbent = Incumbent(case)
    if start is not None:
        incumbent.offer(start, start_seconds, "start")
    events = []

    def note(**entry):
        entry["at_seconds"] = perf_counter() - began
        events.append(entry)

    snapshot = case.snapshot(lp)
    native_first = start_first_seconds if start is not None else None
    for stage in stages:
        program = stage.program
        if stage.source is not None and program is None:
            try:
                program = lp.compile_heuristic(stage.source, cache=stage.cache)
            except (ValueError, TypeError) as error:
                note(stage=stage.name, outcome="rejected", error=str(error)[:200])
                continue
        stalled = 0
        for cycle in range(stage.cycles):
            left = deadline - perf_counter()
            if stage.needs_start and incumbent.ids is None:
                note(stage=stage.name, cycle=cycle, outcome="no_incumbent")
                break
            if not guard.admits(left):
                note(stage=stage.name, cycle=cycle, outcome="guard", left_seconds=left)
                break
            options = dict(stage.options)
            if stage.max_residual_calls is not None:
                options["max_residual_calls"] = stage.max_residual_calls
            try:
                limits = lp.PartitionLimits(
                    time_limit_seconds=max(0.0, deadline - perf_counter() - guard.reserve_seconds),
                    max_work=work, **options,
                )
                extra = {}
                if stage.operations is not None:
                    extra["operations"] = stage.operations
                if program is not None:
                    extra["heuristic"] = program
                result = lp.solve_partition(
                    snapshot, start=incumbent.ids,
                    seed=seed + STAGE_SEED_STRIDE * stage.seed_offset + CYCLE_SEED_STRIDE * cycle,
                    limits=limits, cancel=cancel, **extra,
                )
            except (ValueError, TypeError, NotImplementedError) as error:
                note(stage=stage.name, cycle=cycle, outcome="error", error=str(error)[:200])
                break
            returned = perf_counter() - began
            if native_first is None and result.first_solution_seconds is not None:
                # The cover existed inside the call before the host could see it.
                native_first = returned - result.elapsed_seconds + result.first_solution_seconds
            improved = incumbent.offer(result.selected_ids, returned, stage.name)
            diagnostics = result.diagnostics
            note(
                stage=stage.name, cycle=cycle, outcome="improved" if improved else "kept",
                stop_reason=result.stop_reason, objective=result.objective,
                solver_seconds=result.elapsed_seconds, left_seconds=left,
                repair_calls=diagnostics.repair_calls, truncated_repairs=diagnostics.truncated_repairs,
                accepted_improvements=diagnostics.accepted_improvements, work=diagnostics.work,
                residual_nodes=diagnostics.residual_nodes,
                residual_fallbacks=getattr(diagnostics, "residual_fallbacks", 0),
                truncated_node_limit=getattr(diagnostics, "truncated_node_limit", 0),
                truncated_row_cap=getattr(diagnostics, "truncated_row_cap", 0),
                max_residual_rows=getattr(diagnostics, "max_residual_rows", 0),
            )
            if result.stop_reason != "completed":
                break
            stalled = 0 if improved else stalled + 1
            if stalled >= stage.patience:
                break
    wall = perf_counter() - began
    return {
        "objective": incumbent.cost, "selected_ids": incumbent.ids,
        "first_cover_seconds": incumbent.first_seconds, "first_cost": incumbent.first_cost,
        "native_first_cover_seconds": native_first,
        "objective_at_budget": incumbent.cost_at(budget), "wall_seconds": wall,
        "budget_seconds": budget, "late_seconds": max(0.0, wall - budget),
        "time_left_seconds": budget - wall, "events": events,
        "rejected_covers": incumbent.rejected,
        "history": [list(entry) for entry in incumbent.history],
        "checker": "none" if incumbent.cost is None else "valid",
    }


def adaptive_repair(lp, case, seed, *, budget, guard, start, start_seconds, order="random",
                    iterations=1, patience=6):
    """Shrink after a truncation, expand after three completed unsuccessful
    repairs, keep the size after an improvement. Each call runs `iterations`
    destroy/repair/accept triples. Stop after `patience` calls without
    progress or when the guard binds."""
    began = perf_counter() - start_seconds
    deadline = began + budget
    best_ids, best_cost = tuple(start), check_cover(case, start)
    size = 1
    unsuccessful = stalled = calls = truncated_total = repair_total = 0
    snapshot = case.snapshot(lp)
    sizes = []
    while stalled < patience:
        left = deadline - perf_counter()
        if not guard.admits(left):
            break
        operations = typed_repair(lp, iterations=iterations, order=order, columns=SIZES[size])
        result = lp.solve_partition(
            snapshot, start=best_ids, seed=seed + 7919 * calls, operations=operations,
            limits=lp.PartitionLimits(time_limit_seconds=max(0.0, left - guard.reserve_seconds)),
        )
        calls += 1
        sizes.append(SIZES[size])
        truncated = result.diagnostics.truncated_repairs
        truncated_total += truncated
        repair_total += result.diagnostics.repair_calls
        cost = None if result.selected_ids is None else check_cover(case, result.selected_ids)
        if cost is not None and cost < best_cost:
            best_ids, best_cost = tuple(result.selected_ids), cost
            unsuccessful = stalled = 0
            continue
        stalled += 1
        if truncated:
            size = max(0, size - 1)
            unsuccessful = 0
        else:
            unsuccessful += 1
            if unsuccessful >= 3:
                size = min(len(SIZES) - 1, size + 1)
                unsuccessful = 0
        if result.stop_reason != "completed":
            break
    wall = perf_counter() - began
    return {
        "objective": best_cost, "selected_ids": best_ids, "wall_seconds": wall,
        "late_seconds": max(0.0, wall - budget), "time_left_seconds": budget - wall,
        "calls": calls, "sizes": sizes, "truncated_repairs": truncated_total,
        "repair_calls": repair_total, "checker": "valid",
    }


def percentile(values, fraction):
    values = sorted(values)
    if not values:
        return None
    return values[min(len(values) - 1, max(0, int(fraction * len(values) + 0.999999) - 1))]


def calibrate_guard(lp, cases, seeds, *, jitter=0.0005, program=None):
    """Derive the guard from development runs only.

    The reserve is the p99 of return-and-check time after direct calls plus
    `jitter`. The least useful stage is the p95 duration of one repair
    iteration of `program` (the repair control by default), measured
    without a time limit from the construct-64 cover.
    """
    program = program or lp.compile_heuristic(REPAIR_CONTROL)
    overhead = []
    per_iteration = []
    for case in cases:
        snapshot = case.snapshot(lp)
        for seed in seeds:
            limits = lp.PartitionLimits(
                time_limit_seconds=None, construction_restarts=64, improvement_iterations=0,
            )
            entered = perf_counter()
            result = lp.solve_partition(snapshot, seed=seed, limits=limits)
            returned = perf_counter()
            if result.selected_ids is None:
                continue
            check_cover(case, result.selected_ids)
            checked = perf_counter()
            overhead.append(returned - entered - result.elapsed_seconds + checked - returned)
            repaired = lp.solve_partition(
                snapshot, seed=seed, start=result.selected_ids, heuristic=program,
                limits=lp.PartitionLimits(time_limit_seconds=None),
            )
            calls = max(1, repaired.diagnostics.repair_calls)
            per_iteration.append(repaired.elapsed_seconds / calls)
    reserve = percentile(overhead, 0.99) + jitter
    stage = percentile(per_iteration, 0.95)
    return Guard(reserve_seconds=reserve, min_stage_seconds=stage), {
        "samples": len(overhead), "p99_return_and_check_seconds": percentile(overhead, 0.99),
        "median_return_and_check_seconds": statistics.median(overhead),
        "jitter_seconds": jitter, "p95_repair_iteration_seconds": stage,
        "median_repair_iteration_seconds": statistics.median(per_iteration),
    }
