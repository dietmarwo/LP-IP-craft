#!/usr/bin/env python3
"""Fetch and compare the frozen 59-model MIPLIB 2017 transfer panel."""

import argparse
import gzip
from hashlib import sha256
import json
import math
from pathlib import Path
import shutil
import subprocess
import sys
from tempfile import NamedTemporaryFile
import time
from urllib.request import urlopen
from zipfile import ZipFile

import run

HERE = Path(__file__).resolve().parent
MANIFEST = json.loads((HERE / "miplib2017-manifest.json").read_text())
NATIVE = {
    "default": {},
    "large_lp": json.loads((HERE / "profiles/large_lp.json").read_text()),
    "stock": json.loads((HERE / "profiles/stock.json").read_text()),
}
NATIVE["stock_large_lp"] = NATIVE["stock"] | NATIVE["large_lp"]
HIGHS = {
    "highs": {},
    "highs_no_restart": {"mip_allow_restart": False},
    "highs_no_symmetry": {"mip_detect_symmetry": False},
    "highs_no_presolve": {"presolve": "off"},
    "highs_no_heuristics": {"mip_heuristic_effort": 0.0} | {
        f"mip_heuristic_run_{name}": False
        for name in ("feasibility_jump", "rins", "rens", "root_reduced_cost", "zi_round", "shifting")
    },
    "highs_no_node_cuts": {"mip_allow_cut_separation_at_nodes": False},
    "highs_no_reliability": {"mip_pscost_minreliable": 0},
}
ARMS = tuple(NATIVE) + tuple(HIGHS)
CASES = {case["model"]: case for case in MANIFEST["models"]}


def digest(path):
    checksum = sha256()
    with path.open("rb") as stream:
        for chunk in iter(lambda: stream.read(1 << 20), b""):
            checksum.update(chunk)
    return checksum.hexdigest()


def stage_member(stream, destination, expected, source):
    with NamedTemporaryFile(dir=destination.parent, delete=False) as temp:
        staged = Path(temp.name)
        try:
            shutil.copyfileobj(stream, temp)
            temp.close()
            if digest(staged) != expected:
                raise ValueError(f"{source}: SHA-256 differs from the pinned source")
            staged.replace(destination)
        finally:
            staged.unlink(missing_ok=True)


def download(url, destination, expected):
    with urlopen(url, timeout=90) as response:
        stage_member(response, destination, expected, url)


def fetch(args):
    folder = args.folder
    folder.mkdir(parents=True, exist_ok=True)
    for panel, filename, supplied in (("benchmark", "benchmark-v2.test", args.benchmark_list),
                                      ("easy", "easy-v19.test", args.easy_list)):
        source = MANIFEST["sources"][f"{panel}_list"]
        path = supplied or folder / filename
        if not path.is_file() and supplied is None:
            download(source["url"], path, source["sha256"])
        if digest(path) != source["sha256"]:
            raise ValueError(f"{path}: SHA-256 differs from the pinned instance list")
        members = {line.strip() for line in path.read_text().splitlines()}
        if any(member_path(folder, case["model"]).name not in members
               for case in CASES.values() if case["panel"] == panel):
            raise ValueError(f"{path}: a frozen panel member is missing from the instance list")
    missing = [case for case in CASES.values()
               if not member_path(folder, case["model"]).is_file()
               or digest(member_path(folder, case["model"])) != case["sha256"]]
    archive_needed = any(case["panel"] == "benchmark" for case in missing)
    archive = args.benchmark_archive or folder / "benchmark.zip"
    source = MANIFEST["sources"]["benchmark_archive"]
    if archive_needed:
        if not archive.is_file() and args.benchmark_archive is None:
            download(source["url"], archive, source["sha256"])
        if digest(archive) != source["sha256"]:
            raise ValueError(f"{archive}: SHA-256 differs from the pinned benchmark archive")
    for panel, source_archive in (("benchmark", archive if archive_needed else None),
                                  ("easy", args.easy_archive)):
        cases = [c for c in missing if c["panel"] == panel]
        if source_archive and cases:
            with ZipFile(source_archive) as packed:
                for case in cases:
                    path = member_path(folder, case["model"])
                    with packed.open(path.name) as member:
                        stage_member(member, path, case["sha256"], path.name)
        else:
            for case in cases:
                address = MANIFEST["easy_instance_url"].format(model=case["model"])
                download(address, member_path(folder, case["model"]), case["sha256"])
    print(f"Verified {len(CASES)} frozen MIPLIB 2017 inputs in {folder}")


def member_path(folder, name):
    return folder / f"{name}.mps.gz"


def native(path, profile, cap):
    try:
        row = run.native(gzip.decompress(path.read_bytes()), profile | {
            "mip_diagnostics": True, "mip_trace_limit": 16,
        }, cap)
    except NotImplementedError as error:
        return {"status": "admission_error", "message": str(error)}
    except (UnicodeError, ValueError) as error:
        return {"status": "input_error", "message": str(error)}
    diagnostics = row.pop("diagnostics")
    trace = json.loads(diagnostics.get("mip_search", "{}"))
    root_event = next((event for event in trace.get("events", [])
                       if event["kind"] == "root_relaxation"), None)
    pre = float(diagnostics.get("mip_search.preprocessing_seconds", 0))
    origin = row["input_seconds"] + pre
    root = trace.get("root", {})
    first = trace.get("first_accepted_candidate")
    return row | {
        "sense": trace.get("sense"), "preprocessing_seconds": pre,
        "root": root, "root_finished_seconds": None if root_event is None else
        origin + root_event["elapsed_seconds"],
        "root_stages": json.loads(diagnostics.get("root_stages", "[]")),
        "first_candidate": None if first is None else
        first | {"end_to_end_seconds": origin + first["elapsed_seconds"]},
        "first_certified_incumbent": trace.get("first_certified_incumbent"),
        "presolve": {key: value for key, value in diagnostics.items() if key in
                     ("presolve_removed_rows", "presolve_removed_columns",
                      "lp_singleton_columns", "lp_singleton_fallback")},
        "tree": trace.get("totals"), "failure_site": diagnostics.get("failure_site"),
        "trace_scope": trace.get("scope"),
    }


def highs(path, settings, cap):
    import highspy as hp
    import lp_ip_craft as lp

    run.banner_to_stderr()
    began = time.perf_counter()
    solver = hp.Highs()
    solver.silent()
    options = {"threads": 1, "mip_rel_gap": 0.0, "mip_abs_gap": 0.0} | settings
    for option, value in options.items():
        if solver.setOptionValue(option, value) != hp.HighsStatus.kOk:
            raise ValueError(f"HiGHS rejected {option}={value!r}")
    if solver.readModel(str(path)) != hp.HighsStatus.kOk:
        return {"status": "input_error", "message": "HiGHS rejected pinned MPS"}
    read_time = time.perf_counter() - began
    solver.setOptionValue("time_limit", max(0.001, cap - read_time))
    solver.run()
    wall = time.perf_counter() - began
    info, solution = solver.getInfo(), solver.getSolution()
    bound = info.mip_dual_bound
    audit = None
    if solution.value_valid:
        model, original_columns = run.load_native_model(gzip.decompress(path.read_bytes()))
        highs_columns = solver.getLp().col_names_
        if highs_columns == original_columns:
            point = solution.col_value
        else:
            by_name = dict(zip(highs_columns, solution.col_value, strict=True))
            if len(by_name) != len(original_columns) or set(by_name) != set(original_columns):
                raise ValueError("HiGHS and the independent MPS reader disagree on column names")
            point = [by_name[name] for name in original_columns]
        audit = lp.evaluate(model, point)
    valid = audit is not None and audit.feasible_candidate
    return {"status": solver.modelStatusToString(solver.getModelStatus()).lower(),
            "objective": audit.objective if valid else None, "feasible": valid,
            "reported_objective": info.objective_function_value if solution.value_valid else None,
            "checked_primal_violation": None if audit is None else audit.primal_violation,
            "checked_integrality_violation": None if audit is None else audit.integrality_violation,
            "bound": bound if math.isfinite(bound) else None, "nodes": info.mip_node_count,
            "pivots": info.simplex_iteration_count, "wall": wall, "input_seconds": read_time,
            "version": solver.version(), "revision": solver.githash()}


def child(args):
    import resource

    resource.setrlimit(resource.RLIMIT_AS, (args.memory, args.memory))
    case = CASES[args.model]
    path = member_path(args.folder, args.model)
    if digest(path) != case["sha256"]:
        raise ValueError(f"{path}: SHA-256 differs from the pinned member")
    if args.arm in NATIVE:
        row = native(path, NATIVE[args.arm] | args.options, args.cap)
    else:
        row = highs(path, HIGHS[args.arm] | args.options, args.cap)
    print(json.dumps(row, allow_nan=False))


def solve_one(args, case, arm):
    options = args.profiles.get(arm, {}) | args.options
    child_arm = "default" if arm in args.profiles else arm
    command = [sys.executable, __file__, "child", str(args.folder),
               "--model", case["model"], "--arm", child_arm, "--cap", str(args.cap),
               "--memory", str(args.memory), "--options", json.dumps(options)]
    try:
        response = subprocess.run(command, text=True, capture_output=True,
                                  timeout=args.cap + 10, check=True)
        row = json.loads(response.stdout)
    except subprocess.TimeoutExpired:
        row = {"status": "watchdog_limit"}
    except (subprocess.CalledProcessError, json.JSONDecodeError) as error:
        row = {"status": "runner_error", "message": (getattr(error, "stderr", "") or str(error))[-1000:]}
    obj = row.get("objective")
    agrees = obj is not None and math.isclose(obj, case["objective"], rel_tol=1e-6, abs_tol=1e-6)
    proof = row["status"] == "optimal" and agrees and row.get("feasible") is True and row.get("wall", math.inf) <= args.cap
    return case | row | {"arm": arm, "cap": args.cap, "proof": proof,
                         "objective": obj, "reference_objective": case["objective"], "agrees": agrees}


def solve(args):
    for i, case in enumerate(CASES.values()):
        if i % args.shards != args.shard or (args.split != "all" and case["split"] != args.split):
            continue
        if args.models and case["model"] not in args.models:
            continue
        for repeat in range(1, args.repeats + 1):
            order = args.arms if (i + repeat) % 2 else reversed(args.arms)
            for arm in order:
                if args.deadline is not None and time.time() + args.cap + 10 >= args.deadline:
                    return
                row = solve_one(args, case, arm)
                print(json.dumps(row | {"repeat": repeat}, allow_nan=False), flush=True)


def main():
    cli = argparse.ArgumentParser(description=__doc__)
    modes = cli.add_subparsers(dest="mode", required=True)
    get = modes.add_parser("fetch")
    get.add_argument("folder", type=Path)
    get.add_argument("--benchmark-archive", type=Path)
    get.add_argument("--easy-archive", type=Path)
    get.add_argument("--benchmark-list", type=Path)
    get.add_argument("--easy-list", type=Path)
    for mode in ("solve", "child"):
        cmd = modes.add_parser(mode, help=argparse.SUPPRESS if mode == "child" else None)
        cmd.add_argument("folder", type=Path)
        cmd.add_argument("--cap", type=float, default=MANIFEST["reference"]["cap_seconds"])
        cmd.add_argument("--memory", type=int, default=5 * 2**29, help="process address-space limit in bytes")
        cmd.add_argument("--options", type=json.loads, default={})
        if mode == "solve":
            cmd.add_argument("--arms", nargs="+", default=["default", "large_lp", "highs"])
            cmd.add_argument("--profiles", type=Path, help="JSON map of additional native arm names to options")
            cmd.add_argument("--repeats", type=int, default=1)
            cmd.add_argument("--split", choices=("all", "tuning", "test"), default="all")
            cmd.add_argument("--models", nargs="+", choices=CASES)
            cmd.add_argument("--shards", type=int, default=1)
            cmd.add_argument("--shard", type=int, default=0)
            cmd.add_argument("--deadline", type=int, help="optional Unix time at which to finish")
        else:
            cmd.add_argument("--model", required=True, choices=CASES)
            cmd.add_argument("--arm", required=True, choices=ARMS)
    args = cli.parse_args()
    if args.mode == "fetch":
        fetch(args)
        return
    if not math.isfinite(args.cap) or args.cap <= 0 or args.memory <= 0 or not isinstance(args.options, dict):
        cli.error("cap and memory must be positive and finite, and options must be a JSON object")
    if args.mode == "child":
        child(args)
        return
    args.profiles = json.loads(args.profiles.read_text()) if args.profiles else {}
    if (not isinstance(args.profiles, dict) or set(args.profiles).intersection(ARMS)
            or any(not isinstance(profile, dict) for profile in args.profiles.values())):
        cli.error("profiles must map new native arm names to JSON objects")
    if (not 0 <= args.shard < args.shards or len(set(args.arms)) != len(args.arms)
            or any(arm not in ARMS and arm not in args.profiles for arm in args.arms) or args.repeats < 1):
        cli.error("invalid shard, arm or repeat count")
    solve(args)


if __name__ == "__main__":
    main()
