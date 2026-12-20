"""Contingent replenishment of perishable inventory on binary scenario trees."""

from collections.abc import Mapping
from dataclasses import dataclass
from itertools import combinations
from math import ceil, floor, isfinite
from random import Random
from time import monotonic

# Scalar replay also runs as standalone source in standard-library deployments.
if __package__:
    from . import _native
else:
    _native = None

__all__ = ["LPStartResult", "LPStartSolve", "LPSubtreeResult", "LPSubtreeSolve",
           "evaluate", "evaluate_batch", "lp_fix_and_optimize", "lp_start", "solve"]


def _integer(value, name, minimum=0):
    if type(value) is not int or value < minimum:
        raise ValueError(f"{name} must be an integer >= {minimum}")
    return value


def _vector(values, length, name):
    result = tuple(values)
    if len(result) != length:
        raise ValueError(f"{name} must have {length} entries")
    return tuple(_integer(value, name) for value in result)


@dataclass(frozen=True)
class _Item:
    initial: tuple
    pack: int
    volume: int
    supplier: int
    lead: int
    minimum: int
    regular: int
    express: int
    hold: int
    expire: int
    lost: int

    @property
    def pack_volume(self):
        return self.pack * self.volume


@dataclass(frozen=True)
class _Supplier:
    fee: int
    threshold: int
    rebate: int


_INSTANCE_KEYS = ("days", "cold_capacity", "regular_capacity", "express_capacity",
                  "express_days", "express_fee", "suppliers", "items", "demand")
_SUPPLIER_KEYS = ("fee", "threshold", "rebate")
_ITEM_KEYS = ("initial", "pack", "volume", "supplier", "lead", "minimum",
              "regular", "express", "hold", "expire", "lost")


def _record(value, keys, name):
    if not isinstance(value, Mapping):
        raise ValueError(f"{name} must be a mapping")
    missing = [key for key in keys if key not in value]
    if missing:
        raise ValueError(f"{name} is missing {', '.join(missing)}")
    return value


def _rows(values, name):
    if isinstance(values, (str, bytes)) or not hasattr(values, "__len__"):
        raise ValueError(f"{name} must be a sequence")
    return values


class _Problem:
    def __init__(self, data):
        data = _record(data, _INSTANCE_KEYS, "instance")
        for name in ("regular_capacity", "express_capacity", "suppliers", "items", "demand"):
            _rows(data[name], name)
        self.days = _integer(data["days"], "days")
        self.nodes = (1 << self.days) - 1
        self.first_final = self.nodes // 2
        self.cold = _integer(data["cold_capacity"], "cold_capacity")
        self.quota = _integer(data["express_days"], "express_days")
        self.express_fee = _integer(data["express_fee"], "express_fee")
        self.caps = tuple(_vector(data[name], self.days, name)
                          for name in ("regular_capacity", "express_capacity"))
        self.suppliers = tuple(_Supplier(*(_integer(s[key], key) for key in _SUPPLIER_KEYS))
                               for s in (_record(s, _SUPPLIER_KEYS, "supplier")
                                         for s in data["suppliers"]))
        items = []
        self.unbounded = False
        for row in data["items"]:
            row = _record(row, _ITEM_KEYS, "item")
            initial = tuple(_rows(row["initial"], "initial"))
            if not initial:
                raise ValueError("initial must contain at least one age bucket")
            item = _Item(_vector(initial, len(initial), "initial"),
                         _integer(row["pack"], "pack", 1),
                         *(_integer(row[key], key) for key in
                           ("volume", "supplier", "lead", "minimum", "regular",
                            "express", "hold", "expire", "lost")))
            if item.supplier >= len(self.suppliers):
                raise ValueError("unknown supplier")
            if not item.volume and item.regular < self.suppliers[item.supplier].rebate:
                # Well defined for evaluate; solve rejects it (unbounded rebate).
                self.unbounded = True
            items.append(item)
        self.items = tuple(items)
        self.width = len(items)
        if len(data["demand"]) != 2 * self.nodes:
            raise ValueError("demand must have two rows per decision node")
        self.demand = tuple(_vector(_rows(d, "demand"), self.width, "demand")
                            for d in data["demand"])
        self.groups = [[] for _ in self.suppliers]
        for i, item in enumerate(items):
            self.groups[item.supplier].append(i)
        self.depth = tuple((node + 1).bit_length() - 1 for node in range(self.nodes))
        self.edge_weight = tuple(1 << (self.days - d - 1) for d in self.depth)
        self.sources = tuple(tuple(((node + 1) >> item.lead) - 1
                                   if item.lead <= self.depth[node] else -1 for item in items)
                             for node in range(self.nodes))
        zero_volume_limit = {}
        for i, item in enumerate(items):
            if not item.volume:
                peak = max((row[i] for row in self.demand), default=0)
                zero_volume_limit[i] = max(
                    item.minimum, self.suppliers[item.supplier].threshold,
                    (peak * self.days + item.pack - 1) // item.pack)
        self.bounds = []
        for mode, caps in enumerate(self.caps):
            by_day = []
            for day, cap in enumerate(caps):
                row = []
                for i, item in enumerate(items):
                    maximum = (min(cap, self.cold) // item.pack_volume
                               if item.volume else zero_volume_limit[i])
                    if mode == 0 and (day + item.lead >= self.days or maximum < item.minimum):
                        maximum = 0
                    if mode == 1 and not self.quota:
                        maximum = 0
                    row.append(maximum)
                by_day.append(tuple(row))
            self.bounds.append(tuple(by_day))

    def order_cost(self, regular, express):
        total = sum(r * item.regular + e * item.express
                    for item, r, e in zip(self.items, regular, express))
        if any(express):
            total += self.express_fee
        for indices, supplier in zip(self.groups, self.suppliers):
            packs = sum(regular[i] for i in indices)
            if packs:
                total += supplier.fee - (packs * supplier.rebate if packs >= supplier.threshold else 0)
        return total


def _consume(stock, demand, item, terminal):
    remainder = []
    for units in stock:
        sold = min(demand, units)
        demand -= sold
        remainder.append(units - sold)
    carry = tuple(remainder[1:]) + (0,)
    cost = (demand * item.lost + remainder[0] * item.expire +
            sum(carry) * (item.hold + item.expire * terminal))
    return carry, cost


def _receive(stock, units):
    return stock[:-1] + (stock[-1] + units,) if units else stock


def _zero(problem):
    return [[[0] * problem.width for _ in range(problem.nodes)] for _ in range(2)]


def _evaluate(problem, orders):
    regular, express = orders
    if not problem.nodes:
        return 0

    todo = [(0, tuple(item.initial for item in problem.items), 0)]
    objective = 0
    while todo:
        node, carry, express_used = todo.pop()
        day = problem.depth[node]
        express_used += bool(any(express[node]))
        if express_used > problem.quota:
            raise ValueError(f"express-day quota exceeded at node {node}")
        for mode, matrix in enumerate(orders):
            volume = sum(q * item.pack_volume for q, item in zip(matrix[node], problem.items))
            if volume > problem.caps[mode][day]:
                raise ValueError(f"order capacity exceeded at node {node}")
        morning = []
        for i, item in enumerate(problem.items):
            current = regular[node][i]
            if current and (current < item.minimum or day + item.lead >= problem.days):
                raise ValueError(f"illegal regular order at node {node}, item {i}")
            source = problem.sources[node][i]
            packs = express[node][i] + (regular[source][i] if source >= 0 else 0)
            morning.append(_receive(carry[i], packs * item.pack))
        if sum(sum(stock) * item.volume for stock, item in zip(morning, problem.items)) > problem.cold:
            raise ValueError(f"cold capacity exceeded at node {node}")
        terminal = node >= problem.first_final
        cost = 2 * problem.order_cost(regular[node], express[node])
        for edge in (2 * node, 2 * node + 1):
            next_carry = []
            for item, stock, demand in zip(problem.items, morning, problem.demand[edge]):
                left, expense = _consume(stock, demand, item, terminal)
                next_carry.append(left)
                cost += expense
            if not terminal:
                todo.append((edge + 1, tuple(next_carry), express_used))
        objective += cost * problem.edge_weight[node]
    return objective


def evaluate(instance, solution):
    """Check the plan and return its integer total path cost.

    Raise ValueError for malformed order matrices, infeasible orders, or
    a supplied objective_value that differs from the recomputed cost. This
    validates policy contents and accepts extra mapping keys.
    """
    return _checked_orders(_Problem(instance), solution)[1]


def _parse_orders(problem, solution):
    if not isinstance(solution, Mapping):
        raise ValueError("solution must be a mapping")
    orders = []
    for mode in ("regular", "express"):
        matrix = solution.get(mode)
        if not isinstance(matrix, (list, tuple)) or len(matrix) != problem.nodes:
            raise ValueError(f"{mode} must contain {problem.nodes} rows")
        rows = []
        for row in matrix:
            if not isinstance(row, (list, tuple)):
                raise ValueError(f"{mode} rows must be sequences of integers")
            rows.append(list(_vector(row, problem.width, mode)))
        orders.append(rows)
    return orders


def _check_objective(supplied, objective):
    if type(supplied) is not int or supplied != objective:
        raise ValueError(f"objective_value must equal {objective}")


def _checked_orders(problem, solution):
    orders = _parse_orders(problem, solution)
    objective = _evaluate(problem, orders)
    if "objective_value" in solution:
        _check_objective(solution["objective_value"], objective)
    return orders, objective


def evaluate_batch(instance, solutions, *, workers=1):
    """Check an iterable of policies and return integer costs in input order.

    Each policy uses the same validation as :func:`evaluate`. The first
    invalid policy raises its usual exception. Workers must be a positive
    integer. Policies outside the native integer range use exact Python replay.
    """
    workers = _integer(workers, "workers", 1)
    return _BatchReplay(_Problem(instance)).evaluate(solutions, workers=workers)


class _BatchReplay:
    def __init__(self, problem):
        self.problem = problem
        self.native = None
        native_type = getattr(_native, "_PerishableBatch", None)
        if native_type is not None:
            try:
                self.native = native_type(problem)
            except (OverflowError, TypeError):
                # PyO3 wraps field conversion failures in TypeError. The
                # problem already passed Python's unbounded integer checks.
                pass

    def evaluate(self, solutions, *, workers=1, allow_infeasible=False):
        workers = _integer(workers, "workers", 1)
        prepared = []
        pending_error = None
        try:
            for solution in solutions:
                try:
                    orders = _parse_orders(self.problem, solution)
                    has_claim = "objective_value" in solution
                    claim = solution["objective_value"] if has_claim else None
                    prepared.append((orders, has_claim, claim))
                except ValueError:
                    if not allow_infeasible:
                        raise
                    prepared.append(None)
        except Exception as error:
            # Resolve the parsed prefix first so the earliest failure wins.
            pending_error = error

        native_orders = [tuple(entry[0]) for entry in prepared if entry is not None]
        if self.native is not None and native_orders:
            native_results = iter(self.native.evaluate(native_orders, min(workers, len(native_orders))))
        else:
            native_results = iter((None, True) for _ in native_orders)
        results = []
        for entry in prepared:
            if entry is None:
                results.append(None)
                continue
            orders, has_claim, claimed = entry
            cost, retry = next(native_results)
            try:
                if retry or (cost is None and not allow_infeasible):
                    cost = _evaluate(self.problem, orders)
                if has_claim and cost is not None:
                    _check_objective(claimed, cost)
            except ValueError:
                if not allow_infeasible:
                    raise
                cost = None
            results.append(cost)
        if pending_error is not None:
            raise pending_error
        return results

    def evaluate_replacements(self, base_orders, candidates, *, workers=1):
        """Check candidates of (mode, node, item, quantity) edits to a checked policy."""
        workers = _integer(workers, "workers", 1)
        if not candidates:
            return []
        if self.native is None:
            outcomes = ((None, True) for _ in candidates)
        else:
            outcomes = self.native.evaluate_replacements(tuple(base_orders), candidates,
                                                         min(workers, len(candidates)))
        return [self._replacement_cost(base_orders, edits) if retry else cost
                for edits, (cost, retry) in zip(candidates, outcomes)]

    def _replacement_cost(self, base_orders, edits):
        orders = [list(matrix) for matrix in base_orders]
        try:
            for mode, node, item, quantity in edits:
                if (type(mode) is not int or not 0 <= mode < 2
                        or type(node) is not int or not 0 <= node < self.problem.nodes
                        or type(item) is not int or not 0 <= item < self.problem.width):
                    return None
                _integer(quantity, "quantity")
                row = list(orders[mode][node])
                row[item] = quantity
                orders[mode][node] = row
            return _evaluate(self.problem, orders)
        except (TypeError, ValueError):
            return None


def _solution(orders, objective):
    return {"regular": orders[0], "express": orders[1], "objective_value": objective}


def _checked_start(problem, starting_plan):
    if problem.unbounded:
        raise ValueError("zero-volume item has a negative rebated price")
    if starting_plan is not None:
        return _checked_orders(problem, starting_plan)
    orders = _zero(problem)
    return orders, _evaluate(problem, orders)


def _report(on_incumbent, orders, objective):
    if on_incumbent is not None:
        on_incumbent(_solution([[row.copy() for row in matrix] for matrix in orders], objective))


class _SearchLimit(Exception):
    pass


def _exact(problem, deadline):
    """Enumerate small trees by conditional states, with a fixed work limit."""
    from functools import lru_cache

    remaining = 25_000

    def tick():
        nonlocal remaining
        remaining -= 1
        if remaining < 0 or monotonic() >= deadline:
            raise _SearchLimit

    @lru_cache(maxsize=24)
    def rows(mode, day):
        capacities = problem.caps[mode][day]
        result = []
        partial = [0] * problem.width

        def extend(i, capacity):
            tick()
            if i == problem.width:
                result.append(tuple(partial))
                return
            item = problem.items[i]
            limit = problem.bounds[mode][day][i]
            if item.volume:
                limit = min(limit, capacity // item.pack_volume)
            partial[i] = 0
            extend(i + 1, capacity)
            minimum = 1 if mode else max(1, item.minimum)
            for qty in range(minimum, limit + 1):
                partial[i] = qty
                extend(i + 1, capacity - qty * item.pack_volume)

        extend(0, capacities)
        return tuple(result)

    @lru_cache(maxsize=8192)
    def best(node, carry, pending, quota):
        day = problem.depth[node]
        terminal = node >= problem.first_final
        record = None
        for regular in rows(0, day):
            arriving = tuple(regular[i] if item.lead == 0 else pending[i][0]
                             for i, item in enumerate(problem.items))
            future = tuple(queue[1:] + (regular[i],) if queue else ()
                           for i, queue in enumerate(pending))
            for express in rows(1, day):
                tick()
                uses_express = any(express)
                if uses_express and quota == 0:
                    continue
                morning = tuple(_receive(carry[i], (arriving[i] + express[i]) * item.pack)
                                for i, item in enumerate(problem.items))
                if sum(sum(stock) * item.volume for stock, item in zip(morning, problem.items)) > problem.cold:
                    continue
                cost = 2 * problem.order_cost(regular, express) * problem.edge_weight[node]
                branches = []
                for edge in (2 * node, 2 * node + 1):
                    next_carry = []
                    for item, stock, demand in zip(problem.items, morning, problem.demand[edge]):
                        left, expense = _consume(stock, demand, item, terminal)
                        next_carry.append(left)
                        cost += expense * problem.edge_weight[node]
                    if not terminal:
                        child = best(edge + 1, tuple(next_carry), future, quota - uses_express)
                        if child is None:
                            break
                        branches.append(child)
                        cost += child[0]
                else:
                    if record is None or cost < record[0]:
                        record = cost, regular, express, tuple(branches)
        return record

    try:
        initial = tuple(item.initial for item in problem.items)
        pending = tuple((0,) * min(item.lead, problem.days) for item in problem.items)
        root = best(0, initial, pending, problem.quota)
    except _SearchLimit:
        return None
    if root is None:
        return None
    orders = _zero(problem)
    stack = [(0, root)]
    while stack:
        node, (_, regular, express, branches) = stack.pop()
        orders[0][node] = list(regular)
        orders[1][node] = list(express)
        stack.extend((2 * node + offset, child) for offset, child in enumerate(branches, 1))
    return orders


@dataclass
class _Edit:
    item: int
    quantity: int
    cost: int
    states: list


class _Incumbent:
    """Cache per-item flows so an order edit only replays affected branches."""

    def __init__(self, problem, orders, objective, deadline):
        self.problem = problem
        self.orders = orders
        self.objective = objective
        self.deadline = deadline
        self.cold = [0] * problem.nodes
        self.costs = [[0] * problem.nodes for _ in problem.items]
        self.stock = [[None] * problem.nodes for _ in problem.items]
        self.volume = [[0] * problem.nodes for _ in orders]
        self.express_suffix = [0] * problem.nodes
        for i, item in enumerate(problem.items):
            self.stock[i][0] = item.initial
            for node in range(problem.nodes):
                if node % 128 == 0:
                    self.check_time()
                morning = _receive(self.stock[i][node], self.arriving(i, node) * item.pack)
                self.stock[i][node] = morning
                self.cold[node] += sum(morning) * item.volume
                self.costs[i][node], outcomes = self.outcomes(i, node, morning)
                if node < problem.first_final:
                    self.stock[i][2 * node + 1:2 * node + 3] = outcomes
        for node in reversed(range(problem.nodes)):
            if node % 128 == 0:
                self.check_time()
            for mode in range(2):
                self.volume[mode][node] = sum(q * item.pack_volume for q, item in
                                              zip(orders[mode][node], problem.items))
            self.express_suffix[node] = self._child_quota(node) + bool(any(orders[1][node]))

    def check_time(self):
        if monotonic() >= self.deadline:
            raise _SearchLimit

    def outcomes(self, i, node, morning):
        p = self.problem
        terminal = node >= p.first_final
        left, first = _consume(morning, p.demand[2 * node][i], p.items[i], terminal)
        right, second = _consume(morning, p.demand[2 * node + 1][i], p.items[i], terminal)
        return (first + second) * p.edge_weight[node], (left, right)

    def arriving(self, i, node):
        source = self.problem.sources[node][i]
        return self.orders[1][node][i] + (self.orders[0][source][i] if source >= 0 else 0)

    def edit(self, mode, node, i, quantity):
        self.check_time()
        p = self.problem
        item = p.items[i]
        change = quantity - self.orders[mode][node][i]
        lead = 0 if mode else item.lead
        first = ((node + 1) << lead) - 1
        last = first + (1 << lead)
        states = []
        cost = 0
        for root in range(first, last):
            stack = [(root, change * item.pack)]
            while stack:
                if len(states) % 128 == 0:
                    self.check_time()
                current, adjustment = stack.pop()
                old = self.stock[i][current]
                new = _receive(old, adjustment) if current == root else adjustment
                if old == new:
                    continue
                expense, outcomes = self.outcomes(i, current, new)
                states.append((current, new, (sum(new) - sum(old)) * item.volume, expense))
                cost += expense - self.costs[i][current]
                if current < p.first_final:
                    for child, carry in enumerate(outcomes, 2 * current + 1):
                        morning = _receive(carry, self.arriving(i, child) * item.pack)
                        stack.append((child, morning))
        return _Edit(i, quantity, cost, states)

    def _child_quota(self, node):
        if node >= self.problem.first_final:
            return 0
        return max(self.express_suffix[2 * node + 1], self.express_suffix[2 * node + 2])

    def _can_activate_express(self, node):
        used = 1 + self._child_quota(node)
        while node:
            node = (node - 1) // 2
            used += bool(any(self.orders[1][node]))
        return used <= self.problem.quota

    def assess(self, mode, node, edits):
        self.check_time()
        p = self.problem
        regular, express = (rows[node] for rows in self.orders)
        previous_row = self.orders[mode][node]
        new_row = previous_row.copy()
        volume = self.volume[mode][node]
        cost = 0
        for edit in edits:
            i, qty = edit.item, edit.quantity
            new_row[i] = qty
            volume += (qty - previous_row[i]) * p.items[i].pack_volume
            cost += edit.cost
        if volume > p.caps[mode][p.depth[node]]:
            return None
        if mode and any(new_row) and not any(previous_row) and not self._can_activate_express(node):
            return None
        if len(edits) == 1:
            if any(self.cold[b] + extra > p.cold for b, _, extra, _ in edits[0].states):
                return None
        else:
            stock_change = {}
            for edit in edits:
                for b, _, extra, _ in edit.states:
                    stock_change[b] = stock_change.get(b, 0) + extra
            if any(self.cold[b] + extra > p.cold for b, extra in stock_change.items()):
                return None
        old_price = p.order_cost(regular, express)
        new_price = p.order_cost(regular if mode else new_row, new_row if mode else express)
        cost += 2 * p.edge_weight[node] * (new_price - old_price)
        return (cost, volume, new_row, tuple(edits))

    def apply(self, mode, node, accepted):
        cost, volume, row, edits = accepted
        activated = mode and bool(any(row)) != bool(any(self.orders[mode][node]))
        self.orders[mode][node] = row
        self.volume[mode][node] = volume
        self.objective += cost
        for edit in edits:
            for b, morning, extra, expense in edit.states:
                self.stock[edit.item][b] = morning
                self.cold[b] += extra
                self.costs[edit.item][b] = expense
        if activated:
            while True:
                self.express_suffix[node] = self._child_quota(node) + bool(any(self.orders[1][node]))
                if node == 0:
                    break
                node = (node - 1) // 2


def _quantities(plan, node, mode, i, limit):
    p = plan.problem
    item = p.items[i]
    old = plan.orders[mode][node][i]
    minimum = 1 if mode else max(1, item.minimum)
    if limit < minimum:
        return (0,) if old else ()
    if limit <= 8:
        return tuple(q for q in (0, *range(minimum, limit + 1)) if q != old)

    lead = 0 if mode else item.lead
    first = ((node + 1) << lead) - 1
    count = 1 << lead
    step = max(1, count // 16)
    targets = []
    for b in range(first, first + count, step):
        available = sum(plan.stock[i][b]) - old * item.pack
        for edge in (2 * b, 2 * b + 1):
            need = p.demand[edge][i] - available
            if need > 0:
                targets.append((need + item.pack - 1) // item.pack)
    candidates = {minimum, old - 1, old + 1, limit, (old + limit) // 2}
    if targets:
        targets.sort()
        candidates.update((targets[0], targets[len(targets) // 2], targets[-1]))
        candidates.add(targets[-1] + 1)
    if mode == 0:
        supplier = p.suppliers[item.supplier]
        sibling_packs = sum(plan.orders[0][node][j] for j in p.groups[item.supplier] if j != i)
        candidates.add(supplier.threshold - sibling_packs)
    valid = {max(minimum, min(q, limit)) for q in candidates if q > 0}
    return tuple(sorted((valid | {0}) - {old}))


def _coordinate(plan, node, mode, i):
    p = plan.problem
    item = p.items[i]
    day = p.depth[node]
    limit = p.bounds[mode][day][i]
    if not limit:
        return
    if item.volume:
        available = p.caps[mode][day] - plan.volume[mode][node]
        limit = min(limit, plan.orders[mode][node][i] + available // item.pack_volume)
    best = None
    for qty in _quantities(plan, node, mode, i, limit):
        candidate = plan.assess(mode, node, (plan.edit(mode, node, i, qty),))
        if candidate is not None and candidate[0] < (best[0] if best else 0):
            best = candidate
    if best is not None:
        plan.apply(mode, node, best)


def _supplier_moves(plan, node, supplier_index):
    """Reprice joint orders including crossings of the supplier rebate threshold."""
    p = plan.problem
    supplier = p.suppliers[supplier_index]
    day = p.depth[node]
    row = plan.orders[0][node]
    indices = [i for i in p.groups[supplier_index] if p.bounds[0][day][i]]
    if len(indices) < 2:
        return
    if not (supplier.fee or supplier.rebate) and not any(row[i] for i in indices):
        return
    alternatives = {}
    current_packs = sum(row[i] for i in indices)
    weight = 2 * p.edge_weight[node]
    for i in indices:
        plan.check_time()
        item = p.items[i]
        limit = p.bounds[0][day][i]
        quantities = set(_quantities(plan, node, 0, i, limit))
        gap = supplier.threshold - current_packs
        midpoint = row[i] + (gap + 1) // 2
        if supplier.rebate and max(1, item.minimum) <= midpoint <= limit and midpoint != row[i]:
            quantities.add(midpoint)
        offers = [plan.edit(0, node, i, qty) for qty in sorted(quantities)]
        offers.sort(key=lambda e: e.cost + weight * item.regular * (e.quantity - row[i]))
        preferred = offers[:2]
        preferred.extend(e for e in offers[2:] if e.quantity in (0, midpoint if supplier.rebate else -1))
        alternatives[i] = preferred
    best = None

    def try_move(edits):
        nonlocal best
        candidate = plan.assess(0, node, edits)
        if candidate is not None and candidate[0] < (best[0] if best else 0):
            best = candidate

    # Bounded per-supplier pairs; the prefix can activate a larger shared order.
    for i, j in combinations(indices, 2):
        for first in alternatives[i]:
            for second in alternatives[j]:
                try_move((first, second))
        if supplier.rebate:
            for edit in alternatives[i]:
                exact = supplier.threshold - current_packs - (edit.quantity - row[i]) + row[j]
                if max(1, p.items[j].minimum) <= exact <= p.bounds[0][day][j] and exact != row[j]:
                    try_move((edit, plan.edit(0, node, j, exact)))
    additions = [next((e for e in alternatives[i] if e.quantity > row[i]), None)
                 for i in indices]
    additions = [edit for edit in additions if edit is not None]
    additions.sort(key=lambda e: e.cost + weight * p.items[e.item].regular * (e.quantity - row[e.item]))
    for size in range(3, min(len(additions), 8) + 1):
        try_move(additions[:size])
    removals = [edit for i in indices for edit in alternatives[i] if edit.quantity == 0]
    if len(removals) >= 3:
        try_move(removals)
    if best is not None:
        plan.apply(0, node, best)


def _improve(plan, random, variant):
    problem = plan.problem
    nodes = list(range(problem.nodes))
    if variant == 1:
        nodes.reverse()
    elif variant > 1:
        random.shuffle(nodes)
    try:
        for sweep in range(8):
            start_cost = plan.objective
            if sweep == 1:
                nodes.reverse()
            elif sweep > 1:
                random.shuffle(nodes)
            for node in nodes:
                plan.check_time()
                for mode in range(2):
                    if mode and not any(plan.orders[1][node]) and not plan._can_activate_express(node):
                        continue
                    indices = (range(problem.width) if (sweep + variant) % 2 == 0
                               else range(problem.width - 1, -1, -1))
                    for i in indices:
                        _coordinate(plan, node, mode, i)
                    if mode == 0:
                        for supplier_index in range(len(problem.suppliers)):
                            _supplier_moves(plan, node, supplier_index)
            if sweep >= 1 and start_cost == plan.objective:
                break
    except _SearchLimit:
        pass


def _restart(problem, incumbent, variant, random):
    if variant <= 2:
        return _zero(problem)
    orders = [[row.copy() for row in matrix] for matrix in incumbent]
    if variant % 3 == 0:
        # Reconsider a supplier's orders and their express substitutes together.
        indices = random.choice(problem.groups)
        for node in range(problem.nodes):
            for i in indices:
                orders[0][node][i] = orders[1][node][i] = 0
    elif variant % 3 == 1:
        # Allow the express quota to move to different days on each path.
        orders[1] = [[0] * problem.width for _ in range(problem.nodes)]
    else:
        # Rebuild purchases within a common subtree.
        depth = random.randrange(min(3, problem.days))
        root = random.randrange((1 << depth) - 1, (2 << depth) - 1)
        for height in range(problem.days - depth):
            first = ((root + 1) << height) - 1
            for node in range(first, first + (1 << height)):
                for matrix in orders:
                    matrix[node] = [0] * problem.width
    return orders


def solve(instance, time_limit=1.0, seed=0, *, starting_plan=None, on_incumbent=None):
    """Return a checked order policy and integer total path cost.

    An optional starting_plan follows the evaluate format. It is checked
    even at time_limit=0. An invalid plan raises ValueError. The returned
    policy is no more expensive than the starting plan, or the zero-order
    policy when no start is provided. Optional search failures retain the
    last checked incumbent. If supplied, on_incumbent receives a copy of the
    initial policy and each strictly better checked policy during the search.

    The time limit is cooperative. Parsing and checking policies can
    extend the elapsed time.
    """
    if isinstance(time_limit, bool) or not isinstance(time_limit, (int, float)):
        raise TypeError("time_limit must be a number of seconds")
    if not isfinite(time_limit) or time_limit < 0:
        raise ValueError("time_limit must be finite and nonnegative")
    start = monotonic()
    problem = _Problem(instance)
    best_orders, best_cost = _checked_start(problem, starting_plan)
    # Each accepted candidate is rechecked with a full, uninterruptible
    # simulation; keep room for one such check before the limit.
    check = monotonic() - start
    reserve = max(min(0.1, 0.02 * time_limit) if problem.nodes * problem.width >= 100 else 0.0,
                  1.2 * check)
    deadline = start + time_limit - reserve
    if on_incumbent is not None:
        _report(on_incumbent, best_orders, best_cost)
    if not problem.nodes or not problem.width or monotonic() >= deadline:
        return _solution(best_orders, best_cost)
    random = Random(seed)

    # Only this optional search is guarded. Instance and starting-plan
    # validation above remain visible to callers.
    try:
        if problem.nodes <= 15 and problem.width <= 5:
            exact = _exact(problem, min(deadline, start + time_limit * 0.3))
            if exact is not None:
                try:
                    exact_cost = _evaluate(problem, exact)
                except ValueError:
                    pass
                else:
                    if exact_cost <= best_cost:
                        if on_incumbent is not None and exact_cost < best_cost:
                            best_orders, best_cost = exact, exact_cost
                            _report(on_incumbent, best_orders, best_cost)
                        return _solution(exact, exact_cost)

        startup = monotonic() - start
        for variant in range(12):
            remaining = deadline - monotonic()
            if remaining <= 0 or (variant and remaining < max(0.02, 2 * startup)):
                break
            if variant:
                orders = _restart(problem, best_orders, variant, random)
                try:
                    objective = _evaluate(problem, orders)
                except ValueError:
                    continue
            else:
                # The local search mutates orders. Keep its working copy
                # separate from the checked fallback.
                orders = [[row.copy() for row in matrix] for matrix in best_orders]
                objective = best_cost
            try:
                plan = _Incumbent(problem, orders, objective, deadline)
            except _SearchLimit:
                break
            _improve(plan, random, variant)
            if plan.objective < best_cost:
                try:
                    checked = _evaluate(problem, orders)
                except ValueError:
                    continue
                if checked == plan.objective:
                    best_orders, best_cost = orders, checked
                    if on_incumbent is not None:
                        _report(on_incumbent, best_orders, best_cost)
    except Exception:
        # A failed improvement cannot invalidate a previously checked policy.
        pass
    return _solution(best_orders, best_cost)


@dataclass(frozen=True)
class LPStartSolve:
    """One LP call, with backend time and end-to-end wall time in seconds."""

    stage: str
    status: str
    requested_seconds: float
    backend_seconds: float | None
    wall_seconds: float
    overrun_seconds: float
    backend_limit_seconds: float | None = None
    error: str | None = None


@dataclass(frozen=True)
class LPStartResult:
    """Checked starting plan and timing for the two optional LP calls."""

    plan: dict
    solves: tuple[LPStartSolve, ...]
    build_seconds: float
    build_error: str | None = None


def _round_group(plan, node, mode, indices, targets, keep_activation):
    problem = plan.problem
    row = plan.orders[mode][node]
    best = None
    lower, upper, preferred = [], [], []

    def consider(edits):
        nonlocal best
        candidate = plan.assess(mode, node, edits)
        if candidate is not None and candidate[0] < (best[0] if best else 0):
            if not keep_activation or any(candidate[2][i] for i in indices) == active:
                best = candidate

    active = keep_activation and any(row[i] for i in indices)

    def item_cost(edit):
        item = problem.items[edit.item]
        price = item.express if mode else item.regular
        return edit.cost + 2 * problem.edge_weight[node] * price * (edit.quantity - row[edit.item])

    for i in indices:
        bound = problem.bounds[mode][problem.depth[node]][i]
        if not bound or not isfinite(targets[i]):
            continue
        minimum = 1 if mode else max(1, problem.items[i].minimum)
        target = min(bound, max(0, targets[i]))
        low = floor(target + 1e-7)
        high = ceil(target - 1e-7)
        low = max(minimum, low) if low else 0
        high = max(minimum, high) if high else 0
        edits = {quantity: plan.edit(mode, node, i, quantity)
                 for quantity in sorted({low, high} - {row[i]})}
        if not edits:
            continue
        for edit in edits.values():
            consider((edit,))
        if low in edits:
            lower.append(edits[low])
        if high in edits:
            upper.append(edits[high])
        preferred.append(min(edits.values(), key=item_cost))

    # Whole bundles and cost-ordered subsets can pay a shared fee, reach a
    # rebate, or fit storage and shipment limits when the whole bundle does not.
    for bundle in (lower, upper):
        if len(bundle) > 1:
            consider(bundle)
    preferred.sort(key=item_cost)
    for size in range(2, len(preferred) + 1):
        consider(preferred[:size])
    if best is not None:
        plan.apply(mode, node, best)


def _repair_lp_orders(problem, checked, point, deadline, threshold, *, keep_activation=False):
    original_orders, original_cost = checked
    if point.regular is None or point.express is None or monotonic() >= deadline:
        return checked
    orders = [[row.copy() for row in matrix] for matrix in original_orders]
    try:
        plan = _Incumbent(problem, orders, original_cost, deadline)
    except _SearchLimit:
        return checked
    try:
        for node in range(problem.nodes):
            plan.check_time()
            # Round the activation first. Below-threshold groups can still be
            # reopened if their rounded order pays for itself in replay.
            for active in (True, False):
                for supplier, indices in enumerate(problem.groups):
                    if bool(point.supplier_indicators[node][supplier] >= threshold) == active:
                        _round_group(plan, node, 0, indices, point.regular[node], keep_activation)
            if point.express_indicators[node] >= threshold:
                _round_group(plan, node, 1, range(problem.width), point.express[node], keep_activation)
        for node in range(problem.nodes):
            plan.check_time()
            if point.express_indicators[node] < threshold:
                _round_group(plan, node, 1, range(problem.width), point.express[node], keep_activation)
    except _SearchLimit:
        pass
    if plan.objective < original_cost:
        try:
            cost = _evaluate(problem, orders)
        except ValueError:
            pass
        else:
            if cost == plan.objective:
                return orders, cost
    return checked


def lp_start(instance, time_limit=10.0, *, model=None, method="ipm", threshold=0.5,
             starting_plan=None, on_incumbent=None):
    """Build a checked order policy from a relaxation and a fixed-activation LP.

    With no supplied model, build the full relaxation for this instance.
    A reusable model from perishable_lp.build must belong to the same instance.
    The optional fallback and callback follow solve's starting_plan and
    on_incumbent formats. Setup, checker calls and HiGHS can overrun the
    cooperative time limit. Pass result.plan to solve as its starting_plan.
    """
    if isinstance(time_limit, bool) or not isinstance(time_limit, (int, float)):
        raise TypeError("time_limit must be a number of seconds")
    if not isfinite(time_limit) or time_limit < 0:
        raise ValueError("time_limit must be finite and nonnegative")
    if not 0 < threshold <= 1:
        raise ValueError("threshold must be in (0, 1]")
    if method not in ("ipm", "dual"):
        raise ValueError("method must be ipm or dual")

    started = monotonic()
    problem = _Problem(instance)
    fallback = _checked_start(problem, starting_plan)
    checked = fallback
    check_seconds = monotonic() - started
    deadline = started + time_limit - max(0.05, 1.5 * check_seconds)
    _report(on_incumbent, *checked)
    if not problem.nodes or not problem.width or monotonic() >= deadline:
        return LPStartResult(_solution(*checked), (), 0.0)

    build_seconds = 0.0
    if model is None:
        if any(not item.volume for item in problem.items):
            return LPStartResult(_solution(*checked), (), 0.0, "LP needs positive item volumes")

        before = monotonic()
        try:
            from .perishable_lp import build

            model = build(instance)
        except (ImportError, RuntimeError, ValueError) as error:
            # The LP also refuses valid instances whose weighted data leave
            # the exact binary64 integer range; keep the checked fallback.
            return LPStartResult(_solution(*checked), (), monotonic() - before, str(error))
        build_seconds = monotonic() - before

    solves = []

    def run(stage, share, **options):
        before = monotonic()
        seconds = share * (deadline - before)
        if seconds <= 0:
            return None
        try:
            result = model.solve(seconds, method=method, certify=False, **options)
        except (ImportError, RuntimeError) as error:
            wall = monotonic() - before
            solves.append(LPStartSolve(stage, "error", seconds, None, wall,
                                       max(0.0, wall - seconds), error=str(error)))
            return None
        wall = monotonic() - before
        solves.append(LPStartSolve(stage, result.status, seconds, result.highs_seconds,
                                   wall, max(0.0, wall - seconds),
                                   backend_limit_seconds=getattr(result, "highs_limit", None)))
        return result

    def accept(candidate):
        nonlocal checked
        if candidate[1] < checked[1]:
            checked = candidate
            _report(on_incumbent, *checked)

    point = run("relaxation", 0.55)
    if point is not None and point.regular is not None and point.express is not None:
        before = monotonic()
        rounded = _repair_lp_orders(problem, fallback, point, (before + deadline) / 2, threshold)
        accept(rounded)
        del point
        if monotonic() < deadline:
            fixed = model.indicators(_solution(*rounded))
            point = run("fixed_indicators", 0.65, fixed_indicators=fixed)
            if point is not None:
                accept(_repair_lp_orders(problem, rounded, point, deadline, threshold,
                                         keep_activation=True))
    return LPStartResult(_solution(*checked), tuple(solves), build_seconds)


@dataclass(frozen=True)
class LPSubtreeSolve:
    """A fixed-link subtree MIP, with times in seconds and checked cost."""

    root: int
    status: str
    requested_seconds: float
    backend_limit_seconds: float | None
    backend_seconds: float | None
    build_seconds: float
    solve_seconds: float
    wall_seconds: float
    overrun_seconds: float
    checked_objective: int | None
    improved: bool
    error: str | None = None


@dataclass(frozen=True)
class LPSubtreeResult:
    """Best checked policy and the trace of optional subtree solves."""

    plan: dict
    solves: tuple[LPSubtreeSolve, ...]
    error: str | None = None


def _whole_lp_orders(result):
    def whole(value):
        if not isfinite(value):
            raise ValueError("MIP returned a nonfinite order quantity")
        quantity = round(value)
        if abs(value - quantity) > 1e-6 or quantity < 0:
            raise ValueError("MIP returned a fractional or negative order quantity")
        return int(quantity)

    return {name: [[whole(value) for value in row] for row in matrix]
            for name, matrix in (("regular", result.regular), ("express", result.express))}


def lp_fix_and_optimize(instance, starting_plan, time_limit=10.0, *, seed=0, subtree_days=3,
                        max_subtrees=12, on_incumbent=None):
    """Improve a checked policy by reoptimizing disjoint terminal subtrees.

    Only orders within a selected subtree may change. The incumbent fixes
    the incoming stock, pending receipts, remaining express quota and
    outside orders. Every MIP is warm-started and receives at most one fifth
    of the remaining time. Only a strictly better policy that passes exact
    replay replaces the incumbent. The time limit is cooperative.
    """
    if isinstance(time_limit, bool) or not isinstance(time_limit, (int, float)):
        raise TypeError("time_limit must be a number of seconds")
    if not isfinite(time_limit) or time_limit < 0:
        raise ValueError("time_limit must be finite and nonnegative")
    subtree_days = _integer(subtree_days, "subtree_days", 1)
    max_subtrees = _integer(max_subtrees, "max_subtrees")

    started = monotonic()
    problem = _Problem(instance)
    orders, cost = _checked_orders(problem, starting_plan)
    incumbent = _solution(orders, cost)
    check_seconds = monotonic() - started
    deadline = started + time_limit - max(0.05, 1.5 * check_seconds)
    _report(on_incumbent, orders, cost)
    if not problem.nodes or not problem.width or not max_subtrees or monotonic() >= deadline:
        return LPSubtreeResult(incumbent, ())
    if any(not item.volume for item in problem.items):
        return LPSubtreeResult(incumbent, (), "LP needs positive item volumes")
    try:
        from .perishable_lp import build_subtree
    except ImportError as error:
        return LPSubtreeResult(incumbent, (), str(error))

    depth = max(0, problem.days - subtree_days)
    roots = range((1 << depth) - 1, (2 << depth) - 1)
    selected = Random(seed).sample(roots, min(max_subtrees, len(roots)))
    solves = []
    build_reserve = check_seconds
    for root in selected:
        before = monotonic()
        if deadline - before <= build_reserve + 5 * max(0.025, check_seconds):
            break
        try:
            model, subtree_start = build_subtree(instance, root, incumbent)
        except (ImportError, RuntimeError, ValueError) as error:
            return LPSubtreeResult(incumbent, tuple(solves), str(error))
        solve_started = monotonic()
        build_seconds = solve_started - before
        build_reserve = max(build_reserve, build_seconds)
        request = (deadline - solve_started) / 5
        if request <= 0:
            break

        error_message = None
        checked = None
        backend_limit = backend_seconds = None
        try:
            result = model.solve(request, integer=True, starting_plan=subtree_start, certify=False)
        except (ImportError, RuntimeError, ValueError) as error:
            solve_seconds = monotonic() - solve_started
            status = "error"
            error_message = str(error)
        else:
            solve_seconds = monotonic() - solve_started
            status = result.status
            backend_limit = result.highs_limit
            backend_seconds = result.highs_seconds
            if result.regular is not None and result.express is not None:
                try:
                    local = _whole_lp_orders(result)
                    if any(local[mode] != subtree_start[mode] for mode in local):
                        checked = model.lift(local)
                except ValueError as error:
                    error_message = str(error)

        objective = None if checked is None else checked["objective_value"]
        improved = objective is not None and objective < incumbent["objective_value"]
        if improved:
            incumbent = checked
            _report(on_incumbent, (checked["regular"], checked["express"]), objective)
        solves.append(LPSubtreeSolve(root, status, request, backend_limit, backend_seconds,
                                    build_seconds, solve_seconds, monotonic() - before,
                                    max(0.0, solve_seconds - request), objective, improved,
                                    error_message))
        if status == "error":
            break
    return LPSubtreeResult(incumbent, tuple(solves))
