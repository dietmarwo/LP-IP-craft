#!/usr/bin/env python3
"""Rerun the frozen equal-incumbent panel using stock one-thread solvers."""
import argparse
from concurrent.futures import ThreadPoolExecutor
import json
import math
import os
from pathlib import Path
import subprocess
import sys
import time

from serial_primal import digest, highs_summary, parse_mps, text, verify


def run_native(mps, point, cap, options):
    import lp_ip_craft as lp

    data, _ = parse_mps(text(mps))

    def bounds(values, default):
        return [default if value is None else value for value in values]

    model = lp.Model(sense=data["sense"], objective=data["objective"],
                     objective_offset=data["objective_offset"], kinds=data["kinds"],
                     lower=bounds(data["variable_lower"], -math.inf),
                     upper=bounds(data["variable_upper"], math.inf),
                     row_lower=bounds(data["row_lower"], -math.inf),
                     row_upper=bounds(data["row_upper"], math.inf), **data["matrix"])
    settings = dict(options, time_limit_seconds=cap, mip_diagnostics=True)
    before = time.monotonic()
    result = lp.solve(model, backend="native", options=lp.Options(threads=1),
                      start=point, backend_options=lp.NativeOptions(**settings))
    elapsed = time.monotonic() - before
    metrics = json.loads(result.backend.effective_options.get("diagnostics.mip_search", "{}"))
    return dict(status=result.status, nodes=result.nodes, pivots=result.iterations,
                seconds=elapsed, bound=finite(result.best_bound),
                candidate=verify(data, result.candidate) if result.candidate is not None else None,
                start_status=result.backend.start_status, root=metrics.get("root"),
                first_checked=metrics.get("first_accepted_candidate"),
                first_certified=metrics.get("first_certified_incumbent"),
                checked_root={k: v for k, v in result.backend.effective_options.items()
                              if k.startswith("diagnostics.serial_root_")},
                binary_sha256=digest(Path(lp._native.__file__)))


def finite(value):
    return float(value) if value is not None and math.isfinite(float(value)) else None


def run_highs(args, model, point, names, start_check, directory):
    solution = directory / "start.sol"
    solution.write_text(f"=obj= {start_check['objective']:.17g}\n" + "".join(
        f"{name} {value:.17g}\n" for name, value in zip(names, point, strict=True)
    ))
    options = directory / "highs.options"
    result = directory / "result.sol"
    options.write_text(
        f"threads = 1\nparallel = off\nrandom_seed = 0\ntime_limit = {args.cap}\n"
        "mip_rel_gap = 0\nmip_abs_gap = 0\nmip_feasibility_tolerance = 1e-7\n"
        "write_solution_to_file = true\nwrite_solution_style = 0\n"
        f"solution_file = {result}\n"
    )
    log = directory / "highs.log.txt"
    plain_model = directory / "input.mps"
    plain_model.write_text(text(model), encoding="ascii")
    start = time.monotonic()
    with log.open("w") as stream:
        subprocess.run([str(args.highs), str(plain_model), "--options_file", str(options),
                        "--read_solution_file", str(solution)], check=True,
                       stdout=stream, stderr=subprocess.STDOUT, cwd=directory, timeout=args.cap + 15)
    elapsed = time.monotonic() - start
    plain_model.unlink()
    info = highs_summary(log)
    candidate = None
    if result.exists():
        try:
            from serial_primal_controls import read_start
            data, _ = parse_mps(text(model))
            candidate = verify(data, read_start(result, names))
        except (KeyError, ValueError):
            pass
    return dict(status=info["status"], nodes=info["nodes"], pivots=info["pivots"],
                seconds=elapsed, bound=finite(info["dual_bound"]), candidate=candidate,
                start_status=next((line.strip() for line in log.read_text().splitlines()
                                   if "MIP start" in line or "User-supplied" in line), None),
                binary_sha256=digest(args.highs), supplied_start_sha256=digest(solution))


def run_experimental_root(args, model, point):
    before = time.monotonic()
    payload = json.dumps(dict(model=model, start=point, mode="root_proof", seconds=args.cap,
                              pivot_cap=300_000), allow_nan=False)
    answer = subprocess.run([str(args.experimental_root)], input=payload, text=True, capture_output=True,
                            check=True, timeout=args.cap + 3)
    elapsed = time.monotonic() - before
    replay = json.loads(answer.stdout)
    setup = replay["setup"]
    endpoint = replay["verified_original_bound"]
    certificate = setup["certified_point"]
    return dict(status="optimal" if endpoint is not None else
                "unresolved_root" if setup["eligibility"] == "eligible" else setup["eligibility"],
                nodes=None, pivots=replay["pivots"], seconds=elapsed, bound=endpoint,
                candidate=verify(model, certificate) if certificate is not None else None,
                start_status=setup["eligibility"], fixed_rows=replay["fixed_rows"],
                binary_sha256=digest(args.experimental_root))


def child(args):
    case = next(case for case in json.loads(args.cases.read_text()) if case["model"] == args.case)
    name = case["model"]
    model = args.models / f"{name}.mps.gz"
    start = args.starts / name / "original-point.json"
    source_hashes = digest(model), digest(start)
    if source_hashes != (case["mps_sha256"], case["point_sha256"]):
        raise ValueError(f"input digest mismatch: {name}")
    data, labels = parse_mps(text(model))
    values = json.loads(start.read_text())
    names = labels["columns"]
    point = [values[name] for name in names]
    start_check = verify(data, point)
    expected = case["objective"]
    tolerance = max(1e-6, abs(expected) * 1e-6)
    if not start_check["checked"] or abs(start_check["objective"] - expected) > tolerance:
        raise ValueError(f"start fails original check: {name}: {start_check}")
    profile = json.loads(args.profile.read_text())
    opts = profile["base_native_options"] | profile["measured_stage6"]["option_overrides"]
    directory = args.out / name
    directory.mkdir(parents=True, exist_ok=True)
    if args.arm == "native":
        value = run_native(model, point, args.cap, opts)
    elif args.arm == "highs":
        value = run_highs(args, model, point, names, start_check, directory)
    else:
        value = run_experimental_root(args, data, point)
    candidate = value["candidate"]
    coherent = (value["status"].lower() == "optimal" and candidate is not None
                and candidate["checked"] and value["bound"] is not None
                and abs(candidate["objective"] - expected) <= tolerance
                and abs(value["bound"] - expected) <= tolerance)
    result = dict(model=name, arm=args.arm, cpu=sorted(os.sched_getaffinity(0)),
                  mps_sha256=source_hashes[0], point_sha256=source_hashes[1],
                  start_check=start_check, reference=expected, objective_tolerance=tolerance,
                  cap=args.cap, checked_optimal=coherent, within_process_cap=value["seconds"] <= args.cap,
                  **value)
    result_path = directory / f"{args.arm}.json"
    result_path.write_text(json.dumps(result, allow_nan=False, indent=2) + "\n")


def main():
    p = argparse.ArgumentParser(description=__doc__)
    for name in ("cases", "models", "starts", "profile", "highs", "out"):
        p.add_argument("--" + name, type=lambda value: Path(value).resolve(), required=True)
    p.add_argument("--cap", type=float, default=60.)
    p.add_argument("--cpus", type=int, nargs="+", default=[0])
    p.add_argument("--case")
    p.add_argument("--arm", choices=("native", "highs", "native_root"))
    p.add_argument("--experimental-root", type=lambda value: Path(value).resolve())
    p.add_argument("--resume", action="store_true")
    args = p.parse_args()
    if args.case is not None:
        child(args)
        return
    jobs = [case["model"] for case in json.loads(args.cases.read_text())]
    if len(jobs) != len(set(jobs)) or len(set(args.cpus)) != len(args.cpus):
        p.error("case and CPU selections must be unique")
    args.out.mkdir(parents=True, exist_ok=True)

    experimental_hash = digest(args.experimental_root) if args.experimental_root else None

    def worker(cpu, names):
        errors = []
        for index, name in enumerate(names):
            arms = ("native", "highs") if index % 2 == 0 else ("highs", "native")
            if args.experimental_root:
                arms = (*arms, "native_root")
            for arm in arms:
                previous = args.out / name / f"{arm}.json"
                if args.resume and previous.is_file():
                    prior = json.loads(previous.read_text())
                    if (prior["cap"] == args.cap and prior["cpu"] == [cpu] and
                        (arm != "native_root" or prior["binary_sha256"] == experimental_hash)):
                        continue
                cmd = ["taskset", "-c", str(cpu), sys.executable, __file__, *sys.argv[1:],
                       "--case", name, "--arm", arm]
                proc = subprocess.run(cmd, text=True, capture_output=True, timeout=args.cap + 40)
                if proc.returncode:
                    errors.append(dict(model=name, arm=arm, error=proc.stderr[-3000:]))
        return errors

    with ThreadPoolExecutor(len(args.cpus)) as pool:
        errors = [
            error for batch in pool.map(worker, args.cpus,
                                        [jobs[i::len(args.cpus)] for i in range(len(args.cpus))])
            for error in batch
        ]
    records = [json.loads(path.read_text()) for path in sorted(args.out.glob("*/*.json"))]
    (args.out / "panel.json").write_text(json.dumps(dict(records=records, errors=errors), indent=2))
    if errors:
        raise SystemExit(1)


if __name__ == "__main__":
    main()
