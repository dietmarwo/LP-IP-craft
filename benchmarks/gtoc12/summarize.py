"""Check paired outputs and summarize verified terminations and time ratios."""
import argparse
from collections import Counter, defaultdict
import json
from pathlib import Path
from random import Random
from statistics import mean, median, quantiles


def read_runs(path):
    return [json.loads(line) for file in sorted(path.glob('cpu-*.jsonl'))
            for line in file.read_text().splitlines()]


def solved(record):
    return (record['status']=='optimal' and record['seconds']<=record['seconds_limit']
            and record['score'] is not None and record['bound'] is not None
            and abs(record['bound']-record['score'])<=1e-5)


def summarize(records):
    by_case = defaultdict(list)
    for r in records:
        if r["result"] is not None:
            assert r['result']['valid'],r
        by_case[r['case']].append(r)
    by_size = defaultdict(list)
    for name,rows in sorted(by_case.items()):
        assert len({(r['matrix'],r['start']) for r in rows})==1,name
        best = max((r['score'] for r in rows if r['score'] is not None),default=None)
        for r in rows:
            if best is not None and r['bound'] is not None:
                assert r['bound']+1e-5>=best,(name,r['arm'],r['bound'],best)
            if r['status']=='optimal':
                assert r['score'] is not None and best-r['score']<=1e-5,(name,r['arm'],r['score'],best)
        grouped = defaultdict(list)
        for r in rows:
            grouped[r['arm']].append(r)
        results = {}
        for arm,reps in grouped.items():
            optimums = [x['seconds'] for x in reps if solved(x)]
            penalties = [x['seconds'] if solved(x) else 2*x['seconds_limit'] for x in reps]
            quality = [x['score'] for x in reps if x['score'] is not None]
            results[arm] = dict(optimal_repetitions=len(optimums), repetitions=len(reps),
                                majority=len(optimums)>len(reps)/2,
                                optimal_time=median(optimums) if optimums else None,
                                stop_time=median(x['seconds'] for x in reps),
                                penalized_time=mean(penalties), statuses=Counter(x['status'] for x in reps),
                                score=median(quality) if quality else None)
        by_size[name.split('-')[0]].append(dict(case=name,results=results,best_kg=best))
    output = {}
    for size,cases in by_size.items():
        arms = sorted({arm for c in cases for arm in c['results']})
        result = dict(cases=cases,arms={})
        for arm in arms:
            rs = [c['results'][arm] for c in cases if arm in c['results']]
            result['arms'][arm] = dict(majority_optimal=sum(r['majority'] for r in rs),
                                       total_cases=len(rs),
                                       optimal_repetitions=sum(r['optimal_repetitions'] for r in rs),
                                       repetitions=sum(r['repetitions'] for r in rs),
                                       penalized_time=mean(r['penalized_time'] for r in rs))
        # Pair the candidate with every other arm (highs, gurobi, prior, ...).
        for reference in [arm for arm in arms if arm != 'candidate' and 'candidate' in arms]:
            paired = []
            missed = []
            for c in cases:
                if reference not in c['results'] or 'candidate' not in c['results']:
                    continue
                cand,ref = c['results']['candidate'],c['results'][reference]
                if cand['majority'] and ref['majority']:
                    paired.append(cand['optimal_time']/ref['optimal_time'])
                if ref['majority'] and not cand['majority']:
                    missed.append(c['case'])
            metrics = dict(joint_cases=len(paired),missed_reference=missed)
            if paired:
                rng = Random(367)
                boot = sorted(median(rng.choices(paired,k=len(paired))) for _ in range(2000))
                metrics.update(median_ratio=median(paired),
                               p90_ratio=quantiles(paired,n=10,method='inclusive')[-1] if len(paired)>1 else paired[0],
                               bootstrap_median_95=[boot[49],boot[1949]])
            result[f'candidate_vs_{reference}'] = metrics
        output[size] = result
    return output


if __name__=='__main__':
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument('runs',type=Path)
    a = p.parse_args()
    print(json.dumps(summarize(read_runs(a.runs)),indent=2,allow_nan=False))
