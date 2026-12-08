#!/usr/bin/env python3
"""Compare live RENS visits and interval batches after root separation."""

import argparse
import json
import os
from pathlib import Path
import subprocess

from run_stage6_ipx import compare
from run_stage6_live import audit, model_tape, parse_mps, point, read_text
from run_stage6_presolve import number, records
from run_stage6_root_lp import numeric_agreement


def first_rens(path, visit_limit):
    start = None
    orders, points, intervals, visits = [], [], [], []
    reoptimizations, events, domains = [], [], []
    for line in path.open():
        key, _, _ = line.partition(" ")
        if key in ("root-lp-pivot", "root-lp-flip", "root-lp-rebuild") and start is not None:
            events.append((key, tuple(map(number, line.split()[1:]))))
            continue
        if not (key.startswith("rens-") or key == "submip-launch"):
            continue
        _, *values = line.split()
        if key == "rens-start":
            if start is not None:
                break
            start = tuple(map(number, values))
        elif start is None:
            continue
        elif key == "rens-order":
            orders = tuple(map(int, values))
        elif key == "rens-point":
            points.append(tuple(map(number, values)))
            if len(points) == len(domains) == visit_limit:
                break
        elif key == "rens-domain":
            domains.append(tuple(map(number, values)))
            if len(points) == len(domains) == visit_limit:
                break
        elif key == "rens-eval":
            visits.append(tuple(map(number, values)))
            reoptimizations.append(events)
            events = []
        elif key in ("rens-interval", "rens-bound"):
            intervals.append((key, tuple(map(number, values))))
        elif key == "submip-launch":
            break
    return start, orders, points, intervals, visits, reoptimizations, domains


def first_launch(path):
    launch = []
    for line in path.open():
        if line == "submip-launch-end\n":
            return launch
        if line.startswith("submip-"):
            key, *data = line.split()
            launch.append((key, *map(number, data)))
    return []


def first_aliases(path):
    aliases = []
    for line in path.open():
        if line == "submip-alias-end\n":
            return aliases
        if line.startswith("submip-alias "):
            aliases.append(tuple(map(number, line.split()[1:])))
    return None


def launch_tape(launch, aliases=()):
    cols, num_rows = map(int, launch[0][2:4])
    columns = [[] for _ in range(cols)]
    variables, sides = [], []
    for key, *values in launch[1:]:
        if key == "submip-col":
            _, lo, hi, cost, kind, _ = values
            variables.append(f"{cost} {lo} {hi} {int(kind != 0)}")
        elif key == "submip-row":
            _, lo, hi, _ = values
            sides.append((lo, hi))
        elif key == "submip-entry":
            j, i, value = values
            columns[int(j)].append((int(i), value))
    if len(variables) != cols or len(sides) != num_rows:
        raise ValueError("incomplete sub-MIP model")
    tape = [f"{cols} {num_rows}", *variables, *(f"{lo} {hi}" for lo, hi in sides)]
    for column in columns:
        entries = " ".join(f"{i} {value}" for i, value in column)
        tape.append(f"{len(column)} {entries}")
    tape.extend(f"{int(column)} {int(related)} {scale} {constant}"
                for column, related, scale, constant in aliases)
    return ("\n".join(tape) + "\n").encode()


FIRST_CHILD_PHASES = (
    ("initial-rows", []), ("initial-columns", ["columns"]), ("fast", ["fast"]),
    ("child-after-conflict", ["inherited"]), ("child-after-aggregator", ["aggregate"]),
    ("parallel", ["child-parallel"]),
)

THIRD_CHILD_PHASES = (
    *FIRST_CHILD_PHASES[:-1], ("before-parallel", ["child-before-parallel"]),
    FIRST_CHILD_PHASES[-1], ("after-parallel", ["child-fast"]),
    ("strengthen", ["child-strengthen"]), ("after-strengthen", ["child-after-strengthen"]),
    ("enumeration", ["child-enumeration"]),
)


def child_presolve(rust, out, launch, aliases, phases, order_path=None):
    result = {}
    tape = launch_tape(launch, aliases)
    native_name = "rust-child-order-replay" if order_path is not None else "rust-child"
    for phase, args in phases:
        native, reference = out / f"{native_name}.{phase}", out / f"highs-child.{phase}"
        env = dict(os.environ, LPIP_LAYER_NATIVE_PRESOLVE_STATE=str(native))
        env.pop("LPIP_LAYER_STRENGTHEN_ORDER_REPLAY", None)
        if order_path is not None:
            env["LPIP_LAYER_STRENGTHEN_ORDER_REPLAY"] = str(order_path)
        with (out / f"{native_name}.{phase}.log").open("wb") as log:
            subprocess.run([rust, "mip-presolve-csc", *args], input=tape, stdout=subprocess.DEVNULL,
                           stderr=log, env=env, check=True, timeout=30)
        a, b = list(records(reference)), list(records(native))
        fields = lambda index: index >= 2
        result[phase] = {
            "ordered": numeric_agreement(a, b, 1e-9, fields),
            "canonical": numeric_agreement(sorted(a), sorted(b), 1e-9, fields),
        }
    return result


def first_child_events(path, label):
    launches = 0
    for line in path.open():
        if line.startswith("submip-launch "):
            launches += 1
            if launches > 1:
                break
        if launches and line.startswith(label + " "):
            yield (label, *map(number, line.split()[1:]))


def top_level_retries(path):
    """Keep ordered RENS observations through the third top-level launch."""
    events = {}
    launches = 0
    in_launch = False
    for line in path.open():
        key, _, fields = line.rstrip().partition(" ")
        if key == "submip-launch":
            if not fields.startswith("1 "):
                break
            launches += 1
            in_launch = True
        if launches == 0:
            continue
        if key == "submip-alias-end":
            in_launch = False
            if launches == 3:
                break
        elif in_launch and key.startswith("submip-") and fields:
            events.setdefault("launches", []).append((key, *map(number, fields.split())))
        elif key in ("rens-retry", "rens-eval", "rens-point", "rens-domain", "rens-interval",
                     "rens-bound", "rens-lp-basis", "root-lp-pivot", "root-lp-rebuild", "root-lp-flip",
                     "child-empty-conflict"):
            values = tuple(map(number, fields.split()))
            if key == "root-lp-pivot":
                values = values[:4]
            events.setdefault(key, []).append(values)
        elif key == "submip-result":
            events.setdefault(key, []).append(tuple(fields.split()))
    return launches, events


def compare_retries(reference, native):
    (expected_count, expected), (actual_count, actual) = map(top_level_retries, (reference, native))
    result = {}
    for key in sorted(expected.keys() | actual.keys()):
        a, b = expected.get(key, ()), actual.get(key, ())
        if key in ("rens-point", "rens-domain", "rens-lp-basis"):
            rows = [compare(x, y, 1e-9 if key == "rens-point" else 0.) for x, y in zip(a, b)]
            difference = next(({"record": i, **row["first_difference"]}
                               for i, row in enumerate(rows) if row.get("first_difference")), None)
            if difference is None and len(a) != len(b):
                difference = {"reference_length": len(a), "rust_length": len(b)}
            result[key] = {"reference": len(a), "rust": len(b), "first_difference": difference,
                           "maximum_absolute_delta": max((row["maximum_absolute_delta"] for row in rows),
                                                         default=0.)}
        else:
            result[key] = numeric_agreement(a, b, 0., lambda _: False)
    matches = (
        expected_count == actual_count == 3
        and len(expected.get("rens-retry", ())) == 2
        and len(expected.get("submip-result", ())) == 2
        and all(row["first_difference"] is None for row in result.values())
    )
    a, b = [events.get("rens-bound", ()) for events in (expected, actual)]
    start = 0
    content_mismatches = []
    sizes = [int(interval[-1]) for interval in expected.get("rens-interval", ())]
    for batch, size in enumerate(sizes):
        end = start + size
        if sorted(a[start:end]) != sorted(b[start:end]):
            content_mismatches.append(batch + 1)
        start = end
    return {"reference_launches": expected_count, "rust_launches": actual_count,
            "events": result, "matches": matches,
            "bound_batches_same_contents": start == len(a) == len(b) and not content_mismatches}


def tagged(path, tag):
    with path.open() as trace:
        return [tuple(map(number, line.split()[1:])) for line in trace if line.startswith(tag + " ")]


def compare_child_enumeration(args, child_out, launch, aliases, reference, order_path):
    tape = launch_tape(launch, aliases)
    inherited = child_out.parent / "native-inferences.3"
    expected_model = list(records(child_out / "highs-child.enumeration"))
    expected_leaves = tagged(reference, "enum-row")
    results = {}
    for mode, phase in (
        ("native", "child-binary-enumeration"),
        ("order-replay", "child-binary-enumeration"),
        ("native-clique-finalisation", "child-enumeration-cliques"),
        ("before-probing", "child-before-probing"),
    ):
        state = child_out / f"{mode}.enumeration"
        trace = child_out / f"{mode}.enumeration.trace"
        env = dict(os.environ, LPIP_LAYER_NATIVE_PRESOLVE_STATE=str(state),
                   LPIP_LAYER_CHILD_INFERENCES=str(inherited), LPIP_LAYER_ENUMERATION_SCORES="1")
        for name in ("LPIP_LAYER_ENUMERATION_REPLAY", "LPIP_LAYER_STRENGTHEN_ORDER_REPLAY"):
            env.pop(name, None)
        if mode == "order-replay":
            env["LPIP_LAYER_ENUMERATION_REPLAY"] = str(order_path)
        with trace.open("wb") as stream:
            subprocess.run([args.rust, "mip-presolve-csc", phase],
                           input=tape, stdout=stream, env=env, check=True, timeout=30)
        snapshot = list(records(state))
        target = (list(records(child_out / "highs-child.before-probing"))
                  if mode == "before-probing" else expected_model)
        observed_leaves = tagged(trace, "enum-row")
        results[mode] = {
            "shape": snapshot[0][1:4],
            "leaves": numeric_agreement(expected_leaves, observed_leaves, 0., lambda _: False),
            "model_ordered": numeric_agreement(target, snapshot, 1e-9, lambda i: i >= 2),
            "model_canonical": numeric_agreement(sorted(target), sorted(snapshot), 1e-9,
                                                 lambda i: i >= 2),
        }
    return {"reference_shape": expected_model[0][1:4], **results}


def compare_child_root_lp(args, child_out, reference, lp_tape):
    trace = child_out / "rust-common-root-lp.trace"
    with lp_tape.open("rb") as tape, trace.open("wb") as output:
        subprocess.run([args.rust, "child-root-lp"], stdin=tape, stdout=output, check=True, timeout=30)
    expected_iterations = next(row[-1] for row in tagged(reference, "root") if row[:2] == (1, 0))
    result = tagged(trace, "child-root-lp-finish")
    expected, = tagged(reference, "child-root-lp-point")
    actual = tagged(trace, "child-root-lp-point")
    return {"reference_iterations": expected_iterations,
            "rust_iterations": result[0][0] if result else None,
            "point": compare(expected, actual[0] if actual else (), 1e-9)}


def compare_recursive_result(reference, native, model):
    results = []
    for path in (reference, native):
        terminal = tagged(path, "finish")
        with path.open() as trace:
            candidate = point(trace, number)
        primal = audit(model, candidate)
        results.append({"finish": terminal[0] if terminal else None, "original_point": primal,
                        "exact_integer_feasibility": exact_integer_feasibility(model, candidate)})
    expected, actual = results
    a, b = expected["finish"], actual["finish"]
    matches = bool(
        a and b and a[0] == b[0] == 7 and b[1] <= a[1] and b[2] <= a[2]
        and a[3:] == b[3:]
        and actual["original_point"] and actual["original_point"]["within_1e-6"]
        and actual["original_point"]["objective"] == b[3]
        and actual["exact_integer_feasibility"] is not False
    )
    return {"highs": expected, "rust": actual, "matches": matches}


def exact_integer_feasibility(model, candidate):
    if candidate is None or any(kind == "continuous" for kind in model["kinds"]):
        return None
    data = model["matrix"]
    quantities = (*model["variable_lower"], *model["variable_upper"],
                  *model["row_lower"], *model["row_upper"], *data["values"])
    if any(value is not None and value != int(value) for value in quantities):
        return None
    point = [round(value) for value in candidate]
    if any(abs(x - y) > 1e-6 for x, y in zip(point, candidate)):
        return False

    def within(x, lower, upper):
        return (lower is None or x >= int(lower)) and (upper is None or x <= int(upper))

    if not all(within(*box) for box in zip(point, model["variable_lower"], model["variable_upper"])):
        return False
    for row, bounds in enumerate(zip(model["row_lower"], model["row_upper"])):
        start, stop = data["indptr"][row:row + 2]
        activity = sum(int(data["values"][p]) * point[data["indices"][p]] for p in range(start, stop))
        if not within(activity, *bounds):
            return False
    return True


def compare_third_child(args, out, native, env):
    child_out = out / "third-child"
    child_out.mkdir(exist_ok=True)
    reference = child_out / "highs.trace"
    order_path = child_out / "strengthen-order.txt"
    enumeration_path = child_out / "enumeration-order.txt"
    lp_tape = child_out / "reference-child-root-lp.tape"
    for file in (order_path, enumeration_path, lp_tape):
        file.unlink(missing_ok=True)
    child_env = dict(env, LPIP_LAYER_PRESOLVE_STATE_DEPTH="1", LPIP_LAYER_PRESOLVE_CHILD_INDEX="3",
                     LPIP_LAYER_PRESOLVE_STATE=str(child_out / "highs-child"),
                     LPIP_LAYER_STRENGTHEN_ORDER=str(order_path),
                     LPIP_LAYER_ENUMERATION_ORDER=str(enumeration_path),
                     LPIP_LAYER_THIRD_CHILD_LP=str(lp_tape))
    subprocess.run([args.highs, "live", args.model, reference, "on", "30"],
                   env=child_env, check=True, timeout=90)
    ref, rust = [top_level_retries(path)[1].get("launches", ()) for path in (reference, native)]
    if not ref or ref != rust:
        return {"available": False}
    starts = [i for i, record in enumerate(rust) if record[0] == "submip-launch"]
    if len(starts) != 3:
        return {"available": False}
    launch = rust[starts[-1]:]
    aliases = [record[1:] for record in launch if record[0] == "submip-alias"]
    phases = child_presolve(args.rust, child_out, launch, aliases, THIRD_CHILD_PHASES)
    order_replay = child_presolve(
        args.rust, child_out, launch, aliases, THIRD_CHILD_PHASES[-3:], order_path,
    )
    after_dominated = numeric_agreement(
        list(records(child_out / "highs-child.after-dominated")),
        list(records(child_out / "rust-child-order-replay.after-strengthen")),
        1e-9, lambda index: index >= 2,
    )
    with reference.open() as trace:
        enumeration_setup = [line.strip() for line in trace if line.startswith("child-enumeration-prepared 3 ")]
    native_order = child_out / "rust-strengthen-order.txt"
    strength_state = child_out / "rust-strengthen-traversal.state"
    native_env = dict(os.environ, LPIP_LAYER_STRENGTHEN_NATIVE_ORDER=str(native_order),
                      LPIP_LAYER_NATIVE_PRESOLVE_STATE=str(strength_state))
    native_env.pop("LPIP_LAYER_STRENGTHEN_ORDER_REPLAY", None)
    subprocess.run([args.rust, "mip-presolve-csc", "child-strengthen"],
                   input=launch_tape(launch, aliases), stdout=subprocess.DEVNULL,
                   env=native_env, check=True, timeout=30)
    expected_order, actual_order = [file.read_text().splitlines() for file in (order_path, native_order)]
    return {"available": True, "phases": phases, "strengthening_order_replay": order_replay,
            "native_strengthening_traversal": {
                "reference_rows": len(expected_order), "rust_rows": len(actual_order),
                "matches": bool(expected_order) and actual_order == expected_order,
            },
            "after_dominated": after_dominated, "reference_enumeration_setup": enumeration_setup,
            "enumeration": compare_child_enumeration(args, child_out, launch, aliases, reference,
                                                     enumeration_path),
            "common_input_root_lp": compare_child_root_lp(args, child_out, reference, lp_tape)}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    for name in ("highs", "rust", "model", "out"):
        parser.add_argument("--" + name, required=True, type=Path)
    parser.add_argument("--separator-rounds", type=int, required=True)
    parser.add_argument("--visits", type=int, default=2)
    parser.add_argument("--require-match", action="store_true")
    parser.add_argument("--require-launch-match", action="store_true")
    parser.add_argument("--require-child-prefix-match", action="store_true")
    parser.add_argument("--require-retry-match", action="store_true")
    parser.add_argument("--compare-third-child", action="store_true")
    parser.add_argument("--require-recursive-solve-match", action="store_true")
    parser.add_argument("--compare-root-feasibility", action="store_true")
    args = parser.parse_args()
    if args.require_recursive_solve_match:
        args.compare_third_child = True
    if args.visits < 2:
        parser.error("--visits must include a bounds-only reoptimization")
    out = args.out.resolve()
    out.mkdir(parents=True, exist_ok=True)
    reference = out / "highs.trace"
    native = out / "rust.trace"
    env = dict(os.environ, LPIP_LAYER_RENS_LIVE="1")
    if args.require_child_prefix_match:
        env.update(LPIP_LAYER_PRESOLVE_STATE_DEPTH="1", LPIP_LAYER_PRESOLVE_STATE=str(out / "highs-child"),
                   LPIP_LAYER_PRESOLVE_CHILD_INDEX="1")
    if args.require_child_prefix_match or args.require_retry_match or args.compare_third_child:
        env["LPIP_LAYER_RENS_CHILD_PRESOLVE"] = "1"
    subprocess.run([args.highs, "live", args.model, reference, "on", "30"],
                   env=env, check=True, timeout=90)
    model, _ = parse_mps(read_text(args.model))
    tape = ("\n".join(model_tape(model)) + "\n").encode()
    env.update(LPIP_LAYER_CENTRE_NATIVE="1", LPIP_LAYER_SEPARATOR_ROUNDS=str(args.separator_rounds),
               LPIP_LAYER_RENS_VISITS=str(
                   max(32, args.visits) if args.require_retry_match or args.compare_third_child else args.visits
               ))
    if args.compare_third_child:
        for key in ("LPIP_LAYER_ENUMERATION_REPLAY", "LPIP_LAYER_STRENGTHEN_ORDER_REPLAY"):
            env.pop(key, None)
        env["LPIP_LAYER_RENS_INFERENCE_PREFIX"] = str(out / "native-inferences")
        env["LPIP_LAYER_RENS_CHILD_SOLVE"] = "1"
    with native.open("wb") as trace, (out / "rust.log").open("wb") as log:
        subprocess.run([args.rust, "mip-presolve-prefix", "root-lp"], input=tape,
                       stdout=trace, stderr=log, env=env, check=True, timeout=120)
    a = first_rens(reference, args.visits)
    b = first_rens(native, args.visits)
    first_mismatch = next(
        ({"index": i, "highs": x, "rust": y} for i, (x, y) in enumerate(zip(a[3], b[3])) if x != y),
        None,
    )
    if first_mismatch is None and len(a[3]) != len(b[3]):
        i = min(len(a[3]), len(b[3]))
        first_mismatch = {"index": i, "highs": next(iter(a[3][i:]), None),
                          "rust": next(iter(b[3][i:]), None)}
    pivot_matches = []
    for ref_events, native_events in zip(a[5], b[5]):
        ref_path = [(kind, *fields[:4]) for kind, fields in ref_events]
        native_path = [(kind, *fields[:4]) for kind, fields in native_events]
        pivot_matches.append(numeric_agreement(ref_path, native_path, 0., lambda _: False))
    report = {
        "reference_start": a[0], "rust_start": b[0], "start": compare(a[0], b[0]),
        "order": compare(a[1], b[1]),
        "reference_order_length": len(a[1]), "rust_order_length": len(b[1]),
        "points": [compare(x, y, 1e-9) for x, y in zip(a[2], b[2])],
        "domains": [compare(x, y) for x, y in zip(a[6], b[6])],
        "simplex_paths": pivot_matches,
        "interval_prefix": {"reference": len(a[3]), "rust": len(b[3]), "first_difference": first_mismatch},
        "reference_visits": a[4], "rust_visits": b[4],
    }
    report["matches"] = (all(report[key]["matches"] for key in ("start", "order"))
                         and all(point["matches"] for point in report["points"])
                         and all(domain["matches"] for domain in report["domains"])
                         and all(path["first_difference"] is None for path in pivot_matches)
                         and bool(a[3]) and first_mismatch is None
                         and all(len(rows) == args.visits for rows in (a[4], b[4], a[2], b[2], a[6], b[6]))
                         and a[4] == b[4])
    ref_launch, rust_launch = first_launch(reference), first_launch(native)
    if rust_launch or args.require_launch_match or args.require_child_prefix_match:
        report["launch"] = numeric_agreement(
            ref_launch, rust_launch, 1e-9, lambda index: index >= 2)
        report["launch_matches"] = bool(ref_launch and rust_launch) and (
            report["launch"]["first_difference"] is None)
    if args.require_child_prefix_match and report["launch_matches"]:
        ref_aliases, rust_aliases = first_aliases(reference), first_aliases(native)
        report["inherited_clique_substitutions"] = {"highs": ref_aliases, "rust": rust_aliases}
        report["child_presolve"] = child_presolve(
            args.rust, out, rust_launch, rust_aliases or (), FIRST_CHILD_PHASES,
        )
        for label in ("child-aggregate", "child-empty-conflict"):
            expected, actual = [list(first_child_events(path, label)) for path in (reference, native)]
            report[label] = numeric_agreement(expected, actual, 0., lambda i: i >= 2)
            report[label]["matches"] = bool(expected and actual) and report[label]["first_difference"] is None
        report["child_presolve_matches"] = ref_aliases is not None and ref_aliases == rust_aliases and all(
            phase["ordered"]["first_difference"] is None for phase in report["child_presolve"].values()
        ) and all(report[label]["matches"] for label in ("child-aggregate", "child-empty-conflict"))
    if args.require_retry_match or args.compare_third_child:
        report["top_level_retries"] = compare_retries(reference, native)
    if args.compare_third_child:
        report["third_child"] = compare_third_child(args, out, native, env)
        report["recursive_solve"] = compare_recursive_result(reference, native, model)
    if args.compare_root_feasibility:
        early = out / "rust-root-feasibility.trace"
        with early.open("wb") as stream, (out / "rust-root-feasibility.log").open("wb") as log:
            subprocess.run([args.rust, "mip-presolve-prefix", "root-feasibility"],
                           input=tape, stdout=stream, stderr=log, env=env, check=True, timeout=120)
        report["root_feasibility"] = compare_recursive_result(reference, early, model)
    data = json.dumps(report, indent=2)
    (out / "report.json").write_text(data + "\n")
    print(data)
    if args.require_match and not report["matches"]:
        raise SystemExit(1)
    if args.require_launch_match and not report["launch_matches"]:
        raise SystemExit(1)
    if args.require_child_prefix_match and not report.get("child_presolve_matches", False):
        raise SystemExit(1)
    if args.require_retry_match and not report["top_level_retries"]["matches"]:
        raise SystemExit(1)
    if args.require_recursive_solve_match:
        child = report["third_child"]
        if not (report["recursive_solve"]["matches"] and child.get("available")
                and child["native_strengthening_traversal"]["matches"]
                and child["enumeration"]["native"]["leaves"]["first_difference"] is None):
            raise SystemExit(1)
    if args.compare_root_feasibility and not report["root_feasibility"]["matches"]:
        raise SystemExit(1)


if __name__ == "__main__":
    main()
