"""Restricted opening neighborhoods for deterministic split-demand facility location."""

from __future__ import annotations

import math
import time

from generators import FacilityData

CONTRACT = "deterministic_capacitated_facility_location_sparse_split_demand"
VARIANTS = ("F1", "F1_NEAREST", "F1_RANDOM", "F2", "F3", "F3_GEO")


def validate(case, point):
    """Verify demand, capacity, variable bounds and full cost from domain data."""
    data = case.metadata
    tolerance = 1e-6
    if not isinstance(data, FacilityData) or len(point) != case.model.n:
        return None
    if not all(math.isfinite(value) for value in point):
        return None
    opened = [point[col] for col in data.opening]
    if any(min(abs(value), abs(value - 1)) > tolerance for value in opened):
        return None
    objective = sum(cost * value for cost, value in zip(data.opening_costs, opened))
    loads = [0.0] * len(opened)
    for demand, arcs in zip(data.demands, data.assignments):
        assigned = 0.0
        for site, col, cost in arcs:
            flow = point[col]
            if flow < -tolerance or flow > demand * opened[site] + tolerance:
                return None
            assigned += flow
            loads[site] += flow
            objective += flow * cost
        if abs(assigned - demand) > tolerance:
            return None
    if any(load > cap * value + tolerance
           for load, cap, value in zip(loads, data.capacities, opened)):
        return None
    return objective


def prepare(case, variant, deadline, backend):
    if variant not in ("F3", "F3_GEO") or time.monotonic() >= deadline:
        return None
    solver = backend(case.model, mip=False)
    try:
        opening = case.metadata.opening
        remaining = deadline - time.monotonic()
        if remaining <= 0:
            return None
        result = solver.solve(min(remaining, max(0.1, 0.20 * remaining)))
        if result.status == "optimal" and result.x is not None:
            return tuple(result.x[col] for col in opening)
        return None
    finally:
        solver.close()


def _nearest(data, anchor, eligible):
    return sorted(eligible, key=lambda site: (math.dist(data.coordinates[anchor],
                                                        data.coordinates[site]), site))


def _flow_state(data, point):
    served = [[] for _ in data.opening]
    loads = [0.0] * len(data.opening)
    for arcs in data.assignments:
        eligible = {site: cost for site, _, cost in arcs}
        for site, col, cost in arcs:
            flow = point[col]
            if flow > 1e-6:
                served[site].append((flow, cost, eligible))
                loads[site] += flow
    return served, loads


def _substitutes(data, served, loads, opened, closed, anchors, deadline):
    """Rank by greedy residual routing shortfall, then cost of that routing."""
    anchor_set = set(anchors)
    displaced = sorted((entry for site in anchors for entry in served[site]),
                       key=lambda entry: (len(entry[2]), -entry[0]))
    incumbent_slack = {site: max(0.0, data.capacities[site] - loads[site])
                       for site in opened if site not in anchor_set}
    scores = []
    for candidate in closed:
        if time.monotonic() >= deadline:
            break
        slack = {**incumbent_slack, candidate: data.capacities[candidate]}
        unserved = 0.0
        regret = data.opening_costs[candidate]
        for amount, current_cost, costs in displaced:
            alternatives = sorted((cost, site) for site, cost in costs.items()
                                  if slack.get(site, 0) > 1e-6)
            for cost, site in alternatives:
                flow = min(amount, slack[site])
                amount -= flow
                slack[site] -= flow
                regret += (cost - current_cost) * flow
                if amount <= 1e-6:
                    break
            unserved += amount
        scores.append((unserved, regret, -slack[candidate], candidate))
    return [candidate for _, _, _, candidate in sorted(scores)]


def neighborhoods(case, point, variant, rng, sweep, deadline, *, prepared=None):
    data = case.metadata
    if variant not in VARIANTS or not isinstance(data, FacilityData):
        raise ValueError("unsupported split-demand facility neighborhood")
    if variant in ("F3", "F3_GEO"):
        if prepared is None:
            return
        size = min(len(data.opening), 10)
        ranked = sorted(range(len(data.opening)), key=lambda site: (
            -abs(prepared[site] - point[data.opening[site]])
            -0.5 * min(prepared[site], 1 - prepared[site]), site,
        ))
        for offset in range(0, min(len(ranked), 40), max(1, size // 2)):
            if time.monotonic() >= deadline:
                return
            start = (offset + sweep * max(1, size // 2)) % len(ranked)
            active = (ranked[start:] + ranked[:start])[:size]
            if variant == "F3_GEO":
                active = _nearest(data, active[0], range(len(data.opening)))[:size]
            yield variant, tuple(data.opening[site] for site in active)
        return

    opened = [site for site, col in enumerate(data.opening) if point[col] > 0.5]
    closed = [site for site, col in enumerate(data.opening) if point[col] <= 0.5]
    served, loads = _flow_state(data, point)
    ranked = sorted(opened, key=lambda site: (-data.opening_costs[site],
                                             loads[site] / data.capacities[site], site))
    if ranked:
        offset = sweep * 8 % len(ranked)
        ranked = ranked[offset:] + ranked[:offset]
    for anchor in ranked[:8]:
        if time.monotonic() >= deadline:
            return
        if variant == "F1_RANDOM":
            candidates = rng.sample(closed, min(len(closed), 3))
        elif variant == "F1_NEAREST":
            candidates = _nearest(data, anchor, closed)[:3]
        else:
            candidates = _substitutes(data, served, loads, opened, closed,
                                      (anchor,), deadline)[:3]
        anchor_col = data.opening[anchor]
        if variant == "F2":
            if len(candidates) >= 2:
                additions = tuple(data.opening[site] for site in candidates[:2])
                yield "F2_1_FOR_2", (anchor_col, *additions), {
                    anchor_col: 0, **dict.fromkeys(additions, 1),
                }
            neighbors = _nearest(data, anchor, (site for site in opened if site != anchor))
            if neighbors and closed:
                def interaction(site):
                    shared = sum(flow for flow, _, costs in served[anchor] if site in costs)
                    shared += sum(flow for flow, _, costs in served[site] if anchor in costs)
                    return shared, loads[site] / data.capacities[site]

                partner = max(neighbors[:4], key=interaction)
                replacements = _substitutes(data, served, loads, opened, closed,
                                            (anchor, partner), deadline)
                if replacements:
                    partner_col = data.opening[partner]
                    addition = data.opening[replacements[0]]
                    yield "F2_2_FOR_1", (anchor_col, partner_col, addition), {
                        anchor_col: 0, partner_col: 0, addition: 1,
                    }
        elif candidates:
            # Each candidate gets the same exact residual assignment problem.
            for candidate in candidates:
                addition = data.opening[candidate]
                yield variant, (anchor_col, addition), {anchor_col: 0, addition: 1}
