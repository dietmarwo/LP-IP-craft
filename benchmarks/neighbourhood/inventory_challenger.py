"""Generated capacitated lot sizing with per-period setup and zero terminal stock."""

from dataclasses import dataclass
import math
import time

VARIANTS = ("L1_FIXED", "L1", "L2", "L3")


@dataclass(frozen=True)
class Inventory:
    demand: tuple
    setup_time: tuple
    setup_cost: tuple
    holding_cost: tuple
    processing_time: tuple
    capacity: tuple
    production_cost: tuple
    cells: tuple
    initial_stock: tuple


def validate(case, point):
    """Recompute balances, setup links, capacity and original cost from the instance."""
    data = case.metadata
    if len(point) != case.model.n or not all(map(math.isfinite, point)):
        return None
    load = [0.0] * len(data.capacity)
    costs = []
    tolerance = 1e-6
    for item, row in enumerate(data.cells):
        previous = data.initial_stock[item]
        remaining = sum(data.demand[item])
        for period, (production, setup, inventory) in enumerate(row):
            quantity, opened, stock = point[production], point[setup], point[inventory]
            if min(quantity, stock) < -tolerance or min(abs(opened), abs(opened - 1)) > tolerance:
                return None
            setup_duration = data.setup_time[item]
            unit_duration = data.processing_time[item]
            big_m = min(remaining, max(0, data.capacity[period] - setup_duration) // unit_duration)
            if quantity > big_m * opened + tolerance:
                return None
            demand = data.demand[item][period]
            if abs(previous + quantity - demand - stock) > tolerance:
                return None
            previous = stock
            remaining -= demand
            load[period] += quantity * unit_duration + opened * setup_duration
            costs.extend((quantity * data.production_cost[item][period],
                          opened * data.setup_cost[item], stock * data.holding_cost[item]))
        if abs(previous) > tolerance:
            return None
    if any(used > capacity + tolerance for used, capacity in zip(load, data.capacity)):
        return None
    return math.fsum(costs)


def _restrict(data, point, items, first, end, label):
    selected_items = set(items)
    active = []
    fixed = {}
    for item, row in enumerate(data.cells):
        for period, (production, setup, inventory) in enumerate(row):
            if item in selected_items and first <= period < end:
                active.append(setup)
            else:
                fixed[production] = point[production]
                fixed[inventory] = point[inventory]
    return label, tuple(active), fixed


def _around(period, width, periods):
    start = min(max(0, period - width // 2), periods - width)
    return start, start + width


def _competing(data, point, item, first, end, count):
    def score(other):
        resource_load = 0.0
        transitions = 0.0
        for period in range(first, end):
            production, setup, inventory = data.cells[other][period]
            resource_load += (point[production] * data.processing_time[other]
                              + point[setup] * data.setup_time[other]) / max(1, data.capacity[period])
            prior_stock = (point[data.cells[other][period - 1][2]] if period
                           else data.initial_stock[other])
            transitions += abs(point[inventory] - prior_stock) + point[setup]
        return resource_load, transitions

    rivals = sorted((other for other in range(len(data.cells)) if other != item),
                    key=lambda other: (*score(other), -other), reverse=True)
    return (item, *rivals[:count - 1])


def neighborhoods(case, point, variant, rng, sweep, deadline):
    """Keep all original equations and commit the complement to the last checked point.

    L1 advances by the interior width, so adjacent tail/head periods remain
    open for reconsideration. The full-model solve in each slice supplies a
    feasible continuation of each committed prefix, including its end stock.
    """
    if variant not in VARIANTS:
        raise ValueError(f"unknown inventory neighborhood {variant}")
    data = case.metadata
    periods = len(data.capacity)
    items = range(len(data.cells))
    width = min(4, periods)
    if variant in ("L1", "L1_FIXED"):
        step = max(1, width - 2) if variant == "L1" else width
        starts = range(0, periods, step)
        for first in starts:
            if time.monotonic() >= deadline:
                return
            end = min(periods, first + width)
            yield _restrict(data, point, items, first, end, variant)
            if end == periods:
                break
        return

    pressure = [sum(point[row[p][0]] * data.processing_time[i]
                    + point[row[p][1]] * data.setup_time[i]
                    for i, row in enumerate(data.cells)) / max(1, capacity)
                for p, capacity in enumerate(data.capacity)]
    anchors = []
    for item, row in enumerate(data.cells):
        for period, (_, setup, stock) in enumerate(row):
            if point[setup] <= 0.5:
                continue
            previous = (point[row[period - 1][2]] if period else data.initial_stock[item])
            cost = data.setup_cost[item]
            priority = (pressure[period], abs(point[stock] - previous), cost) if variant == "L2" else (cost,)
            anchors.append((priority, item, period))
    seen = set()
    for index, (_, item, period) in enumerate(sorted(anchors, reverse=True)):
        if time.monotonic() >= deadline:
            return
        first, end = _around(period, width, periods)
        if variant == "L3" and (index + sweep) % 2 == 0:
            selected, first, end, label = (item,), 0, periods, "L3_ITEM"
        elif variant == "L3":
            selected, label = items, "L3_PERIOD"
        else:
            selected = _competing(data, point, item, first, end, max(2, len(items) // 4))
            label = "L2_CAPACITY"
        key = tuple(sorted(selected)), first, end
        if key not in seen:
            seen.add(key)
            yield _restrict(data, point, selected, first, end, label)
