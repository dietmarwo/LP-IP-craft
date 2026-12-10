#!/usr/bin/env python3
"""Matched cold engine comparison. Run each engine in a fresh Python process."""
import argparse
from concurrent.futures import ThreadPoolExecutor
import gzip
import hashlib
import json
import math
import os
from pathlib import Path
from queue import Empty, Queue
import subprocess
import sys
from time import perf_counter

from stage2 import native_model

ENGINES = ("native", "highs-rust")
FOLLOWUP = {
    "stage6_primal_portfolio": True,
    "stage6_endpoint_learning": True,
    "checked_start_root_proof": True,
    "dual_cutoff_interval": 0,
    "node_limit": 100_000,
}


def read_checked(path, digest):
    data = path.read_bytes()
    if hashlib.sha256(data).hexdigest() != digest:
        raise ValueError(f"input digest mismatch: {path}")
    return json.loads(data)


def evaluate(data, point):
    if point is None or len(point) != len(data["objective"]) or not all(map(math.isfinite, point)):
        return None
    matrix = data["matrix"]
    ptr, columns, values = (matrix[key] for key in ("indptr", "indices", "values"))
    activities = (
        math.fsum(values[k] * point[columns[k]] for k in range(ptr[i], ptr[i + 1]))
        for i in range(len(ptr) - 1)
    )

    def violation(lower, upper, vector):
        return max(
            (max(0., x - u if u is not None else 0., l - x if l is not None else 0.)
             for l, u, x in zip(lower, upper, vector, strict=True)), default=0.,
        )

    return {
        "objective": math.fsum([data["objective_offset"],
                                *[c * x for c, x in zip(data["objective"], point, strict=True)]]),
        "variable": violation(data["variable_lower"], data["variable_upper"], point),
        "rows": violation(data["row_lower"], data["row_upper"], activities),
        "integrality": max(
            (abs(x - round(x)) for k, x in zip(data["kinds"], point, strict=True)
             if k != "continuous"), default=0.,
        ),
    }


def solve_case(args, plan):
    import lp_ip_craft as lp
    started = perf_counter()
    spec = plan["cases"][args.model]
    data = read_checked(args.inputs / f"{args.model}.json", spec["model_sha256"])
    model = native_model(data)
    loaded = perf_counter() - started
    settings = plan["native_options"] | FOLLOWUP | {
        "time_limit_seconds": max(0.01, args.seconds - loaded),
        "iteration_limit": args.pivots,
        "node_limit": args.nodes,
    }
    result = lp.solve(model, backend="native", options=lp.Options(threads=1),
                      backend_options=lp.NativeOptions(**settings))
    elapsed = perf_counter() - started
    options = result.backend.effective_options
    diag = {key.removeprefix("diagnostics.simplex_ab."): value
            for key, value in options.items() if key.startswith("diagnostics.simplex_ab.")}
    if diag.get("engine") != args.engine:
        raise AssertionError(f"expected benchmark engine {args.engine}, got {diag}")
    if int(diag["shared_pivots"]) > args.pivots:
        raise AssertionError(f"global pivot cap exceeded: {diag}")
    if int(diag["all.pivots"]) != int(diag["shared_pivots"]):
        raise AssertionError(f"unmetered LP work: {diag}")
    search = json.loads(options.get("diagnostics.mip_search", "{}"))
    root_stages = json.loads(options.get("diagnostics.root_stages", "[]"))
    evaluation = evaluate(data, result.candidate)
    feasible = evaluation is not None and max(evaluation[key] for key in ("variable", "rows", "integrality")) <= 1e-7
    optimum, tolerance = spec["published_optimum"], spec["objective_tolerance"]
    bound = result.best_bound
    finite_bound = bound if bound is not None and math.isfinite(bound) else None
    sign = 1 if data["sense"] == "minimize" else -1
    bound_valid = finite_bound is not None and sign * (finite_bound - optimum) <= tolerance
    proof = (result.status == "optimal" and feasible
             and abs(evaluation["objective"] - optimum) <= tolerance
             and bound_valid and abs(finite_bound - optimum) <= tolerance
             and elapsed <= args.seconds)
    if result.candidate is not None:
        payload = json.dumps(result.candidate, separators=(",", ":"), allow_nan=False).encode()
        args.record.with_suffix(".point.json.gz").write_bytes(gzip.compress(payload, mtime=0))
    trace = {
        "root": search.get("root"), "totals": search.get("totals"),
        "terminal": search.get("terminal"), "clock": search.get("clock", []),
        "first_candidate": search.get("first_accepted_candidate"),
        "first_certified": search.get("first_certified_incumbent"),
        "root_stages": root_stages,
    }
    record = {
        "model": args.model, "engine": args.engine, "repeat": args.repeat,
        "cpu": sorted(os.sched_getaffinity(0)), "cap": args.seconds, "pivot_cap": args.pivots,
        "node_cap": args.nodes,
        "status": result.status, "seconds": elapsed, "input_seconds": loaded,
        "backend_seconds": result.backend.total_seconds, "pivots": result.iterations,
        "nodes": result.nodes, "bound": finite_bound, "target": optimum, "tolerance": tolerance,
        "sense": data["sense"], "bound_valid": bound_valid, "evaluation": evaluation,
        "feasible": feasible, "proof": proof, "lp": diag, "trace": trace,
        "model_sha256": spec["model_sha256"],
        "failure": options.get("diagnostics.failure_site"),
    }
    args.record.write_text(json.dumps(record, allow_nan=False) + "\n")


def run_panel(args, plan):
    models = args.models or plan["official_cold_models"]
    args.out.mkdir(parents=True, exist_ok=True)
    wrap = Path(__file__).resolve()
    jobs = Queue()
    for model in models:
        jobs.put(model)
    session = {
        "models": models, "cpus": args.cpus, "repeats": args.repeats,
        "cap": args.seconds, "pivots": args.pivots,
        "node_cap": args.nodes,
        "settings": plan["native_options"] | FOLLOWUP | {"node_limit": args.nodes},
        "binding_sha256": hashlib.sha256((args.binding / "lp_ip_craft/_native.abi3.so").read_bytes()).hexdigest(),
    }
    session_path = args.out / "session.json"
    if session_path.exists() and json.loads(session_path.read_text()) != session:
        raise ValueError(f"benchmark settings differ from {session_path}; use a fresh output directory")
    session_path.write_text(json.dumps(session, indent=2) + "\n")

    def lane(cpu):
        while True:
            try:
                model = jobs.get_nowait()
            except Empty:
                return
            for repeat in range(1, args.repeats + 1):
                rotation = (models.index(model) + repeat) % 2
                for engine in ENGINES[rotation:] + ENGINES[:rotation]:
                    record = args.out / f"{model}-{repeat}-{engine}.json"
                    command = [
                        "taskset", "-c", str(cpu), sys.executable, str(wrap),
                        "--manifest", str(args.manifest), "--inputs", str(args.inputs),
                        "--seconds", str(args.seconds), "--pivots", str(args.pivots),
                        "--nodes", str(args.nodes),
                        "child", "--model", model, "--engine", engine,
                        "--repeat", str(repeat), "--record", str(record),
                    ]
                    env = os.environ | {
                        "PYTHONPATH": str(args.binding), "LPIP_SIMPLEX_AB": engine,
                        "OMP_NUM_THREADS": "1", "OPENBLAS_NUM_THREADS": "1",
                    }
                    if record.is_file():
                        continue
                    try:
                        with record.with_suffix(".log").open("w") as log:
                            code = subprocess.run(command, env=env, stdout=log, stderr=subprocess.STDOUT,
                                                  timeout=args.seconds + 20).returncode
                    except subprocess.TimeoutExpired:
                        code = "watchdog"
                    if code == 0 and record.is_file():
                        entry = json.loads(record.read_text())
                        print(model, repeat, engine, entry["status"], entry["proof"],
                              round(entry["seconds"], 3), entry["bound"],
                              entry["lp"].get("reference_calls"), flush=True)
                    else:
                        record.with_suffix(".failed").write_text(str(code) + "\n")
                        print(model, repeat, engine, "ERROR", code, flush=True)

    with ThreadPoolExecutor(max_workers=len(args.cpus)) as pool:
        list(pool.map(lane, args.cpus))


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--manifest", type=Path, required=True)
    parser.add_argument("--inputs", type=Path, required=True)
    parser.add_argument("--seconds", type=float, default=60.)
    parser.add_argument("--pivots", type=int, default=300_000)
    parser.add_argument("--nodes", type=int, default=FOLLOWUP["node_limit"],
                        help="shared search node limit")
    actions = parser.add_subparsers(dest="action", required=True)
    child = actions.add_parser("child")
    child.add_argument("--model", required=True)
    child.add_argument("--engine", required=True, choices=ENGINES)
    child.add_argument("--repeat", type=int, required=True)
    child.add_argument("--record", type=Path, required=True)
    panel = actions.add_parser("run")
    panel.add_argument("--binding", type=Path, required=True)
    panel.add_argument("--out", type=Path, required=True)
    panel.add_argument("--cpus", type=int, nargs="+", required=True)
    panel.add_argument("--repeats", type=int, default=1)
    panel.add_argument("--models", nargs="+")
    args = parser.parse_args()
    if args.nodes < 0:
        parser.error("--nodes must be nonnegative")
    plan = json.loads(args.manifest.read_text())
    if args.action == "child":
        solve_case(args, plan)
    else:
        run_panel(args, plan)


if __name__ == "__main__":
    main()
