"""Benchmark checked exact covers, including matched-runtime controls."""

from __future__ import annotations

import argparse
import hashlib
import json
import math
import os
import platform
import random
import resource
import statistics
import subprocess
import sys
from collections import Counter
from dataclasses import asdict, dataclass, field, replace
from itertools import accumulate
from pathlib import Path
from time import perf_counter

from fixtures import PAIRED_SEEDS, check_cover, crew_transfer, fixtures, reference
from selection import BASELINE_OPTIONS, CONTROL

HERE = Path(__file__).resolve().parent
TIMED_BUDGET = 0.025
WORK_CAP = 20_000_000


def read_policy(name):
    return json.loads((HERE / "policies" / f"{name}.json").read_text())


def generated_policy(conflicts=0.15, coverage=-0.5, neighborhood=5, *, repair=True):
    """A reproducible structure whose three bounded parameters can be tuned."""
    policy = read_policy("cost")
    policy["steps"][0].update(
        minimize=[
            "add",
            ["div", ["feature", "cost"], ["feature", "coverage_size"], 0],
            ["mul", conflicts, ["feature", "conflict_count"]],
            ["mul", coverage, ["feature", "coverage_size"]],
        ],
        restarts=8,
        choice={"top_k": 3},
    )
    if repair:
        policy["steps"].append({
            "op": "repeat",
            "max_iterations": 16,
            "body": [
                {"op": "destroy", "order": "random", "columns": neighborhood},
                {"op": "repair", "method": "exact_cover", "max_columns": 350},
                {"op": "accept", "rule": "strict_improvement"},
            ],
        })
    return policy


@dataclass(frozen=True)
class Arm:
    name: str
    source: dict | None = None
    program: object | None = None
    execution: str = "bytecode"
    options: dict = field(default_factory=dict)
    priced: bool = False
    operations: tuple | None = None


def input_order_hash(case):
    """Identify the row and column order passed to the solver."""
    return hashlib.sha256(json.dumps((case.row_ids, case.column_ids)).encode()).hexdigest()[:16]


def run_partition(
    lp, case, arm, seed, *, budget, work=WORK_CAP, start=None, cache=True, cancel=None,
    repetition=0,
):
    began = perf_counter()
    snapshot = case.snapshot(lp)
    setup_seconds = perf_counter() - began
    program = arm.program
    compile_seconds = None
    price_seconds = None
    price_objective = None
    features = None
    if arm.source is not None and program is None:
        stage = perf_counter()
        program = lp.compile_heuristic(arm.source, cache=cache)
        compile_seconds = perf_counter() - stage
    if arm.priced:
        stage = perf_counter()
        features, price_objective = lp_features(lp, case, remaining(budget, began))
        price_seconds = perf_counter() - stage
    limits = lp.PartitionLimits(
        time_limit_seconds=remaining(budget, began), max_work=work, **arm.options
    )
    entered = perf_counter()
    operation_arg = {} if arm.operations is None else {"operations": arm.operations}
    result = lp.solve_partition(
        snapshot, seed=seed, limits=limits, start=start, features=features,
        heuristic=program, execution=arm.execution, cancel=cancel, **operation_arg,
    )
    returned = perf_counter()
    ids = result.selected_ids
    objective = None if ids is None else check_cover(case, ids)
    finished = perf_counter()
    ref_type, ref_cost = reference(case)
    assert result.status == ("no_incumbent" if ids is None else "feasible"), result
    assert result.objective == objective, (case.name, objective, result)
    assert result.diagnostics.work <= work, (case.name, work, result)
    assert result.model_id == case.name and result.revision == 0, result
    if ref_type == "exhaustive_optimum" and objective is not None:
        assert ref_cost is not None and objective >= ref_cost, (case.name, ref_cost, result)
    checked_start = None
    if start is not None:
        checked_start = check_cover(case, start)
        assert objective is not None and objective <= checked_start, (case.name, checked_start, result)
        assert result.diagnostics.start_accepted, (case.name, result)
    return {
        "kind": "partition", "case": case.name, "family": case.family, "fold": case.fold,
        "case_hash": case.digest(), "input_order": input_order_hash(case), "revision": 0,
        "rows": case.rows, "columns": len(case.columns),
        "arm": arm.name, "seed": seed, "repetition": repetition, "options": arm.options,
        "checker": "none" if objective is None else "valid", "start_cost": checked_start,
        "first_cost": result.trace[0].objective if result.trace else None,
        "policy_hash": None if program is None else program.hash,
        "status": result.status, "stop_reason": result.stop_reason, "selected_ids": ids,
        "objective": objective, "reference": ref_type, "reference_cost": ref_cost,
        "trace": [asdict(event) for event in result.trace],
        "diagnostics": asdict(result.diagnostics),
        "budget_seconds": budget, "max_work": work, "setup_seconds": setup_seconds,
        "compile_seconds": compile_seconds, "price_seconds": price_seconds,
        "checked_lp_objective": price_objective,
        "solver_seconds": result.elapsed_seconds,
        "call_seconds": returned - entered,
        "validation_seconds": finished - returned,
        "bind_and_wrapper_seconds": max(0.0, returned - entered - result.elapsed_seconds),
        "first_cover_seconds": (
            None if result.first_solution_seconds is None
            else entered - began + result.first_solution_seconds
        ),
        "wall_seconds": finished - began,
        "time_left_seconds": None if budget is None else budget - (finished - began),
        "peak_rss_kib": resource.getrusage(resource.RUSAGE_SELF).ru_maxrss,
    }


def remaining(budget, began):
    return None if budget is None else max(0.0, budget - (perf_counter() - began))


def _highs_model(case, *, mip):
    import highspy as h
    import numpy as np

    solver = h.Highs()
    for option, value in (("output_flag", False), ("threads", 1)):
        assert solver.setOptionValue(option, value) == h.HighsStatus.kOk
    n = len(case.columns)
    equalities = [1.0] * case.rows
    assert solver.addRows(case.rows, equalities, equalities, 0, [], [], []) == h.HighsStatus.kOk
    flat = [row for support in case.columns for row in support]
    offsets = list(accumulate(map(len, case.columns), initial=0))
    upper = 1.0 if mip else h.kHighsInf
    assert solver.addCols(
        n, case.costs, [0.0] * n, [upper] * n, len(flat), offsets[:-1], flat, [1.0] * len(flat)
    ) == h.HighsStatus.kOk
    if mip:
        types = np.ones(n, dtype=np.uint8)
        assert solver.changeColsIntegrality(n, np.arange(n, dtype=np.int32), types) == h.HighsStatus.kOk
    return solver


def lp_features(lp, case, budget):
    """Check the original-space nonnegative relaxation and dual stationarity."""
    import highspy as h

    began = perf_counter()
    solver = _highs_model(case, mip=False)
    if budget is not None:
        solver.setOptionValue("time_limit", remaining(budget, began))
    solver.run()
    if solver.getModelStatus() != h.HighsModelStatus.kOptimal:
        raise RuntimeError(f"{case.name}: unavailable priced control ({solver.getModelStatus()})")
    solution = solver.getSolution()
    primal, dual = solution.col_value, solution.row_dual
    activities = [0.0] * case.rows
    tolerance = 1e-7
    for x, cost, support in zip(primal, case.costs, case.columns):
        assert math.isfinite(x) and x >= -tolerance
        reduced_cost = cost - math.fsum(dual[row] for row in support)
        assert reduced_cost >= -tolerance and abs(x * reduced_cost) <= tolerance
        for row in support:
            activities[row] += x
    value = math.fsum(x * cost for x, cost in zip(primal, case.costs))
    assert max(abs(activity - 1) for activity in activities) <= tolerance
    assert abs(value - math.fsum(dual)) <= tolerance
    features = lp.PartitionFeatures(
        model_id=case.name, revision=0, row_ids=case.row_ids, column_ids=case.column_ids,
        row_duals=dual, lp_primal=primal,
    )
    return features, value


def vector_ids(case, vector):
    if vector is None:
        return None
    assert len(vector) == len(case.columns)
    assert all(abs(x) <= 1e-7 or abs(x - 1) <= 1e-7 for x in vector), vector
    return tuple(column_id for column_id, x in zip(case.column_ids, vector) if x > 0.5)


def run_native_mip(lp, case, arm, seed, *, budget):
    began = perf_counter()
    model = case.original_model(lp)
    start = case.planted if arm == "native-warm" else None
    start_vector = None
    if start is not None:
        check_cover(case, start)
        selected = set(start)
        start_vector = [float(column_id in selected) for column_id in case.column_ids]
    result = lp.solve(
        model, backend="native", start=start_vector, options=lp.Options(threads=1),
        backend_options=lp.NativeOptions(
            time_limit_seconds=remaining(budget, began), component_threads=1,
        ),
    )
    ids = vector_ids(case, result.candidate)
    checked = None if ids is None else check_cover(case, ids)
    if checked is not None:
        assert result.evaluation.feasible_candidate and abs(result.evaluation.objective - checked) <= 1e-7
    if start is not None:
        assert checked is not None and checked <= check_cover(case, start)
    ref_type, ref_cost = reference(case)
    bound = result.best_bound
    if bound is not None and checked is not None:
        assert bound <= checked + 1e-7, (case.name, arm, bound, checked)
    elapsed = perf_counter() - began
    return {
        "kind": "mip", "case": case.name, "family": case.family, "fold": case.fold,
        "arm": arm, "seed": seed, "objective": checked, "backend_status": result.status,
        "selected_ids": ids, "best_bound": bound, "reference": ref_type,
        "reference_cost": ref_cost, "budget_seconds": budget, "wall_seconds": elapsed,
        "first_cover_seconds": elapsed if ids is not None else None,
        "first_cover_clock": "checked_at_backend_return",
        "start_status": result.backend.start_status, "mip_nodes": result.nodes,
        "simplex_iterations": result.iterations, "solver_seconds": result.backend.solve_seconds,
    }


def run_highs(lp, case, arm, seed, *, budget):
    """Charge hybrid construction, model construction and setter to one budget."""
    import highspy as h

    began = perf_counter()
    seed_result = None
    start = None
    if arm == "highs-warm":
        start = case.planted
    elif arm == "highs-hybrid":
        seed_result = run_partition(lp, case, Arm(CONTROL), seed, budget=budget / 3)
        start = seed_result["selected_ids"]
    solver = _highs_model(case, mip=True)
    solver.setOptionValue("random_seed", seed)
    start_status = None
    if start is not None:
        check_cover(case, start)
        selected = set(start)
        start_status = solver.setSolution(
            len(case.columns), list(range(len(case.columns))),
            [1.0 if column_id in selected else 0.0 for column_id in case.column_ids],
        )
        assert start_status == h.HighsStatus.kOk
    solver.setOptionValue("time_limit", remaining(budget, began))
    solved = perf_counter()
    solver.run()
    returned = perf_counter()
    solution = solver.getSolution()
    status = solver.getModelStatus()
    info = solver.getInfo()
    backend_ids = None
    if solution.value_valid and info.primal_solution_status == h.SolutionStatus.kSolutionStatusFeasible:
        backend_ids = vector_ids(case, solution.col_value)
        assert abs(check_cover(case, backend_ids) - info.objective_function_value) <= 1e-7
    candidates = [ids for ids in (backend_ids, start) if ids is not None]
    ids = min(candidates, key=lambda choice: check_cover(case, choice), default=None)
    cost = None if ids is None else check_cover(case, ids)
    first = seed_result["first_cover_seconds"] if seed_result else None
    if arm == "highs-warm" and start is not None:
        first = solved - began
    bound = info.mip_dual_bound
    bound = bound if math.isfinite(bound) else None
    if bound is not None and cost is not None:
        assert bound <= cost + 1e-7, (case.name, arm, bound, cost)
    ref_type, ref_cost = reference(case)
    if ref_type == "exhaustive_optimum" and cost is not None:
        assert ref_cost is not None and cost >= ref_cost
        if status == h.HighsModelStatus.kOptimal:
            assert cost == ref_cost
    return {
        "kind": "mip", "case": case.name, "family": case.family, "fold": case.fold,
        "arm": arm, "seed": seed, "objective": cost, "backend_status": str(status),
        "selected_ids": ids, "best_bound": bound, "reference": ref_type,
        "reference_cost": ref_cost, "mip_nodes": info.mip_node_count,
        "simplex_iterations": info.simplex_iteration_count,
        "gap_to_bound": None if cost is None or bound is None else (cost - bound) / max(1, abs(cost)),
        "solver_seconds": returned - solved,
        "budget_seconds": budget, "wall_seconds": perf_counter() - began,
        "first_cover_seconds": first if first is not None else (None if ids is None else returned - began),
        "first_cover_clock": "checked_at_backend_return" if first is None else "checked_start_available",
        "start_set_status": None if start_status is None else str(start_status),
        "backend_improved_start": start is not None and backend_ids is not None
        and check_cover(case, backend_ids) < check_cover(case, start),
    }


def percentile(values, fraction=0.95):
    values = sorted(values)
    return None if not values else values[math.ceil(fraction * len(values)) - 1]


def summary(rows):
    feasible = [row for row in rows if row["objective"] is not None]
    possible = sum(row["reference_cost"] is not None for row in rows)
    first = [row["first_cover_seconds"] for row in feasible if row["first_cover_seconds"] is not None]
    first_counts = {str(limit): sum(time <= limit for time in first) for limit in (0.1, 0.25, 1, 2)}
    relative = [
        (row["objective"] - row["reference_cost"]) / max(1, abs(row["reference_cost"]))
        for row in feasible
    ]
    wall = [row["wall_seconds"] for row in rows]
    lateness = [
        row["wall_seconds"] - row["budget_seconds"]
        for row in rows if row["budget_seconds"] is not None
    ]
    return {
        "runs": len(rows), "known_feasible_runs": possible, "checked_covers": len(feasible),
        "no_cover_on_known_feasible": possible - len(feasible),
        "first_cover_counts": first_counts, "p95_first_cover_seconds": percentile(first),
        "median_relative_to_reference_on_success": statistics.median(relative) if relative else None,
        "worst_relative_to_reference_on_success": max(relative, default=None),
        "median_wall_seconds": statistics.median(wall) if wall else None,
        "p95_wall_seconds": percentile(wall),
        "runs_late_by_more_than_one_ms": sum(delta > 0.001 for delta in lateness),
        "max_overrun_seconds": max(0.0, max(lateness, default=0.0)),
        "stop_reasons": dict(Counter(row.get("stop_reason", row.get("backend_status")) for row in rows)),
    }


def paired_summary(baseline, contender):
    key = lambda row: (row["case"], row["seed"])
    left = {key(row): row for row in baseline}
    right = {key(row): row for row in contender}
    assert len(left) == len(baseline) and len(right) == len(contender) and left.keys() == right.keys()
    lost = gained = 0
    differences = []
    worst = None
    for scenario, original in left.items():
        before, after = original["objective"], right[scenario]["objective"]
        if before is None and after is not None:
            gained += 1
        elif before is not None and after is None:
            lost += 1
        elif before is not None and after is not None:
            relative = (after - before) / max(1, abs(before))
            differences.append(relative)
            if worst is None or relative > worst["relative_cost_change"]:
                worst = {"case": scenario[0], "seed": scenario[1], "relative_cost_change": relative}
    return {
        "common_covers": len(differences), "gained_covers": gained, "lost_covers": lost,
        "cost_better": sum(change < 0 for change in differences),
        "cost_same": sum(change == 0 for change in differences),
        "cost_worse": sum(change > 0 for change in differences),
        "median_paired_relative_cost_change": statistics.median(differences) if differences else None,
        "worst_pair": worst,
    }


def paired_matrix(lp, cases, arms, *, budget, seeds=PAIRED_SEEDS, emit=lambda row: None):
    by_arm = {arm.name: [] for arm in arms}
    for case_index, case in enumerate(cases):
        for seed_index, seed in enumerate(seeds):
            offset = (case_index + seed_index) % len(arms)
            for arm in arms[offset:] + arms[:offset]:
                if arm.name.startswith("highs-"):
                    row = run_highs(lp, case, arm.name, seed, budget=budget)
                elif arm.name.startswith("native-"):
                    row = run_native_mip(lp, case, arm.name, seed, budget=budget)
                else:
                    row = run_partition(lp, case, arm, seed, budget=budget)
                by_arm[arm.name].append(row)
                emit(row)
    return by_arm


def deterministic_signature(row):
    return (
        row["status"], row["stop_reason"], row["selected_ids"], row["objective"],
        tuple((event["operation"], event["objective"], event["work"]) for event in row["trace"]),
        row["diagnostics"],
    )


def check_equal_runtime(lp, emit):
    source = read_policy("cost")
    program = lp.compile_heuristic(source)
    options = BASELINE_OPTIONS["construct-1"]
    arms = [
        Arm("direct-equivalent", options=options),
        Arm("interpreted", source, program, execution="reference", options=options),
        Arm("warm-bytecode", source, program, options=options),
        Arm("uncached-bytecode", source, options=options),
    ]
    # No singleton pre-pass or LP guidance in any arm.
    cases = [case for case in crew_transfer() if "no-singletons" in case.name]
    cases.extend(case for case in fixtures("development") if case.name.endswith("-05"))
    wall_by_arm = {arm.name: [] for arm in arms}
    work_parity = {arm.name: 0 for arm in arms[1:]}
    decision_parity = work_parity.copy()
    runs_per_arm = 0
    for rep in range(7):
        for case_index, case in enumerate(cases):
            for cap in (1500, WORK_CAP):
                offset = (rep + case_index) % len(arms)
                observed = {}
                for arm in arms[offset:] + arms[:offset]:
                    row = run_partition(lp, case, arm, PAIRED_SEEDS[rep % 3], budget=None, work=cap, cache=False)
                    observed[arm.name] = row
                    wall_by_arm[arm.name].append(row["wall_seconds"])
                    emit({"experiment": "matched_runtime", "repeat": rep, **row})
                runs_per_arm += 1
                direct = deterministic_signature(observed["direct-equivalent"])
                compiled = deterministic_signature(observed["warm-bytecode"])
                assert compiled == deterministic_signature(observed["interpreted"]), observed
                assert compiled == deterministic_signature(observed["uncached-bytecode"]), observed
                for arm in arms[1:]:
                    signature = deterministic_signature(observed[arm.name])
                    work_parity[arm.name] += direct == signature
                    decision_parity[arm.name] += direct[:5] == signature[:5]
    report = {
        "kind": "matched_runtime_summary", "runs_per_arm": runs_per_arm,
        "full_direct_matches": work_parity, "direct_decision_matches": decision_parity,
        "median_wall_seconds": {name: statistics.median(times) for name, times in wall_by_arm.items()},
        "p95_wall_seconds": {name: percentile(times) for name, times in wall_by_arm.items()},
    }
    return report


def check_explicit_runtime(lp, emit):
    if not hasattr(lp, "PartitionConstruct"):
        return None
    source = read_policy("cost")
    source["steps"][0].update(restarts=4, choice={"top_k": 3})
    source["steps"].extend([
        {"op": "destroy", "order": "highest_cost", "columns": 5},
        {"op": "repair", "method": "exact_cover", "max_columns": 350},
        {"op": "accept", "rule": "strict_improvement"},
        {"op": "exchange", "max_columns": 350},
        {"op": "accept", "rule": "strict_improvement"},
    ])
    program = lp.compile_heuristic(source)
    operations = (
        lp.PartitionConstruct(scoring="cheapest", restarts=4, top_k=3),
        lp.PartitionDestroy(order="highest_cost", columns=5),
        lp.PartitionRepair(method="exact_cover", max_columns=350),
        lp.PartitionAccept(),
        lp.PartitionExchange(max_columns=350),
        lp.PartitionAccept(),
    )
    arms = [
        Arm("direct-operations", operations=operations),
        Arm("interpreted-operations", source, program, execution="reference"),
        Arm("bytecode-operations", source, program),
    ]
    tested = 0
    # The forced and infeasible cases also test operation skipping.
    for case in (*fixtures("development"), *crew_transfer()):
        for seed in PAIRED_SEEDS:
            results = [
                run_partition(lp, case, arm, seed, budget=None, work=100_000)
                for arm in arms
            ]
            signatures = [deterministic_signature(result) for result in results]
            assert all(signature == signatures[0] for signature in signatures), results
            for result in results:
                emit({"experiment": "matched_explicit_operations", **result})
            tested += 1
    return {"kind": "matched_explicit_operations_summary", "runs_per_arm": tested}


def check_programs(lp, count, emit):
    rng = random.Random(37209)
    cases = [case for case in fixtures("development") if case.name.endswith(("-01", "-02", "-03"))]
    for index in range(count):
        source = generated_policy(
            round(rng.uniform(-1, 1), 5), round(rng.uniform(-4, 4), 5),
            rng.choice((3, 5, 8, 12)), repair=index % 2 == 0,
        )
        source["steps"][0]["restarts"] = rng.randint(1, 8)
        source["steps"][0]["choice"]["top_k"] = rng.randint(1, 5)
        program = lp.compile_heuristic(source)
        case = cases[index % len(cases)]
        seed = PAIRED_SEEDS[index % len(PAIRED_SEEDS)]
        left = run_partition(lp, case, Arm("interpreter", source, program, "reference"), seed, budget=None)
        right = run_partition(lp, case, Arm("bytecode", source, program), seed, budget=None)
        assert deterministic_signature(left) == deterministic_signature(right), (source, left, right)
    emit({"kind": "generated_program_parity", "programs": count, "generation_seed": 37209})


def check_residual_oracles(lp, emit, *, highs):
    for case in fixtures():
        if case.rows > 15:
            continue
        _, expected = reference(case)
        if highs:
            control = run_highs(lp, case, "highs-cold", PAIRED_SEEDS[0], budget=0.25)
            if expected is None:
                assert control["backend_status"] == "HighsModelStatus.kInfeasible", control
            else:
                assert control["backend_status"] == "HighsModelStatus.kOptimal", control
                assert control["objective"] == expected
            emit({"experiment": "tiny_oracle", **control})
        for method in ("exact_cover", "residual_mip"):
            # Destroy the complete incumbent to make the residual the entire tiny problem.
            source = read_policy("cost")
            source["steps"] = [
                {"op": "destroy", "order": "highest_cost", "columns": 15},
                {"op": "repair", "method": method, "max_columns": 500},
                {"op": "accept", "rule": "strict_improvement"},
            ]
            arm = Arm("tiny-" + method, source, lp.compile_heuristic(source))
            row = run_partition(lp, case, arm, PAIRED_SEEDS[0], budget=None, start=case.planted)
            assert row["objective"] == expected, row
            emit({"experiment": "tiny_oracle", **row})


def reject(callback, label, emit):
    try:
        callback()
    except (ValueError, TypeError, NotImplementedError) as error:
        emit({"kind": "rejection", "case": label, "error": str(error)})
    else:
        raise AssertionError(f"Accepted unsupported input: {label}")


def check_bindings(lp, budget, emit, *, priced=False):
    from concurrent.futures import ThreadPoolExecutor

    case = next(crew_transfer())
    opts = BASELINE_OPTIONS["construct-1"]
    program = lp.compile_heuristic(read_policy("cost"))
    arm = Arm("shared-program", program=program, options=opts)
    with ThreadPoolExecutor(max_workers=2) as workers:
        batch = list(crew_transfer())
        inputs = [
            (
                replace(batch[index % len(batch)], name=f"rebind-{index:03}"),
                PAIRED_SEEDS[index % 3],
            )
            for index in range(100)
        ]
        expected = {
            (item.name, seed): deterministic_signature(run_partition(lp, item, arm, seed, budget=None))
            for item, seed in set(inputs)
        }

        def solve(pair):
            item, seed = pair
            return deterministic_signature(run_partition(lp, item, arm, seed, budget=None))

        before = resource.getrusage(resource.RUSAGE_SELF).ru_maxrss
        for (item, seed), result in zip(inputs, workers.map(solve, inputs)):
            assert result == expected[item.name, seed], item.name
        after = resource.getrusage(resource.RUSAGE_SELF).ru_maxrss
    emit({"kind": "binding_reuse", "models": len(inputs), "threads": 2, "peak_rss_before": before, "peak_rss_after": after})
    for model, label in (
        (case.original_model(lp, packing=True), "packing"),
        (case.original_model(lp, coefficient=1 - 1e-9), "near-unit"),
    ):
        reject(lambda: lp.PartitionSnapshot.from_model(model, model_id=label), label, emit)
    reject(lambda: lp.compile_heuristic(read_policy("cost"), target="other"), "different target", emit)
    savings = lp.compile_heuristic(read_policy("savings"))
    reject(lambda: lp.solve_partition(case.snapshot(lp), heuristic=savings), "missing singleton capability", emit)
    singleton_case = list(crew_transfer())[1]
    emit(run_partition(lp, singleton_case, Arm("savings-policy", program=savings), 7, budget=budget))
    for candidate in (*fixtures("holdout"), *crew_transfer()):
        if candidate.planted is not None:
            for work in (0, 30):
                emit(run_partition(
                    lp, candidate, arm, 7, budget=None if work == 0 else 0.0,
                    work=work, start=candidate.planted,
                ))
    cancelled = lp.Cancellation()
    cancelled.cancel()
    row = run_partition(lp, case, arm, 7, budget=None, start=case.planted, cancel=cancelled)
    assert row["stop_reason"] == "cancelled", row
    emit({"experiment": "pre_cancelled_start", **row})
    if priced:
        source = read_policy("priced")
        program = lp.compile_heuristic(source)
        arm = Arm("lp-guided", source=source, program=program, priced=True)
        # Empty feature values suffice for a missing-capability negative test.
        reject(lambda: lp.solve_partition(case.snapshot(lp), heuristic=program), "missing LP features", emit)
        features, _ = lp_features(lp, case, budget)
        stale = lp.PartitionFeatures(
            model_id=case.name, revision=1, row_ids=case.row_ids, column_ids=case.column_ids,
            row_duals=features.row_duals, lp_primal=features.lp_primal,
        )
        reject(
            lambda: lp.solve_partition(case.snapshot(lp), features=stale, heuristic=program),
            "stale feature revision", emit,
        )
        for item in crew_transfer():
            for seed in PAIRED_SEEDS:
                emit(run_partition(lp, item, arm, seed, budget=budget))


def check_cold(samples, emit, *, source=None, engine="bytecode"):
    times = []
    for index in range(samples):
        argv = [sys.executable, __file__, "_cold-sample", "--sample", str(index), "--engine", engine]
        if source is not None:
            argv.extend(("--policy", str(source)))
        started = perf_counter()
        output = subprocess.run(argv, check=True, capture_output=True, text=True, timeout=15)
        record = json.loads(output.stdout)
        record.update(process_wall_seconds=perf_counter() - started, sample=index)
        emit(record)
        times.append(record)
    report = {
        "kind": "cold_summary", "samples": samples, "engine": engine,
        "policy_file": None if source is None else str(source),
    }
    for name in (
        "import_seconds", "compile_seconds", "cache_hit_compile_seconds",
        "compile_and_binding_seconds", "call_seconds", "wall_seconds", "process_wall_seconds",
        "peak_rss",
    ):
        values = [row[name] for row in times if row[name] is not None]
        report[f"median_{name}"] = statistics.median(values) if values else None
        report[f"p95_{name}"] = percentile(values)
    emit(report)
    return report


def cold_sample(index, source_file, engine):
    began = perf_counter()
    import lp_ip_craft as lp

    imported = perf_counter()
    source = read_policy("cost") if source_file is None else json.loads(Path(source_file).read_text())
    case = [case for case in crew_transfer() if "no-singletons" in case.name][index % 3]
    options = BASELINE_OPTIONS["construct-1"] if source_file is None else {}
    arm = (
        Arm("cold-direct", options=options) if engine == "direct"
        else Arm("cold-" + engine, source=source, execution=engine, options=options)
    )
    row = run_partition(lp, case, arm, PAIRED_SEEDS[index % 3], budget=None)
    wall = perf_counter() - began
    cache_hit = None
    if engine != "direct":
        started = perf_counter()
        lp.compile_heuristic(source)
        cache_hit = perf_counter() - started
    print(json.dumps({
        **row, "kind": "cold_sample", "wall_seconds": wall, "import_seconds": imported - began,
        "compile_and_binding_seconds": (
            None if row["compile_seconds"] is None
            else row["compile_seconds"] + row["bind_and_wrapper_seconds"]
        ),
        "cache_hit_compile_seconds": cache_hit, "peak_rss": resource.getrusage(resource.RUSAGE_SELF).ru_maxrss,
    }, allow_nan=False))


def metadata(lp):
    return {
        "kind": "metadata", "platform": platform.platform(), "python": sys.version,
        "version": lp.__version__, "seed_values": PAIRED_SEEDS,
        "base_commit": subprocess.run(
            ["git", "-C", str(HERE), "rev-parse", "HEAD"], capture_output=True, text=True
        ).stdout.strip(),
        "command": sys.argv,
        "cpu_affinity": sorted(os.sched_getaffinity(0)),
    }


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    sub = parser.add_subparsers(dest="mode", required=True)
    run = sub.add_parser("run")
    run.add_argument("--output", type=Path, required=True)
    run.add_argument("--budget", type=float, default=TIMED_BUDGET)
    run.add_argument("--programs", type=int, default=1000)
    run.add_argument("--cold", type=int, default=30)
    run.add_argument("--highs", action="store_true", help="also run priced and HiGHS MIP controls")
    run.add_argument("--highs-budget", type=float, default=0.1)
    cold = sub.add_parser("cold")
    cold.add_argument("--output", type=Path, required=True)
    cold.add_argument("--samples", type=int, default=30)
    cold.add_argument("--policy", type=Path)
    cold.add_argument("--engine", choices=("direct", "reference", "bytecode"), default="bytecode")
    sample = sub.add_parser("_cold-sample")
    sample.add_argument("--sample", type=int, required=True)
    sample.add_argument("--policy", type=Path)
    sample.add_argument("--engine", choices=("direct", "reference", "bytecode"), default="bytecode")
    args = parser.parse_args()
    if args.mode == "_cold-sample":
        cold_sample(args.sample, args.policy, args.engine)
        return
    import lp_ip_craft as lp

    with args.output.open("w", encoding="utf-8") as stream:
        def emit(record):
            print(json.dumps(record, allow_nan=False), file=stream, flush=True)

        def report(record):
            emit(record)
            print(json.dumps(record, allow_nan=False), flush=True)

        emit(metadata(lp))
        if args.mode == "cold":
            print(json.dumps(check_cold(args.samples, emit, source=args.policy, engine=args.engine), allow_nan=False), flush=True)
            return
        check_programs(lp, args.programs, emit)
        report(check_equal_runtime(lp, emit))
        explicit = check_explicit_runtime(lp, emit)
        if explicit is not None:
            report(explicit)
        check_residual_oracles(lp, emit, highs=args.highs)
        check_bindings(lp, max(0.1, args.budget), emit, priced=args.highs)
        source = generated_policy()
        arms = [Arm(name, options=options) for name, options in BASELINE_OPTIONS.items()]
        arms.append(Arm("generated", source, lp.compile_heuristic(source)))
        exchange_source = generated_policy(repair=False)
        exchange_source["steps"].append({
            "op": "repeat", "max_iterations": 16, "body": [
                {"op": "exchange", "max_columns": 350},
                {"op": "accept", "rule": "strict_improvement"},
            ],
        })
        arms.append(Arm("construct-exchange", exchange_source, lp.compile_heuristic(exchange_source)))
        for fold in ("development", "holdout", "transfer"):
            cases = list(crew_transfer() if fold == "transfer" else fixtures(fold))
            timed = paired_matrix(lp, cases, arms, budget=args.budget, emit=emit)
            for name, records in timed.items():
                report({
                    "kind": "timed_summary", "fold": fold, "arm": name, **summary(records),
                    "vs_direct": paired_summary(timed[CONTROL], records),
                    "families": {
                        family: summary([row for row in records if row["family"] == family])
                        for family in sorted({row["family"] for row in records})
                    },
                })
        if args.highs:
            mip = [Arm(name) for name in (
                "highs-cold", "highs-warm", "highs-hybrid", "native-cold", "native-warm", CONTROL,
            )]
            scored = paired_matrix(lp, list(crew_transfer()), mip, budget=args.highs_budget, emit=emit)
            for name, records in scored.items():
                report({
                    "kind": "transfer_mip_summary", "arm": name,
                    **summary(records), "vs_highs_cold": paired_summary(scored["highs-cold"], records),
                })
        if args.cold:
            for engine in ("direct", "reference", "bytecode"):
                print(json.dumps(check_cold(args.cold, emit, engine=engine), allow_nan=False), flush=True)


if __name__ == "__main__":
    main()
