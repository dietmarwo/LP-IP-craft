"""Generated MIPs with a feasible construction and known block semantics."""

from __future__ import annotations

import math
import random
from dataclasses import dataclass

from lp_ip_craft import Model
from lp_ip_craft.neighbourhood import Blocks


@dataclass(frozen=True)
class Case:
    model: Model
    blocks: Blocks
    start: tuple[float, ...]


class _Builder:
    def __init__(self):
        self.cost = []
        self.kinds = []
        self.upper = []
        self.start = []
        self.indptr = [0]
        self.indices = []
        self.values = []
        self.row_lower = []
        self.row_upper = []

    def column(self, cost, *, upper=math.inf, binary=False, start=0):
        col = len(self.cost)
        self.cost.append(cost)
        self.kinds.append("binary" if binary else "continuous")
        self.upper.append(1 if binary else upper)
        self.start.append(start)
        return col

    def row(self, terms, *, lo=-math.inf, up=math.inf):
        for col, coef in sorted(terms):
            if coef:
                self.indices.append(col)
                self.values.append(coef)
        self.indptr.append(len(self.indices))
        self.row_lower.append(lo)
        self.row_upper.append(up)

    def case(self, groups):
        model = Model(objective=self.cost, kinds=self.kinds, lower=[0] * len(self.cost),
                      upper=self.upper, indptr=self.indptr, indices=self.indices, values=self.values,
                      row_lower=self.row_lower, row_upper=self.row_upper)
        return Case(model, Blocks(model, groups), tuple(self.start))


def lot_sizing(seed: int, items: int, periods: int) -> Case:
    """Multi-item production and inventory, with setup costs and capacity time."""
    rng, form = random.Random(seed), _Builder()
    demand = [[rng.choices(range(10), [6] + [1] * 9)[0] for _ in range(periods)]
              for _ in range(items)]
    setup_time = [rng.randint(2, 8) for _ in range(items)]
    setup_cost = [rng.randint(18, 65) for _ in range(items)]
    holding_cost = [rng.randint(1, 4) for _ in range(items)]
    processing_time = [rng.randint(1, 3) for _ in range(items)]
    capacity = []
    for period in range(periods):
        required = sum(processing_time[i] * demand[i][period] + setup_time[i]
                       for i in range(items) if demand[i][period])
        capacity.append(required + max(6, required // 9))
    groups = [[] for _ in range(periods)]
    capacity_rows = [[] for _ in range(periods)]
    for item in range(items):
        last_inventory = None
        for period, quantity in enumerate(demand[item]):
            production = form.column(rng.randint(1, 6), start=quantity)
            setup = form.column(setup_cost[item], binary=True, start=int(quantity > 0))
            inventory = form.column(holding_cost[item], upper=0 if period == periods - 1 else math.inf)
            groups[period].append(setup)
            max_production = min(sum(demand[item][period:]),
                                 max(0, capacity[period] - setup_time[item]) // processing_time[item])
            form.row([(production, 1), (setup, -max_production)], up=0)
            balance = [(production, 1), (inventory, -1)]
            if last_inventory is not None:
                balance.append((last_inventory, 1))
            form.row(balance, lo=quantity, up=quantity)
            capacity_rows[period].extend([(production, processing_time[item]), (setup, setup_time[item])])
            last_inventory = inventory
    for terms, cap in zip(capacity_rows, capacity):
        form.row(terms, up=cap)
    return form.case(groups)


def facility_location(seed: int, sites: int, customers: int) -> Case:
    """Capacitated location with geographically sparse, splittable demand."""
    rng, form = random.Random(seed), _Builder()
    site_xy = [(rng.randrange(100), rng.randrange(100)) for _ in range(sites)]
    customer_xy = [(rng.randrange(100), rng.randrange(100)) for _ in range(customers)]
    opening = [form.column(rng.randint(50, 140), binary=True, start=1) for _ in site_xy]
    capacity_rows = [[] for _ in site_xy]
    base_load = [0] * sites
    for x, y in customer_xy:
        demand = rng.randint(3, 14)
        costs = [1 + round(math.hypot(x - xx, y - yy)) for xx, yy in site_xy]
        closest = sorted(range(sites), key=costs.__getitem__)[:min(sites, 12)]
        chosen = min(closest, key=lambda site: (base_load[site] + costs[site], site))
        base_load[chosen] += demand
        balance = []
        for site in closest:
            flow = form.column(costs[site], upper=demand, start=demand if site == chosen else 0)
            balance.append((flow, 1))
            capacity_rows[site].append((flow, 1))
            form.row([(flow, 1), (opening[site], -demand)], up=0)
        form.row(balance, lo=demand, up=demand)
    nominal = max(10, 3 * sum(base_load) // (2 * sites))
    for site, terms in enumerate(capacity_rows):
        cap = max(base_load[site], rng.randint(nominal, 2 * nominal))
        form.row([*terms, (opening[site], -cap)], up=0)
    group_size = max(1, sites // 12)
    # Spatial blocks keep neighbouring sites available in the same sub-MIP.
    ordered = sorted(range(sites), key=lambda site: site_xy[site])
    return form.case([opening[site] for site in ordered[i:i + group_size]]
                     for i in range(0, sites, group_size))


def network_design(seed: int, nodes: int, commodities: int) -> Case:
    """Multi-commodity flow with shared capacities and fixed charges on directed arcs."""
    if nodes < 2:
        raise ValueError("require at least two nodes")
    rng, form = random.Random(seed), _Builder()
    arcs = [(node, (node + 1) % nodes) for node in range(nodes)]
    present = set(arcs)
    for node in range(nodes):
        candidates = [target for target in range(nodes) if target != node and (node, target) not in present]
        arcs.extend((node, target) for target in rng.sample(candidates, min(3, len(candidates))))
    output = [[] for _ in arcs]
    load = [0] * len(arcs)
    opened = [form.column(rng.randint(20, 90), binary=True, start=int(arc < nodes))
              for arc in range(len(arcs))]
    for _ in range(commodities):
        source, sink = rng.sample(range(nodes), 2)
        quantity = rng.randint(2, 12)
        path = {(source + step) % nodes for step in range((sink - source) % nodes)}
        balance = [[] for _ in range(nodes)]
        for index, (tail, head) in enumerate(arcs):
            used = quantity if index in path else 0
            flow = form.column(rng.randint(1, 8), upper=quantity, start=used)
            load[index] += used
            output[index].append((flow, 1))
            balance[tail].append((flow, 1))
            balance[head].append((flow, -1))
        for node, row in enumerate(balance):
            rhs = quantity if node == source else -quantity if node == sink else 0
            form.row(row, lo=rhs, up=rhs)
    groups = [[] for _ in range(nodes)]
    for index, row in enumerate(output):
        capacity = max(load[index], rng.randint(10, 25 + commodities))
        form.row([*row, (opened[index], -capacity)], up=0)
        groups[arcs[index][0]].append(opened[index])
    group_size = max(1, nodes // 15)
    return form.case([col for group in groups[i:i + group_size] for col in group]
                     for i in range(0, nodes, group_size))
