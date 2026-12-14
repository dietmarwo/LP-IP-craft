"""Independent original-coordinate arithmetic and cold HiGHS control."""

from dataclasses import dataclass
from math import isclose, isfinite
from time import perf_counter

import numpy as np

TOLERANCE = 1e-7


class Matrix:
    def __init__(self, rows, columns):
        self.columns = columns
        self.rows = np.fromiter((i for col in columns for i, _ in col), dtype=np.int32)
        self.values = np.fromiter((v for col in columns for _, v in col), dtype=np.float64)
        sizes = np.asarray([len(col) for col in columns], dtype=np.int32)
        self.col_indices = np.repeat(np.arange(len(columns), dtype=np.int32), sizes)
        self.col_starts = np.concatenate(([0], np.cumsum(sizes, dtype=np.int32))).astype(np.int32)
        self.row_order = np.argsort(self.rows, kind="stable")
        row_sizes = np.bincount(self.rows, minlength=rows)
        self.row_starts = np.concatenate(([0], np.cumsum(row_sizes, dtype=np.int32))).astype(np.int32)


class Prepared:
    def __init__(self, snapshot, prior_matrix=None):
        self.snapshot = snapshot
        if prior_matrix is None or prior_matrix.columns is not snapshot.matrix:
            prior_matrix = Matrix(len(snapshot.rows), snapshot.matrix)
        self.matrix = prior_matrix
        self.costs = np.asarray(snapshot.costs, dtype=np.float64)
        self.col_lo, self.col_hi = np.asarray(snapshot.bounds, dtype=np.float64).reshape(-1, 2).T
        self.row_lo, self.row_hi = np.asarray(snapshot.rows, dtype=np.float64).reshape(-1, 2).T

    def native(self, lp):
        matrix = self.matrix
        return lp.Model(
            objective=self.costs, objective_offset=self.snapshot.offset, sense=self.snapshot.sense,
            lower=self.col_lo, upper=self.col_hi, row_lower=self.row_lo, row_upper=self.row_hi,
            indptr=matrix.row_starts, indices=matrix.col_indices[matrix.row_order],
            values=matrix.values[matrix.row_order],
        )

    def highs(self, highspy):
        problem = highspy.HighsLp()
        problem.num_col_ = len(self.costs)
        problem.num_row_ = len(self.row_lo)
        problem.col_cost_ = self.costs
        problem.col_lower_ = self.col_lo
        problem.col_upper_ = self.col_hi
        problem.row_lower_ = self.row_lo
        problem.row_upper_ = self.row_hi
        problem.offset_ = self.snapshot.offset
        problem.sense_ = (highspy.ObjSense.kMinimize if self.snapshot.sense == "minimize"
                          else highspy.ObjSense.kMaximize)
        problem.a_matrix_.format_ = highspy.MatrixFormat.kColwise
        problem.a_matrix_.start_ = self.matrix.col_starts
        problem.a_matrix_.index_ = self.matrix.rows
        problem.a_matrix_.value_ = self.matrix.values
        return problem


@dataclass
class Answer:
    status: str
    iterations: int = 0
    objective: float | None = None
    x: object = None
    y: object = None
    rc: object = None
    bound: float | None = None

    @classmethod
    def native(cls, result):
        return cls(
            result.status, result.iterations,
            None if result.evaluation is None else result.evaluation.objective,
            result.candidate, None if result.duals is None else result.duals.row_duals,
            None if result.duals is None else result.duals.reduced_costs, result.best_bound,
        )


def require_highs_ok(status):
    if status.name != "kOk":
        raise RuntimeError(f"HiGHS API status {status}")


def open_highs(highspy, prepared, presolve):
    solver = highspy.Highs()
    for key, value in {
        "output_flag": False,
        "threads": 1,
        "solver": "simplex",
        "simplex_strategy": 1,
        "presolve": presolve,
        "primal_feasibility_tolerance": TOLERANCE,
        "dual_feasibility_tolerance": TOLERANCE,
    }.items():
        require_highs_ok(solver.setOptionValue(key, value))
    require_highs_ok(solver.passModel(prepared.highs(highspy)))
    return solver


def solve_highs(solver):
    require_highs_ok(solver.run())
    status = solver.getModelStatus().name
    status = {
        "kOptimal": "optimal", "kInfeasible": "infeasible", "kUnbounded": "unbounded",
        "kUnboundedOrInfeasible": "infeasible_or_unbounded", "kTimeLimit": "time_limit",
        "kIterationLimit": "iteration_limit",
    }.get(status, status)
    iterations = solver.getInfo().simplex_iteration_count
    if status != "optimal":
        return Answer(status, iterations)
    value = solver.getSolution()
    if not (value.value_valid and value.dual_valid):
        raise RuntimeError("HiGHS optimal result has no primal–dual pair")
    return Answer(status, iterations, solver.getObjectiveValue(), value.col_value,
                  value.row_dual, value.col_dual)


def checked_vector(values, shape, name):
    arr = np.asarray(values, dtype=np.float64)
    if arr.shape != shape or not np.all(np.isfinite(arr)):
        raise ValueError(f"invalid {name} vector")
    return arr


def primal_evidence(model, x):
    a = model.matrix
    activity = np.bincount(a.rows, weights=a.values * x[a.col_indices], minlength=len(model.row_lo))
    bound_violation = np.maximum(model.col_lo - x, x - model.col_hi).max(initial=0.0)
    row_violation = np.maximum(model.row_lo - activity, activity - model.row_hi).max(initial=0.0)
    return activity, float(max(bound_violation, row_violation))


def residuals(model, answer):
    """Reconstruct activities, stationarity and complementary slackness from A."""
    x = checked_vector(answer.x, model.costs.shape, "primal")
    y = checked_vector(answer.y, model.row_lo.shape, "row dual")
    rc = checked_vector(answer.rc, model.costs.shape, "reduced costs")
    a = model.matrix
    activity, primal = primal_evidence(model, x)
    aty = np.bincount(a.col_indices, weights=a.values * y[a.rows], minlength=len(x))
    signs = 0.0
    complementarity = 0.0
    dual_objective = 0.0
    orientation = 1 if model.snapshot.sense == "minimize" else -1
    for value, dual, lower, upper in (
        (x, rc, model.col_lo, model.col_hi), (activity, y, model.row_lo, model.row_hi),
    ):
        limit = np.where(orientation * dual > 0, lower, upper)
        finite = np.isfinite(limit)
        signs = max(signs, float(np.abs(dual[~finite]).max(initial=0.0)))
        product = np.abs(dual[finite] * (value[finite] - limit[finite]))
        complementarity = max(complementarity, float(product.max(initial=0.0)))
        dual_objective += float(dual[finite] @ limit[finite])
    primal_objective = float(x @ model.costs)
    return {
        "objective": primal_objective + model.snapshot.offset,
        "primal": primal,
        "stationarity": float(np.abs(model.costs - aty - rc).max(initial=0.0)),
        "dual_sign": signs,
        "complementarity": complementarity,
        "duality_gap": abs(primal_objective - dual_objective) /
                       (1 + abs(primal_objective) + abs(dual_objective)),
    }


def exact_lagrangian_bound(snapshot, row_duals):
    """Evaluate the box relaxation exactly for these binary64 row prices."""
    from fractions import Fraction

    sense = 1 if snapshot.sense == "minimize" else -1
    prices = tuple(Fraction(price) for price in row_duals)
    residuals = [Fraction(c) - sum(Fraction(v) * prices[i] for i, v in column)
                 for c, column in zip(snapshot.costs, snapshot.matrix, strict=True)]
    bound = Fraction(snapshot.offset)
    for multipliers, intervals in ((prices, snapshot.rows), (residuals, snapshot.bounds)):
        for multiplier, (lower, upper) in zip(multipliers, intervals, strict=True):
            if not multiplier:
                continue
            side = lower if sense * multiplier > 0 else upper
            if not isfinite(side):
                return None
            bound += multiplier * Fraction(side)
    return bound


def compare(model, answer, *, session=False, exact_bounds=False):
    """Return independently computed metrics and one entry per failed check."""
    started = perf_counter()
    evidence = {"status": answer.status, "iterations": answer.iterations, "bound": answer.bound}
    failures = []
    if answer.status == "optimal":
        measured = residuals(model, answer)
        evidence.update(measured)
        objective = measured["objective"]
        scale = max(1.0, float(np.abs(model.costs).max(initial=0.0)))
        limits = {"primal": TOLERANCE, "stationarity": TOLERANCE * scale,
                  "dual_sign": TOLERANCE * scale, "duality_gap": TOLERANCE,
                  "complementarity": TOLERANCE * (scale + 1 + abs(objective - model.snapshot.offset))}
        for key, limit in limits.items():
            if not isfinite(measured[key]) or measured[key] > limit:
                failures.append(f"{key} {measured[key]:.6g} exceeds {limit:.6g}")
        if answer.objective is None or not objectives_agree(objective, answer.objective):
            failures.append(f"reported objective {answer.objective} differs from {objective}")
        if answer.bound is not None:
            signed_gap = objective - answer.bound
            if model.snapshot.sense == "maximize":
                signed_gap = -signed_gap
            if not isfinite(answer.bound) or signed_gap < -TOLERANCE * max(1.0, abs(objective)):
                failures.append(f"bound {answer.bound} crosses optimal objective {objective}")
            elif exact_bounds:
                from fractions import Fraction

                exact = exact_lagrangian_bound(model.snapshot, answer.y)
                published = Fraction(answer.bound)
                sense = 1 if model.snapshot.sense == "minimize" else -1
                if exact is None or sense * published > sense * exact:
                    failures.append(f"bound {answer.bound} crosses its exact Lagrangian bound {exact}")
    elif session:
        if any(value is not None for value in (answer.y, answer.rc, answer.bound)):
            failures.append("nonoptimal session result contains published dual or bound data")
        if answer.status == "unbounded" and answer.x is not None:
            point = checked_vector(answer.x, model.costs.shape, "unbounded feasible point")
            _, violation = primal_evidence(model, point)
            if not isfinite(violation) or violation > TOLERANCE:
                failures.append("unbounded session result contains an infeasible point")
        elif answer.x is not None:
            failures.append("stopped session result contains published primal data")
    evidence["failures"] = failures
    evidence["check_seconds"] = perf_counter() - started
    return evidence


def objectives_agree(first, second):
    return isclose(first, second, rel_tol=TOLERANCE, abs_tol=TOLERANCE)
