"""Optional HiGHS relaxation for :mod:`lp_ip_craft.perishable` inventory trees."""

from array import array
from collections.abc import Mapping
from dataclasses import dataclass
from math import inf, isfinite
from time import monotonic

from . import Model, safe_dual_bound
from .perishable import evaluate

__all__ = ["ModelStats", "ScenarioModel", "SolveResult", "build", "build_subtree", "build_stages", "StageProjection"]


@dataclass(frozen=True)
class ModelStats:
    """Dimensions of the original LP and elapsed time to build it."""

    nodes: int
    node_items: int
    columns: int
    rows: int
    nonzeros: int
    build_seconds: float


@dataclass(frozen=True)
class SolveResult:
    """Relaxation result in total cost summed across equally likely paths.

    The order and indicator arrays are available when HiGHS supplies a point.
    Replaying whole-pack orders is necessary to obtain a feasible policy.
    ``bound`` applies to the model with the requested indicator fixings.
    """

    status: str
    objective: float | None = None
    bound: float | None = None
    regular: object = None
    express: object = None
    supplier_indicators: object = None
    express_indicators: object = None
    solve_seconds: float = 0.0
    highs_seconds: float = 0.0
    highs_limit: float = 0.0


def _nonnegative(value, name, minimum=0):
    if type(value) is not int or value < minimum:
        raise ValueError(f"{name} must be an integer >= {minimum}")
    return value


def _vector(values, size, name):
    values = tuple(_nonnegative(value, name) for value in values)
    if len(values) != size:
        raise ValueError(f"{name} must have {size} entries")
    return values


def _normalize(data):
    # Copy the model inputs so callers can reuse or edit their instance later.
    try:
        days = _nonnegative(data["days"], "days", 1)
        count = (1 << days) - 1
        suppliers = tuple({key: _nonnegative(row[key], key)
                           for key in ("fee", "threshold", "rebate")}
                          for row in data["suppliers"])
        items = []
        for row in data["items"]:
            item = {key: _nonnegative(row[key], key, 1 if key in ("pack", "volume") else 0)
                    for key in ("pack", "volume", "supplier", "lead", "minimum", "regular",
                                "express", "hold", "expire", "lost")}
            item["initial"] = tuple(_nonnegative(q, "initial") for q in row["initial"])
            if not item["initial"]:
                raise ValueError("initial must have at least one age bucket")
            if item["supplier"] >= len(suppliers):
                raise ValueError("unknown supplier")
            items.append(item)
        demand = tuple(_vector(row, len(items), "demand") for row in data["demand"])
        if len(demand) != 2 * count:
            raise ValueError("demand must have two rows per decision node")
        return {
            "days": days, "items": tuple(items), "suppliers": suppliers, "demand": demand,
            **{name: _nonnegative(data[name], name)
               for name in ("cold_capacity", "express_days", "express_fee")},
            **{name: _vector(data[name], days, name)
               for name in ("regular_capacity", "express_capacity")},
        }
    except (KeyError, TypeError) as exc:
        raise ValueError(f"invalid scenario-tree instance: {exc}") from exc


def _exact_float(value):
    if abs(value) > 2**53 and value not in (-inf, inf):
        raise ValueError("model coefficient or bound exceeds the exact binary64 integer range")
    return value


class _Matrix:
    def __init__(self):
        self.cost = array("d")
        self.upper = array("d")
        self.integer = array("i")
        self.row_lower = array("d")
        self.row_upper = array("d")
        self.start = array("i", [0])
        self.index = array("i")
        self.value = array("d")

    def column(self, upper, cost=0, integer=False):
        col = len(self.cost)
        self.cost.append(_exact_float(cost))
        self.upper.append(_exact_float(upper))
        if integer and upper:
            self.integer.append(col)
        return col

    def row(self, entries, lower=-inf, upper=inf):
        for col, value in sorted(entries):
            if value:
                self.index.append(col)
                self.value.append(_exact_float(value))
        self.start.append(len(self.index))
        self.row_lower.append(_exact_float(lower))
        self.row_upper.append(_exact_float(upper))

    def equality(self, entries, rhs=0):
        self.row(entries, rhs, rhs)

    def native(self, integer=False, lower=None, upper=None):
        kinds = None
        if integer:
            kinds = ["continuous"] * len(self.cost)
            for j in self.integer:
                kinds[j] = "integer"
        return Model(objective=self.cost, lower=[0.] * len(self.cost) if lower is None else lower,
                     upper=self.upper if upper is None else upper, row_lower=self.row_lower,
                     row_upper=self.row_upper, indptr=self.start, indices=self.index,
                     values=self.value, kinds=kinds)


@dataclass
class _Node:
    regular: tuple
    express: tuple
    supplier: tuple
    urgent: int
    minimum: tuple
    rebates: tuple
    quota: int | None
    outcomes: tuple


@dataclass
class _Outcome:
    remainder: tuple
    shortage: tuple


def _order_caps(data, volumes, day):
    regular_cap = data["regular_capacity"][day]
    express_cap = data["express_capacity"][day]
    cold = data["cold_capacity"]
    regular, express = [], []
    for item, volume in zip(data["items"], volumes):
        regular_max = min(regular_cap, cold) // volume
        if day + item["lead"] >= data["days"] or regular_max < item["minimum"]:
            regular_max = 0
        regular.append(regular_max)
        express.append(min(express_cap, cold) // volume if data["express_days"] else 0)
    return regular, express


def _group_cap(columns, volumes, cap, individual):
    return min(sum(individual[j] for j in columns),
               cap // min((volumes[j] for j in columns), default=1))


def _order_columns(matrix, data, groups, volumes, day, weight):
    items, suppliers = data["items"], data["suppliers"]
    regular_cap, express_cap = _order_caps(data, volumes, day)
    group_caps = [_group_cap(members, volumes, data["regular_capacity"][day], regular_cap)
                  for members in groups]
    express_max = _group_cap(range(len(items)), volumes, min(data["express_capacity"][day],
                             data["cold_capacity"]), express_cap)
    regular = tuple(matrix.column(maximum, weight * (item["regular"] - (
        suppliers[item["supplier"]]["rebate"]
        if group_caps[item["supplier"]] >= suppliers[item["supplier"]]["threshold"] else 0)), True)
        for item, maximum in zip(items, regular_cap))
    express = tuple(matrix.column(maximum, weight * item["express"], True)
                    for item, maximum in zip(items, express_cap))
    supplier = tuple(matrix.column(int(bool(maximum)), weight * vendor["fee"], True)
                     for maximum, vendor in zip(group_caps, suppliers))
    urgent = matrix.column(int(bool(express_max)), weight * data["express_fee"], True)
    minimum = tuple(matrix.column(1, integer=True) if maximum and item["minimum"] > 1 else None
                    for item, maximum in zip(items, regular_cap))

    matrix.row(zip(regular, volumes), upper=data["regular_capacity"][day])
    matrix.row(zip(express, volumes), upper=data["express_capacity"][day])
    matrix.row([(j, 1) for j in express] + [(urgent, -express_max)], upper=0)
    matrix.row([(j, -1) for j in express] + [(urgent, 1)], upper=0)
    # Individual links strengthen the aggregate activation inequalities.
    for j, maximum in zip(express, express_cap):
        if maximum and maximum < express_max:
            matrix.row(((j, 1), (urgent, -maximum)), upper=0)

    rebates = []
    for members, maximum, vendor, enabled in zip(groups, group_caps, suppliers, supplier):
        orders = [(regular[j], 1) for j in members if regular_cap[j]]
        matrix.row(orders + [(enabled, -maximum)], upper=0)
        matrix.row([(j, -1) for j, _ in orders] + [(enabled, 1)], upper=0)
        for j in members:
            cap = regular_cap[j]
            if minimum[j] is not None:
                matrix.row(((regular[j], 1), (minimum[j], -cap)), upper=0)
                matrix.row(((minimum[j], items[j]["minimum"]), (regular[j], -1)), upper=0)
                matrix.row(((minimum[j], 1), (enabled, -1)), upper=0)
            elif cap and cap < maximum:
                matrix.row(((regular[j], 1), (enabled, -cap)), upper=0)
        threshold = vendor["threshold"]
        if vendor["rebate"] and 1 < threshold <= maximum:
            qualifies = matrix.column(1, integer=True)
            # Purchase prices already include the rebate. Charge it back on
            # purchases in the below-threshold branch of this disjunction.
            undiscounted = matrix.column(threshold - 1, weight * vendor["rebate"])
            matrix.row(((qualifies, 1), (enabled, -1)), upper=0)
            matrix.row(((undiscounted, 1), (enabled, 1 - threshold),
                        (qualifies, threshold - 1)), upper=0)
            matrix.row(orders + [(undiscounted, -1), (qualifies, -maximum)], upper=0)
            matrix.row(orders + [(undiscounted, -1), (qualifies, -threshold)], lower=0)
            rebates.append((qualifies, undiscounted))
        else:
            rebates.append(None)
    return regular, express, supplier, urgent, minimum, tuple(rebates)


def _stock_rows(matrix, data, nodes, node, day, order, aggregate, scheduled):
    regular, express, _, _, _, _ = order
    items = data["items"]
    cold = data["cold_capacity"]
    parent_remainder = nodes[(node - 1) // 2].outcomes[(node - 1) % 2].remainder if node else None
    weight = 1 << (data["days"] - day - 1)
    terminal = day == data["days"] - 1
    available = []
    cold_terms = []
    initial_volume = 0
    for j, item in enumerate(items):
        life = len(item["initial"])
        packs = [(express[j], item["pack"])]
        if day >= item["lead"]:
            source = ((node + 1) >> item["lead"]) - 1
            purchase = regular if source == node else nodes[source].regular
            packs.append((purchase[j], item["pack"]))
        if node:
            old = [[(col, 1)] for col in parent_remainder[j][1:]]
            constants = [0] * life
        else:
            old = [[] for _ in range(life - 1)]
            constants = list(item["initial"])
        if scheduled is not None:
            constants[-1] += scheduled[day][j]
        initial_volume += sum(constants) * item["volume"]
        morning = [term for group in old for term in group] + packs
        cold_terms.extend((col, coef * item["volume"]) for col, coef in morning)
        available.append((old, packs, constants, morning))
    matrix.row(cold_terms, upper=cold - initial_volume)

    outcomes = []
    for request in data["demand"][2 * node:2 * node + 2]:
        remainder, shortage = [], []
        for item, demand, (old, packs, constants, morning) in zip(items, request, available):
            life = len(item["initial"])
            amount = cold // item["volume"]
            ages = min(life, 2) if aggregate else life
            costs = [item["expire"]] + [item["hold"] + terminal * item["expire"]] * (ages - 1)
            leftovers = tuple(matrix.column(amount, weight * cost) for cost in costs)
            lost = matrix.column(demand, weight * item["lost"])
            matrix.equality([(col, 1) for col in leftovers] + [(lost, -1)] +
                            [(col, -coef) for col, coef in morning], sum(constants) - demand)
            if ages > 1:
                if aggregate:
                    # Fresh units cannot expire today. Any old carry may.
                    matrix.row([(leftovers[0], 1)] + [(col, -coef) for terms in old
                               for col, coef in terms], upper=constants[0])
                else:
                    for col, terms, constant in zip(leftovers, [*old, packs], constants):
                        matrix.row([(col, 1)] + [(j, -coef) for j, coef in terms], upper=constant)
            remainder.append(leftovers)
            shortage.append(lost)
        outcomes.append(_Outcome(tuple(remainder), tuple(shortage)))
    return tuple(outcomes)


def build(instance, *, formulation="full"):
    """Build a reusable relaxation of a complete binary perishable inventory tree.

    The instance format is shared with :func:`lp_ip_craft.perishable.evaluate`.
    The horizon and item volumes must be positive. ``full`` tracks remaining shelf life;
    ``aggregate`` relaxes expiry dates for carried inventory and uses fewer rows.
    """
    start = monotonic()
    return _build(_normalize(instance), formulation, start)


def _build(data, formulation, start, scheduled=None, link=None):
    if formulation not in ("full", "aggregate"):
        raise ValueError("formulation must be 'full' or 'aggregate'")
    items, days = data["items"], data["days"]
    count = len(data["demand"]) // 2
    volumes = [item["pack"] * item["volume"] for item in items]
    groups = [[] for _ in data["suppliers"]]
    for j, item in enumerate(items):
        groups[item["supplier"]].append(j)
    matrix = _Matrix()
    nodes, stages = [], []
    for node in range(count):
        day = (node + 1).bit_length() - 1
        if len(stages) <= day:
            stages.append(len(matrix.integer))
        order = _order_columns(matrix, data, groups, volumes, day, 1 << (days - day))
        used = None
        if 0 < data["express_days"] < days:
            used = matrix.column(min(data["express_days"], day + 1))
            terms = [(used, 1), (order[3], -1)]
            if node:
                terms.append((nodes[(node - 1) // 2].quota, -1))
            matrix.equality(terms)
        outcomes = _stock_rows(matrix, data, nodes, node, day, order, formulation == "aggregate",
                               scheduled)
        nodes.append(_Node(*order, used, outcomes))
    native = matrix.native()
    stats = ModelStats(count, count * len(items), native.n, native.m, native.nnz, monotonic() - start)
    return ScenarioModel(data, nodes, matrix, native, formulation, stats,
                         stages + [len(matrix.integer)], scheduled, link)


@dataclass
class _Link:
    data: dict
    orders: dict
    indices: tuple
    outside_cost: int = 0

    def merge(self, plan):
        if not isinstance(plan, Mapping):
            raise ValueError("subtree plan must be a mapping")
        lifted = {}
        for name, original in self.orders.items():
            rows = plan.get(name)
            if not isinstance(rows, (tuple, list)) or len(rows) != len(self.indices):
                raise ValueError(f"{name} must have one row per subtree node")
            matrix = list(original)
            for node, row in zip(self.indices, rows):
                matrix[node] = row
            lifted[name] = matrix
        cost = evaluate(self.data, lifted)
        return {**{name: [list(row) for row in rows] for name, rows in lifted.items()},
                "objective_value": cost}


def build_subtree(instance, root, linking_plan, *, formulation="full"):
    """Build a conditional model for one subtree and return it with its start.

    Earlier orders determine the carried inventory, pending receipts and
    remaining quota at ``root``. Outside orders stay fixed. Use ``model.lift``
    to replay a candidate in the original tree. A subtree bound covers the
    conditional subtree cost and cannot certify a bound on the full optimum.
    """
    begin = monotonic()
    data = _normalize(instance)
    total = evaluate(data, linking_plan)
    root = _nonnegative(root, "subtree root")
    if root >= len(data["demand"]) // 2:
        raise ValueError("subtree root must be a decision node")
    orders = {name: tuple(tuple(row) for row in linking_plan[name])
              for name in ("regular", "express")}
    day = (root + 1).bit_length() - 1
    days = data["days"] - day
    ancestors = [((root + 1) >> (day - t)) - 1 for t in range(day)]
    quota = data["express_days"] - sum(any(orders["express"][n]) for n in ancestors)
    items = data["items"]
    stocks = [item["initial"] for item in items]
    for t, (n, child) in enumerate(zip(ancestors, [*ancestors[1:], root])):
        demand = data["demand"][child - 1]
        for j, item in enumerate(items):
            source = t - item["lead"]
            packs = orders["express"][n][j]
            if source >= 0:
                packs += orders["regular"][ancestors[source]][j]
            morning = (*stocks[j][:-1], stocks[j][-1] + packs * item["pack"])
            leftovers, _ = _issue(morning, demand[j])
            stocks[j] = tuple(leftovers[1:]) + (0,)

    def pending(t, j, item):
        source = day + t - item["lead"]
        return orders["regular"][ancestors[source]][j] * item["pack"] if 0 <= source < day else 0

    scheduled = tuple(tuple(pending(t, j, item) for j, item in enumerate(items)) for t in range(days))
    indices = tuple(n + (root << ((n + 1).bit_length() - 1)) for n in range((1 << days) - 1))
    link = _Link(data, orders, indices)
    local = {**data, "days": days, "express_days": quota,
             "demand": tuple(data["demand"][2 * n + b] for n in indices for b in (0, 1)),
             "items": tuple({**item, "initial": stock} for item, stock in zip(items, stocks)),
             **{name: data[name][day:] for name in ("regular_capacity", "express_capacity")}}
    model = _build(local, formulation, begin, scheduled, link)
    plan = {name: [list(rows[n]) for n in indices] for name, rows in orders.items()}
    point = model._encode(plan)
    cost = sum(int(c) * int(x) for c, x in zip(model._matrix.cost, point))
    link.outside_cost = total - cost
    plan["objective_value"] = cost
    return model, plan


def _issue(stock, requested):
    leftovers = []
    for quantity in stock:
        sold = min(quantity, requested)
        leftovers.append(quantity - sold)
        requested -= sold
    return leftovers, requested


class ScenarioModel:
    """Retained sparse inventory model with optional indicator fixings."""

    def __init__(self, data, nodes, matrix, native, formulation, stats, stages, scheduled, link):
        self._data, self._nodes, self._matrix, self._native = data, nodes, matrix, native
        self.formulation, self.stats = formulation, stats
        self._stages, self._scheduled, self._link = stages, scheduled, link

    def stage_integer_columns(self):
        """Return the unfixed MIP integer column indices grouped by tree stage."""
        return [list(self._matrix.integer[start:stop])
                for start, stop in zip(self._stages, self._stages[1:])]

    def _evaluate(self, plan):
        if self._link is None:
            return evaluate(self._data, plan)
        exact = self._link.merge(plan)["objective_value"] - self._link.outside_cost
        self._check_subtree_cost(plan, exact)
        return exact

    def lift(self, plan):
        """Return a checked full-tree policy after replacing this linked subtree."""
        if self._link is None:
            raise ValueError("only a linked subtree has a full-tree policy to lift into")
        lifted = self._link.merge(plan)
        self._check_subtree_cost(plan, lifted["objective_value"] - self._link.outside_cost)
        return lifted

    @staticmethod
    def _check_subtree_cost(plan, exact):
        if "objective_value" in plan and (type(plan["objective_value"]) is not int or
                                          plan["objective_value"] != exact):
            raise ValueError(f"subtree objective_value must equal {exact}")

    def indicators(self, plan):
        """Return the supplier and express activation pattern of a checked plan."""
        self._evaluate(plan)
        supplier, express = [], []
        for regular, urgent in zip(plan["regular"], plan["express"]):
            row = [0] * len(self._data["suppliers"])
            for item, quantity in zip(self._data["items"], regular):
                if quantity:
                    row[item["supplier"]] = 1
            supplier.append(row)
            express.append(int(any(urgent)))
        return {"supplier": supplier, "express": express}

    def as_model(self, *, integer=False):
        """Return the unrestricted public :class:`lp_ip_craft.Model`.

        With ``integer=True``, order quantities and pricing and activation
        indicators are integral. Age issuing remains relaxed.
        """
        return self._matrix.native(integer=True) if integer else self._native

    def encode(self, plan):
        """Map a checked integer policy to a model point at the same cost."""
        self._evaluate(plan)
        return self._encode(plan)

    def _encode(self, plan):
        point = array("d", [0.]) * self.stats.columns
        items = self._data["items"]
        carries = [tuple(item["initial"] for item in items)]
        quota = [0]
        for n, node in enumerate(self._nodes):
            day = (n + 1).bit_length() - 1
            carrying = carries[n]
            ordinary, urgent = plan["regular"][n], plan["express"][n]
            grouped = [0] * len(node.supplier)
            morning = []
            for j, item in enumerate(items):
                point[node.regular[j]] = ordinary[j]
                point[node.express[j]] = urgent[j]
                if node.minimum[j] is not None:
                    point[node.minimum[j]] = bool(ordinary[j])
                grouped[item["supplier"]] += ordinary[j]
                source = ((n + 1) >> item["lead"]) - 1
                packs = urgent[j] + (plan["regular"][source][j] if day >= item["lead"] else 0)
                receipts = 0 if self._scheduled is None else self._scheduled[day][j]
                morning.append(carrying[j][:-1] + (carrying[j][-1] + packs * item["pack"] + receipts,))
            for col, cols, quantity, vendor in zip(node.supplier, node.rebates, grouped,
                                                   self._data["suppliers"]):
                point[col] = bool(quantity)
                if cols is not None:
                    point[cols[0]] = quantity >= vendor["threshold"]
                    point[cols[1]] = 0 if point[cols[0]] else quantity
            point[node.urgent] = bool(any(urgent))
            used = quota[n] + int(point[node.urgent])
            if node.quota is not None:
                point[node.quota] = used
            for b, outcome in enumerate(node.outcomes):
                carry = []
                demand = self._data["demand"][2 * n + b]
                for stock, requested, remainder, shortage in zip(morning, demand, outcome.remainder,
                                                                  outcome.shortage):
                    leftovers, requested = _issue(stock, requested)
                    carry.append(tuple(leftovers[1:]) + (0,))
                    if self.formulation == "aggregate" and len(leftovers) > 1:
                        leftovers = (leftovers[0], sum(leftovers[1:]))
                    for col, amount in zip(remainder, leftovers):
                        point[col] = amount
                    point[shortage] = requested
                carries.append(tuple(carry))
                quota.append(used)
        return point

    def decode(self, point, *, tolerance=1e-7):
        """Read whole-pack orders and return their independently replayed cost.

        Raise ValueError if an order is fractional to the given tolerance or
        if replay violates a constraint. The other model columns are ignored.
        """
        if not isfinite(tolerance) or not 0 <= tolerance < 0.5:
            raise ValueError("tolerance must be finite and in [0, 0.5)")
        if len(point) != self.stats.columns:
            raise ValueError("point must have one value per model column")

        def whole(col):
            value = point[col]
            if not isfinite(value) or abs(value - round(value)) > tolerance or round(value) < 0:
                raise ValueError("point contains a nonintegral or negative order quantity")
            return int(round(value))

        plan = {name: [[whole(col) for col in getattr(node, name)] for node in self._nodes]
                for name in ("regular", "express")}
        plan["objective_value"] = self._evaluate(plan)
        return plan

    def _fixings(self, indicators):
        if indicators is None:
            return {}
        if not isinstance(indicators, Mapping) or indicators.keys() - {"supplier", "express"}:
            raise ValueError("fixed_indicators must map 'supplier' and/or 'express' to arrays")
        fixed = {}

        def add(col, value):
            if value is not None:
                if value not in (0, 1):
                    raise ValueError("indicator fixings must be 0, 1 or None")
                fixed[col] = int(value)

        for name, values in indicators.items():
            if len(values) != len(self._nodes):
                raise ValueError(f"fixed {name} indicators must have one row per decision node")
            for node, row in zip(self._nodes, values):
                if name == "express":
                    add(node.urgent, row)
                else:
                    if len(row) != len(node.supplier):
                        raise ValueError("fixed supplier rows must have one entry per supplier")
                    for col, value in zip(node.supplier, row):
                        add(col, value)
        return fixed

    def solve(self, time_limit=60.0, *, method="ipm", fixed_indicators=None, integer=False,
              starting_plan=None, certify=True):
        """Solve an unrestricted or indicator-fixed model on one HiGHS thread.

        Choose ``'ipm'`` (without crossover) or ``'dual'`` for LPs. An integer
        solve accepts an optional checked ``starting_plan`` and uses HiGHS MIP.
        Each supplied indicator is 0, 1, or None (free). Supplier entries are
        indexed by node then supplier and express entries by node. A fixed
        indicator of 1 requires purchasing at least one pack.

        LP bounds are computed with :func:`lp_ip_craft.safe_dual_bound` using
        the available row duals (or zero duals). Pass ``certify=False`` when
        only the relaxed point is needed. Integer solves return no bound.
        The deadline is cooperative and conversion and certification take time.
        """
        start = monotonic()
        if method not in ("ipm", "dual"):
            raise ValueError("method must be 'ipm' or 'dual'")
        if not isfinite(time_limit) or time_limit < 0:
            raise ValueError("time_limit must be finite and nonnegative")
        if starting_plan is not None and not integer:
            raise ValueError("starting_plan is available only for an integer solve")
        fixed = self._fixings(fixed_indicators)
        if any(value > self._matrix.upper[col] for col, value in fixed.items()):
            return SolveResult("infeasible", solve_seconds=monotonic() - start)

        import highspy as hs
        import numpy as np

        def arrays(point):
            def orders(name, width):
                columns = [getattr(node, name) for node in self._nodes]
                return point[np.asarray(columns, dtype=np.int32).reshape(len(self._nodes), width)]

            return dict(regular=orders("regular", len(self._data["items"])),
                        express=orders("express", len(self._data["items"])),
                        supplier_indicators=orders("supplier", len(self._data["suppliers"])),
                        express_indicators=point[np.array([n.urgent for n in self._nodes], dtype=np.int32)])

        matrix = self._matrix
        lower = np.zeros(self.stats.columns)
        upper = np.array(matrix.upper)
        for col, value in fixed.items():
            lower[col] = upper[col] = value
        native = self._native
        duals = None
        objective = None
        highs_seconds = 0.
        highs_limit = 0.
        candidate = {}
        status = "time_limit"
        if monotonic() - start < time_limit:
            h = hs.Highs()

            def accept(result):
                if result == hs.HighsStatus.kError:
                    raise RuntimeError("HiGHS rejected the inventory model or solve options")

            accept(h.setOptionValue("output_flag", False))
            accept(h.setOptionValue("threads", 1))
            accept(h.setOptionValue("parallel", "off"))
            if not integer:
                accept(h.setOptionValue("solver", "ipm" if method == "ipm" else "simplex"))
                if method == "ipm":
                    accept(h.setOptionValue("run_crossover", "off"))
                else:
                    accept(h.setOptionValue("simplex_strategy", 1))
            lp = hs.HighsLp()
            lp.num_col_, lp.num_row_ = self.stats.columns, self.stats.rows
            lp.col_cost_ = np.asarray(matrix.cost)
            lp.col_lower_, lp.col_upper_ = lower, upper
            lp.row_lower_, lp.row_upper_ = np.asarray(matrix.row_lower), np.asarray(matrix.row_upper)
            lp.a_matrix_.format_ = hs.MatrixFormat.kRowwise
            lp.a_matrix_.start_ = np.asarray(matrix.start)
            lp.a_matrix_.index_ = np.asarray(matrix.index)
            lp.a_matrix_.value_ = np.asarray(matrix.value)
            accept(h.passModel(lp))
            if integer:
                cols = np.asarray(matrix.integer)
                accept(h.changeColsIntegrality(len(cols), cols,
                                               np.full(len(cols), hs.HighsVarType.kInteger, dtype=np.uint8)))
            remaining = time_limit - (monotonic() - start)
            if starting_plan is not None and remaining > 0:
                point = np.asarray(self.encode(starting_plan))
                if np.any(point < lower) or np.any(point > upper):
                    raise ValueError("starting_plan violates fixed indicators")
                warm_start = hs.HighsSolution()
                warm_start.col_value = point
                warm_start.value_valid = True
                accept(h.setSolution(warm_start))
                remaining = time_limit - (monotonic() - start)
            if remaining > 0:
                accept(h.setOptionValue("time_limit", remaining))
                highs_limit = remaining
                before = monotonic()
                run_status = h.run()
                highs_seconds = monotonic() - before
                hs_status = hs.HighsModelStatus
                status = {hs_status.kOptimal: "optimal", hs_status.kInfeasible: "infeasible",
                          hs_status.kUnbounded: "unbounded", hs_status.kTimeLimit: "time_limit",
                          hs_status.kIterationLimit: "iteration_limit", hs_status.kMemoryLimit: "memory_limit",
                          hs_status.kSolveError: "error"}.get(h.getModelStatus(), "unknown")
                if run_status == hs.HighsStatus.kError:
                    status = "error"
                solution = h.getSolution()
                primal_feasible = h.getInfo().primal_solution_status == hs.SolutionStatus.kSolutionStatusFeasible
                if status != "error" and solution.value_valid and (status == "optimal" or primal_feasible):
                    candidate = arrays(np.asarray(solution.col_value))
                    objective = h.getObjectiveValue()
                if certify and not integer and status != "error" and solution.dual_valid:
                    duals = solution.row_dual
                del h
        bound = None
        if certify and not integer and status != "infeasible":
            if fixed:
                native = matrix.native(lower=lower, upper=upper)
            if duals is not None and all(isfinite(value) for value in duals):
                # A multiplier of the wrong sign against an infinite row side
                # makes the box-based bound unavailable, even at roundoff scale.
                duals = np.asarray(duals)
                duals[np.isneginf(matrix.row_lower) & (duals > 0)] = 0.
                duals[np.isposinf(matrix.row_upper) & (duals < 0)] = 0.
                bound = safe_dual_bound(native, duals).bound
            if bound is None:
                bound = safe_dual_bound(native, np.zeros(self.stats.rows)).bound
        return SolveResult(status, objective, bound, **candidate, solve_seconds=monotonic() - start,
                           highs_seconds=highs_seconds, highs_limit=highs_limit)


class _StageCore(ScenarioModel):
    def _fixings(self, indicators):
        if indicators is None:
            return {}
        fixed = {}
        for key in ("supplier", "express"):
            rows = indicators[key]
            if len(rows) != (1 << len(self._nodes)) - 1:
                raise ValueError("expected an activation per history")
            for t, node in enumerate(self._nodes):
                start = (1 << t) - 1
                values = rows[start:2 * start + 1]
                cols = node.supplier if key == "supplier" else [node.urgent]
                for j, col in enumerate(cols):
                    data = [v[j] for v in values] if key == "supplier" else values
                    if not all(v in (0, 1) for v in data):
                        raise ValueError("only binary activations can be averaged")
                    fixed[col] = sum(data) / len(data)
        return fixed


class StageProjection:
    """Relax the tree by averaging histories at each depth.

    This model retains one mean order per day and item, with two mean
    outcomes (the smaller and larger demand in each sibling pair). Stock
    is pooled across histories. Indicator fixings apply to daily frequencies,
    not individual decisions. Only the unrestricted bound is global.
    """

    def __init__(self, core):
        self._core = core
        self.stats = core.stats

    def indicators(self, plan):
        """Return checked per-history activations for a frequency re-solve."""
        return self._core.indicators(plan)

    def solve(self, time_limit=10.0, *, method="dual", fixed_indicators=None, certify=True):
        """Return a bound and broadcast average quantities for local repair."""
        from dataclasses import replace

        result = self._core.solve(time_limit, method=method, fixed_indicators=fixed_indicators,
                                  certify=certify)
        if result.regular is None:
            return result
        return replace(result, **{
            name: [v for t, v in enumerate(getattr(result, name)) for _ in range(1 << t)]
            for name in ("regular", "express", "supplier_indicators", "express_indicators")
        })


def build_stages(instance):
    """Project the full scenario tree into one decision per stage in expectation.

    At every age and for each item, average the two groups of residuals
    separately after sorting sibling demand for that item. Both groups see
    the same mean morning stock. Their equally weighted carry becomes the
    next opening inventory. Day-level procurement and capacity inequalities
    are linear and therefore hold for their means, even with order lead
    times. Summing the path quotas gives the expected express usage cap.
    This projection drops cross-history restrictions. Each feasible tree
    maps to a point of the same cost using exact dyadic averages.
    """
    start = monotonic()
    data = _normalize(instance)
    items, days = data["items"], data["days"]
    volumes = [item["pack"] * item["volume"] for item in items]
    groups = [[] for _ in data["suppliers"]]
    for j, item in enumerate(items):
        groups[item["supplier"]].append(j)
    matrix, nodes = _Matrix(), []
    paths = 1 << days
    for t in range(days):
        order = _order_columns(matrix, data, groups, volumes, t, paths)
        regular, express = order[:2]
        count = 1 << t
        start_edge = 2 * (count - 1)
        requests = data["demand"][start_edge:start_edge + 2 * count]
        cold, initial = [], 0
        outcomes = [[], []]
        for j, item in enumerate(items):
            units = data["cold_capacity"] // item["volume"]
            life = len(item["initial"])
            ages = [[] for _ in range(life)]
            constants = [0] * life if t else item["initial"]
            initial += sum(constants) * item["volume"]
            if t:
                for previous in nodes[-1].outcomes:
                    for k, col in enumerate(previous.remainder[j][1:]):
                        ages[k].append((col, 0.5))
            ages[-1].append((express[j], item["pack"]))
            if t >= item["lead"]:
                source = nodes[t - item["lead"]].regular if item["lead"] else regular
                ages[-1].append((source[j], item["pack"]))
            opening = [term for terms in ages for term in terms]
            cold.extend((c, a * item["volume"]) for c, a in opening)
            for side, select in enumerate((min, max)):
                demand = sum(select(requests[q][j], requests[q+1][j])
                             for q in range(0, 2 * count, 2))
                mean = _exact_float(demand) / count
                # Difference of dyadics must itself be exactly representable.
                rhs = _exact_float(sum(constants) * count - demand) / count
                rest = []
                for k, terms in enumerate(ages):
                    cost = (item["expire"] if not k else
                            item["hold"] + (t == days - 1) * item["expire"])
                    col = matrix.column(units, (paths // 2) * cost)
                    matrix.row([(col, 1)] + [(c, -a) for c, a in terms], upper=constants[k])
                    rest.append(col)
                outcomes[side].append(rest)
                lost = matrix.column(mean, (paths // 2) * item["lost"])
                matrix.equality([(c, 1) for c in rest] + [(lost, -1)] +
                                [(c, -a) for c, a in opening], rhs)
        matrix.row(cold, upper=data["cold_capacity"] - initial)
        nodes.append(_Node(*order, None, tuple(_Outcome(a, ()) for a in outcomes)))
    if days:
        matrix.row([(node.urgent, 1) for node in nodes], upper=data["express_days"])
    native = matrix.native()
    stats = ModelStats(days, days * len(items), native.n, native.m, native.nnz, monotonic() - start)
    return StageProjection(_StageCore(data, nodes, matrix, native, "stages", stats, (), None, None))
