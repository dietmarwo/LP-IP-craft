"""An equivalent integer-day formulation for the benchmark's integer dates."""
from collections import defaultdict

from cluster import RATE, lookup
from model import Matrix, supported_options


def build_integer_days(case, thresholds):
    cap = case['horizon_days']
    if not float(cap).is_integer() or not 0 <= cap < 2**40:
        raise ValueError('integer-day mode needs a bounded integer horizon')
    m = Matrix()
    m.score_scale = RATE
    table = lookup(case)
    visits = defaultdict(list)
    for ship,path in enumerate(case['paths']):
        if len(path)<=1:
            continue
        pools = [table[a,b] for a,b in zip(path,path[1:])]
        if any(not (float(d).is_integer() and float(a).is_integer() and 0<=d<=a<=cap)
               for p in pools for _,d,a in p):
            raise ValueError('integer-day mode requires in-window integer epochs')
        support = supported_options(pools,case['max_prop'])
        fuel = []
        previous = None
        for leg,(pool,rows) in enumerate(zip(pools,support)):
            m.original_indices[ship,leg] = rows
            xs = [m.variable(0,1,binary=True) for _ in rows]
            m.choice[ship,leg] = xs
            m.row([(x,1) for x in xs],1,1)
            if not xs:
                continue
            departures = [(x,pool[i][1]) for x,i in zip(xs,rows)]
            arrivals = [(x,pool[i][2]) for x,i in zip(xs,rows)]
            if leg==0:
                visits[path[0]].append((ship,0,departures))
            visits[path[leg+1]].append((ship,leg+1,arrivals))
            if previous:
                m.row([*previous,*[(x,-t) for x,t in departures]],hi=0)
                if thresholds:
                    for t in sorted({d for _,d in departures}):
                        late = [x for x,a in previous if a>t]
                        early = [x for x,d in departures if d<=t]
                        if late and early:
                            m.row([(x,1) for x in late+early],hi=1)
            previous = arrivals
            fuel.extend((x,pool[i][0]) for x,i in zip(xs,rows))
        m.row(fuel,hi=case['max_prop'])
    for pair in visits.values():
        if len(pair)!=2:
            continue
        (s,i,a),(t,j,b) = pair
        a_vals = [v for _,v in a]
        b_vals = [v for _,v in b]
        d = a+[(x,-v) for x,v in b]
        lo,hi = min(a_vals)-max(b_vals),max(a_vals)-min(b_vals)
        if lo>=0 or s==t and i>j:
            for x,v in d:
                m.c[x] -= v
        elif hi<=0 or s==t:
            for x,v in d:
                m.c[x] += v
        else:
            mass = m.variable(0,max(-lo,hi),obj=-1.,integer=True)
            h = m.variable(0,1,binary=True)
            minus = [(mass,1)]+[(x,-v) for x,v in d]
            plus = [(mass,1)]+d
            m.row(minus,lo=0)
            m.row(plus,lo=0)
            m.row(minus+[(h,2*lo)],hi=0)
            m.row(plus+[(h,2*hi)],hi=2*hi)
            m.mining_days.append((d,mass,h))
    return m.freeze()
