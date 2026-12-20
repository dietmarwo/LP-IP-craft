"""Time the installed inventory evaluator on generated, checked policies."""

import argparse
import json
from random import Random
from statistics import median
from time import perf_counter

from lp_ip_craft import perishable


def fixture(days, width, count, seed):
    random = Random(seed)
    nodes = (1 << days) - 1
    items = [
        dict(initial=[1, 0, 0], pack=1, volume=1, supplier=i % 2, lead=i % 3,
             minimum=1, regular=3, express=7, hold=1, expire=2, lost=11)
        for i in range(width)
    ]
    data = dict(
        days=days, cold_capacity=width * 8, regular_capacity=[width] * days,
        express_capacity=[width] * days, express_days=days, express_fee=3,
        suppliers=[dict(fee=4, threshold=2, rebate=1) for _ in range(2)],
        items=items, demand=[[random.randrange(4) for _ in items] for _ in range(2 * nodes)],
    )
    policies = []
    for _ in range(count):
        regular = [[random.randrange(2) if node.bit_length() + item["lead"] <= days else 0
                    for item in items] for node in range(1, nodes + 1)]
        express = [[random.randrange(2) for _ in items] for _ in range(nodes)]
        policies.append(dict(regular=regular, express=express))
    return data, policies


def benchmark(args):
    data, plans = fixture(args.days, args.items, args.batch_size, args.seed)
    reference = [perishable.evaluate(data, plan) for plan in plans]
    runners = {
        "scalar": lambda: [perishable.evaluate(data, plan) for plan in plans],
        "batch_one": lambda: perishable.evaluate_batch(data, plans),
        "batch_two": lambda: perishable.evaluate_batch(data, plans, workers=2),
    }
    timings = {name: [] for name in runners}
    for run in range(args.repeats + 1):
        order = list(runners)
        offset = run % len(order)
        for name in order[offset:] + order[:offset]:
            start = perf_counter()
            costs = runners[name]()
            elapsed = perf_counter() - start
            if costs != reference:
                raise RuntimeError(f"{name} produced a different cost")
            if run:
                timings[name].append(elapsed)
    return dict(settings=vars(args), seconds=timings,
                median_seconds={name: median(times) for name, times in timings.items()})


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--days", type=int, default=7)
    parser.add_argument("--items", type=int, default=12)
    parser.add_argument("--batch-size", type=int, default=16)
    parser.add_argument("--repeats", type=int, default=3)
    parser.add_argument("--seed", type=int, default=1729)
    args = parser.parse_args()
    if not 1 <= args.days <= 16 or min(args.items, args.batch_size, args.repeats) < 1:
        parser.error("Use 1 to 16 days and positive item, batch and repeat counts")
    if (1 << args.days) * args.items * args.batch_size > 8_000_000:
        parser.error("Reduce the tree width, horizon or batch size")
    print(json.dumps(benchmark(args), indent=2))
