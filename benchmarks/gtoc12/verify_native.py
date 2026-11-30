"""Compare a native GTOC12 profile with exhaustive tiny-schedule optima."""
import argparse
import json
from types import SimpleNamespace

from cluster import enumerate_oracle, generate
from model import build, check, minimum_fuel_start
from run import native


def verify(profile, seeds):
    for seed in seeds:
        case = generate("tiny", seed)
        expected = enumerate_oracle(case)["optimum"]
        matrix = build(case, "pruned")
        start = minimum_fuel_start(case, matrix)
        args = SimpleNamespace(seconds=5., gap=0., trace="")
        status, point, bound, *_ = native(matrix, start, args, profile)
        if expected is None:
            assert status == "infeasible", (seed, status)
            continue
        assert status == "optimal", (seed, status)
        replay = check(case, matrix, point, float(matrix.c @ point))
        assert replay["valid"], (seed, replay)
        assert abs(replay["score_kg"] - expected) <= 1e-5, seed
        assert abs(bound + expected) <= 1e-5, (seed, bound, expected)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--options", type=json.loads, default={})
    parser.add_argument("--cases", type=int, default=60)
    args = parser.parse_args()
    verify(args.options, range(1, args.cases + 1))
    print(json.dumps(dict(cases=args.cases, failures=0, options=args.options)))
