#!/usr/bin/env python3
"""Run and replay the one-sided MIP campaign on pinned Data-Miplib3 instances."""
import argparse
import gzip
import hashlib
import json
import math
import os
from fractions import Fraction
from pathlib import Path
import platform
import struct
import sys
import tempfile
from time import perf_counter

import lp_ip_craft as lp

sys.path.insert(0, str(Path(__file__).resolve().parents[2]))
from scripts.mps_to_model import parse_mps
from test2_windows import append_rows, chains, dominant_caps, reversed_chain, separate_windows, sparse_rows

HASHES = {
    "pp08a": "6c92dc85a1cf84985e68561bd8ebce1e3b821aeda326418414be4f6a19985321",
    "pp08aCUTS": "19e5579d18f6fed2f012e7eed2529e7057a603d95862c241d9464949e12140ba",
    "set1ch": "b4be692a9952bf9bf4c93e3794a4fe548bce48debbc4cbe8175fac366d4a594c",
}
TARGET = {"pp08a": 7350., "pp08aCUTS": 7350., "set1ch": 54537.75}
PROFILES = {
    "stock": {},
    "open": {"one_sided_mip": True},
    "gmi": {"one_sided_mip": True, "gmi_cuts": True},
    "gmi2": {"one_sided_mip": True, "gmi_cuts": True, "mip_cut_rounds": 2},
    "mir": {"one_sided_mip": True, "mir_cuts": True},
    "both": {"one_sided_mip": True, "gmi_cuts": True, "mir_cuts": True},
    "quota": {"one_sided_mip": True, "gmi_cuts": True, "mir_cuts": True, "root_cut_family_quota": True},
    "flow": {"one_sided_mip": True, "flow_cover_cuts": True},
    "gmi-flow": {"one_sided_mip": True, "gmi_cuts": True, "flow_cover_cuts": True},
    "cutoff": {"objective_cutoff_bounds": True, "gmi_cuts": True},
    "strong": {"one_sided_mip": True, "gmi_cuts": True, "scalable_branching": True,
               "estimated_diving": True, "dive_node_limit": 8},
    "primal": {"one_sided_mip": True, "gmi_cuts": True, "root_heuristics": True},
    "windows": {"one_sided_mip": True},
    "windows-gmi": {"one_sided_mip": True, "gmi_cuts": True},
    "windows-primal": {"one_sided_mip": True, "gmi_cuts": True, "root_heuristics": True},
    "windows-long": {"one_sided_mip": True, "gmi_cuts": True, "mip_cut_rounds": 12},
    "windows-deep": {"one_sided_mip": True, "gmi_cuts": True, "mip_cut_rounds": 16},
    "windows-reverse": {"one_sided_mip": True},
    "windows-reverse-gmi": {"one_sided_mip": True, "gmi_cuts": True},
    "windows-reverse-caps": {"one_sided_mip": True},
    "dominance": {"gmi_cuts": True},
    "balance": {"balance_chain_cuts": "bound", "balance_chain_heuristic": True},
    "interval-mir": {"one_sided_mip": True, "lot_sizing_cut_rounds": 6, "mir_cuts": True},
    "interval-mir-20": {"one_sided_mip": True, "lot_sizing_cut_rounds": 5,
                        "mir_cuts": True, "mip_cut_limit": 20},
    "interval-mir-12": {"one_sided_mip": True, "lot_sizing_cut_rounds": 7,
                        "mir_cuts": True, "mip_cut_limit": 12},
    "interval-gmi2": {"one_sided_mip": True, "lot_sizing_cut_rounds": 16,
                      "gmi_cuts": True, "mip_cut_rounds": 2},
    # The MILPBench round's retention profiles (benchmarks/milpbench/lotsizing).
    "interval-mir-20-retain": {"one_sided_mip": True, "lot_sizing_cut_rounds": 5,
                               "mir_cuts": True, "mip_cut_limit": 20,
                               "lot_sizing_cut_limit": 192, "lot_sizing_zero_dual_limit": 16,
                               "one_sided_shrink_first": True},
    "interval-mir-12-retain": {"one_sided_mip": True, "lot_sizing_cut_rounds": 7,
                               "mir_cuts": True, "mip_cut_limit": 12,
                               "lot_sizing_zero_dual_limit": 32, "one_sided_shrink_first": True},
    "interval-gmi2-retain": {"one_sided_mip": True, "lot_sizing_cut_rounds": 16,
                             "gmi_cuts": True, "mip_cut_rounds": 2,
                             "lot_sizing_zero_dual_limit": 256},
}


def model_of(data, relax=False):
    return lp.Model(
        sense=data["sense"], objective=data["objective"], objective_offset=data["objective_offset"],
        lower=[-math.inf if v is None else v for v in data["variable_lower"]],
        upper=[math.inf if v is None else v for v in data["variable_upper"]],
        row_lower=[-math.inf if v is None else v for v in data["row_lower"]],
        row_upper=[math.inf if v is None else v for v in data["row_upper"]],
        kinds=None if relax else data["kinds"], **data["matrix"],
    )


def finite(v):
    return v if v is not None and math.isfinite(v) else None


def read_case(folder, case, run_dir):
    archive = folder / f"{case}.gz"
    before = archive.read_bytes()
    compressed = hashlib.sha256(before).hexdigest()
    if case in HASHES and compressed != HASHES[case]:
        raise ValueError(f"changed public MPS archive {case}")
    content = gzip.decompress(before)
    mps = run_dir / f"{case}.mps"
    mps.write_bytes(content)
    data, names = parse_mps(content.decode("ascii"))
    model_hash = hashlib.sha256(json.dumps(data, sort_keys=True, separators=(",", ":")).encode()).hexdigest()
    return (mps, data, names, dict(archive_sha256=compressed, mps_sha256=hashlib.sha256(content).hexdigest(),
                                   model_sha256=model_hash))


def compare_input(data, names, grb):
    if names["columns"] != [v.VarName for v in grb.getVars()]:
        raise ValueError("different Gurobi column order")
    if names["rows"] != [r.ConstrName for r in grb.getConstrs()]:
        raise ValueError("different Gurobi row order")
    if data["sense"] != ("minimize" if grb.ModelSense == 1 else "maximize"):
        raise ValueError("different objective sense")
    if data["objective"] != [v.Obj for v in grb.getVars()] or data["objective_offset"] != grb.ObjCon:
        raise ValueError("different objective")
    if any((t != "continuous") != (v.VType != "C") for t, v in zip(data["kinds"], grb.getVars(), strict=True)):
        raise ValueError("different integer domains")
    bounds = [(finite(v.LB), finite(v.UB)) for v in grb.getVars()]
    if bounds != list(zip(data["variable_lower"], data["variable_upper"], strict=True)):
        raise ValueError("different column bounds")
    rows = [(r.RHS if r.Sense != "<" else None, r.RHS if r.Sense != ">" else None) for r in grb.getConstrs()]
    if rows != list(zip(data["row_lower"], data["row_upper"], strict=True)):
        raise ValueError("different row bounds")
    matrix = grb.getA().tocsr()
    matrix.sort_indices()
    if data["matrix"] != dict(indptr=matrix.indptr.tolist(), indices=matrix.indices.tolist(), values=matrix.data.tolist()):
        raise ValueError("different coefficient matrix")


def external(name, path, model, start, seconds, seed, env, end_to_end=False):
    began = perf_counter()
    if name == "gurobi":
        import gurobipy as g
        with g.read(str(path), env) as m:
            m.Params.Threads = 1
            m.Params.Seed = seed
            m.Params.TimeLimit = seconds
            m.Params.MIPGap = m.Params.MIPGapAbs = 0
            m.Params.FeasibilityTol = m.Params.IntFeasTol = 1e-7
            if start is not None:
                m.setAttr("Start", m.getVars(), start)
            ready = perf_counter()
            if end_to_end:
                m.Params.TimeLimit = max(0., seconds - (ready - began))
            m.optimize()
            return dict(
                version=".".join(map(str, g.gurobi.version())),
                status={g.GRB.OPTIMAL: "optimal", g.GRB.TIME_LIMIT: "time_limit",
                        g.GRB.INFEASIBLE: "infeasible"}.get(m.Status, f"gurobi_{m.Status}"),
                point=m.getAttr("X") if m.SolCount else None, bound=finite(m.ObjBound),
                nodes=int(m.NodeCount), solve_seconds=perf_counter() - ready, seconds=perf_counter() - began,
            )
    import highspy as h
    import numpy as np
    solver = h.Highs()
    for k, v in {"output_flag": False, "threads": 1, "parallel": "off", "time_limit": seconds,
                 "mip_rel_gap": 0., "mip_abs_gap": 0., "mip_feasibility_tolerance": 1e-7,
                 "random_seed": seed}.items():
        if solver.setOptionValue(k, v) != h.HighsStatus.kOk:
            raise ValueError(f"HiGHS option {k} was rejected")
    if solver.readModel(str(path)) != h.HighsStatus.kOk:
        raise ValueError(f"HiGHS failed to read {path.name}")
    if solver.getNumCol() != len(model["objective"]) or solver.getNumRow() != len(model["row_lower"]):
        raise ValueError("different HiGHS dimensions")
    if start is not None:
        solver.setSolution(len(start), np.arange(len(start), dtype=np.int32), np.array(start))
    ready = perf_counter()
    if end_to_end:
        solver.setOptionValue("time_limit", max(0., seconds - (ready - began)))
    solver.run()
    info = solver.getInfo()
    status = solver.getModelStatus()
    solution = solver.getSolution()
    return dict(version=solver.version(), status={
        h.HighsModelStatus.kOptimal: "optimal", h.HighsModelStatus.kTimeLimit: "time_limit",
        h.HighsModelStatus.kInfeasible: "infeasible",
    }.get(status, str(status)), point=solution.col_value if solution.value_valid else None,
        bound=finite(info.mip_dual_bound), nodes=info.mip_node_count,
        solve_seconds=perf_counter() - ready, seconds=perf_counter() - began)


def window_strengthening(data, names, deadline, rounds, bidirectional):
    products = list(chains(data, names))
    if bidirectional:
        products += [reversed_chain(chain) for chain in products]
    seen = set()
    added = 0
    pivots = 0
    for _ in range(rounds):
        remaining = deadline - perf_counter()
        if remaining <= 0:
            break
        result = lp.solve(model_of(data, relax=True), backend="native",
                          backend_options=lp.NativeOptions(time_limit_seconds=remaining, decompose=False))
        pivots += result.iterations
        if result.status != "optimal":
            break
        rows = separate_windows(products, result.candidate, seen)
        if not rows:
            break
        data = append_rows(data, rows)
        added += len(rows)
    return data, added, pivots


def native(profile, case, data, names, start, seconds, nodes, diagnostic, overrides=None):
    began = perf_counter()
    added = pivots = 0
    settings = {**PROFILES[profile], **(overrides or {})}
    if profile in {"dominance", "windows-reverse-caps"}:
        data = dominant_caps(data, names, case)
    if profile.startswith("windows"):
        rounds = {"windows-long": 10, "windows-deep": 20}.get(profile, 5)
        data, added, pivots = window_strengthening(
            data, names, began + seconds, rounds, profile.startswith("windows-reverse"),
        )
    model = model_of(data)
    ready = perf_counter()
    settings = lp.NativeOptions(
        time_limit_seconds=max(0., seconds - (ready - began)), node_limit=nodes,
        iteration_limit=None, decompose=False, mip_diagnostics=diagnostic,
        mip_trace_limit=64, **settings,
    )
    try:
        r = lp.solve(model, backend="native", start=start, backend_options=settings)
    except NotImplementedError as error:
        return dict(status="unsupported", message=str(error), point=None, bound=None,
                    seconds=perf_counter() - began, solve_seconds=perf_counter() - ready)
    ended = perf_counter()
    details = dict(r.backend.effective_options)
    tree = json.loads(details.get("diagnostics.mip_search", "{}"))
    stages = json.loads(details.get("diagnostics.root_stages", "[]"))
    return dict(status=r.status, point=r.candidate, bound=r.best_bound, nodes=r.nodes,
        error=details.get("diagnostics.failure_site"), iterations=r.iterations + pivots,
        seconds=ended - began, solve_seconds=ended - ready, window_cuts=added, window_pivots=pivots,
        native_setup_seconds=r.backend.conversion_seconds,
        native_kernel_seconds=r.backend.solve_seconds, native_check_seconds=r.backend.check_seconds,
        root=tree.get("root"), terminal_frontier=tree.get("terminal_frontier"),
        incumbent_events=tree.get("incumbent_progress", []),
        clock=tree.get("clock", []), root_stages=stages,
        first_candidate=tree.get("first_accepted_candidate"),
        detail={k.removeprefix("diagnostics."): v for k, v in details.items()
                if k.startswith("diagnostics.one_sided_") or k in (
                    "diagnostics.lot_sizing_cuts", "diagnostics.lot_sizing_pivots",
                    "diagnostics.root_basis_reuses", "diagnostics.root_cuts_pruned",
                    "diagnostics.rational_witness_attempts", "diagnostics.rational_witness_work",
                    "diagnostics.rational_witness_successes", "diagnostics.rational_witness_outcome",
                    "diagnostics.block_symmetry_rows",
                    "diagnostics.gmi_cuts", "diagnostics.mir_cuts", "diagnostics.flow_cover_cuts",
                    "diagnostics.objective_cutoff_sides", "diagnostics.objective_cutoff_start_pivots",
                    "diagnostics.leaf_open", "diagnostics.certified_incumbents", "diagnostics.mir_vubs",
                    "diagnostics.cut_exact_work", "diagnostics.pruned_nodes", "diagnostics.root_rens_found",
                    "diagnostics.root_separation_nodes", "diagnostics.root_separation_pivots",
                )})


def to_float(bits):
    return struct.unpack(">d", bytes.fromhex(bits))[0]


def replay_certificate(data, event, rows):
    box = event["box"]
    lower = list(map(to_float, box["lower"]))
    upper = list(map(to_float, box["upper"]))
    prices = list(map(to_float, event["row_duals"]))
    farkas = event["source"] == "farkas"
    sign = 1 if farkas or data["sense"] == "minimize" else -1
    objective = [0.] * len(lower) if farkas else data["objective"]
    residual = [sign * Fraction(c) for c in objective]
    total = Fraction() if farkas else sign * Fraction(data["objective_offset"])
    for i, price in enumerate(prices):
        y = sign * Fraction(price)
        if y == 0:
            continue
        selected = data["row_lower" if y > 0 else "row_upper"][i]
        assert selected is not None, event
        total += y * Fraction(selected)
        for j, c in rows[i].items():
            residual[j] -= y * Fraction(c)
    for j, r in enumerate(residual):
        if r:
            b = lower[j] if r > 0 else upper[j]
            assert math.isfinite(b), event
            total += r * Fraction(b)
    returned = Fraction(to_float(event["bound"]))
    assert returned <= total and (not farkas or returned > 0), (returned, total)
    return float(returned), len(lower)


def replay(case, data, names, path):
    rows = list(sparse_rows(data))
    outcomes = []
    for limit in [1, 2, 3, 32, 256]:
        trace = path / f"{case}-{limit}.jsonl"
        os.environ["LPIP_DECISION_FILE"] = str(trace)
        try:
            result = native("open", case, data, names, None, 5., limit, True, {
                "presolve": False, "dive_node_limit": 1, "incumbent_heuristic": False,
            })
        finally:
            os.environ.pop("LPIP_DECISION_FILE", None)
        if not trace.exists():
            raise ValueError("replay requires a binding built with decision-capture")
        events = [json.loads(line) for line in trace.read_text().splitlines()]
        proofs = [e for e in events if e["kind"] == "one_sided_bound"]
        for event in proofs:
            assert event["rows"] == len(rows)
            replay_certificate(data, event, rows)
        root = [to_float(e["bound"]) for e in proofs if e["depth"] == 0]
        children = [e for e in proofs if e["depth"] == 1]
        if root and result["bound"] is not None:
            assert result["bound"] >= max(root) - 1e-9
        outcomes.append(dict(case=case, nodes=limit, bound=result["bound"], root=max(root, default=None),
                             checked=len(proofs), children=[(e["node"], e["source"],
                                 to_float(e["bound"])) for e in children], status=result["status"]))
    return outcomes


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--data", type=Path, required=True)
    parser.add_argument("--cases", nargs="+", default=list(HASHES))
    parser.add_argument("--arms", nargs="+", choices=sorted(set(PROFILES) | {"gurobi", "highs"}), default=["open"])
    parser.add_argument("--starts", nargs="+", choices=["cold", "common", "optimal"], default=["cold"])
    parser.add_argument("--seconds", nargs="+", type=float, default=[3.])
    parser.add_argument("--repeats", type=int, default=1)
    parser.add_argument("--nodes", type=int)
    parser.add_argument("--diagnostic", action="store_true")
    parser.add_argument("--end-to-end", action="store_true",
                        help="Charge rereading and conversion of the same uncompressed MPS to every arm.")
    parser.add_argument("--replay", action="store_true")
    args = parser.parse_args()
    using_gurobi = "gurobi" in args.arms or set(args.starts) != {"cold"}
    env = None
    if using_gurobi:
        import gurobipy as g
        env = g.Env(empty=True)
        env.setParam("OutputFlag", 0)
        env.start()
    with tempfile.TemporaryDirectory(prefix="lpip-test2-") as tmp:
        for case in args.cases:
            path, data, names, hashes = read_case(args.data, case, Path(tmp))
            original = model_of(data)
            if args.replay:
                for row in replay(case, data, names, Path(tmp)):
                    print(json.dumps(row), flush=True)
                continue
            starts = {"cold": None}
            if env is not None:
                with g.read(str(path), env) as check:
                    compare_input(data, names, check)
                    check.Params.Threads = 1
                    for mode in args.starts:
                        if mode == "cold":
                            continue
                        check.reset()
                        if mode == "common":
                            for variable in check.getVars():
                                if variable.VType != "C":
                                    variable.LB = variable.UB
                            check.update()
                        elif "common" in starts:
                            for j, variable in enumerate(check.getVars()):
                                variable.LB = original.lower[j]
                            check.update()
                        check.optimize()
                        if check.Status != g.GRB.OPTIMAL:
                            raise ValueError(f"unable to derive {mode} start for {case}")
                        starts[mode] = check.getAttr("X")
                        assert lp.evaluate(original, starts[mode]).feasible_candidate
            for seconds in args.seconds:
                for mode in args.starts:
                    for rep in range(args.repeats):
                        shift = rep % len(args.arms)
                        arms = args.arms[shift:] + args.arms[:shift]
                        for arm in arms:
                            if arm in {"dominance", "windows-reverse-caps"} and case not in {"pp08a", "set1ch"}:
                                continue
                            if arm in PROFILES:
                                parsed, labels, read_seconds = data, names, 0.
                                if args.end_to_end:
                                    read_start = perf_counter()
                                    parsed, labels = parse_mps(path.read_text(encoding="ascii"))
                                    read_seconds = perf_counter() - read_start
                                row = native(arm, case, parsed, labels, starts[mode],
                                             max(0., seconds - read_seconds), args.nodes, args.diagnostic)
                                row["seconds"] += read_seconds
                                row["read_seconds"] = read_seconds
                            else:
                                row = external(arm, path, data, starts[mode], seconds, rep, env,
                                               end_to_end=args.end_to_end)
                            point = row.pop("point")
                            ev = lp.evaluate(original, point) if point is not None else None
                            row["checked"] = ev.feasible_candidate if ev else None
                            row["objective"] = ev.objective if ev and ev.feasible_candidate else None
                            if (target := TARGET.get(case)) is not None and row["bound"] is not None:
                                assert row["bound"] <= target + 1e-5, (case, arm, row)
                            print(json.dumps(dict(case=case, arm=arm, start=mode, rep=rep, limit=seconds,
                                                  python=platform.python_version(), **hashes, **row),
                                             allow_nan=False), flush=True)
    if env is not None:
        env.close()


if __name__ == "__main__":
    main()
