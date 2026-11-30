"""One CSR matrix for the three solvers. Minimize negative kilograms."""
from collections import defaultdict
from fractions import Fraction
import math
import numpy as np
from scipy.sparse import coo_matrix
from cluster import RATE, lookup, score_choices

INF = float("inf")


class Matrix:
    def __init__(self):
        self.c, self.lb, self.ub, self.binary, self.integer = [], [], [], [], []
        self.score_scale = 1.
        self.mining_days = []
        self.rowlo, self.rowhi = [], []
        self.ii, self.jj, self.v = [], [], []
        self.choice = {}
        self.original_indices = {}
        self.epochs = {}
        self.mining_pairs = []

    def variable(self,lo,hi,binary=False,obj=0.,integer=False):
        j = len(self.c)
        self.c.append(obj)
        self.lb.append(lo)
        self.ub.append(hi)
        self.binary.append(binary)
        self.integer.append(integer)
        return j

    def row(self, terms, lo=-INF, hi=INF):
        i = len(self.rowlo)
        self.rowlo.append(lo)
        self.rowhi.append(hi)
        for j, coeff in terms:
            if coeff:
                self.ii.append(i)
                self.jj.append(j)
                self.v.append(coeff)

    def freeze(self):
        self.A = coo_matrix((self.v,(self.ii,self.jj)),shape=(len(self.rowlo),len(self.c))).tocsr()
        self.A.eliminate_zeros()
        for k in ('c','lb','ub','rowlo','rowhi'):
            setattr(self,k,np.asarray(getattr(self,k),dtype=float))
        self.binary = np.asarray(self.binary,dtype=bool)
        self.integer = np.asarray(self.integer,dtype=bool)
        return self


def compatible_minimum(keys, cost, limits):
    """Cheapest compatible option and its index for each queried time."""
    order = np.argsort(keys, kind="stable")
    costs = cost[order]
    best = np.minimum.accumulate(costs)
    changed = np.r_[True, costs[1:] < best[:-1]]
    best_index = np.maximum.accumulate(np.where(changed, np.arange(len(costs)), 0))
    rank = np.searchsorted(keys[order], limits, side="right")
    return np.r_[np.inf,best][rank], np.r_[-1,order[best_index]][rank]


def fuel_prefixes(arrays):
    forward, predecessors = [arrays[0][:,0]], []
    for previous, current in zip(arrays, arrays[1:]):
        cost, parent = compatible_minimum(previous[:,2],forward[-1],current[:,1])
        forward.append(current[:,0]+cost)
        predecessors.append(parent)
    return forward,predecessors


def supported_options(pools, budget):
    """Original option IDs that belong to a time- and fuel-feasible ship path."""
    if any(not pool for pool in pools):
        return [[] for _ in pools]
    if not pools:
        return []
    arrays = [np.asarray(p, dtype=float) for p in pools]

    forward, _ = fuel_prefixes(arrays)
    backward = [arrays[-1][:,0]]
    for current, following in reversed(list(zip(arrays, arrays[1:]))):
        backward.append(current[:,0] + compatible_minimum(-following[:,1], backward[-1], -current[:,2])[0])
    return [np.flatnonzero(left+right-leg[:,0] <= budget+1e-8).tolist()
            for left,right,leg in zip(forward,reversed(backward),arrays)]


def outward_upper(value):
    """Round an exact derived upper bound outward once."""
    nearest = float(value)
    return math.nextafter(nearest, INF) if Fraction(nearest) < value else nearest


def build(case, form, *, historical=False, thresholds=False):
    if form not in ('literal','bounded','tight','pruned'):
        raise ValueError(form)
    m = Matrix()
    tab, visits = lookup(case), defaultdict(list)
    H = case['horizon_days']
    rate = Fraction(RATE)
    if thresholds and form != 'pruned':
        raise ValueError('threshold cuts require the pruned form')
    if not all(math.isfinite(v) and v>=0 for v in [H,case['max_prop']]):
        raise ValueError("expected finite nonnegative horizon and budget")
    mass_cap = RATE*H if historical else outward_upper(rate*Fraction(H))
    for s,path in enumerate(case['paths']):
        A, S, windows, ship_fuel = [], [], [], []
        for j in range(len(path)):
            upper = INF if form=='literal' else H
            A.append(m.variable(0,upper))
            S.append(m.variable(0,upper))
            windows.append((0,H))
        m.epochs[s] = (A,S)
        pools = [tab[a,b] for a,b in zip(path,path[1:])]
        indices = (supported_options(pools,case['max_prop']) if form=='pruned'
                   else [list(range(len(pool))) for pool in pools])
        incoming = None
        for j,(pool,ids) in enumerate(zip(pools,indices)):
            opts = [pool[t] for t in ids]
            m.original_indices[s,j] = ids
            if not opts:
                m.row([],lo=1,hi=1)
                m.choice[s,j] = []
                continue
            if any(not (math.isfinite(v) and v>=0) for o in opts for v in o) or any(
                    not 0<=o[1]<=o[2]<=H for o in opts):
                raise ValueError("invalid transfer in supplied horizon")
            xs = [m.variable(0,1,True) for o in opts]
            m.choice[s,j] = xs
            if thresholds and incoming:
                previous_x, arrivals = incoming
                departures = [opt[1] for opt in opts]
                for t in sorted(set(departures)):
                    late = [x for x,a in zip(previous_x,arrivals) if a>t]
                    early = [x for x,d in zip(xs,departures) if d<=t]
                    if 0<len(late)<len(previous_x) and 0<len(early)<len(xs):
                        m.row([(x,1) for x in late+early],hi=1)
            incoming = xs,[opt[2] for opt in opts]
            m.row([(x,1) for x in xs],1,1)
            m.row([(S[j],1)]+[(x,-o[1]) for x,o in zip(xs,opts)],0,0)
            m.row([(A[j+1],1)]+[(x,-o[2]) for x,o in zip(xs,opts)],0,0)
            if j==0:
                windows[0] = min(o[1] for o in opts), max(o[1] for o in opts)
            windows[j+1] = min(o[2] for o in opts), max(o[2] for o in opts)
            ship_fuel.extend((x,o[0]) for x,o in zip(xs,opts))
        if path:
            m.row([(A[0],1),(S[0],-1)],0,0)
        for j,a in enumerate(path):
            m.row([(A[j],1),(S[j],-1)],hi=0)
            if len(path)>1:
                visits[a].append((A[j],windows[j]))
        m.row(ship_fuel,hi=case['max_prop'])
    for pair in visits.values():
        if len(pair)!=2:
            continue
        (a,(la,ua)), (b,(lb,ub)) = pair
        low,high = RATE*(la-ub),RATE*(ua-lb)
        mass = m.variable(0,INF if form=='literal' else mass_cap,obj=-1.)
        order = m.variable(0,1,True)
        m.mining_pairs.append((a,b,mass,order))
        # d=k*(A1-A2). For h=0, mass=d; for h=1, mass=-d.
        minus = [(mass,1),(a,-RATE),(b,RATE)]
        plus = [(mass,1),(a,RATE),(b,-RATE)]
        neg_m = 2*max(0.,-low) if form in ('tight','pruned') else 100000.
        pos_m = 2*max(0.,high) if form in ('tight','pruned') else 100000.
        if not historical and form in ('tight','pruned'):
            neg_m = outward_upper(2*rate*max(0,Fraction(ub)-Fraction(la)))
            pos_m = outward_upper(2*rate*max(0,Fraction(ua)-Fraction(lb)))
        m.row(minus,lo=0)
        m.row(plus,lo=0)
        m.row(minus+[(order,-neg_m)],hi=0)
        m.row(plus+[(order,pos_m)],hi=pos_m)
    return m.freeze()


def point_for_choices(case, m, plans):
    """Reconstruct the model's continuous variables for checked transfer indices."""
    score_choices(case, plans)
    table = lookup(case)
    x = np.zeros(len(m.c))
    for ship, (path, choices) in enumerate(zip(case['paths'], plans)):
        if not choices:
            continue
        arrivals, departures = m.epochs.get(ship, ([],[]))
        for j, (a, b, original) in enumerate(zip(path, path[1:], choices)):
            reduced = m.original_indices[ship, j].index(original)
            _, departure, arrival = table[a,b][original]
            x[m.choice[ship, j][reduced]] = 1
            if arrivals:
                x[departures[j]], x[arrivals[j+1]] = departure, arrival
        if arrivals:
            x[arrivals[0]], x[departures[-1]] = x[departures[0]], x[arrivals[-1]]
    for a, b, mass, order in m.mining_pairs:
        diff = x[a]-x[b]
        x[mass], x[order] = RATE*abs(diff), int(diff<0)
    for delta, mass, order in m.mining_days:
        diff = sum(coef*x[j] for j,coef in delta)
        x[mass], x[order] = abs(diff), int(diff<0)
    return x


def minimum_fuel_start(case,m):
    """Complete starting point from a minimum-fuel path for each ship."""
    table = lookup(case)
    plans = []
    for s,path in enumerate(case['paths']):
        pools = [np.asarray([table[a,b][t] for t in m.original_indices[s,j]])
                 for j,(a,b) in enumerate(zip(path,path[1:]))]
        if not pools:
            plans.append([])
            continue
        if any(len(p)==0 for p in pools):
            return None
        costs, parents = fuel_prefixes(pools)
        last = int(np.argmin(costs[-1]))
        if costs[-1][last]>case['max_prop']+1e-8:
            return None
        choices = [last]
        for pred in reversed(parents):
            choices.append(int(pred[choices[-1]]))
        plans.append([m.original_indices[s,j][t] for j,t in enumerate(reversed(choices))])
    try:
        return point_for_choices(case,m,plans)
    except ValueError:
        return None

def check(case,m,x,obj):
    if x is None:
        return None
    x = np.asarray(x,dtype=float)
    if not np.isfinite(x).all() or obj is None or not math.isfinite(obj):
        return dict(valid=False,reason="nonfinite candidate or objective")
    ax = m.A@x
    vio = max(0.,max(m.lb-x,default=0.),max(x-m.ub,default=0.),
              max(m.rowlo-ax,default=0.),max(ax-m.rowhi,default=0.))
    integral = x[m.binary | m.integer]
    ivio = max(abs(integral-np.rint(integral)),default=0.)
    plans = [[] for path in case['paths']]
    try:
        for (s,j),xs in m.choice.items():
            indices = [t for t,i in enumerate(xs) if x[i]>.5]
            if len(indices)!=1:
                raise ValueError("expected one selected transfer")
            plans[s].append(m.original_indices[s,j][indices[0]])
        score,fuels = score_choices(case,plans)
        err = max(abs(score+obj*m.score_scale), abs(score+(m.c@x)*m.score_scale))
        return dict(valid=bool(vio<=1e-6 and ivio<=1e-7 and err<=1e-5),
                    score_kg=score,score_error_kg=err,max_violation=vio,
                    max_integer_violation=ivio, choices=plans, ship_propellant_kg=fuels)
    except ValueError as e:
        return dict(valid=False,reason=str(e),max_violation=vio,max_integer_violation=ivio)
