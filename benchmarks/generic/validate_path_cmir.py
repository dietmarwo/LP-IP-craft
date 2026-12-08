#!/usr/bin/env python3
"""Check exact c-MIR on small fixed-charge networks against HiGHS.

The arcs have dyadic flows, ordinary and complemented binary controls,
nonzero affine intercepts, and lower links. Balances are planted from
feasible flows. Near-capacity and impossible instances exercise both
sides of the feasibility check.
"""
import argparse
from collections import Counter
import json
import math
import random

from lp_ip_craft import NativeOptions, Options, evaluate, solve
from validate_search import banner_to_stderr, model_of, problem, reference_answer

TRANSFORMED = dict(path_cuts=True, path_cut_strategy="transformed")
ARMS = {
    "stock": {},
    "classic": dict(path_cuts=True, mir_cuts=True),
    "transformed": TRANSFORMED,
    "affine_gmi": dict(gmi_cuts=True, gmi_affine_bounds=True),
    "combined": dict(TRANSFORMED, gmi_cuts=True, mir_cuts=True, flow_cover_cuts=True,
                     node_separation=True, node_cut_source="root_pool"),
    "combined_affine": dict(TRANSFORMED, gmi_cuts=True, gmi_affine_bounds=True,
                            mir_cuts=True, flow_cover_cuts=True),
    "probed_path": dict(TRANSFORMED, probing_affine_bounds=True),
    "path_covers": dict(TRANSFORMED, probing_affine_bounds=True,
                        path_cover_cuts=True, path_cut_range_recovery=True),
    "probed": dict(TRANSFORMED, gmi_cuts=True, gmi_affine_bounds=True,
                   probing_affine_bounds=True),
}


def generate(rng, case, indirect_bounds=False):
    nodes = rng.randint(4, 7)
    arcs = [(j, (j + 1) % nodes) for j in range(nodes)]
    choices = [(i, j) for i in range(nodes) for j in range(nodes) if i != j and (i, j) not in arcs]
    arcs.extend(rng.sample(choices, rng.randint(2, 6)))
    count = len(arcs)
    flow_bounds = []
    costs, charges = [], []
    flows, rows, aux = [], [], []
    for e, _ in enumerate(arcs):
        endpoints = [rng.randrange(3) / 8, rng.randrange(10, 46) / 4]
        min_loads = [0., rng.randrange(5) / 8]
        complemented = rng.randrange(3) == 0
        if complemented:
            endpoints.reverse()
            min_loads.reverse()
        gate = rng.randrange(2)
        flows.append(rng.randint(int(8 * min_loads[gate]), int(8 * endpoints[gate])) / 8)
        flow_bounds.append(max(endpoints) + 0.5)
        costs.append(rng.randrange(6) / 16)
        charge = rng.randrange(2, 24) / 4
        charges.append(-charge if complemented else charge)
        scale = rng.choice((1., 1.5, 3., 5.25, 7.))
        gate_col = e + count
        gate_columns = [gate_col]
        if indirect_bounds and e % 3 == 0:
            copy = 2 * count + len(aux)
            gate_columns.append(copy)
            aux.append(copy)
            rows.append((0., 0., {gate_col: 1., copy: -1.}))
        up = scale * (endpoints[0] - endpoints[1]) / len(gate_columns)
        lo = scale * (min_loads[1] - min_loads[0]) / len(gate_columns)
        rows.append((-math.inf, scale * endpoints[0],
                     {e: scale, **dict.fromkeys(gate_columns, up)}))
        if min_loads[0] != min_loads[1]:
            rows.append((-math.inf, -scale * min_loads[0],
                         {e: -scale, **dict.fromkeys(gate_columns, lo)}))
        if e == 0 and case % 11 in (0, 1):
            delta = 2. ** -18
            near = max(endpoints) + (delta if case % 11 == 0 else -delta)
            rows.append((near, math.inf, {e: 1.}))
    for i in range(nodes):
        balance = {k: 1. if u == i else -1. for k, (u, v) in enumerate(arcs) if u == i or v == i}
        net = sum(c * flows[j] for j, c in balance.items())
        rows.append((net, net, balance))
    sense = "maximize" if case % 2 else "minimize"
    gates = count + len(aux)
    objective = costs + charges + [0.] * len(aux)
    if sense == "maximize":
        objective = [-c for c in objective]
    return sense, objective, [0.] * (count + gates), flow_bounds + [1.] * gates, (
        ["continuous"] * count + ["binary"] * gates), rows


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--cases", type=int, default=300)
    parser.add_argument("--seed", type=int, default=86795)
    arms = ARMS
    parser.add_argument("--arms", nargs="+", choices=arms, default=list(ARMS))
    parser.add_argument("--indirect-bounds", action="store_true", help="add links that need mixed probing")
    args = parser.parse_args()
    banner_to_stderr()
    rng = random.Random(args.seed)
    statuses, activity = Counter(), Counter()
    wrong, conflicts = [], []
    unverified = 0
    for case in range(args.cases):
        data = generate(rng, case, args.indirect_bounds)
        sense = data[0]
        model = model_of(data)
        (reference, optimum), conflict = reference_answer(model, sense, data)
        unverified += reference not in ("optimal", "infeasible")
        if conflict:
            conflicts.append(dict(case=case, highs=conflict, reference=[reference, optimum]))
        for arm in args.arms:
            settings = NativeOptions(**dict(arms[arm], decompose=False, component_threads=1,
                                             mip_presolve=False,
                                             node_limit=25_000, mip_diagnostics=True))
            result = solve(model, backend="native", options=Options(threads=1),
                           backend_options=settings)
            statuses[f"{arm}:{reference}->{result.status}"] += 1
            for key, value in dict(result.backend.effective_options).items():
                if key.startswith(("diagnostics.path_", "diagnostics.gmi_affine_", "diagnostics.probe_affine_")) and value.isdigit():
                    activity[f"{arm}:{key.removeprefix('diagnostics.')}"] += int(value)
            issue = problem(sense, reference, optimum, result)
            if result.candidate is not None and not evaluate(model, result.candidate).feasible_candidate:
                issue = "returned point fails original-model check"
            if issue:
                wrong.append(dict(case=case, arm=arm, problem=issue))
    print(json.dumps(dict(cases=args.cases, seed=args.seed, indirect_bounds=args.indirect_bounds,
                          wrong=len(wrong), examples=wrong[:10],
                          unverified_references=unverified, highs_presolve_conflicts=conflicts,
                          activity=dict(sorted(activity.items())), statuses=dict(sorted(statuses.items())))))
    return int(bool(wrong))


if __name__ == "__main__":
    raise SystemExit(main())
