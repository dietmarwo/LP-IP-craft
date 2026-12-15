"""Decomposition helpers with independent checks (since 0.37.0).

Two-stage stochastic LPs, robust rows and bilevel followers share one rule:
publish only what an independent check has confirmed.

- :class:`ScenarioRecourse` keeps one retained LP per scenario (a native
  :class:`~lp_ip_craft.LpSession` or a persistent ``highspy.Highs``, see
  :class:`NativeBackend` and :class:`HighsBackend`) and re-solves it for
  each first-stage point;
  :meth:`ScenarioRecourse.evaluate_cold` re-solves every scenario from
  scratch and is the value to publish.
- :func:`benders` runs the L-shaped method with optimality cuts and Farkas
  feasibility cuts appended to a master LP session (or a caller-supplied
  master solver for integer first stages).
- :func:`adversarial_loop` drives a robust cutting-plane loop around a
  caller's master and worst-case oracle.
- :func:`budget_counterpart` builds the Bertsimas–Sim counterpart of rows
  with budgeted uncertainty; :func:`worst_case_activity` checks it.
- :func:`follower_check` compares a follower's response with the follower's
  optimum.

The recourse problem of scenario ``s`` is
``min q_s^T y  s.t.  row_lower_s - T_s x <= W y <= row_upper_s - T_s x,
y_lower <= y <= y_upper``, where ``W``, the bounds and default costs come
from a continuous :class:`~lp_ip_craft.Model`.
"""

from __future__ import annotations

import math
import time
from collections.abc import Callable, Sequence
from dataclasses import dataclass, field
from itertools import combinations

from ._native import Model
from ._session import AppendRows, LpSession, RowBounds, SessionLimits, SessionRow

__all__ = [
    "AdversarialResult",
    "BackendSolution",
    "HighsBackend",
    "NativeBackend",
    "BendersResult",
    "CounterpartMap",
    "FollowerCheck",
    "RecourseEvaluation",
    "Scenario",
    "ScenarioRecourse",
    "adversarial_loop",
    "benders",
    "budget_counterpart",
    "extensive_form",
    "follower_check",
    "worst_case_activity",
]

Sparse = tuple[Sequence[int], Sequence[int], Sequence[float]]


@dataclass(frozen=True)
class Scenario:
    """One scenario: probability, technology matrix rows (CSR over the first
    stage) and optional replacements of row bounds and recourse costs."""

    probability: float
    technology: Sparse | None = None
    row_lower: Sequence[float] | None = None
    row_upper: Sequence[float] | None = None
    costs: Sequence[float] | None = None


@dataclass(frozen=True)
class RecourseEvaluation:
    """Recourse at one first-stage point."""

    feasible: bool
    #: Probability-weighted recourse cost (``inf`` if any scenario is infeasible).
    value: float
    #: Per-scenario optimal values (``inf`` for infeasible scenarios).
    values: tuple[float, ...]
    #: Per-scenario subgradients of the recourse value with respect to x.
    subgradients: tuple[tuple[float, ...], ...] | None
    #: Per infeasible scenario: (coefficients, rhs) of a cut ``coef^T x >= rhs``.
    feasibility_cuts: tuple[tuple[int, tuple[float, ...], float], ...] = ()
    seconds: float = 0.0


@dataclass(frozen=True)
class BackendSolution:
    """What a retained LP reports after a solve, in LP-IP-craft's dual
    convention (``c = A.T @ row_duals + reduced_costs``)."""

    status: str
    objective: float | None = None
    x: tuple[float, ...] | None = None
    row_duals: tuple[float, ...] | None = None
    #: Unverified infeasibility prices; callers check the sign themselves.
    farkas: tuple[float, ...] | None = None


class NativeBackend:
    """A retained LP on :class:`~lp_ip_craft.LpSession`."""

    name = "native"

    def __init__(self, model: Model) -> None:
        self.session = LpSession(model)
        self._next_id = model.m

    def set_row_bounds(self, rows: Sequence[int], lower: Sequence[float], upper: Sequence[float]) -> None:
        edits = [RowBounds(int(r), float(lo), float(up)) for r, lo, up in zip(rows, lower, upper)]
        self.session.apply(edits, self.session.revision)

    def add_rows(self, rows: Sequence[tuple[Sequence[int], Sequence[float], float, float]]) -> None:
        batch = []
        for cols, vals, lo, up in rows:
            batch.append(SessionRow(self._next_id, list(cols), list(vals), lo, up))
            self._next_id += 1
        self.session.apply([AppendRows(batch)], self.session.revision)

    def solve(self, time_limit_seconds: float | None = None) -> BackendSolution:
        limits = None if time_limit_seconds is None else SessionLimits(time_limit_seconds=max(0.0, time_limit_seconds))
        out = self.session.solve(limits)
        result = out.result
        if result.status == "optimal":
            return BackendSolution("optimal", result.evaluation.objective, tuple(result.candidate),
                                   tuple(result.duals.row_duals))
        if result.status == "infeasible":
            ray = None if out.dual_ray is None else tuple(out.dual_ray)
            return BackendSolution("infeasible", farkas=ray)
        return BackendSolution(result.status)

    def close(self) -> None:
        self.session.close()


class HighsBackend:
    """A retained LP on a persistent ``highspy.Highs`` (presolve off, so
    warm starts and dual rays are available)."""

    name = "highspy"

    def __init__(self, model: Model) -> None:
        import highspy
        import numpy as np

        self._hs, self._np = highspy, np
        h = highspy.Highs()
        h.setOptionValue("output_flag", False)
        h.setOptionValue("presolve", "off")
        lp = highspy.HighsLp()
        lp.num_col_, lp.num_row_ = model.n, model.m
        lp.offset_ = model.objective_offset
        if model.sense == "maximize":
            lp.sense_ = highspy.ObjSense.kMaximize
        lp.col_cost_ = np.array(model.objective, dtype=float)
        lp.col_lower_ = self._bounds(model.lower)
        lp.col_upper_ = self._bounds(model.upper)
        lp.row_lower_ = self._bounds(model.row_lower)
        lp.row_upper_ = self._bounds(model.row_upper)
        lp.a_matrix_.format_ = highspy.MatrixFormat.kRowwise
        lp.a_matrix_.start_ = np.array(model.indptr, dtype=np.int32)
        lp.a_matrix_.index_ = np.array(model.indices, dtype=np.int32)
        lp.a_matrix_.value_ = np.array(model.values, dtype=float)
        h.passModel(lp)
        self.h = h

    def _bounds(self, values):
        inf = self._hs.kHighsInf
        return self._np.array([inf if v == math.inf else -inf if v == -math.inf else v for v in values], dtype=float)

    def set_row_bounds(self, rows, lower, upper) -> None:
        np = self._np
        self.h.changeRowsBounds(len(rows), np.array(rows, dtype=np.int32), self._bounds(lower), self._bounds(upper))

    def add_rows(self, rows) -> None:
        np = self._np
        starts, index, value = [], [], []
        for cols, vals, _, _ in rows:
            starts.append(len(index))
            index += list(cols)
            value += list(vals)
        self.h.addRows(len(rows), self._bounds([r[2] for r in rows]), self._bounds([r[3] for r in rows]),
                       len(index), np.array(starts, dtype=np.int32), np.array(index, dtype=np.int32),
                       np.array(value, dtype=float))

    def solve(self, time_limit_seconds: float | None = None) -> BackendSolution:
        hs = self._hs
        self.h.setOptionValue("time_limit", math.inf if time_limit_seconds is None else max(0.0, time_limit_seconds))
        self.h.run()
        status = self.h.getModelStatus()
        if status == hs.HighsModelStatus.kOptimal:
            solution = self.h.getSolution()
            return BackendSolution("optimal", self.h.getInfo().objective_function_value,
                                   tuple(solution.col_value), tuple(solution.row_dual))
        if status == hs.HighsModelStatus.kInfeasible:
            _, has_ray, ray = self.h.getDualRay()
            return BackendSolution("infeasible", farkas=tuple(float(v) for v in ray) if has_ray else None)
        if status in (hs.HighsModelStatus.kUnbounded, hs.HighsModelStatus.kUnboundedOrInfeasible):
            return BackendSolution("unbounded")
        return BackendSolution(str(status))

    def close(self) -> None:
        self.h.clear()


def _backend(kind, model: Model):
    if kind == "native":
        return NativeBackend(model)
    if kind == "highspy":
        return HighsBackend(model)
    if callable(kind):
        return kind(model)
    raise ValueError("backend must be 'native', 'highspy' or a callable(model)")


def _rows(sparse: Sparse | None, m: int, n1: int) -> list[list[tuple[int, float]]]:
    out: list[list[tuple[int, float]]] = [[] for _ in range(m)]
    if sparse is None:
        return out
    indptr, indices, values = sparse
    if len(indptr) != m + 1:
        raise ValueError("technology must have one CSR row per recourse row")
    for r in range(m):
        for e in range(indptr[r], indptr[r + 1]):
            j = int(indices[e])
            if not 0 <= j < n1:
                raise ValueError("technology column outside the first stage")
            out[r].append((j, float(values[e])))
    return out


def _model_with(model: Model, *, objective=None, row_lower=None, row_upper=None) -> Model:
    return Model(
        sense=model.sense, objective=list(objective if objective is not None else model.objective),
        objective_offset=model.objective_offset, lower=list(model.lower), upper=list(model.upper),
        kinds=list(model.kinds), row_lower=list(row_lower if row_lower is not None else model.row_lower),
        row_upper=list(row_upper if row_upper is not None else model.row_upper),
        indptr=list(model.indptr), indices=list(model.indices), values=list(model.values),
    )


class ScenarioRecourse:
    """Second-stage LPs of a two-stage stochastic program, one session each."""

    def __init__(self, recourse: Model, scenarios: Sequence[Scenario], first_stage_size: int,
                 *, backend="native") -> None:
        if recourse.is_mip:
            raise ValueError("the recourse model must be continuous")
        if recourse.sense != "minimize":
            raise ValueError("the recourse model must minimize")
        if not scenarios:
            raise ValueError("at least one scenario is required")
        total = math.fsum(s.probability for s in scenarios)
        if any(s.probability < 0 for s in scenarios) or abs(total - 1.0) > 1e-9:
            raise ValueError("scenario probabilities must be nonnegative and sum to 1")
        self.recourse = recourse
        self.scenarios = tuple(scenarios)
        self.n1 = int(first_stage_size)
        self.m = recourse.m
        self._technology = [_rows(s.technology, self.m, self.n1) for s in scenarios]
        self.backend = backend
        self._sessions: list = [None] * len(scenarios)
        # Column view of W for Farkas cuts.
        self._w_cols: list[list[tuple[int, float]]] = [[] for _ in range(recourse.n)]
        indptr, indices, values = recourse.indptr, recourse.indices, recourse.values
        for r in range(self.m):
            for e in range(indptr[r], indptr[r + 1]):
                self._w_cols[indices[e]].append((r, values[e]))

    def _base(self, s: int) -> tuple[list[float], list[float]]:
        sc = self.scenarios[s]
        lo = list(sc.row_lower) if sc.row_lower is not None else list(self.recourse.row_lower)
        up = list(sc.row_upper) if sc.row_upper is not None else list(self.recourse.row_upper)
        return lo, up

    def _shifted(self, s: int, x: Sequence[float]) -> tuple[list[float], list[float]]:
        lo, up = self._base(s)
        for r, row in enumerate(self._technology[s]):
            shift = math.fsum(a * x[j] for j, a in row)
            lo[r] -= shift
            up[r] -= shift
        return lo, up

    def _scenario_model(self, s: int, lo=None, up=None) -> Model:
        sc = self.scenarios[s]
        return _model_with(self.recourse, objective=sc.costs, row_lower=lo, row_upper=up)

    def _session(self, s: int):
        session = self._sessions[s]
        if session is None:
            session = _backend(self.backend, self._scenario_model(s))
            self._sessions[s] = session
        return session

    def _checked_cut(self, s: int, prices: Sequence[float], x: Sequence[float]):
        """A feasibility cut that provably cuts off ``x``, from ``prices`` or
        their negation (backends differ in sign convention), or ``None``."""
        for sign in (1.0, -1.0):
            coef, rhs = self._farkas_cut(s, [sign * y for y in prices])
            if not math.isfinite(rhs):
                continue
            scale = max(1.0, abs(rhs), max((abs(c) for c in coef), default=0.0))
            if rhs - math.fsum(c * v for c, v in zip(coef, x)) > 1e-9 * scale:
                return coef, rhs
        return None

    def _farkas_cut(self, s: int, prices: Sequence[float]) -> tuple[tuple[float, ...], float]:
        """``coef^T x >= rhs``, valid for every x with a feasible recourse:
        feasibility needs ``min y^T (s - W y_var) <= 0`` over the boxes."""
        lo, up = self._base(s)
        rhs_terms = []
        for r, y in enumerate(prices):
            if y > 0:
                rhs_terms.append(y * lo[r])
            elif y < 0:
                rhs_terms.append(y * up[r])
        # min over the recourse box of -y^T W y_var.
        for j, col in enumerate(self._w_cols):
            g = -math.fsum(prices[r] * a for r, a in col)
            if g > 0:
                rhs_terms.append(g * self.recourse.lower[j])
            elif g < 0:
                rhs_terms.append(g * self.recourse.upper[j])
        coef = [0.0] * self.n1
        for r, row in enumerate(self._technology[s]):
            for j, a in row:
                coef[j] += prices[r] * a
        return tuple(coef), math.fsum(rhs_terms)

    def evaluate(self, x: Sequence[float], *, time_limit_seconds: float | None = None) -> RecourseEvaluation:
        """Warm evaluation through the retained sessions."""
        if len(x) != self.n1:
            raise ValueError("x has the wrong length")
        began = time.perf_counter()
        values, subgradients, cuts = [], [], []
        for s in range(len(self.scenarios)):
            session = self._session(s)
            lo, up = self._shifted(s, x)
            session.set_row_bounds(range(self.m), lo, up)
            left = None if time_limit_seconds is None else time_limit_seconds - (time.perf_counter() - began)
            out = session.solve(left)
            status = out.status
            if status == "optimal":
                values.append(out.objective)
                pi = out.row_duals
                g = [0.0] * self.n1
                for r, row in enumerate(self._technology[s]):
                    for j, a in row:
                        g[j] -= pi[r] * a
                subgradients.append(tuple(g))
            elif status == "infeasible":
                values.append(math.inf)
                subgradients.append(tuple([0.0] * self.n1))
                cut = None if out.farkas is None else self._checked_cut(s, out.farkas, x)
                if cut is not None:
                    cuts.append((s, *cut))
            else:
                raise RuntimeError(f"scenario {s}: recourse LP ended with status {status}")
        probabilities = [sc.probability for sc in self.scenarios]
        feasible = all(math.isfinite(v) for v in values)
        value = math.fsum(p * v for p, v in zip(probabilities, values)) if feasible else math.inf
        return RecourseEvaluation(feasible, value, tuple(values), tuple(subgradients), tuple(cuts),
                                  time.perf_counter() - began)

    def evaluate_cold(self, x: Sequence[float]) -> float:
        """Independent check: solve every scenario from scratch.

        Returns the probability-weighted recourse cost, ``inf`` if a scenario
        is infeasible. This is the value to publish for a first-stage point.
        """
        from . import solve

        total = []
        for s, sc in enumerate(self.scenarios):
            lo, up = self._shifted(s, x)
            result = solve(self._scenario_model(s, lo, up), backend="native")
            if result.status == "infeasible":
                return math.inf
            if result.status != "optimal":
                raise RuntimeError(f"scenario {s}: cold recourse LP ended with status {result.status}")
            total.append(sc.probability * result.evaluation.objective)
        return math.fsum(total)

    def close(self) -> None:
        for session in self._sessions:
            if session is not None:
                session.close()
        self._sessions = [None] * len(self.scenarios)


def extensive_form(first_stage: Model, recourse: ScenarioRecourse) -> Model:
    """The deterministic equivalent: first-stage columns, then one copy of
    the recourse columns per scenario, weighted by its probability."""
    if first_stage.sense != "minimize":
        raise ValueError("the first stage must minimize")
    n1, m1 = first_stage.n, first_stage.m
    rec = recourse.recourse
    objective = list(first_stage.objective)
    lower, upper, kinds = list(first_stage.lower), list(first_stage.upper), list(first_stage.kinds)
    row_lower, row_upper = list(first_stage.row_lower), list(first_stage.row_upper)
    indptr, indices, values = [0], [], []
    for r in range(m1):
        for e in range(first_stage.indptr[r], first_stage.indptr[r + 1]):
            indices.append(first_stage.indices[e])
            values.append(first_stage.values[e])
        indptr.append(len(indices))
    for s, sc in enumerate(recourse.scenarios):
        offset = n1 + s * rec.n
        costs = sc.costs if sc.costs is not None else rec.objective
        objective += [sc.probability * c for c in costs]
        lower += list(rec.lower)
        upper += list(rec.upper)
        kinds += ["continuous"] * rec.n
        lo, up = recourse._base(s)
        for r in range(rec.m):
            row = {j: a for j, a in recourse._technology[s][r]}
            for e in range(rec.indptr[r], rec.indptr[r + 1]):
                row[offset + rec.indices[e]] = row.get(offset + rec.indices[e], 0.0) + rec.values[e]
            for j in sorted(row):
                indices.append(j)
                values.append(row[j])
            indptr.append(len(indices))
            row_lower.append(lo[r])
            row_upper.append(up[r])
    return Model(sense="minimize", objective=objective, objective_offset=first_stage.objective_offset,
                 lower=lower, upper=upper, kinds=kinds, row_lower=row_lower, row_upper=row_upper,
                 indptr=indptr, indices=indices, values=values)


@dataclass(frozen=True)
class BendersResult:
    x: tuple[float, ...] | None
    #: Checked upper bound: first-stage cost plus cold-evaluated recourse.
    upper_bound: float
    #: Master LP lower bound (valid only for an LP master solved to optimality).
    lower_bound: float
    iterations: int
    optimality_cuts: int
    feasibility_cuts: int
    stop_reason: str
    history: tuple[tuple[float, float, float], ...] = field(default_factory=tuple)


def benders(
    first_stage: Model,
    recourse: ScenarioRecourse,
    *,
    theta_lower: float,
    multi_cut: bool = True,
    deadline_seconds: float = 10.0,
    max_iterations: int = 500,
    tolerance: float = 1e-7,
    master_solver: Callable[[Model], tuple[Sequence[float], float, bool]] | None = None,
    backend="native",
) -> BendersResult:
    """L-shaped method. ``theta_lower`` bounds every scenario's recourse cost
    from below (for example 0 for nonnegative recourse costs).

    The master is an LP session over ``first_stage``'s columns plus one
    ``theta`` column per scenario (or one in total); cuts are appended as
    rows (``backend`` as in :class:`ScenarioRecourse`). For an integer first
    stage pass ``master_solver(model)``, which
    returns ``(x, objective, proved_optimal)``; its lower bound counts only
    when proved. Every incumbent is re-evaluated by
    :meth:`ScenarioRecourse.evaluate_cold` before it is accepted.
    """
    if first_stage.sense != "minimize":
        raise ValueError("the first stage must minimize")
    began = time.perf_counter()
    n1, m1 = first_stage.n, first_stage.m
    scenarios = len(recourse.scenarios)
    thetas = scenarios if multi_cut else 1
    probabilities = [sc.probability for sc in recourse.scenarios]
    objective = list(first_stage.objective) + (probabilities if multi_cut else [1.0])
    master = Model(
        sense="minimize", objective=objective, objective_offset=first_stage.objective_offset,
        lower=list(first_stage.lower) + [float(theta_lower)] * thetas,
        upper=list(first_stage.upper) + [math.inf] * thetas,
        kinds=["continuous"] * (n1 + thetas),
        row_lower=list(first_stage.row_lower), row_upper=list(first_stage.row_upper),
        indptr=list(first_stage.indptr), indices=list(first_stage.indices), values=list(first_stage.values),
    )
    integer_kinds = list(first_stage.kinds) + ["continuous"] * thetas
    session = _backend(backend, master) if master_solver is None else None
    cut_rows: list[tuple[list[int], list[float], float]] = []
    best_x, upper, lower = None, math.inf, -math.inf
    history, opt_cuts, feas_cuts = [], 0, 0
    stop = "max_iterations"
    for iteration in range(1, max_iterations + 1):
        if time.perf_counter() - began > deadline_seconds:
            stop = "deadline"
            break
        if session is not None:
            left = deadline_seconds - (time.perf_counter() - began)
            out = session.solve(left)
            if out.status != "optimal":
                stop = f"master_{out.status}"
                break
            point = out.x
            master_value = out.objective
            proved = True
        else:
            rows_lo = list(master.row_lower) + [c[2] for c in cut_rows]
            rows_up = list(master.row_upper) + [math.inf] * len(cut_rows)
            indptr, indices, values = list(master.indptr), list(master.indices), list(master.values)
            for cols, vals, _ in cut_rows:
                indices += cols
                values += vals
                indptr.append(len(indices))
            model = Model(sense="minimize", objective=objective, objective_offset=first_stage.objective_offset,
                          lower=list(master.lower), upper=list(master.upper), kinds=integer_kinds,
                          row_lower=rows_lo, row_upper=rows_up, indptr=indptr, indices=indices, values=values)
            point, master_value, proved = master_solver(model)
        if proved:
            lower = max(lower, master_value)
        x = list(point[:n1])
        theta = list(point[n1:])
        evaluation = recourse.evaluate(x)
        new_rows = []
        if not evaluation.feasible:
            for _, coef, rhs in evaluation.feasibility_cuts:
                cols = [j for j in range(n1) if coef[j] != 0.0]
                new_rows.append((cols, [coef[j] for j in cols], rhs))
                feas_cuts += 1
            if not evaluation.feasibility_cuts:
                stop = "infeasible_scenario_without_ray"
                break
        else:
            first_cost = math.fsum(c * v for c, v in zip(first_stage.objective, x)) + first_stage.objective_offset
            candidate = first_cost + evaluation.value
            if candidate < upper - tolerance * max(1.0, abs(upper) if math.isfinite(upper) else 1.0):
                checked = first_cost + recourse.evaluate_cold(x)
                if checked < upper:
                    upper, best_x = checked, tuple(x)
            groups = range(scenarios) if multi_cut else [None]
            for k, s in enumerate(groups):
                if s is None:
                    value = evaluation.value
                    grad = [math.fsum(p * g[j] for p, g in zip(probabilities, evaluation.subgradients))
                            for j in range(n1)]
                else:
                    value = evaluation.values[s]
                    grad = list(evaluation.subgradients[s])
                if theta[k] >= value - tolerance * max(1.0, abs(value)):
                    continue
                # theta_k - grad^T x >= value - grad^T x_hat
                rhs = value - math.fsum(g * v for g, v in zip(grad, x))
                cols = [j for j in range(n1) if grad[j] != 0.0] + [n1 + k]
                vals = [-grad[j] for j in range(n1) if grad[j] != 0.0] + [1.0]
                new_rows.append((cols, vals, rhs))
                opt_cuts += 1
        history.append((time.perf_counter() - began, lower, upper))
        if math.isfinite(upper) and upper - lower <= tolerance * max(1.0, abs(upper)):
            stop = "optimal"
            break
        if not new_rows:
            stop = "no_violated_cut"
            break
        if session is not None:
            session.add_rows([(cols, vals, rhs, math.inf) for cols, vals, rhs in new_rows])
        cut_rows.extend(new_rows)
    else:
        iteration = max_iterations
    if session is not None:
        session.close()
    return BendersResult(best_x, upper, lower, iteration, opt_cuts, feas_cuts, stop, tuple(history))


@dataclass(frozen=True)
class AdversarialResult:
    x: object
    scenarios: tuple
    iterations: int
    violation: float
    stop_reason: str


def adversarial_loop(
    master: Callable[[list], object],
    worst_case: Callable[[object], tuple[object, float]],
    *,
    initial: Sequence = (),
    tolerance: float = 1e-7,
    deadline_seconds: float = 10.0,
    max_iterations: int = 200,
) -> AdversarialResult:
    """Robust cutting planes: ``x = master(scenarios)``, then
    ``scenario, violation = worst_case(x)``; stop when the violation is at
    most ``tolerance``. Only a solution confirmed by ``worst_case`` is
    returned as robust (``stop_reason == "robust"``)."""
    began = time.perf_counter()
    scenarios = list(initial)
    x, violation = None, math.inf
    for iteration in range(1, max_iterations + 1):
        if time.perf_counter() - began > deadline_seconds:
            return AdversarialResult(x, tuple(scenarios), iteration - 1, violation, "deadline")
        x = master(scenarios)
        scenario, violation = worst_case(x)
        if violation <= tolerance:
            return AdversarialResult(x, tuple(scenarios), iteration, violation, "robust")
        scenarios.append(scenario)
    return AdversarialResult(x, tuple(scenarios), max_iterations, violation, "max_iterations")


def worst_case_activity(
    indices: Sequence[int], values: Sequence[float], deviations: Sequence[float],
    gamma: int, x: Sequence[float],
) -> float:
    """``sum a_j x_j + max_{|S| <= gamma} sum_{j in S} dev_j |x_j|`` (integer gamma)."""
    if gamma < 0 or int(gamma) != gamma:
        raise ValueError("gamma must be a nonnegative integer")
    nominal = math.fsum(a * x[j] for j, a in zip(indices, values))
    extra = sorted((abs(d) * abs(x[j]) for j, d in zip(indices, deviations)), reverse=True)
    return nominal + math.fsum(extra[:int(gamma)])


@dataclass(frozen=True)
class CounterpartMap:
    """Positions of the added variables: ``z[row]`` and ``p[row][k]``."""

    original_columns: int
    z: dict[int, int]
    p: dict[int, list[int]]


def budget_counterpart(
    model: Model, uncertain: dict[int, tuple[Sequence[float], int]],
) -> tuple[Model, CounterpartMap]:
    """Bertsimas–Sim robust counterpart of ``<=`` rows.

    ``uncertain[r] = (deviations, gamma)`` gives one deviation per entry of
    row ``r`` (in the row's stored order) and an integer budget. Each such
    row needs a finite upper bound and an infinite lower bound, and every
    column with a nonzero deviation must have a nonnegative lower bound. The
    counterpart adds ``z_r`` and ``p_rk`` with ``a^T x + gamma z_r + sum p_rk
    <= b`` and ``z_r + p_rk >= dev_k x_k``.
    """
    n, m = model.n, model.m
    objective, lower, upper = list(model.objective), list(model.lower), list(model.upper)
    kinds = list(model.kinds)
    rows_lo, rows_up = list(model.row_lower), list(model.row_upper)
    entries: list[list[tuple[int, float]]] = []
    for r in range(m):
        entries.append([(model.indices[e], model.values[e]) for e in range(model.indptr[r], model.indptr[r + 1])])
    z, p = {}, {}
    extra_rows: list[tuple[list[tuple[int, float]], float, float]] = []
    for r, (deviations, gamma) in sorted(uncertain.items()):
        if not 0 <= r < m or len(deviations) != len(entries[r]):
            raise ValueError(f"row {r}: one deviation per stored entry is required")
        if math.isfinite(rows_lo[r]) or not math.isfinite(rows_up[r]):
            raise ValueError(f"row {r} must be a <= row")
        if int(gamma) != gamma or gamma < 0:
            raise ValueError("gamma must be a nonnegative integer")
        z[r] = len(objective)
        objective.append(0.0)
        lower.append(0.0)
        upper.append(math.inf)
        kinds.append("continuous")
        entries[r].append((z[r], float(gamma)))
        p[r] = []
        for (j, _), dev in zip(list(entries[r][:-1]), deviations):
            if dev == 0.0:
                continue
            if lower[j] < 0:
                raise ValueError(f"column {j} with a deviation needs a nonnegative lower bound")
            k = len(objective)
            p[r].append(k)
            objective.append(0.0)
            lower.append(0.0)
            upper.append(math.inf)
            kinds.append("continuous")
            entries[r].append((k, 1.0))
            # z_r + p_k - dev * x_j >= 0
            extra_rows.append(([(z[r], 1.0), (k, 1.0), (j, -abs(dev))], 0.0, math.inf))
    indptr, indices, values = [0], [], []
    for row in entries:
        for j, a in sorted(row):
            indices.append(j)
            values.append(a)
        indptr.append(len(indices))
    for row, lo, up in extra_rows:
        for j, a in sorted(row):
            indices.append(j)
            values.append(a)
        indptr.append(len(indices))
        rows_lo.append(lo)
        rows_up.append(up)
    counterpart = Model(sense=model.sense, objective=objective, objective_offset=model.objective_offset,
                        lower=lower, upper=upper, kinds=kinds, row_lower=rows_lo, row_upper=rows_up,
                        indptr=indptr, indices=indices, values=values)
    return counterpart, CounterpartMap(n, z, p)


@dataclass(frozen=True)
class FollowerCheck:
    feasible: bool
    response_value: float | None
    optimal_value: float | None
    gap: float | None
    optimal: bool
    status: str


def follower_check(
    follower: Model, response: Sequence[float], *, tolerance: float = 1e-6,
    time_limit_seconds: float = 10.0,
) -> FollowerCheck:
    """Is ``response`` an optimal follower decision?

    ``follower`` must already contain the leader's decisions (as bounds or
    right-hand sides). The response must be feasible and its objective must
    match the follower's proven optimum within ``tolerance`` (relative). A
    plausible response is not enough for bilevel feasibility.
    """
    from . import NativeOptions, evaluate, solve

    evaluation = evaluate(follower, list(response))
    if not evaluation.feasible_candidate:
        return FollowerCheck(False, None, None, None, False, "response_infeasible")
    result = solve(follower, backend="native",
                   backend_options=NativeOptions(time_limit_seconds=time_limit_seconds))
    if result.status != "optimal":
        return FollowerCheck(True, evaluation.objective, None, None, False, result.status)
    best = result.evaluation.objective
    gap = evaluation.objective - best if follower.sense == "minimize" else best - evaluation.objective
    ok = gap <= tolerance * max(1.0, abs(best))
    return FollowerCheck(True, evaluation.objective, best, gap, ok, "optimal")


def enumerate_budget_worst_case(values, deviations, gamma, x) -> float:
    """Reference for tests: enumerate every deviation subset of size <= gamma."""
    best = 0.0
    k = len(values)
    for size in range(0, min(gamma, k) + 1):
        for subset in combinations(range(k), size):
            best = max(best, math.fsum(abs(deviations[t]) * abs(x[t]) for t in subset))
    return math.fsum(v * xv for v, xv in zip(values, x)) + best
