"""Optional, single-threaded references using the same CSR arrays."""
from math import inf, isfinite
from time import perf_counter


def bound(value):
    return float(value) if value is not None and isfinite(value) and abs(value) < 1e30 else None


def native(matrix, start, budget, settings, log, deadline=None):
    import lp_ip_craft as lp

    arrays = dict(matrix)
    for key in ("lower", "upper", "row_lower", "row_upper"):
        default = -inf if key.endswith("lower") else inf
        arrays[key] = [default if v is None else v for v in arrays[key]]
    model = lp.Model(**arrays)
    before = perf_counter()
    if deadline is not None:
        budget = max(0., deadline - before)
    answer = lp.solve(model, backend="native", options=lp.Options(threads=1), start=start,
                      backend_options=lp.NativeOptions(
                          time_limit_seconds=budget, node_limit=None, iteration_limit=None,
                          component_threads=1, mip_diagnostics=log is not None, **settings))
    return dict(
        seconds=perf_counter() - before, status=answer.status, bound=bound(answer.best_bound),
        objective=answer.evaluation.objective if answer.evaluation else None,
        point=answer.candidate, nodes=answer.nodes, pivots=answer.iterations,
        metadata=dict(answer.backend.effective_options) if log is not None else None,
        version=lp.__version__,
    )


def highs(matrix, start, budget, settings, log, deadline=None):
    import highspy as h
    import numpy as np

    solver = h.Highs()
    options = dict(output_flag=log is not None, log_to_console=False, threads=1, time_limit=budget,
                   random_seed=0, mip_rel_gap=0., mip_abs_gap=0., mip_feasibility_tolerance=1e-7,
                   primal_feasibility_tolerance=1e-7, dual_feasibility_tolerance=1e-7)
    if log is not None:
        options["log_file"] = str(log)
    options.update(settings)
    for key, value in options.items():
        if solver.setOptionValue(key, value) != h.HighsStatus.kOk:
            raise ValueError(f"invalid HiGHS option {key}")
    problem = h.HighsLp()
    problem.num_col_ = len(matrix["objective"])
    problem.num_row_ = len(matrix["row_upper"])
    problem.col_cost_ = matrix["objective"]
    problem.offset_ = matrix["objective_offset"]
    for target, key, missing in (("col_lower_", "lower", -inf), ("col_upper_", "upper", inf),
                                 ("row_lower_", "row_lower", -inf), ("row_upper_", "row_upper", inf)):
        setattr(problem, target, [missing if x is None else x for x in matrix[key]])
    mip = "binary" in matrix["kinds"]
    if mip:
        problem.integrality_ = [h.HighsVarType.kInteger] * problem.num_col_
    problem.a_matrix_.format_ = h.MatrixFormat.kRowwise
    problem.a_matrix_.start_ = matrix["indptr"]
    problem.a_matrix_.index_ = matrix["indices"]
    problem.a_matrix_.value_ = matrix["values"]
    if solver.passModel(problem) != h.HighsStatus.kOk:
        raise RuntimeError("HiGHS rejected the model")
    if start is not None:
        if solver.setSolution(len(start), np.arange(len(start), dtype=np.int32), np.asarray(start)) == h.HighsStatus.kError:
            raise RuntimeError("HiGHS rejected the start")
    if deadline is not None:
        solver.setOptionValue("time_limit", max(0., deadline - perf_counter()))
    before = perf_counter()
    run = solver.run()
    elapsed = perf_counter() - before
    info, sol = solver.getInfo(), solver.getSolution()
    point = sol.col_value if sol.value_valid and info.primal_solution_status == h.SolutionStatus.kSolutionStatusFeasible else None
    status = solver.modelStatusToString(solver.getModelStatus()).lower().replace(" ", "_")
    return dict(seconds=elapsed, status="error" if run == h.HighsStatus.kError else status.removesuffix("_reached"),
                objective=info.objective_function_value if point is not None else None, point=point,
                bound=bound(info.mip_dual_bound) if mip else None, nodes=info.mip_node_count,
                pivots=info.simplex_iteration_count, version=solver.version())


def gurobi(matrix, start, budget, settings, log, deadline=None):
    import gurobipy as gp
    import numpy as np
    from scipy.sparse import csr_matrix

    shape = len(matrix["row_upper"]), len(matrix["objective"])
    csr = csr_matrix((matrix["values"], matrix["indices"], matrix["indptr"]), shape=shape)
    mip = "binary" in matrix["kinds"]
    with gp.Env(empty=True) as env:
        env.setParam("OutputFlag", int(log is not None))
        env.setParam("LogToConsole", 0)
        if log:
            env.setParam("LogFile", str(log))
        try:
            env.start()
            with gp.Model(env=env) as solver:
                options = dict(Threads=1, Seed=0, TimeLimit=budget, FeasibilityTol=1e-7,
                               IntFeasTol=1e-7, OptimalityTol=1e-7, MIPGap=0., MIPGapAbs=0.)
                for key, value in (options | settings).items():
                    solver.setParam(key, value)
                x = solver.addMVar(shape[1], lb=0., ub=1., obj=matrix["objective"], vtype="B" if mip else "C")
                solver.ObjCon = matrix["objective_offset"]
                lows, ups = matrix["row_lower"], matrix["row_upper"]
                eq = np.asarray([i for i, (a, b) in enumerate(zip(lows, ups)) if a is not None and a == b], dtype=int)
                le = np.asarray([i for i, (a, b) in enumerate(zip(lows, ups)) if b is not None and a != b], dtype=int)
                if len(eq):
                    solver.addMConstr(csr[eq], x, "=", np.array(ups, dtype=float)[eq])
                if len(le):
                    solver.addMConstr(csr[le], x, "<", np.array(ups, dtype=float)[le])
                if start is not None:
                    x.Start = start
                solver.update()
                if deadline is not None:
                    solver.Params.TimeLimit = max(0., deadline - perf_counter())
                before = perf_counter()
                solver.optimize()
                elapsed = perf_counter() - before
                codes = {gp.GRB.OPTIMAL: "optimal", gp.GRB.INFEASIBLE: "infeasible",
                         gp.GRB.TIME_LIMIT: "time_limit", gp.GRB.NODE_LIMIT: "node_limit",
                         gp.GRB.ITERATION_LIMIT: "iteration_limit", gp.GRB.NUMERIC: "numerical_failure"}
                point = x.X.tolist() if solver.SolCount else None
                return dict(seconds=elapsed, status=codes.get(solver.Status, str(solver.Status)),
                            objective=solver.ObjVal if point is not None else None, point=point,
                            bound=bound(solver.ObjBound) if mip else None, nodes=int(solver.NodeCount),
                            pivots=int(solver.IterCount), work=solver.Work, version=".".join(map(str, gp.gurobi.version())))
        except gp.GurobiError as exc:
            if exc.errno not in (10009, 10010):
                raise
            return dict(seconds=0., status={10009: "license_unavailable", 10010: "license_limit"}[exc.errno],
                        objective=None, bound=None, point=None, errno=exc.errno)
