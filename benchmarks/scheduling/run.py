"""Solve the PSPLIB cases with LP-IP-craft, Gurobi or HiGHS and audit them.

The protocol is the comparison's: one thread, a 15 s limit, zero requested
gaps, tolerances of 1e-7, cold starts unless `--warm`. A run counts as a proof
only if the solver reports optimal, the decoded schedule passes the
independent precedence and resource check, and its makespan equals the
published optimum (or lies in the published bounds).

    python run.py --arm native --runs 3 > native.jsonl
    python run.py --arm gurobi --cases j306_3,j3038_3
    python run.py --arm native --options '{"group_conflict_cuts": true}'
"""
import argparse
import json
from pathlib import Path
import sys
import time

import numpy as np

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))
import psplib  # noqa: E402

TOL = 1e-7


def native(m, args, warm):
    from lp_ip_craft import Model, NativeOptions, Options, solve
    model = Model(objective=m["objective"], lower=m["lower"], upper=m["upper"],
                  row_lower=m["row_lower"], row_upper=m["row_upper"], indptr=m["indptr"],
                  indices=m["indices"], values=m["values"], kinds=["binary"] * len(m["columns"]))
    settings = dict(time_limit_seconds=args.limit, mip_relative_gap=0.0, mip_absolute_gap=0.0,
                    component_threads=1)
    settings.update(json.loads(args.options))
    started = time.perf_counter()
    r = solve(model, backend="native", start=m["start"] if warm else None,
              options=Options(threads=1), backend_options=NativeOptions(**settings))
    seconds = time.perf_counter() - started
    eo = r.backend.effective_options
    keep = {k[len("diagnostics."):]: v for k, v in eo.items() if k.startswith("diagnostics.") and
            any(s in k for s in ("failure", "group_conflict", "nodes", "pruned", "ordered_group"))}
    return dict(status=r.status, seconds=seconds, x=r.candidate,
                objective=r.evaluation.objective if r.evaluation else None,
                bound=r.best_bound, nodes=r.nodes, message=r.message, diagnostics=keep)


def gurobi(m, args, warm):
    import gurobipy as gp
    from scipy.sparse import csr_matrix
    n = len(m["columns"])
    a = csr_matrix((m["values"], m["indices"], m["indptr"]), shape=(len(m["row_lower"]), n))
    lo, hi = np.array(m["row_lower"]), np.array(m["row_upper"])
    with gp.Env(empty=True) as env:
        env.setParam("OutputFlag", 0)
        env.start()
        with gp.Model(env=env) as g:
            p = g.Params
            p.Threads, p.Seed, p.TimeLimit = 1, 0, args.limit
            p.MIPGap = p.MIPGapAbs = 0
            p.FeasibilityTol = p.IntFeasTol = p.OptimalityTol = TOL
            x = g.addMVar(n, lb=0, ub=1, obj=m["objective"], vtype="B")
            eq = lo == hi
            g.addMConstr(a[eq], x, "=", lo[eq])
            up = ~eq & np.isfinite(hi)
            g.addMConstr(a[up], x, "<", hi[up])
            down = ~eq & np.isfinite(lo)
            g.addMConstr(a[down], x, ">", lo[down])
            if warm:
                x.Start = np.array(m["start"])
            started = time.perf_counter()
            g.optimize()
            seconds = time.perf_counter() - started
            status = {2: "optimal", 9: "time_limit"}.get(g.Status, f"gurobi_{g.Status}")
            has = g.SolCount > 0
            return dict(status=status, seconds=seconds, x=list(x.X) if has else None,
                        objective=g.ObjVal if has else None, bound=g.ObjBound,
                        nodes=int(g.NodeCount), message="")


def highs(m, args, warm):
    import os
    import highspy
    # HiGHS prints its banner to file descriptor 1 on construction, which
    # would break the JSON lines on stdout.
    sys.stdout.flush()
    saved, null = os.dup(1), os.open(os.devnull, os.O_WRONLY)
    os.dup2(null, 1)
    try:
        h = highspy.Highs()
        h.setOptionValue("output_flag", False)
    finally:
        os.dup2(saved, 1)
        os.close(saved)
        os.close(null)
    h.setOptionValue("threads", 1)
    h.setOptionValue("time_limit", float(args.limit))
    h.setOptionValue("mip_rel_gap", 0.0)
    h.setOptionValue("mip_abs_gap", 0.0)
    h.setOptionValue("mip_feasibility_tolerance", TOL)
    h.setOptionValue("primal_feasibility_tolerance", TOL)
    h.setOptionValue("dual_feasibility_tolerance", TOL)
    lp = highspy.HighsLp()
    n, rows = len(m["columns"]), len(m["row_lower"])
    lp.num_col_, lp.num_row_ = n, rows
    lp.col_cost_ = np.array(m["objective"])
    lp.col_lower_, lp.col_upper_ = np.zeros(n), np.ones(n)
    lp.row_lower_ = np.array(m["row_lower"])
    lp.row_upper_ = np.array(m["row_upper"])
    lp.a_matrix_.format_ = highspy.MatrixFormat.kRowwise
    lp.a_matrix_.start_ = np.array(m["indptr"])
    lp.a_matrix_.index_ = np.array(m["indices"])
    lp.a_matrix_.value_ = np.array(m["values"])
    lp.integrality_ = [highspy.HighsVarType.kInteger] * n
    h.passModel(lp)
    if warm:
        sol = highspy.HighsSolution()
        sol.col_value = list(m["start"])
        h.setSolution(sol)
    started = time.perf_counter()
    h.run()
    seconds = time.perf_counter() - started
    status = h.modelStatusToString(h.getModelStatus()).lower().replace(" ", "_")
    info = h.getInfo()
    x = list(h.getSolution().col_value) if info.primal_solution_status == 2 else None
    return dict(status="optimal" if status == "optimal" else status, seconds=seconds, x=x,
                objective=info.objective_function_value if x else None,
                bound=info.mip_dual_bound, nodes=int(info.mip_node_count), message="")


def audit(m, r, reference):
    if r["x"] is None:
        r["schedule"] = None
        r["proof"] = False
        return r
    starts, problem = psplib.decode(m, r["x"])
    r["schedule_error"] = problem
    makespan = None if starts is None else starts[-1]
    r["makespan"] = makespan
    lo, hi = reference if isinstance(reference, tuple) else (reference, reference)
    bound_ok = r["bound"] is not None and abs(r["bound"] - makespan) <= max(1e-5, 1e-9 * abs(makespan)) \
        if makespan is not None else False
    r["proof"] = bool(r["status"] == "optimal" and problem is None and makespan is not None
                      and lo <= makespan <= hi and bound_ok and r["seconds"] <= r["limit"] + 1)
    del r["x"]
    return r


def main():
    parser = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
    parser.add_argument("--arm", choices=["native", "gurobi", "highs"], default="native")
    parser.add_argument("--cases", default=",".join(psplib.ELIGIBLE))
    parser.add_argument("--runs", type=int, default=3)
    parser.add_argument("--limit", type=float, default=15.0)
    parser.add_argument("--warm", action="store_true", help="start from the horizon schedule")
    parser.add_argument("--options", default="{}", help="native options as JSON")
    args = parser.parse_args()
    solve = {"native": native, "gurobi": gurobi, "highs": highs}[args.arm]
    for name in args.cases.split(","):
        m = psplib.build(name)
        for run in range(args.runs):
            r = solve(m, args, args.warm)
            r.update(case=name, run=run, arm=args.arm, limit=args.limit, warm=args.warm,
                     options=json.loads(args.options) if args.arm == "native" else None)
            r = audit(m, r, psplib.CASES[name][2])
            print(json.dumps(r), flush=True)


if __name__ == "__main__":
    main()
