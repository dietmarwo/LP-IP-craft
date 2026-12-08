#!/usr/bin/env python3
"""Compare the frozen reference-order root and tree proof checkpoints."""
import argparse
import csv
from fractions import Fraction
import json
import math
from pathlib import Path
import subprocess

from serial_primal import digest, parse_mps, text, verify
from stage2_bound import boxed_lower


def finite(value):
    number = float(value)
    return number if math.isfinite(number) else None


def layers(path):
    with path.open() as src:
        records = list(csv.DictReader(src))
    offset = [int(record["original"]) for record in records]
    assert sorted(set(offset)) == sorted(offset)
    return records, offset


def domain(model):
    return dict(lower=model["variable_lower"], upper=model["variable_upper"])


def executable(args, model, mode, **inputs):
    packet = dict(model=model, mode=mode, seconds=args.seconds, pivot_cap=args.pivots) | inputs
    result = subprocess.run([str(args.native)], input=json.dumps(packet, allow_nan=False),
                            check=True, capture_output=True, text=True, timeout=args.seconds + 3)
    return json.loads(result.stdout)


def probe(args, model, basis=None):
    response = subprocess.run([str(args.probe), str(model), str(basis) if basis else "-",
                               str(args.pivots), str(args.seconds)],
                              check=True, text=True, capture_output=True, timeout=args.seconds + 3)
    values = dict(line.split(maxsplit=1) for line in response.stdout.splitlines())
    return dict(status=values["status"], pivots=int(values["pivots"]),
                objective=finite(values.get("objective", "nan")),
                point=list(map(float, values.get("point", "").split())),
                dual=list(map(float, values.get("dual", "").split())),
                ray=list(map(float, values.get("ray", "").split())))


def row_terms(model, row):
    a = model["matrix"]
    first, last = a["indptr"][row:row + 2]
    return dict(zip(a["indices"][first:last], a["values"][first:last], strict=True))


def check_map(original, small, columns, rows):
    assert len(columns) == len(small["objective"]) and len(rows) == len(small["row_lower"])
    assert all(0 <= j < len(original["objective"]) for j in columns)
    assert all(0 <= row < len(original["row_lower"]) for row in rows)
    retained = set(columns)
    coefficients_changed = 0
    for i, r in enumerate(rows):
        before = {j: c for j, c in row_terms(original, r).items() if j in retained and c}
        after = {columns[j]: c for j, c in row_terms(small, i).items() if c}
        coefficients_changed += before != after
    assert small["sense"] == original["sense"]
    assert small["objective_offset"] == original["objective_offset"]
    assert small["objective"] == [original["objective"][j] for j in columns]
    return dict(rows=len(rows), columns=len(columns), changed_retained_coefficients=coefficients_changed,
                removed_rows=len(original["row_lower"]) - len(rows),
                removed_columns=len(original["objective"]) - len(columns))


def exact_incumbent(model, point):
    x = list(map(Fraction, point))
    for index, value in enumerate(x):
        lower, upper = model["variable_lower"][index], model["variable_upper"][index]
        assert (lower is None or lower <= value) and (upper is None or value <= upper)
        assert model["kinds"][index] == "continuous" or value.denominator == 1
    for i, (lower, upper) in enumerate(zip(model["row_lower"], model["row_upper"], strict=True)):
        total = sum(Fraction(coefficient) * x[j] for j, coefficient in row_terms(model, i).items() if x[j])
        assert (lower is None or lower <= total) and (upper is None or total <= upper)
    return Fraction(model["objective_offset"]) + sum(
        Fraction(c) * value for c, value in zip(model["objective"], x, strict=True) if c
    )


def compare_deductions(setup, stack, original, original_rows):
    restored = domain(original)
    lower, upper = list(restored["lower"]), list(restored["upper"])
    with stack.open() as stream:
        ordered = list(csv.DictReader(stream))
    reference = []
    for change in ordered:
        col = int(change["col"])
        is_upper = change["side"] == "U"
        value = float(change["value"])
        (upper if is_upper else lower)[col] = value
        reason = int(change["reason"])
        row = original_rows[int(change["index"])] if reason in (-3, -4) else None
        reference.append(dict(column=col, side=change["side"], value=value, reason=reason, row=row))
    expected = dict(lower=lower, upper=upper)
    native = setup["projected_domain"]
    differences = [j for j, (a, b, c, d) in enumerate(zip(
        expected["lower"], expected["upper"], native["lower"], native["upper"], strict=True))
                   if (a, b) != (c, d)]
    # Keep the separately applied cap in both sequences. Rust emits a row
    # change for signed zero on the first row. Numeric equality treats it as
    # unchanged, and skipping that record gives the effective bound order.
    native_actions = [dict(column=setup["carrier"], side="U",
                           value=setup["cap_domain"]["upper"][setup["carrier"]])]
    prior = {side: list(values) for side, values in setup["cap_domain"].items()}
    for item in setup["deductions"]:
        j = item["column"]
        for name, side in (("lower", "L"), ("upper", "U")):
            if item[name] != prior[name][j]:
                native_actions.append(dict(column=j, side=side, value=item[name]))
                prior[name][j] = item[name]
    prefix = 0
    for first, second in zip(native_actions, reference):
        if any(first[k] != second[k] for k in ("column", "side", "value")):
            break
        prefix += 1
    return dict(
        reference_changes=len(reference), native_changes=len(native_actions), common_prefix=prefix,
        first_native=native_actions[prefix] if prefix < len(native_actions) else None,
        first_reference=reference[prefix] if prefix < len(reference) else None,
        final_domain_differences=differences, reference_domain=expected,
    )


def root(args):
    original, names = parse_mps(text(args.neos))
    start = json.loads(args.start.read_text())
    checked = verify(original, start)
    assert checked["checked"]
    warm = args.root_traces / "neos-914441-warm-control.lp_solved.0.2792"
    warm_mps = Path(f"{warm}.mps")
    first, _ = parse_mps(text(warm_mps))
    _, first_rows = layers(Path(f"{warm}.rows"))
    _, first_cols = layers(Path(f"{warm}.bounds"))
    assert first_rows == list(range(len(original["row_lower"])))
    assert first_cols == list(range(len(original["objective"])))
    warm_map = check_map(original, first, first_cols, first_rows)
    assert warm_map["changed_retained_coefficients"] == 0
    assert first["row_lower"] == original["row_lower"] and first["row_upper"] == original["row_upper"]

    unrestricted = args.root_traces / "neos-914441-warm-no-objective.root_enter.0.0.bounds"
    entry, entry_cols = layers(unrestricted)
    assert entry_cols == first_cols
    shared_model = {
        **original,
        **{f"variable_{side}": [finite(row[side]) for row in entry] for side in ("lower", "upper")},
    }
    setup = executable(args, shared_model, "setup", start=start)
    original_setup = executable(args, original, "setup", start=start)
    assert setup["certified_objective"] == 9347772 and setup["eligibility"] == "eligible"
    first_bad = next(j for j, u in enumerate(original["variable_upper"]) if u == 1.)
    bad = start.copy()
    bad[first_bad] = 2.
    rejected = executable(args, original, "setup", start=bad)
    assert rejected["eligibility"] == "rejected_start" and rejected["oriented_cutoff"] is None
    stack = args.root_traces / "neos-914441-warm-control.root_enter.0.0.stack"
    compared = compare_deductions(setup, stack, shared_model, first_rows)
    assert compared["reference_domain"] == domain(first)
    highs = probe(args, warm_mps)
    assert highs["status"] == "Infeasible" and highs["ray"]
    common = executable(args, original, "farkas", domain=domain(first), row_dual=highs["ray"])
    proof, rejected_at = boxed_lower(first, highs["ray"], [0.] * len(first["objective"]))
    assert common["farkas_margin"] is None or (proof is not None and 0 < common["farkas_margin"] <= proof)

    same_box = executable(args, original, "root_lp", domain=domain(first), restart=False)
    native_driver = executable(args, original, "root_proof", start=start)
    assert native_driver["verified_original_bound"] == original_setup["certified_objective"]
    assert native_driver["first_lp"]["bounds"] == original_setup["projected_domain"]
    stopped_driver = executable(args, original, "root_proof", start=start, **{"pivot_cap": 0})
    certified_point = original_setup["certified_point"]
    exact_objective = exact_incumbent(original, certified_point)
    assert exact_objective == native_driver["verified_original_bound"]
    proof_lp = native_driver["restart_lp"] or native_driver["first_lp"]
    bounds = proof_lp["bounds"]
    original_box = {**original, "variable_lower": bounds["lower"], "variable_upper": bounds["upper"]}
    exact_driver_margin, driver_rejection = boxed_lower(
        original_box, proof_lp["row_duals"], [0.] * len(original["objective"]),
    )
    assert exact_driver_margin is not None and 0 < proof_lp["farkas_margin"] <= exact_driver_margin
    native_driver["independent_exact_margin"] = str(exact_driver_margin)
    native_driver["independent_rejection"] = driver_rejection
    native_driver["independent_exact_objective"] = str(exact_objective)
    assert stopped_driver["pivots"] == 0 and stopped_driver["verified_original_bound"] is None

    restart = args.root_traces / "neos-914441-warm-no-objective.lp_solved.1.19709"
    restarted_path = Path(f"{restart}.mps")
    restarted, _ = parse_mps(text(restarted_path))
    _, row_map = layers(Path(f"{restart}.rows"))
    _, col_map = layers(Path(f"{restart}.bounds"))
    remap = check_map(original, restarted, col_map, row_map)
    restarted_ref = probe(args, restarted_path)
    restarted_lp = executable(args, restarted, "root_lp", domain=domain(restarted), restart=False)
    assert restarted_ref["status"] == "Optimal"
    assert abs(restarted_lp["lp"]["objective"] - restarted_ref["objective"]) <= 0.1
    return dict(
        original_sha256=digest(args.neos), start_sha256=digest(args.start), start_check=checked,
        setup=setup, original_setup=original_setup, rejected_start=rejected, rejected_column=names["columns"][first_bad],
        reference_scope_map=warm_map, comparison=compared, same_lp=dict(
            highs_pivots=highs["pivots"], reference_farkas=highs["ray"], verifier=common,
            exact_reference_margin=str(proof) if proof is not None else None,
            exact_rejection=rejected_at, native=same_box,
        ),
        native_driver=native_driver, stopped_driver=stopped_driver,
        reference_alternate_restart=dict(
            map_audit=remap, row_map=row_map, col_map=col_map,
            reduced_reference=dict(status=restarted_ref["status"], pivots=restarted_ref["pivots"],
                                   objective=restarted_ref["objective"]),
            reduced_native=restarted_lp,
        ),
    )


def frozen_tree(path, model, names):
    base = {}
    snapshots = []
    for raw in text(path).splitlines():
        key, *values = raw.split("\t")
        if key == "event":
            snapshots.append(dict(name=values[0], status=values[1], objective=float.fromhex(values[2]),
                                  pivots=int(values[3])))
        elif key in ("split", "grandchild_split", "column_names", "row_names", "start",
                     "row_indptr", "row_indices", "row_values", "row_lower", "row_upper", "cost"):
            base[key] = values
        elif snapshots:
            snapshots[-1][key] = values
    assert base["column_names"] == names["columns"] and base["row_names"] == names["rows"]
    for field in ("row_indptr", "row_indices"):
        assert list(map(int, base[field])) == model["matrix"][field[4:]]
    assert list(map(float.fromhex, base["row_values"])) == model["matrix"]["values"]
    assert list(map(float.fromhex, base["cost"])) == model["objective"]
    for side in ("lower", "upper"):
        assert [finite(float.fromhex(x)) for x in base[f"row_{side}"]] == model[f"row_{side}"]
    start = list(map(float.fromhex, base["start"]))
    assert verify(model, start)["checked"]
    ops = dict(parent=dict(op="root"))
    for name, which, side, index in (
        ("down", "split", "down", 3), ("up", "split", "up", 4),
        ("down_down", "grandchild_split", "down", 3), ("down_up", "grandchild_split", "up", 4),
    ):
        split = base[which]
        ops[name] = dict(op=side, column=int(split[0]), value=float.fromhex(split[index]))
    events = []
    for snap in snapshots:
        active = {side: [finite(float.fromhex(x)) for x in snap[side]] for side in ("lower", "upper")}
        dual = list(map(float.fromhex, snap["row_dual"]))
        basis = list(map(int, snap["column_basis"] + snap["row_basis"]))
        events.append(dict(name=snap["name"], domain=active, row_dual=dual, basis=basis,
                           reference_objective=snap["objective"], reference_pivots=snap["pivots"],
                           **ops.get(snap["name"], dict(op="restore"))))
    assert len(events) == 9
    assert events[0]["domain"] == domain(model)
    return events, start


def write_highs_basis(path, states, names):
    tags = {"lower": 0, "basic": 1, "upper": 2, "zero": 3}
    n = len(names["columns"])
    m = len(names["rows"])
    assert len(states) == n + m
    body = "HiGHS_basis_file v2\nValid\n"
    body += f"# Columns {n}\n" + "".join(
        f"{name} {tags[status]}\n" for name, status in zip(names["columns"], states[:n], strict=True))
    body += f"# Rows {m}\n" + "".join(
        f"{name} {tags[status]}\n" for name, status in zip(names["rows"], states[n:], strict=True))
    path.write_text(body)


def tree(args):
    model, names = parse_mps(text(args.swath))
    events, start = frozen_tree(args.swath_trace, model, names)
    common = executable(args, model, "common_tree", events=events)
    assert len(common) == len(events) and all(step["domain_matched"] for step in common)
    for event, got in zip(events, common, strict=True):
        exact, rejection = boxed_lower({
            **model, "variable_lower": event["domain"]["lower"], "variable_upper": event["domain"]["upper"],
        }, event["row_dual"])
        assert got["safe_bound"] is not None and exact is not None and got["safe_bound"] <= exact
        got["exact_bound"] = str(exact)
        got["reference_pivots"] = event["reference_pivots"]
        got["reference_objective"] = event["reference_objective"]
        got["name"] = event["name"]
    perturbed = list(events[0]["row_dual"])
    perturbed[0] += 2. ** -40
    mutation = executable(args, model, "common_tree", events=[dict(events[0], row_dual=perturbed)])
    assert mutation[0]["safe_bound"] is None
    repaired_mutation = executable(args, model, "repaired_dual",
                                   domain=events[0]["domain"], row_dual=perturbed)
    assert repaired_mutation["safe_bound"] is None
    wrong_snapshot = executable(args, model, "common_tree",
                                events=[events[0], events[1], dict(events[2], domain=events[0]["domain"])])
    assert not wrong_snapshot[-1]["domain_matched"]
    cold = executable(args, model, "tree", events=events, basis=None)
    imported = executable(args, model, "tree", events=events, basis=events[0]["basis"])
    cutoff = verify(model, start)["objective"]
    for arm in (cold, imported):
        for event, native in zip(events, arm, strict=True):
            assert native["bounds"] == event["domain"]
            assert native["status"] == "optimal"
            assert abs(native["objective"] - event["reference_objective"]) <= 1e-7
            box = {**model, "variable_lower": event["domain"]["lower"],
                   "variable_upper": event["domain"]["upper"]}
            exact, reason = boxed_lower(box, native["row_duals"])
            assert native["safe_bound"] is not None
            assert exact is not None and native["safe_bound"] <= exact
            native["independent_endpoint"] = str(exact) if exact is not None else None
            native["independent_rejection"] = reason
            native["name"] = event["name"]
            native["strict_disposition"] = (
                "open_below_checked_objective" if native["safe_bound"] < cutoff
                else "bound_reaches_checked_objective"
            )
        for child, restored, before in ((2, 3, 1), (4, 5, 1), (1, 6, 0), (7, 8, 0)):
            assert arm[restored]["basis"] == arm[before]["basis"] and arm[restored]["pivots"] == 0
            assert arm[child]["bounds"] != arm[restored]["bounds"]
    basis = args.out / "swath-native-parent.bas"
    write_highs_basis(basis, cold[0]["basis"]["states"], names)
    highs_cold = probe(args, args.swath)
    highs_imported = probe(args, args.swath, basis=basis)
    assert abs(highs_cold["objective"] - highs_imported["objective"]) <= 1e-7
    return dict(original_sha256=digest(args.swath), trace_sha256=digest(args.swath_trace),
                start=verify(model, start), common=common, cold=cold, imported_highs_basis=imported,
                open_column_perturbation=mutation[0], repaired_open_column_perturbation=repaired_mutation,
                wrong_domain_snapshot=wrong_snapshot[-1],
                highs_native_basis_root={
                    "cold_pivots":highs_cold["pivots"], "imported_pivots":highs_imported["pivots"],
                    "objective": highs_imported["objective"],
                })


def main():
    p = argparse.ArgumentParser(description=__doc__)
    for key in ("native", "probe", "neos", "start", "root-traces", "swath", "swath-trace", "out"):
        p.add_argument(f"--{key}", type=lambda value: Path(value).resolve(), required=True)
    p.add_argument("--seconds", type=float, default=30.)
    p.add_argument("--pivots", type=int, default=15000)
    args = p.parse_args()
    args.out.mkdir(parents=True, exist_ok=True)
    for name, function in (("root", root), ("tree", tree)):
        result = function(args)
        header = dict(schema="serial-proof/1", native=digest(args.native), reference=digest(args.probe),
                      seconds=args.seconds, pivots=args.pivots)
        (args.out / f"{name}.json").write_text(json.dumps({**header, **result}, allow_nan=False) + "\n")
        print(f"Recorded {name} replay")


if __name__ == "__main__":
    main()
