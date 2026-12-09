#!/usr/bin/env python3
"""Measure a pinned HiGHS MIP baseline, CSR wrapper overhead and presolve swap.

Use the original qualification's stage6-panel.json, combined-holdout.json,
transfer-holdout.json and policy.json. Inputs are checked before solving.
Raw JSONL retains each arm, timing phase, original evaluation and bound.
"""
import argparse
from concurrent.futures import ThreadPoolExecutor
import gzip
import json
import math
import os
from pathlib import Path
import subprocess
import sys
import time

from stage2 import ROOT, digest, native_model

sys.path.insert(0, str(ROOT / "benchmarks/generic"))
sys.path.insert(0, str(ROOT / "scripts"))
from cold_lp import CPP_PIN, highs_model
from mps_to_model import parse_mps

ARMS = ("highs", "wrapped", "native", "swap")


def check_status(hp, status, operation):
    if status == hp.HighsStatus.kError:
        raise ValueError(f"{operation}: {status}")


def open_project(args, name):
    plan = json.loads(args.qualification.read_bytes())
    cases = plan["cases"]
    if name in cases:
        info = cases[name]
        path = args.miplib2017 / f"{name}.mps.gz"
        original, compressed = info["mps_sha256"], info["source_sha256"]
        return plan, info, path, original, compressed, "miplib2017", info["published_optimum"]
    held = {case["name"]: case for case in json.loads(args.holdouts.read_bytes())["cases"]}
    transfer = ({case["name"]: case for case in json.loads(args.transfer.read_bytes())["cases"]}
                if args.transfer else {})
    info = (held | transfer)[name]
    if info.get("unseen"):
        suite = "transfer" if name in transfer else "binary"
        path = args.additional / f"{name}.mps"
    else:
        suite, path = "miplib3", args.miplib3 / f"{name}.mps"
    return plan, info, path, info["input_sha256"], None, suite, info["objective"]


def read_checked(path, plain, compressed):
    data = path.read_bytes()
    if compressed:
        if digest(data) != compressed:
            raise ValueError(f"compressed digest differs: {path}")
        data = gzip.decompress(data)
    if digest(data) != plain:
        raise ValueError(f"input digest differs: {path}")
    return data


def setup_highs(hp):
    h = hp.Highs()
    commit = h.githash()
    if h.version() != "1.16.1" or len(commit) < 7 or not CPP_PIN.startswith(commit):
        raise ValueError(f"expected HiGHS 1.16.1 at {CPP_PIN}, got {h.version()} {commit}")
    for key, value in {
        "threads": 1, "parallel": "off", "random_seed": 0, "output_flag": False,
        "mip_rel_gap": 0., "mip_abs_gap": 0.,
    }.items():
        check_status(hp, h.setOptionValue(key, value), key)
    return h


def reduced_model(lp, hp, model):
    import scipy.sparse as sparse

    matrix = model.a_matrix_
    m, n = model.num_row_, model.num_col_
    arrays = matrix.value_, matrix.index_, matrix.start_
    if m == 0 or len(matrix.value_) == 0:
        csr = sparse.csr_matrix((m, n))
    elif matrix.format_ == hp.MatrixFormat.kColwise:
        csr = sparse.csc_matrix(arrays, shape=(m, n)).tocsr()
    else:
        csr = sparse.csr_matrix(arrays, shape=(m, n))
    csr.sort_indices()
    kinds = []
    for kind in model.integrality_:
        if kind == hp.HighsVarType.kContinuous:
            kinds.append("continuous")
        elif kind in (hp.HighsVarType.kInteger, hp.HighsVarType.kImplicitInteger):
            # HiGHS's reduced MIP lists both in integral_cols. The native
            # model uses a single integer kind for both reduced domains.
            kinds.append("integer")
        else:
            raise ValueError(f"unsupported reduced-model integrality: {kind}")
    return lp.Model(
        objective=model.col_cost_, objective_offset=model.offset_,
        sense="minimize" if model.sense_ == hp.ObjSense.kMinimize else "maximize",
        kinds=kinds or ["continuous"] * n, lower=model.col_lower_, upper=model.col_upper_,
        row_lower=model.row_lower_, row_upper=model.row_upper_,
        indptr=csr.indptr, indices=csr.indices, values=csr.data,
    )


def native_run(lp, model, options, seconds):
    return lp.solve(model, backend="native", options=lp.Options(threads=1),
                    backend_options=lp.NativeOptions(**(
                        options | {"time_limit_seconds": max(0., seconds)}
                    )))


def swap(lp, hp, h, settings, began, cap):
    presolve_start = time.perf_counter()
    check_status(hp, h.setOptionValue("time_limit", max(0., cap - (presolve_start - began))),
                 "presolve deadline")
    check_status(hp, h.presolve(), "presolve")
    pre = h.getModelPresolveStatus()
    reduced = h.getPresolvedLp()
    row = {"presolve_status": str(pre), "reduced_rows": reduced.num_row_, "reduced_columns": reduced.num_col_,
           "presolve_seconds": time.perf_counter() - presolve_start}
    if pre == hp.HighsPresolveStatus.kInfeasible:
        return row | {"status": "infeasible"}, None
    if pre == hp.HighsPresolveStatus.kUnboundedOrInfeasible:
        return row | {"status": "infeasible_or_unbounded"}, None
    if pre == hp.HighsPresolveStatus.kTimeout:
        return row | {"status": "time_limit"}, None
    if pre == hp.HighsPresolveStatus.kReducedToEmpty:
        result = {"status": "optimal", "reduced_objective": reduced.offset_, "nodes": 0, "pivots": 0}
        point = []
    elif pre in (hp.HighsPresolveStatus.kReduced, hp.HighsPresolveStatus.kNotReduced):
        model = reduced_model(lp, hp, reduced)
        solved = native_run(lp, model, settings, cap - (time.perf_counter() - began))
        result = {"status": solved.status, "reduced_objective": (
            None if solved.evaluation is None else solved.evaluation.objective
        ), "bound": solved.best_bound, "nodes": solved.nodes, "pivots": solved.iterations}
        point = solved.candidate
    else:
        raise ValueError(f"unexpected presolve state: {pre}")
    if point is None:
        return row | result, None
    solution = hp.HighsSolution()
    solution.value_valid = True
    solution.col_value = point
    post_start = time.perf_counter()
    check_status(hp, h.postsolve(solution), "postsolve")
    lifted = h.getSolution()
    if not lifted.value_valid:
        raise ValueError("postsolve failed to produce an original-space point")
    if pre == hp.HighsPresolveStatus.kReducedToEmpty:
        # The empty model's entire objective is its constant; the landed
        # point must agree with it before this is counted as a proof.
        result["bound"] = reduced.offset_
    return row | result | {"postsolve_seconds": time.perf_counter() - post_start}, lifted.col_value


def solve_case(args, name, arm):
    import highspy as hp
    import lp_ip_craft as lp

    plan, info, path, plain, compressed, suite, optimum = open_project(args, name)
    source = read_checked(path, plain, compressed)
    tolerance = info.get("objective_tolerance", max(1e-5, abs(optimum) * 1e-8))
    cap = args.cap
    began = time.perf_counter()
    point = None
    model = None
    if arm == "highs":
        h = setup_highs(hp)
        check_status(hp, h.readModel(str(path)), "read original MPS")
        column_names = h.getLp().col_names_
    else:
        data, _ = parse_mps(source.decode("ascii"))
        model = native_model(data)
        if arm != "native":
            h = setup_highs(hp)
            check_status(hp, h.passModel(highs_model(hp, data, mixed=True)), "admit original CSR")
            if h.getNumNz() != sum(value != 0. for value in data["matrix"]["values"]):
                raise ValueError("HiGHS removed a nonzero coefficient from the original CSR")
    conversion = time.perf_counter() - began
    if arm in ("native", "swap"):
        settings = plan["native_options"] | {"boolean_feasibility": True, "early_mip_feasibility": False}
        if suite != "miplib3":
            settings["stage6_primal_portfolio"] = True
        if args.policy:
            profile = json.loads(args.policy.read_bytes())["models"].get(name, {})
            settings.update(profile.get("options", {}))
    if arm == "native":
        solved = native_run(lp, model, settings, cap - conversion)
        row = {"status": solved.status, "bound": solved.best_bound, "nodes": solved.nodes,
               "pivots": solved.iterations, "solve_seconds": solved.backend.solve_seconds}
        point = solved.candidate
    elif arm == "swap":
        row, point = swap(lp, hp, h, settings, began, cap)
    else:
        check_status(hp, h.setOptionValue("time_limit", max(0., cap - conversion)), "time limit")
        solve_start = time.perf_counter()
        check_status(hp, h.run(), "solve original MIP")
        info, solution = h.getInfo(), h.getSolution()
        row = {"status": h.modelStatusToString(h.getModelStatus()).lower().replace(" ", "_"),
               "bound": info.mip_dual_bound if math.isfinite(info.mip_dual_bound) else None,
               "nodes": info.mip_node_count, "pivots": info.simplex_iteration_count,
               "solve_seconds": time.perf_counter() - solve_start}
        if solution.value_valid and info.primal_solution_status == hp.SolutionStatus.kSolutionStatusFeasible:
            point = solution.col_value
    solver_wall = time.perf_counter() - began
    check_start = time.perf_counter()
    if arm == "highs" and point is not None:
        data, names = parse_mps(source.decode("ascii"))
        model = native_model(data)
        if column_names != names["columns"]:
            by_name = dict(zip(column_names, point, strict=True))
            if len(by_name) != len(names["columns"]) or set(by_name) != set(names["columns"]):
                raise ValueError("original model and HiGHS disagree on MPS column names")
            point = [by_name[col] for col in names["columns"]]
    audit = lp.evaluate(model, point) if point is not None else None
    check_seconds = time.perf_counter() - check_start
    value = audit.objective if audit and audit.feasible_candidate else None
    bound = row.get("bound")
    if bound is not None and not math.isfinite(bound):
        bound = None
    reduced_value = row.get("reduced_objective")
    matches_reduced = reduced_value is None or value is not None and abs(value - reduced_value) <= tolerance
    wall = solver_wall + (check_seconds if arm != "highs" else 0.)
    proof = (row["status"] == "optimal" and wall <= cap and matches_reduced
             and value is not None and abs(value - optimum) <= tolerance
             and bound is not None and abs(bound - optimum) <= tolerance)
    return row | {
        "model": name, "arm": arm, "suite": suite, "cap": cap, "wall": wall,
        "conversion_seconds": conversion, "check_seconds": check_seconds,
        "original_objective": value, "original_feasible": None if audit is None else audit.feasible_candidate,
        "original_primal_violation": None if audit is None else audit.primal_violation,
        "bound": bound, "target": optimum, "tolerance": tolerance, "proof": proof,
        "highs_version": hp.Highs().version(), "highs_commit": hp.Highs().githash(),
        "mps_sha256": plain, "cpu": list(os.sched_getaffinity(0)),
    }


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    for key in ("qualification", "holdouts", "miplib2017", "miplib3", "additional"):
        parser.add_argument(f"--{key}", type=Path, required=True)
    parser.add_argument("--transfer", type=Path)
    parser.add_argument("--policy", type=Path)
    parser.add_argument("--cap", type=float, default=60.)
    parser.add_argument("--cpus", type=int, nargs="+", default=[min(os.sched_getaffinity(0))])
    parser.add_argument("--models", nargs="+")
    parser.add_argument("--arms", nargs="+", choices=ARMS, default=ARMS)
    parser.add_argument("--repeats", type=int, default=1)
    parser.add_argument("--child", nargs=2)
    args = parser.parse_args()
    if not math.isfinite(args.cap) or args.cap <= 0 or args.repeats < 1:
        parser.error("cap must be finite and positive, and repeats must be at least one")
    if args.child:
        print(json.dumps(solve_case(args, *args.child), allow_nan=False))
        return
    plan = json.loads(args.qualification.read_bytes())
    cases = json.loads(args.holdouts.read_bytes())["cases"]
    if args.transfer:
        cases += json.loads(args.transfer.read_bytes())["cases"]
    names = args.models or plan["official_cold_models"] + [case["name"] for case in cases]
    if len(set(names)) != len(names) or len(set(args.cpus)) != len(args.cpus):
        parser.error("models and CPU IDs must be unique")

    def lane(item):
        lane_index, cpu = item
        for i in range(lane_index, len(names), len(args.cpus)):
            for repeat in range(1, args.repeats + 1):
                offset = (i + repeat - 1) % len(args.arms)
                for arm in args.arms[offset:] + args.arms[:offset]:
                    case = [names[i], arm]
                    cmd = ["taskset", "-c", str(cpu), sys.executable, __file__,
                           *sys.argv[1:], "--child", *case]
                    try:
                        run = subprocess.run(cmd, capture_output=True, text=True, timeout=args.cap + 30)
                        row = json.loads(run.stdout) if run.returncode == 0 else {
                            "status": "runner_error", "error": run.stderr[-2000:],
                        }
                    except subprocess.TimeoutExpired:
                        row = {"status": "watchdog_limit"}
                    print(json.dumps({"model": names[i], "arm": arm, "repeat": repeat, "cpu": [cpu],
                                      **row}, allow_nan=False), flush=True)

    with ThreadPoolExecutor(max_workers=len(args.cpus)) as pool:
        list(pool.map(lane, enumerate(args.cpus)))


if __name__ == "__main__":
    main()
