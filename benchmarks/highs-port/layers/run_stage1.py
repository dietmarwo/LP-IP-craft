#!/usr/bin/env python3
"""Compare HiGHS and Rust scaling bit-for-bit on frozen and generated LPs."""
import argparse
from hashlib import sha256
import itertools
import json
import math
from pathlib import Path
import random
import struct
import subprocess

STEPS = [(0, 20), (1, 20), (-1, 20), (1, 20), (2, 20), (3, 6),
         (4, 20), (-1, 20), (4, 20), (-1, 20), (0, 20)]
SEED = 20261206


def parent_fixture(path):
    data = memoryview(path.read_bytes())
    pos = 0

    def read(fmt):
        nonlocal pos
        r = struct.unpack_from("<" + fmt, data, pos)
        pos += struct.calcsize("<" + fmt)
        return r

    def vector(fmt):
        length, = read("Q")
        return read(f"{length}{fmt}")

    columns, rows, sense, offset = read("iiid")
    cost, lo, up, rl, ru = [vector("d") for _ in range(5)]
    count, = read("Q")
    assert count == 0, "expected a continuous relaxation fixture"
    orientation, m_cols, m_rows = read("iii")
    assert (columns, rows) == (m_cols, m_rows)
    start, end, index = [vector("i") for _ in range(3)]
    assert not end
    return columns, rows, orientation, sense, offset, [
        start, index, vector("d"), cost, lo, up, rl, ru,
    ]


def convert(data):
    a = data["matrix"]
    box = [
        [sign * math.inf if v is None else v for v in data[key]]
        for key, sign in (
            ("variable_lower", -1), ("variable_upper", 1),
            ("row_lower", -1), ("row_upper", 1),
        )
    ]
    return len(box[0]), len(box[2]), 2, 1 if data["sense"] == "minimize" else -1, data["objective_offset"], [
        a["indptr"], a["indices"], a["values"], data["objective"], *box,
    ]


def generated(gen, rows, columns, orientation, sense, magnitude):
    cells = [[] for _ in range(rows if orientation == 2 else columns)]
    for col in range(columns):
        for row in range(rows):
            if gen.random() < 0.35:
                value = (-1 if gen.randrange(2) else 1) * gen.uniform(0.21, 4.9) * 2. ** gen.randrange(-magnitude, magnitude + 1)
                a, b = (row, col) if orientation == 2 else (col, row)
                cells[a].append((b, value))
    start, index, values = [0], [], []
    for cell in cells:
        gen.shuffle(cell)
        for j, value in cell:
            index.append(j)
            values.append(value)
        start.append(len(index))

    def bounds(count):
        pairs = [(-math.inf, math.inf), (-math.inf, 4.), (-0., math.inf), (-3., 3.), (2., 2.)]
        box = [gen.choice(pairs) for _ in range(count)]
        return [p[0] for p in box], [p[1] for p in box]

    cost = [gen.choice([0., -0., -0.023, 3.7, -15.9]) for _ in range(columns)]
    return columns, rows, orientation, sense, gen.uniform(-3., 3.), [
        start, index, values, cost, *bounds(columns), *bounds(rows),
    ]


def packet(case, operations):
    n, m, orientation, sense, offset, arrays = case
    def binary64(x):
        return f"{struct.unpack('>Q', struct.pack('>d', x))[0]:x}"
    lines = [f"{n} {m} {orientation} {sense} {binary64(offset)}"]
    for slot, values in enumerate(arrays):
        render = str if slot < 2 else binary64
        lines.append(" ".join(itertools.chain([str(len(values))], map(render, values))))
    lines.append(str(len(operations)))
    lines.extend(f"{step} {limit}" for step, limit in operations)
    return ("\n".join(lines) + "\n").encode()


def invoke(exe, fixture):
    return subprocess.run([str(exe)], input=fixture, capture_output=True, check=True, timeout=30).stdout


def main():
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument("--reference", required=True, type=Path)
    p.add_argument("--rust", required=True, type=Path)
    p.add_argument("--parent", required=True, type=Path)
    p.add_argument("--cases", nargs="*", type=Path, default=[])
    p.add_argument("--out", required=True, type=Path)
    a = p.parse_args()
    a.out.mkdir(parents=True, exist_ok=True)
    gen = random.Random(SEED)
    cases = [("lectsched-parent", parent_fixture(a.parent), STEPS)]
    cases.extend((path.stem, convert(json.loads(path.read_text())), STEPS) for path in a.cases)
    cases.extend(
        (f"synthetic-{k}", generated(gen, *[gen.randrange(0, 16) for _ in range(2)],
                                     1 + k % 2, (-1 if k % 3 else 1), k % 27),
         [(strategy, (cap + k) % 21) for strategy, cap in STEPS])
        for k in range(256)
    )
    results = []
    for name, case, steps in cases:
        fixture = packet(case, steps)
        expected = invoke(a.reference, fixture)
        actual = invoke(a.rust, fixture)
        if expected != actual:
            for suffix, content in (("input", fixture), ("cpp", expected), ("rust", actual)):
                (a.out / f"{name}.{suffix}").write_bytes(content)
            for i, (x, y) in enumerate(itertools.zip_longest(expected.splitlines(), actual.splitlines())):
                if x != y:
                    diff = next((j for j, (u, v) in enumerate(itertools.zip_longest(
                        (x or b"").split(), (y or b"").split())) if u != v), 0)
                    raise AssertionError((name, i // 15, i % 15, diff,
                                          (x or b"").split()[diff:diff+3],
                                          (y or b"").split()[diff:diff+3]))
        results.append({
            "case": name, "columns": case[0], "rows": case[1], "operations": len(steps),
            "input": sha256(fixture).hexdigest(), "output": sha256(expected).hexdigest(),
        })
        if name == "lectsched-parent":
            (a.out / "composed_scale.txt").write_bytes(actual)
    report = {"seed": SEED, "cases": len(results), "operations": sum(r["operations"] for r in results),
              "comparisons": results}
    (a.out / "summary.json").write_text(json.dumps(report, indent=2) + "\n")
    print(f"Matched all binary64 fields and indices on {report['cases']} LPs and "
          f"{report['operations']} transitions.")


if __name__ == "__main__":
    main()
