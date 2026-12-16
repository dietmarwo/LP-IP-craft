"""Compare checked kernel starts on generated conflict knapsacks at 10 s."""
import json
import random
import time
import lp_ip_craft as lp
from compare import check, solve_highs

def generate(n, seed):
    rng = random.Random(seed)
    w = [rng.randrange(10, 101) for _ in range(n)]
    p = [max(1, x + rng.randrange(-10, 11)) for x in w]
    edges = [(i, j) for i in range(n) for j in range(i) if rng.random() < .02]
    return dict(n=n, w=w, p=p, capacity=sum(w)//10, edges=edges, sense='maximize')

def run(n, seed, hybrid):
    start = time.monotonic()
    problem = 'kp_conflict'
    inst = generate(n, seed)
    model = lp.SelectionModel(inst['p'], sense='maximize', conflicts=inst['edges'],
                              rows=[lp.Row(range(n), inst['w'], upper=inst['capacity'])])
    warm, proved = (solve_highs(problem, inst, 3.0, seed) if hybrid else (None, False))
    value = check(problem, inst, warm)
    if value is None:
        warm = []
    if not proved:
        result = lp.solve_selection(model, start=warm, seed=seed,
                   limits=lp.SelectionLimits(time_limit_seconds=max(0., 9.8 - (time.monotonic()-start))))
        cost = check(problem, inst, result.selected_ids)
        assert cost == model.check(result.selected_ids) and cost >= (value or 0)
    else:
        cost = value
    assert cost is not None
    return dict(n=n, seed=seed, hybrid=hybrid, warm=value, cost=cost, proved=proved,
                elapsed=time.monotonic()-start)

if __name__ == '__main__':
    for n in (50, 150, 300, 500):
        for j in range(3):
            for arm in (bool(j % 2), not bool(j % 2)):
                print(json.dumps(run(n, 451616 + n + j, arm)), flush=True)
