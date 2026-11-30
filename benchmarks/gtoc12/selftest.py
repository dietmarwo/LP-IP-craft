"""Check exact fixtures, generated tiny optima and alternative formulations."""
import argparse
from fractions import Fraction
from itertools import product
import json
import math
from pathlib import Path

import numpy as np

from cluster import RATE, enumerate_oracle, generate, lookup, score_choices
from compact import build_integer_days
from mining import candidate_rows
from model import build, check, minimum_fuel_start, point_for_choices, outward_upper
from schedule import improve


def exact_failure_rows(matrix, point):
    def q(v):
        return Fraction.from_float(float(v))
    exact = list(map(q,point))
    for i,j,k,_ in matrix.mining_pairs:
        exact[k] = q(RATE)*abs(exact[i]-exact[j])
    if any((math.isfinite(lo) and q(lo)>value) or (math.isfinite(hi) and value>q(hi))
           for lo,hi,value in zip(matrix.lb,matrix.ub,exact)):
        raise ValueError('exact bound violation')
    failed = []
    for i,(lo,hi) in enumerate(zip(matrix.rowlo,matrix.rowhi)):
        l,u = matrix.A.indptr[i:i+2]
        activity = sum(q(a)*exact[j] for j,a in zip(matrix.A.indices[l:u],matrix.A.data[l:u]))
        if (math.isfinite(lo) and q(lo)>activity) or (math.isfinite(hi) and activity>q(hi)):
            failed.append(i)
    return failed


def historical_replay(directory):
    count = 0
    for source,category in [('pruned.jsonl','large'),('cluster44.jsonl','cluster44')]:
        for line in (directory/'results'/source).read_text().splitlines():
            run = json.loads(line)
            if run['solver']!='highs' or not run['case'].startswith(category):
                continue
            case = json.loads((directory/'cases'/f"{run['case']}.json").read_text())
            historical = build(case,'pruned',historical=True)
            corrected = build(case,'pruned')
            choices = run['checked']['choices']
            fails = exact_failure_rows(historical,point_for_choices(case,historical,choices))
            assert fails
            if run['case']=='large-12':
                assert 174 in fails
            assert not exact_failure_rows(corrected,point_for_choices(case,corrected,choices))
            assert not exact_failure_rows(corrected,minimum_fuel_start(case,corrected))
            count += 2
    return count


def tiny(seed):
    case = generate('tiny',seed)
    tab = lookup(case)
    betas = [list(product(*(range(len(tab[a,b])) for a,b in zip(path,path[1:]))))
             for path in case['paths']]
    oracle = enumerate_oracle(case)
    variants = [build(case,'tight'),build(case,'pruned'),
                build(case,'pruned',thresholds=True),build_integer_days(case,True)]
    mining_rows = list(candidate_rows(case, variants[1]))
    admitted = 0
    for choices in product(*betas):
        try:
            kg,_ = score_choices(case,choices)
        except ValueError:
            continue
        admitted += 1
        assert kg <= oracle['optimum']+1e-12
        for m in variants:
            x = point_for_choices(case,m,choices)
            assert check(case,m,x,float(m.c@x))['valid']
            assert not exact_failure_rows(m,x)
        matrix = variants[1]
        x = list(map(Fraction, point_for_choices(case, matrix, choices)))
        for a, b, mass, _ in matrix.mining_pairs:
            x[mass] = Fraction(RATE) * abs(x[a] - x[b])
        for _, row in mining_rows:
            assert sum(Fraction(c) * x[j] for j, c in row.items()) <= 0
    assert admitted==oracle['feasible_schedules']
    for m in variants:
        x = minimum_fuel_start(case,m)
        assert check(case,m,x,float(m.c@x))['valid']
        start,_ = improve(case,m)
        y = point_for_choices(case,m,start)
        assert check(case,m,y,float(m.c@y))['valid']
        assert m.c@y <= m.c@x+1e-9
    return admitted


def boundary():
    # Reverse order, fractional epochs, an exact connection and a singleton.
    case = dict(paths=[[3], [0,1,0], [4,1]], max_prop=3., horizon_days=10.,
                edges=[dict(a=0,b=1,options=[[1.,1.,2.25]]),
                       dict(a=1,b=0,options=[[1.,2.25,4.]]),
                       dict(a=4,b=1,options=[[1.,0.,0.5]])])
    m = build(case,'pruned',thresholds=True)
    point = list(map(Fraction, minimum_fuel_start(case, m)))
    assert not exact_failure_rows(m, minimum_fuel_start(case, m))
    for a, b, mass, _ in m.mining_pairs:
        point[mass] = Fraction(RATE) * abs(point[a] - point[b])
    for _, row in candidate_rows(case, m):
        assert sum(Fraction(c) * point[j] for j, c in row.items()) <= 0
    assert enumerate_oracle(case)['optimum'] == RATE*(3.+1.75)
    case['max_prop'] = 1.5
    assert minimum_fuel_start(case,build(case,'pruned')) is None
    case['edges'][0]['options'] = []
    assert minimum_fuel_start(case,build(case,'pruned')) is None


if __name__=='__main__':
    p = argparse.ArgumentParser()
    p.add_argument('--historical',type=Path)
    args = p.parse_args()
    required = 2*Fraction.from_float(RATE)*3699
    assert Fraction.from_float(float(required))<required<=Fraction.from_float(outward_upper(required))
    boundary()
    schedules = sum(tiny(seed) for seed in (12,37,83))
    references = 0 if args.historical is None else historical_replay(args.historical)
    print(json.dumps(dict(exact_tiny_schedules=schedules,exact_reference_points=references,
                          forms=4,boundary_checks='passed')))
