"""Construct an improved warm start with per-ship time/fuel label searches."""
from collections import defaultdict
from time import perf_counter

import numpy as np

from cluster import lookup, score_choices
from model import fuel_prefixes


def ship_plan(case, matrix, ship):
    table = lookup(case)
    route = case["paths"][ship]
    return [
        [(t, *table[a,b][t]) for t in matrix.original_indices[ship, j]]
        for j,(a,b) in enumerate(zip(route, route[1:]))
    ]


def min_fuel(options):
    if not options:
        return []
    forward, parents = fuel_prefixes([np.asarray([leg[1:] for leg in pool]) for pool in options])
    idx = int(np.argmin(forward[-1]))
    if not np.isfinite(forward[-1][idx]):
        return None
    indices = [idx]
    for predecessor in reversed(parents):
        idx = int(predecessor[idx])
        indices.append(idx)
    return [layer[index][0] for layer,index in zip(options,reversed(indices))]


def visit_times(path, transfers, choices):
    times = []
    for leg,(a,b,t) in enumerate(zip(path,path[1:],choices)):
        _,departure,arrival = transfers[a,b][t]
        if leg == 0:
            times.append(departure)
        times.append(arrival)
    return times


def prune(labels):
    """For one arrival, discard heavier labels with equal or lower reward."""
    best = -float("inf")
    kept = []
    for label in sorted(labels, key=lambda l: (l[0], -l[1])):
        if label[1] > best:
            best = label[1]
            kept.append(label)
    return kept


def best_response(pools, visit_reward, fuel_budget, work_limit):
    """Optimize one route conditional on the other ships' schedules."""
    numerator, fuel_denominator = float(fuel_budget).as_integer_ratio()
    units = [[float(leg[1]).as_integer_ratio() for leg in pool] for pool in pools]
    denominator = max(fuel_denominator, max(d for pool in units for _,d in pool))
    budget = numerator*(denominator//fuel_denominator)
    labels = []
    work = 0
    for j,(pool,weights) in enumerate(zip(pools,units)):
        next_labels = []
        for (t,_,departure,arrival),(n,d) in zip(pool,weights):
            fuel = n*(denominator//d)
            reward = visit_reward[j+1](arrival)
            if j == 0:
                reward += visit_reward[0](departure)
                candidates = [(fuel,reward,(t,))] if fuel<=budget else []
            else:
                candidates = []
                for previous_time,previous_labels in labels:
                    if previous_time>departure:
                        continue
                    work += len(previous_labels)
                    if work>work_limit:
                        return None,work
                    for previous_fuel,previous_reward,plan in previous_labels:
                        if previous_fuel+fuel<=budget:
                            candidates.append((previous_fuel+fuel,previous_reward+reward,(*plan,t)))
            if candidates:
                next_labels.append((arrival,prune(candidates)))
        labels = next_labels
    complete = (label for _,arrivals in labels for label in arrivals)
    best = max(complete,key=lambda label:(label[1],-label[0]),default=None)
    return (None if best is None else list(best[2])),work


def improve(case, matrix, max_work=250_000, rounds=5):
    """Visit each ship and keep only independently checked score improvements."""
    began = perf_counter()
    paths,table = case["paths"],lookup(case)
    pools = [ship_plan(case,matrix,s) for s in range(len(paths))]
    if any(not layer for route in pools for layer in route):
        return None,perf_counter()-began
    plans = [min_fuel(route) for route in pools]
    if any(plan is None for plan in plans):
        return None,perf_counter()-began
    try:
        score,_ = score_choices(case,plans)
    except ValueError:
        return None,perf_counter()-began
    visits = defaultdict(list)
    for ship,path in enumerate(paths):
        if len(path)>1:
            for j,a in enumerate(path):
                visits[a].append((ship,j))
    for _ in range(rounds):
        changed = False
        for ship,path in enumerate(paths):
            if not pools[ship] or max_work<=0:
                continue
            all_times = [visit_times(p,table,plan) for p,plan in zip(paths,plans)]
            reward = []
            for j,a in enumerate(path):
                if len(visits[a])!=2:
                    reward.append(lambda t:0)
                    continue
                other,k = next(v for v in visits[a] if v!=(ship,j))
                if other==ship:
                    sign = -1 if j<k else 1
                    reward.append(lambda t, sign=sign:sign*t)
                else:
                    partner = all_times[other][k]
                    reward.append(lambda t, partner=partner:abs(t-partner))
            candidate,work = best_response(pools[ship],reward,case["max_prop"],max_work)
            max_work -= work
            if candidate is None:
                continue
            proposal = plans.copy()
            proposal[ship] = candidate
            candidate_score,_ = score_choices(case,proposal)
            if candidate_score>score+1e-9:
                plans,score = proposal,candidate_score
                changed = True
        if not changed:
            break
    return plans,perf_counter()-began
