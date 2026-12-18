"""Generated MIPs with a feasible construction and known block semantics."""

from __future__ import annotations

import math
import random
from dataclasses import dataclass

from lp_ip_craft import Model
from lp_ip_craft.neighbourhood import Blocks

if __package__:
    from .inventory_challenger import Inventory
else:
    from inventory_challenger import Inventory


@dataclass(frozen=True)
class Case:
    model: Model
    blocks: Blocks
    start: tuple[float, ...]
    metadata: object = None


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

    def case(self, groups, metadata=None):
        model = Model(objective=self.cost, kinds=self.kinds, lower=[0] * len(self.cost),
                      upper=self.upper, indptr=self.indptr, indices=self.indices, values=self.values,
                      row_lower=self.row_lower, row_upper=self.row_upper)
        return Case(model, Blocks(model, groups), tuple(self.start), metadata)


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
    cells = [[] for _ in range(items)]
    production_cost = [[] for _ in range(items)]
    for item in range(items):
        last_inventory = None
        for period, quantity in enumerate(demand[item]):
            unit_cost = rng.randint(1, 6)
            production = form.column(unit_cost, start=quantity)
            production_cost[item].append(unit_cost)
            setup = form.column(setup_cost[item], binary=True, start=int(quantity > 0))
            inventory = form.column(holding_cost[item], upper=0 if period == periods - 1 else math.inf)
            cells[item].append((production, setup, inventory))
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
    metadata = Inventory(
        tuple(map(tuple, demand)), tuple(setup_time), tuple(setup_cost), tuple(holding_cost),
        tuple(processing_time), tuple(capacity), tuple(map(tuple, production_cost)),
        tuple(map(tuple, cells)), (0,) * items,
    )
    return form.case(groups, metadata=metadata)


@dataclass(frozen=True)
class FacilityData:
    opening: tuple[int, ...]
    opening_costs: tuple[int, ...]
    capacities: tuple[int, ...]
    demands: tuple[int, ...]
    assignments: tuple[tuple[tuple[int, int, int], ...], ...]
    coordinates: tuple[tuple[int, int], ...]
    profile: str


def facility_location(seed: int, sites: int, customers: int, *, stratum: str = "dispersed") -> Case:
    """Capacitated location with geographically sparse, splittable demand."""
    if stratum not in ("dispersed", "clustered", "tight"):
        raise ValueError(f"unsupported facility stratum: {stratum}")
    rng, form = random.Random(seed), _Builder()
    site_xy = [(rng.randrange(100), rng.randrange(100)) for _ in range(sites)]
    customer_xy = [(rng.randrange(100), rng.randrange(100)) for _ in range(customers)]
    if stratum == "clustered":
        centers = [(20, 20), (20, 80), (80, 20), (80, 80)]

        def cluster_point():
            x, y = rng.choice(centers)
            return x + rng.randrange(-10, 11), y + rng.randrange(-10, 11)

        site_xy = [cluster_point() for _ in site_xy]
        customer_xy = [cluster_point() for _ in customer_xy]
    opening_costs = [rng.randint(50, 140) for _ in site_xy]
    opening = [form.column(cost, binary=True, start=1) for cost in opening_costs]
    demands, assignments, capacities = [], [], []
    capacity_rows = [[] for _ in site_xy]
    base_load = [0] * sites
    for x, y in customer_xy:
        demand = rng.randint(3, 14)
        costs = [1 + round(math.hypot(x - xx, y - yy)) for xx, yy in site_xy]
        closest = sorted(range(sites), key=costs.__getitem__)[:min(sites, 12)]
        chosen = min(closest, key=lambda site: (base_load[site] + costs[site], site))
        base_load[chosen] += demand
        balance = []
        assignments.append([])
        demands.append(demand)
        for site in closest:
            flow = form.column(costs[site], upper=demand, start=demand if site == chosen else 0)
            balance.append((flow, 1))
            assignments[-1].append((site, flow, costs[site]))
            capacity_rows[site].append((flow, 1))
            form.row([(flow, 1), (opening[site], -demand)], up=0)
        form.row(balance, lo=demand, up=demand)
    nominal = max(10, 3 * sum(base_load) // (2 * sites))
    for site, terms in enumerate(capacity_rows):
        cap = max(base_load[site], rng.randint(nominal, 2 * nominal))
        if stratum == "tight":
            cap = base_load[site] + max(1, math.ceil(base_load[site] / 12))
        capacities.append(cap)
        form.row([*terms, (opening[site], -cap)], up=0)
    group_size = max(1, sites // 12)
    # Spatial blocks keep neighbouring sites available in the same sub-MIP.
    ordered = sorted(range(sites), key=lambda site: site_xy[site])
    metadata = FacilityData(
        tuple(opening), tuple(opening_costs), tuple(capacities), tuple(demands),
        tuple(map(tuple, assignments)), tuple(site_xy), stratum,
    )
    return form.case([[opening[site] for site in ordered[i:i + group_size]]
                      for i in range(0, sites, group_size)], metadata)


def network_design(seed: int, nodes: int, commodities: int, *, stratum="source") -> Case:
    """Multi-commodity flow with shared capacities and fixed charges on directed arcs."""
    degree = {"source": 3, "sparse": 1, "dense": 6, "tight_cut": 3}[stratum]
    if nodes < 2:
        raise ValueError("require at least two nodes")
    rng, form = random.Random(seed), _Builder()
    arcs = [(node, (node + 1) % nodes) for node in range(nodes)]
    present = set(arcs)
    for node in range(nodes):
        candidates = [target for target in range(nodes) if target != node and (node, target) not in present]
        if stratum == "tight_cut":
            candidates = [target for target in candidates if (node < nodes // 2) == (target < nodes // 2)]
        arcs.extend((node, target) for target in rng.sample(candidates, min(degree, len(candidates))))
    output = [[] for _ in arcs]
    load = [0] * len(arcs)
    opening_costs = [rng.randint(20, 90) for _ in arcs]
    opened = [form.column(cost, binary=True, start=int(arc < nodes))
              for arc, cost in enumerate(opening_costs)]
    flow_costs = [[] for _ in arcs]
    demands = []
    for _ in range(commodities):
        source, sink = rng.sample(range(nodes), 2)
        quantity = rng.randint(2, 12)
        demands.append((source, sink, quantity))
        path = {(source + step) % nodes for step in range((sink - source) % nodes)}
        balance = [[] for _ in range(nodes)]
        for index, (tail, head) in enumerate(arcs):
            used = quantity if index in path else 0
            cost = rng.randint(1, 8)
            flow = form.column(cost, upper=quantity, start=used)
            flow_costs[index].append(cost)
            load[index] += used
            output[index].append((flow, 1))
            balance[tail].append((flow, 1))
            balance[head].append((flow, -1))
        for node, row in enumerate(balance):
            rhs = quantity if node == source else -quantity if node == sink else 0
            form.row(row, lo=rhs, up=rhs)
    groups = [[] for _ in range(nodes)]
    capacities = []
    for index, row in enumerate(output):
        capacity = max(load[index], rng.randint(10, 25 + commodities))
        if stratum == "tight_cut" and ((arcs[index][0] < nodes // 2) != (arcs[index][1] < nodes // 2)):
            capacity = max(1, load[index])
        capacities.append(capacity)
        form.row([*row, (opened[index], -capacity)], up=0)
        groups[arcs[index][0]].append(opened[index])
    group_size = max(1, nodes // 15)
    return form.case([[col for group in groups[i:i + group_size] for col in group]
                      for i in range(0, nodes, group_size)],
                     {"nodes": nodes, "arcs": arcs, "opening": opened, "capacity": capacities,
                      "demands": demands, "flow": [[col for col, _ in row] for row in output],
                      "opening_costs": opening_costs, "flow_costs": flow_costs})
