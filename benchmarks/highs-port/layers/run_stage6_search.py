#!/usr/bin/env python3
"""Drive isolated Stage 6 search operators with common inputs."""
import argparse
from hashlib import sha256
from itertools import zip_longest
import json
from pathlib import Path
import random
import subprocess


def queue():
    yield "8"
    # Signed-zero ties, limit equality, global-bound pruning, slot reuse.
    yield "I -0.0 1.0 3 1 0 L 2.0 0"
    yield "I 0.0 1.0 2 1 0 U 1.0 1"
    yield "I 0.0 1.0 4 2 1 U 2.0 0 U 1.0 2"
    yield "Q 0 1.0"
    yield "Q 0 1.5"
    yield "Q 0 2.0"
    yield "E"
    yield "B"
    yield "I -1.0 4.0 1 1 1 L 3.0 3"
    yield "L 0.0"
    yield "I 0.0 2.0 2 1 1 U 2.0 4"
    yield "I 1.0 2.0 2 1 1 L 3.0 5"
    yield "P 3.0"
    yield "G 1 1.0 2.999999 0.000001"
    yield "L inf"
    rng = random.Random(564)
    for label in range(6, 1006):
        mode = rng.randrange(10)
        if mode < 6:
            lb = rng.randrange(-8, 16) / 4
            estimate = lb + rng.randrange(12) / 4
            candidates = rng.sample(range(8), rng.randrange(6))
            bounds = " ".join(
                f"{j} {rng.choice('LU')} {rng.randrange(-4, 9)}"
                for j in candidates
            )
            yield f"I {lb} {estimate} {rng.randrange(1, 44)} {len(candidates)} {bounds} {label}"
        elif mode == 6:
            yield rng.choice("BE")
        elif mode == 7:
            yield f"P {rng.randrange(-4, 18) / 4}"
        elif mode == 8:
            yield f"L {rng.randrange(-8, 20) / 4}"
        else:
            yield f"G {rng.randrange(8)} {rng.randrange(-6, 0)} {rng.randrange(1, 10)} 0.0"
        if label % 25 == 4:
            yield f"Q {label % 8} {(label % 12) / 2}"
    for _ in range(100):
        yield "B"


def score():
    yield "5 8"
    rng = random.Random(290)
    for i in range(900):
        col = rng.randrange(5)
        mode = rng.randrange(12)
        if mode < 4:
            yield f"G {col} {rng.choice([-0.77, -0.25, -0.1, 0.12, 0.5])} {rng.randrange(20) / 17}"
        elif mode < 6:
            yield f"I {col} {rng.choice('LU')} {rng.randrange(200)}"
        elif mode == 6:
            yield f"C {col} {rng.choice('LU')}"
        elif mode == 7:
            yield f"F {col} {rng.choice('LU')}"
        elif mode == 8:
            yield f"D {rng.choice([1., 2., 11., 1e6])}"
        elif mode == 9:
            yield f"M {rng.choice([0, 1, 8, 18, 100])}"
        else:
            yield "A"
        if i % 25 == 12:
            for _ in range(400):
                yield "A"
        yield f"Q {col} {rng.randrange(-30, 29) + rng.choice([.125, .33, .51, .9])} 0.000001"


def cutoff():
    rng = random.Random(1883)
    for i in range(600):
        scale = rng.choice([0., 1., 2., 8.])
        offset = rng.choice([0., -0.0, 2., -2., 1e16, -1e16])
        upper = rng.choice([0., -0., offset, -offset, rng.randrange(-200, 200) / 8, 1e100])
        absolute = rng.choice([0., 1e-9, 1e-6, .125, .5, 10.])
        relative = rng.choice([0., 1e-9, 1e-6, .001, .125])
        yield f"C{i} {scale} {offset} {rng.choice([0., 1e-6])} 1e-9 {upper} {absolute} {relative}"


def branch():
    yield "B0 3 1 1e-6 1e-6"
    yield ".5 .5 .5 1 1 1 1 1 4"
    yield ".5 -.5 .5 1 1 1 1 2 2"
    yield ".5 -.5 .5 1 1 1 1 3 3"
    rng = random.Random(137)
    for i in range(1, 701):
        count = rng.randrange(1, 32)
        yield f"B{i} {count} {rng.randrange(2)} 1e-6 {rng.choice([1e-6, .001, .01])}"
        for _ in range(count):
            gain = [rng.choice([0., 1e-6, .01, 1., 2., 10., 'inf']) for _ in range(2)]
            reliability = [int(value != 'inf' and bool(rng.randrange(2))) for value in gain]
            open_nodes = [rng.randrange(7), rng.randrange(7)]
            yield " ".join(map(str, (
                rng.choice([.125, .25, .333, .5, .8]), rng.choice([-.125, .25, .33]),
                rng.randrange(40) / 36, *gain, *reliability, *open_nodes,
            )))


def bounds():
    rng = random.Random(142)
    for i in range(320):
        count = rng.randrange(1, 12)
        yield f"P{i} {count} 2 {rng.choice([1e-6, 1e-7])}"
        for j in range(count):
            lo = rng.choice([-4.0000001, -1.999999, -.0000001, -0., 0., .0000001, 1.75])
            hi = lo + rng.choice([0., .00000001, .1, 1.2, 10.])
            if j % 5 == 3:
                lo = "-inf"
            if j % 5 == 4:
                hi = "inf"
            yield f"{lo} {hi} {rng.randrange(2)}"
        yield "-inf inf"
        yield "1 0" if i % 7 == 3 else "0 1"


def checked_run(args, mode, inputs):
    tape = ("\n".join(inputs) + "\n").encode()
    (args.out / f"{mode}.input").write_bytes(tape)
    results = []
    for name, engine in (("highs", args.highs), ("rust", args.rust)):
        result = subprocess.check_output([engine, mode], input=tape, timeout=30)
        (args.out / f"{mode}.{name}.trace").write_bytes(result)
        results.append(result)
    if results[0] != results[1]:
        for idx, (expected, got) in enumerate(zip_longest(*(v.splitlines() for v in results)), 1):
            if expected != got:
                raise ValueError(f"{mode} line {idx}\nHiGHS {expected!r}\nRust {got!r}")
    return {
        "input_sha256": sha256(tape).hexdigest(),
        "trace_sha256": sha256(results[0]).hexdigest(),
        "matched_events": len(results[0].splitlines()),
    }


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    for name in ("highs", "rust", "out"):
        parser.add_argument("--" + name, required=True, type=Path)
    args = parser.parse_args()
    args.out.mkdir(parents=True, exist_ok=True)
    operators = (("queue", queue), ("score", score), ("cutoff", cutoff), ("branch", branch), ("bounds", bounds))
    report = {mode: checked_run(args, mode, inputs()) for mode, inputs in operators}
    (args.out / "components.json").write_text(json.dumps(report, indent=2) + "\n")
    print(json.dumps(report, indent=2))


if __name__ == "__main__":
    main()
