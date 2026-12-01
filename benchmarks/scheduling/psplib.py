"""Time-indexed MILPs for single-mode PSPLIB projects, and their checker.

The formulation is the one used by the Gurobi comparison of 30 November
2026 ("Five LP-IP-craft benchmarks against Gurobi", test 3). Each case has the
rows x columns that comparison reported (see `CASES`):

- one binary per job and start time in the job's window, from its precedence
  earliest start to the horizon minus its longest remaining path (the job's
  own duration included);
- one exactly-one row per job;
- one row per precedence arc, `sum t x[j,t] - sum t x[i,t] >= d_i`;
- one renewable-capacity row per resource and period `t < H` that has at
  least one term: a job with positive demand that can be running at `t`;
- minimize the start of the sink.

The horizon `H` is the best makespan of serial schedules built from two
deterministic priority rules (latest finish time, latest start time) and 32
random priorities, `numpy.random.default_rng(777000 + 100 * jobs + parameter)`.

    python fetch.py                   # download PSPLIB's files (pinned SHA-256)
    python psplib.py check            # rebuild every case and compare sizes
"""
import argparse
from pathlib import Path
import sys

import numpy as np

HERE = Path(__file__).resolve().parent
DATA = HERE / "data"

# name: (rows, columns, published optimum or (lower, upper) bounds)
CASES = {
    "j301_3": (258, 481, 47), "j306_3": (284, 390, 48), "j3011_3": (404, 727, 81),
    "j3016_3": (224, 135, 36), "j3017_3": (276, 319, 60), "j3022_3": (334, 427, 63),
    "j3027_3": (330, 390, 60), "j3032_3": (318, 277, 57), "j3033_3": (306, 570, 55),
    "j3038_3": (329, 467, 59), "j3043_3": (348, 475, 57), "j3048_3": (300, 220, 50),
    "j601_3": (425, 1288, 68), "j606_3": (451, 1298, 72), "j6011_3": (459, 1176, 76),
    "j6016_3": (367, 714, 53), "j6017_3": (543, 1981, 89), "j6022_3": (466, 1110, 70),
    "j6027_3": (478, 1233, 76), "j6032_3": (514, 1046, 85), "j6041_3": (673, 4516, (89, 98)),
}
# The 20 size-eligible cases of the comparison; j6041_3 exceeds Gurobi's
# size-limited license.
ELIGIBLE = [name for name in CASES if name != "j6041_3"]


def instance_path(name):
    return DATA / ("j30" if name.startswith("j30") else "j60") / f"{name}.sm"


def parse(path):
    lines = Path(path).read_text().splitlines()
    at = next(k for k, line in enumerate(lines) if line.startswith("PRECEDENCE RELATIONS"))
    succ = {}
    k = at + 2
    while not lines[k].startswith("*"):
        p = lines[k].split()
        succ[int(p[0]) - 1] = [int(v) - 1 for v in p[3:3 + int(p[2])]]
        k += 1
    at = next(k for k, line in enumerate(lines) if line.startswith("REQUESTS/DURATIONS"))
    k = at + 3
    dur, req = {}, {}
    while not lines[k].startswith("*"):
        p = lines[k].split()
        dur[int(p[0]) - 1] = int(p[2])
        req[int(p[0]) - 1] = [int(v) for v in p[3:]]
        k += 1
    at = next(k for k, line in enumerate(lines) if line.startswith("RESOURCEAVAILABILITIES"))
    cap = [int(v) for v in lines[at + 2].split()]
    n = len(dur)
    return dict(n=n, succ=[succ[j] for j in range(n)], dur=[dur[j] for j in range(n)],
                req=[req[j] for j in range(n)], cap=cap)


def paths(p):
    n, succ, d = p["n"], p["succ"], p["dur"]
    pred = [[] for _ in range(n)]
    for i in range(n):
        for j in succ[i]:
            pred[j].append(i)
    es = [0] * n
    for j in range(n):  # PSPLIB numbers jobs topologically
        for i in pred[j]:
            es[j] = max(es[j], es[i] + d[i])
    tail = [0] * n
    for j in reversed(range(n)):
        tail[j] = d[j] + max([tail[s] for s in succ[j]], default=0)
    return pred, es, tail


def serial_schedule(p, priority):
    """Serial schedule generation: the eligible job with the smallest priority
    value (ties by index) starts at its earliest resource-feasible time."""
    n, d, req, cap = p["n"], p["dur"], p["req"], p["cap"]
    pred, _, _ = paths(p)
    use = np.zeros((len(cap), sum(d) + max(d) + 1), dtype=int)
    start, done = [None] * n, set()
    while len(done) < n:
        eligible = [j for j in range(n) if j not in done and all(i in done for i in pred[j])]
        j = min(eligible, key=lambda j: (priority[j], j))
        t = max([start[i] + d[i] for i in pred[j]], default=0)
        while not all(use[k, t:t + d[j]].max(initial=0) + req[j][k] <= cap[k] for k in range(len(cap))):
            t += 1
        start[j] = t
        done.add(j)
        for k in range(len(cap)):
            use[k, t:t + d[j]] += req[j][k]
    return start, max(start[j] + d[j] for j in range(n))


def horizon(p, name):
    n, d = p["n"], p["dur"]
    _, _, tail = paths(p)
    total = sum(d)
    latest_start = [total - tail[j] for j in range(n)]
    latest_finish = [total - tail[j] + d[j] for j in range(n)]
    jobs = n - 2
    parameter = int(name[3:].split("_")[0])
    rng = np.random.default_rng(777000 + 100 * jobs + parameter)
    best = None
    for priority in [latest_finish, latest_start] + [list(rng.permutation(n)) for _ in range(32)]:
        start, makespan = serial_schedule(p, priority)
        if check_schedule(p, start) is None and (best is None or makespan < best[1]):
            best = (start, makespan)
    return best


def check_schedule(p, start):
    """None if the schedule satisfies precedence and integer resource use."""
    n, d, req, cap = p["n"], p["dur"], p["req"], p["cap"]
    for i in range(n):
        for j in p["succ"][i]:
            if start[j] < start[i] + d[i]:
                return f"precedence {i + 1} -> {j + 1}"
    end = max(start[j] + d[j] for j in range(n))
    for k in range(len(cap)):
        for t in range(end):
            used = sum(req[j][k] for j in range(n) if start[j] <= t < start[j] + d[j])
            if used > cap[k]:
                return f"resource {k + 1} over capacity at {t}"
    return None


def build(name):
    """The model as CSR arrays, with the column map and the horizon schedule."""
    p = parse(instance_path(name))
    start, h = horizon(p, name)
    return build_project(p, start, h, name)


def build_project(p, start, h, name=None):
    """The time-indexed model of project `p` for horizon `h`; `start` is a
    feasible schedule with makespan at most `h`."""
    n, d, req, cap = p["n"], p["dur"], p["req"], p["cap"]
    _, es, tail = paths(p)
    ls = [h - tail[j] for j in range(n)]
    columns, first = [], []
    for j in range(n):
        first.append(len(columns))
        columns += [(j, t) for t in range(es[j], ls[j] + 1)]
    index = {c: k for k, c in enumerate(columns)}
    rows, lo, hi = [], [], []
    for j in range(n):
        rows.append([(index[(j, t)], 1.0) for t in range(es[j], ls[j] + 1)])
        lo.append(1.0), hi.append(1.0)
    for i in range(n):
        for j in p["succ"][i]:
            row = [(index[(j, t)], float(t)) for t in range(es[j], ls[j] + 1) if t != 0]
            row += [(index[(i, t)], -float(t)) for t in range(es[i], ls[i] + 1) if t != 0]
            rows.append(sorted(row))
            lo.append(float(d[i])), hi.append(float("inf"))
    for k in range(len(cap)):
        for t in range(h):
            row = []
            for j in range(n):
                if d[j] == 0 or req[j][k] == 0:
                    continue
                for s in range(max(es[j], t - d[j] + 1), min(ls[j], t) + 1):
                    row.append((index[(j, s)], float(req[j][k])))
            if row:
                rows.append(sorted(row))
                lo.append(-float("inf")), hi.append(float(cap[k]))
    indptr, indices, values = [0], [], []
    for row in rows:
        for c, v in row:
            indices.append(c), values.append(v)
        indptr.append(len(indices))
    sink = n - 1
    objective = [float(t) if j == sink else 0.0 for (j, t) in columns]
    start_point = [1.0 if start[j] == t else 0.0 for (j, t) in columns]
    return dict(name=name, project=p, columns=columns, objective=objective,
                lower=[0.0] * len(columns), upper=[1.0] * len(columns),
                row_lower=lo, row_upper=hi, indptr=indptr, indices=indices, values=values,
                horizon=h, start=start_point, horizon_schedule=start)


def decode(model, x, tolerance=1e-6):
    """The schedule a solution selects, or an error string."""
    starts = [None] * model["project"]["n"]
    for (j, t), v in zip(model["columns"], x):
        if v > 1 - tolerance:
            if starts[j] is not None:
                return None, f"job {j + 1} starts twice"
            starts[j] = t
        elif v > tolerance:
            return None, f"job {j + 1} has fractional value {v}"
    if any(s is None for s in starts):
        return None, "a job has no start"
    return starts, check_schedule(model["project"], starts)


def main():
    parser = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
    parser.add_argument("command", choices=["check"])
    args = parser.parse_args()
    bad = 0
    for name, (r, c, _) in CASES.items():
        m = build(name)
        got = (len(m["row_lower"]), len(m["columns"]))
        ok = got == (r, c)
        bad += not ok
        print(f"{name}: {got[0]} x {got[1]} (log {r} x {c}) horizon {m['horizon']} {'ok' if ok else 'MISMATCH'}")
    sys.exit(1 if bad else 0)


if __name__ == "__main__":
    main()
