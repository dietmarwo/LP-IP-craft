"""Synthetic GTOC12-style fixed routes and transfer tables. Times are elapsed days."""
from __future__ import annotations
from collections import defaultdict
from itertools import product
import math
import random

RATE = 10 / 365.25
HORIZON = 5479
PRESETS = {
    "tiny": (2, 2, 3), "small": (2, 3, 6),
    "medium": (3, 5, 8), "large": (4, 7, 16), "cluster44": (8, 10, 20),
}


def from_original(paths, transfer_dict, max_prop, horizon=HORIZON, epoch_origin=0):
    """Adapt existing tuple-keyed inputs. Bounds use [origin, origin + horizon]."""
    legs = sorted({(a,b) for path in paths for a,b in zip(path,path[1:])})
    edges = []
    for a,b in legs:
        opts = [[float(v[0]), float(v[1])-epoch_origin, float(v[3])-epoch_origin]
                for v in transfer_dict[a,b]]
        edges.append(dict(a=int(a), b=int(b), options=opts))
    return dict(paths=[list(map(int,p)) for p in paths], edges=edges,
                max_prop=float(max_prop), horizon_days=horizon, epoch_origin=epoch_origin)


def generate(size, seed):
    ships, legs, count = PRESETS[size]
    rng = random.Random(seed)
    n = ships * (legs+1) // 2
    # Draw a connected cluster; every asteroid has one deployment and one pickup.
    visits = [*range(n)] * 2
    while True:
        rng.shuffle(visits)
        paths = [visits[i:i+legs+1] for i in range(0,len(visits),legs+1)]
        used = {(a,b) for p in paths for a,b in zip(p,p[1:])}
        if any(a == b for a,b in used):
            continue
        reached = {paths[0][0]}
        for _ in range(n):
            for a,b in used:
                if a in reached or b in reached:
                    reached.update((a,b))
        if len(reached) == n:
            break
    planted = defaultdict(list)
    for p in paths:
        start, end = rng.randrange(250,900), rng.randrange(4260,5000)
        nominal = [round(start+(end-start)*i/legs)+rng.randrange(-75,76)
                   for i in range(legs+1)]
        for j,(a,b) in enumerate(zip(p,p[1:])):
            departure = nominal[j] + (rng.randrange(25,100) if j else 0)
            departure = min(departure, nominal[j+1]-1)
            arrival = min(nominal[j+1], departure+rng.randrange(120,370))
            mass = round((1500/legs) * rng.uniform(.64,.97), 3)
            planted[a,b].append((mass,departure,arrival))
    # Include one directed cycle to make the candidate graph strongly connected.
    # Its off-route pairs are available to the generator but absent from the fixed-path MILP.
    order = list(range(n))
    rng.shuffle(order)
    edge_keys = sorted(set(planted) | set(zip(order,order[1:]+order[:1])))
    edges = []
    for a,b in edge_keys:
        base = planted[a,b]
        opts = set(base)
        while len(opts) < count:
            departure = rng.randrange(0,HORIZON-90)
            if base and rng.random() < .5:
                departure = int(min(HORIZON-91,max(0,rng.choice(base)[1]+rng.randrange(-800,801))))
            duration = rng.randrange(80,min(460,HORIZON-departure)+1)
            mass = round((1500/legs) * rng.uniform(.48,1.75), 3)
            opts.add((mass, departure, departure+duration))
        edges.append(dict(a=a,b=b,options=sorted(opts,key=lambda x:(x[1],x[2],x[0]))))
    return dict(name=f"{size}-{seed}", seed=seed, generated=True, max_prop=1500.,
                horizon_days=HORIZON, epoch_origin=0, paths=paths, edges=edges)


def lookup(case):
    return {(e['a'],e['b']):e['options'] for e in case['edges']}


def score_choices(case, choices):
    table, arrivals = lookup(case), defaultdict(list)
    fuels = []
    if len(choices) != len(case['paths']):
        raise ValueError("wrong ship count")
    for p,chosen in zip(case['paths'],choices):
        if len(chosen) != max(0,len(p)-1):
            raise ValueError("wrong leg count")
        fuel = 0.
        last = 0.
        for j,(a,b,t) in enumerate(zip(p,p[1:],chosen)):
            if not 0 <= t < len(table[a,b]):
                raise ValueError("invalid transfer index")
            mass,dep,arr = table[a,b][t]
            if not 0 <= dep <= arr <= case['horizon_days'] or last > dep+1e-8:
                raise ValueError("incompatible epochs")
            if j == 0:
                arrivals[a].append(dep)
            arrivals[b].append(arr)
            fuel += mass
            last = arr
        if fuel > case['max_prop']+1e-7:
            raise ValueError("propellant exceeded")
        fuels.append(fuel)
    score = RATE*sum(abs(v[0]-v[1]) for v in arrivals.values() if len(v)==2)
    return score,fuels


def enumerate_oracle(case):
    """Enumerate per ship, then cross-ship combinations, independent of the MILP."""
    table = lookup(case)
    feasible = []
    for p in case['paths']:
        single = dict(case, paths=[p])
        choices = []
        for seq in product(*(range(len(table[a,b])) for a,b in zip(p,p[1:]))):
            try:
                score_choices(single,[seq])
            except ValueError:
                continue
            choices.append(seq)
        feasible.append(choices)
    best = max((score_choices(case,plans)[0] for plans in product(*feasible)),default=None)
    return dict(optimum=best, feasible_schedules=math.prod(map(len,feasible)))
