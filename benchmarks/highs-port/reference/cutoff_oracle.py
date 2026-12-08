"""Generate binary64 scalar cutoff fixtures with the pinned HiGHS probe."""

import argparse
import itertools
import json
import math
from pathlib import Path
import struct
import subprocess


def bits(value):
    return struct.pack(">d", value).hex()


def fixtures(probe):
    # These costs and domains let HiGHS classify the objective from a real
    # model. Include integers with a gcd, fractional spacing, and a genuinely
    # continuous objective.
    profiles = (
        ("integer", [1.0, 3.0], [1, 1]),
        ("integer_gcd", [2.0, -4.0], [1, 1]),
        ("fractional", [0.25, -0.75], [1, 1]),
        ("continuous", [0.25, -0.75], [1, 0]),
    )
    incumbents = (-8.0, 0.0, 8.0)
    gaps = ((0.0, 0.0), (0.5, 0.0), (0.0, 0.125), (1.0, 0.125))
    for profile, sign, offset, incumbent, tol, (absolute, relative) in itertools.product(
        profiles, (1, -1), (0.0, 7.0, 1e16), incumbents, (1e-7, 1e-5), gaps
    ):
        name, costs, integrality = profile
        yield scenario(
            probe, name, costs, integrality, sign, offset, incumbent, tol, absolute, relative
        )
    for name, costs, integrality in profiles:
        for sign in (1, -1):
            for pivot in (-8.0, 0.0, 0.5, 8.0, 2.0**53):
                for incumbent in (math.nextafter(pivot, -math.inf), pivot,
                                  math.nextafter(pivot, math.inf)):
                    yield scenario(
                        probe, name, costs, integrality, sign, 16.0, incumbent,
                        1e-7, 0.0, 0.0
                    )


def scenario(probe, name, costs, integrality, sign, offset, incumbent, tol, absolute, relative):
    # HiGHS transforms maximization to minimization before calling the scalar
    # cutoff routine. Pass oriented costs and offset, while recording user sense
    # and offset separately. Do not round through the offset-bearing incumbent.
    oriented_costs = [sign * cost for cost in costs]
    oriented_offset = sign * offset
    transport = [
        "cutoff", "2", "0", "0", bits(oriented_offset),
        *(bits(cost) for cost in oriented_costs),
        bits(0.0), bits(0.0), bits(1.0), bits(1.0),
        *(str(kind) for kind in integrality),
        "0",  # Empty CSR row pointer.
        bits(incumbent), bits(tol), bits(absolute), bits(relative),
    ]
    captured = subprocess.run(
        [probe], input=" ".join(transport), text=True, capture_output=True, check=True
    )
    data = json.loads(captured.stdout)
    assert data["loaded_model"]["offset"] == bits(oriented_offset)
    assert data["loaded_model"]["objective"] == list(map(bits, oriented_costs))
    assert data["loaded_model"]["integrality"] == integrality
    assert data["result"]["feasibility"] == bits(tol), data
    return {
        "profile": name,
        "sense": "minimize" if sign == 1 else "maximize",
        "original_offset": bits(offset),
        "oriented_incumbent": bits(incumbent),
        "absolute_gap": bits(absolute),
        "relative_gap": bits(relative),
        "oriented_costs": list(map(bits, oriented_costs)),
        "integrality": integrality,
        **data["result"],
    }


def number(encoded):
    return struct.unpack(">d", bytes.fromhex(encoded))[0]


def compare_native(native, rows, mutate_sense=False):
    transport = []
    for row in rows:
        sign = 1 if row["sense"] == "minimize" else -1
        offset = sign * number(row["original_offset"])
        value = number(row["oriented_incumbent"]) + offset
        if mutate_sense and row["sense"] == "maximize":
            value, offset = -value, -offset
        transport.append(" ".join([
            bits(value), bits(offset), row["feasibility"], row["scale"],
            row["absolute_gap"], row["relative_gap"],
            *row["oriented_costs"], bits(row["integrality"][1]),
        ]))
    solved = subprocess.run(
        [native.resolve()], input="\n".join(transport), text=True, capture_output=True, check=True
    )
    responses = solved.stdout.splitlines()
    assert len(responses) == len(rows)
    counts = {}
    details = []
    spacing_counts = {}
    for row, response in zip(rows, responses, strict=True):
        sign = 1 if row["sense"] == "minimize" else -1
        offset = sign * number(row["original_offset"])
        incumbent = number(row["oriented_incumbent"])
        value = incumbent + offset
        improvement, gap, detected = response.split()
        scale = number(row["scale"])
        spacing = 1.0 / scale if scale else 0.0
        if number(detected) == spacing:
            spacing_category = "match"
        elif scale and abs(offset) >= 2**49 and number(detected) == 0.0:
            # Rust's production classification excludes objective ranges
            # whose offset consumes the reserved representable lattice bits.
            spacing_category = "native_guard_rejected_large_offset"
        else:
            spacing_category = "difference"
            details.append({"kind": "spacing", "native": detected, "highs": bits(spacing), "fixture": row})
        spacing_counts[spacing_category] = spacing_counts.get(spacing_category, 0) + 1
        for key, native_bits in zip(("improvement", "gap"), (improvement, gap), strict=True):
            expected = number(row[key]) + offset
            observed = number(native_bits)
            if not math.isfinite(observed) or observed >= value:
                category = "difference"
            elif bits(expected) == native_bits:
                category = "bit_match"
            elif abs(expected - observed) <= 2 * max(math.ulp(expected), math.ulp(observed)):
                category = "within_two_ulps"
            elif abs(expected - observed) <= 2 * (
                math.ulp(number(row[key])) + math.ulp(offset) + math.ulp(expected)
            ):
                # Rust adds the margin after restoring the offset. HiGHS
                # restores the offset after the margin. Cancellation can
                # amplify a one-ULP intermediate rounding discrepancy.
                category = "offset_arithmetic_order"
            elif (
                value - offset != incumbent
                and number(row["scale"]) != 0.0
                and abs(expected - observed)
                    <= 1.0 / number(row["scale"]) + 2 * (math.ulp(expected) + math.ulp(observed))
            ):
                # HiGHS keeps the objective sum offset-free. Adding a large
                # offset can erase a neighbor before Rust receives this input.
                category = "offset_transport_loses_incumbent_bits"
            else:
                category = "difference"
            counts[category] = counts.get(category, 0) + 1
            if category == "difference":
                details.append({"kind": key, "native": native_bits, "highs": bits(expected), "fixture": row})
    return {
        "rows": len(rows), "decisions": 2 * len(rows), "counts": counts,
        "spacing_counts": spacing_counts, "differences": details,
    }


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--probe", required=True, type=Path)
    parser.add_argument("--output", required=True, type=Path)
    parser.add_argument("--native", type=Path)
    parser.add_argument("--comparison", type=Path)
    parser.add_argument("--mutate-native-sense", action="store_true",
                        help="inject wrong Rust max orientation for sensitivity testing")
    args = parser.parse_args()
    if (args.native is None) != (args.comparison is None):
        parser.error("--native and --comparison are required together")
    rows = list(fixtures(args.probe.resolve()))
    args.output.write_text("".join(json.dumps(row, sort_keys=True) + "\n" for row in rows))
    print(f"Captured {len(rows)} pinned HiGHS cutoff rows")
    if args.native is not None:
        comparison = compare_native(args.native, rows, args.mutate_native_sense)
        args.comparison.write_text(json.dumps(comparison, indent=2) + "\n")
        print(f"Compared {comparison['decisions']} scalar decisions: {comparison['counts']}")
        print(f"Compared {len(rows)} live spacing classifications: {comparison['spacing_counts']}")
        if comparison["differences"]:
            raise SystemExit(1)


if __name__ == "__main__":
    main()
