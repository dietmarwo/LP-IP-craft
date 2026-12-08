#!/usr/bin/env python3
"""Run independently checked, pinned foundation follow-up solves."""
import argparse
from concurrent.futures import ThreadPoolExecutor
import gzip
import json
import math
from pathlib import Path
from queue import Empty, Queue
import resource
import subprocess
import sys
from threading import Lock
import time

import miplib2017 as panel
import run


def cases(kind):
    if kind == "miplib2017":
        return panel.CASES
    return {name: dict(model=name, sha256=digest, split=split) for name, digest, split in run.MODELS}


def json_result(out):
    lines = [line for line in out.splitlines() if line.startswith("{")]
    if len(lines) != 1:
        raise ValueError(f"Expected one result, received {len(lines)}")
    return json.loads(lines[0])


def solve(args):
    import lp_ip_craft as lp

    spec = json.loads(args.config.read_text())
    case = cases(spec["panel"])[args.model]
    settings = spec["arms"][args.arm]
    if spec["panel"] == "miplib2017":
        path = panel.member_path(args.folder, args.model)
        if panel.digest(path) != case["sha256"]:
            raise ValueError("Mismatch against frozen MPS digest")
        content = gzip.decompress(path.read_bytes())
    else:
        content = run.mps_text(args.folder, args.model, case["sha256"])
    began = time.perf_counter()
    began_cpu = time.process_time()
    model, names = run.load_native_model(content)
    start = None
    if args.starts is not None:
        source = args.starts / args.model / "original-point.json"
        coordinates = json.loads(source.read_text())
        start = [coordinates[name] for name in names]
        checked_start = lp.evaluate(model, start)
        if not checked_start.feasible_candidate:
            raise ValueError("Reference start failed verification on original input")
        reference = case.get("objective")
        if reference is not None and not math.isclose(
            reference, checked_start.objective, abs_tol=1e-6, rel_tol=1e-6
        ):
            raise ValueError(f"Reference start objective {checked_start.objective} differs from {reference}")
    load_seconds = time.perf_counter() - began
    options = {"node_limit": None, "iteration_limit": None, "component_threads": 1,
               "mip_diagnostics": True, "mip_trace_limit": 48} | settings
    options["time_limit_seconds"] = max(.01, spec["cap"] - load_seconds)
    native_options = options if "profile" in options else lp.NativeOptions(**options)
    try:
        result = lp.solve(model, backend="native", start=start, options=lp.Options(threads=1),
                          backend_options=native_options)
    except NotImplementedError as error:
        return {"status": "admission_error", "message": str(error)}
    wall = time.perf_counter() - began
    cpu_seconds = time.process_time() - began_cpu
    checked = lp.evaluate(model, result.candidate) if result.candidate is not None else None
    diagnostic = {k.removeprefix("diagnostics."): v for k, v in result.backend.effective_options.items()
                  if k.startswith("diagnostics.")}
    trace = json.loads(diagnostic.pop("mip_search", "{}"))
    stages = json.loads(diagnostic.pop("root_stages", "[]"))
    valid = checked is not None and checked.feasible_candidate
    reference = case.get("objective")
    agrees = valid and (reference is None or math.isclose(reference, checked.objective, abs_tol=1e-6, rel_tol=1e-6))
    root_bounds = [stage["bound"] for stage in stages if stage.get("bound") is not None]
    serial_root = trace.get("root", {}).get("conservative_bound")
    if serial_root is not None:
        root_bounds.append(serial_root)
    component_roots = diagnostic.get("component_roots_complete") == "true"
    if component_roots and result.best_bound is not None:
        root_bounds.append(result.best_bound)
    orientation = min if model.sense == "maximize" else max
    selected = sum(int(diagnostic.get(k, 0)) for k in
                   ("gmi_cuts", "mir_cuts", "flow_cover_cuts", "mixed_cover_cuts", "path_cuts", "zero_half_cuts",
                    "single_row_cover_cuts"))
    stages_with_bounds = [stage for stage in stages if stage.get("bound") is not None]
    root_reoptimized = not selected or len(stages_with_bounds) > 1 or serial_root is not None or component_roots
    relative = None if result.gap is None else result.gap.relative
    return {
        "status": result.status, "objective": checked.objective if valid else None,
        "start_objective": checked_start.objective if start is not None else None,
        "feasible": valid, "agrees": agrees, "reference_objective": reference,
        "proof": bool(agrees and result.status == "optimal" and wall <= spec["cap"]),
        "bound": result.best_bound, "root_bound": orientation(root_bounds, default=None),
        "root_reoptimized": root_reoptimized, "component_roots_complete": component_roots,
        "sense": model.sense,
        "gap": relative if relative is not None and math.isfinite(relative) else None,
        "nodes": result.nodes, "pivots": result.iterations,
        "wall": wall, "cpu_seconds": cpu_seconds, "input_seconds": load_seconds, "start_status": result.backend.start_status,
        "conversion_seconds": result.backend.conversion_seconds,
        "solve_seconds": result.backend.solve_seconds, "check_seconds": result.backend.check_seconds,
        "diagnostics": diagnostic, "trace": trace, "root_stages": stages,
    }


def launch(args):
    import lp_ip_craft._native as native

    spec = json.loads(args.config.read_text())
    available = cases(spec["panel"])
    deadline = args.deadline or math.inf
    binary = Path(native.__file__)
    sha = panel.digest(binary)
    settings_sha = panel.digest(args.config)
    old = set()
    if args.output.is_file():
        for line in args.output.read_text().splitlines():
            row = json.loads(line)
            if (row["status"] not in ("runner_error", "watchdog_limit")
                and row["native_binding_sha256"] == sha and row["experiment_sha256"] == settings_sha):
                old.add((row["model"], row["arm"], row["repeat"]))
    jobs = Queue()
    requested = [(name, case) for name, case in available.items()
                 if name in spec.get("cases", available)
                 and (spec.get("split", "all") in ("all", case["split"]))]
    for i, (name, case) in enumerate(requested):
        if args.shard is not None:
            shard, shards = args.shard
            if i % shards != shard:
                continue
        for repeat in range(1, spec.get("repeats", 1) + 1):
            ordered = list(spec["arms"])
            if (repeat + i) % 2 == 0:
                ordered.reverse()
            for arm in ordered:
                if (name, arm, repeat) not in old:
                    jobs.put((name, case, arm, repeat))
    lock = Lock()
    args.output.parent.mkdir(parents=True, exist_ok=True)
    with args.output.open("a", buffering=1) as out, ThreadPoolExecutor(max_workers=len(args.cpus)) as pool:
        def lane(cpu):
            while time.time() + spec["cap"] + 15 < deadline:
                try:
                    name, case, arm, repeat = jobs.get_nowait()
                except Empty:
                    break
                command = [sys.executable, __file__, "child", str(args.folder), str(args.config),
                           "--model", name, "--arm", arm]
                if args.starts is not None:
                    command.extend(["--starts", str(args.starts)])
                try:
                    response = subprocess.run(["taskset", "-c", str(cpu), *command], capture_output=True,
                                              text=True, timeout=spec["cap"] + 15, check=True)
                    row = json_result(response.stdout)
                except subprocess.TimeoutExpired:
                    row = {"status": "watchdog_limit"}
                except (subprocess.CalledProcessError, ValueError) as error:
                    row = {"status": "runner_error", "message": (getattr(error, "stderr", None) or str(error))[-1800:]}
                row.update(model=name, arm=arm, cpu=cpu, split=case["split"], repeat=repeat, cap=spec["cap"],
                           mps_sha256=case["sha256"], native_binding_sha256=sha, experiment_sha256=settings_sha,
                           source_commit=args.commit)
                with lock:
                    out.write(json.dumps(row, allow_nan=False) + "\n")

        for worker in [pool.submit(lane, cpu) for cpu in args.cpus]:
            worker.result()


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    modes = parser.add_subparsers(dest="mode", required=True)
    child, parent = modes.add_parser("child"), modes.add_parser("run")
    for mode in (child, parent):
        mode.add_argument("folder", type=Path)
        mode.add_argument("config", type=Path)
        mode.add_argument("--starts", type=Path)
    child.add_argument("--model", required=True)
    child.add_argument("--arm", required=True)
    parent.add_argument("output", type=Path)
    parent.add_argument("--cpus", type=int, nargs="+", required=True)
    parent.add_argument("--shard", type=int, nargs=2, metavar=("INDEX", "COUNT"))
    parent.add_argument("--deadline", type=int)
    parent.add_argument("--commit", required=True)
    args = parser.parse_args()
    if args.mode == "run" and args.shard is not None and not 0 <= args.shard[0] < args.shard[1]:
        parser.error("--shard requires 0 <= INDEX < COUNT")
    if args.mode == "child":
        resource.setrlimit(resource.RLIMIT_AS, (5 * 2**29, 5 * 2**29))
        print(json.dumps(solve(args), allow_nan=False))
    else:
        launch(args)


if __name__ == "__main__":
    main()
