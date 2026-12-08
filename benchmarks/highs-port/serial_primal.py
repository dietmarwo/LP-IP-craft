#!/usr/bin/env python3
"""Replay ordered private RENS decisions on the captured HiGHS LP response."""
import argparse
import gzip
import hashlib
import json
import math
from pathlib import Path
import re
import struct
import subprocess
import sys

sys.path.insert(0, str(Path(__file__).resolve().parents[2] / "scripts"))
from mps_to_model import parse_mps


def digest(path):
    return hashlib.sha256(path.read_bytes()).hexdigest()


def bits(value):
    return struct.pack(">d", value).hex()


def unbits(value):
    return struct.unpack(">d", bytes.fromhex(value))[0]


def text(path):
    if path.suffix == ".gz":
        return gzip.decompress(path.read_bytes()).decode("ascii")
    return path.read_text(encoding="ascii")


def read_events(path):
    events = []
    current = None
    for line in text(path).splitlines():
        key, *values = line.split()
        if key == "event":
            if current is not None or len(values) != 8:
                raise ValueError("invalid reference event header")
            phase, level, seq, col, value, infeasible, depth, pivots = values
            current = dict(phase=phase, level=int(level), seq=int(seq), column=int(col),
                           value=bits(float.fromhex(value)), conflict=bool(int(infeasible)),
                           depth=int(depth), pivots=int(pivots), change=[], cuts=[], clauses=[])
        elif current is None:
            raise ValueError("reference field outside event")
        elif key == "end":
            events.append(current)
            current = None
        elif key == "change":
            col, side, value, reason, index = values
            current[key].append([int(col), int(side), bits(float.fromhex(value)), int(reason), int(index)])
        elif key == "cut":
            pool, row, rhs, *terms = values
            assert len(terms) % 2 == 0
            current["cuts"].append(dict(
                pool=int(pool), row=int(row), rhs=bits(float.fromhex(rhs)),
                terms=[[int(terms[k]), bits(float.fromhex(terms[k + 1]))]
                       for k in range(0, len(terms), 2)],
            ))
        elif key == "clause":
            pool, clause, *literals = values
            assert len(literals) % 3 == 0
            current["clauses"].append(dict(
                pool=int(pool), clause=int(clause),
                literals=[[int(literals[k]), int(literals[k + 1]), bits(float.fromhex(literals[k + 2]))]
                          for k in range(0, len(literals), 3)],
            ))
        elif key in {"lower", "upper", "val", "cost", "row_lower", "row_upper",
                     "point", "row_dual", "reduced_cost", "objective", "edge_weights"}:
            current[key] = [bits(float.fromhex(value)) for value in values]
        elif key == "model":
            n, m, model_rows, offset, tolerance, cutoff = values
            current.update(n=int(n), m=int(m), model_rows=int(model_rows),
                           offset=bits(float.fromhex(offset)), tolerance=bits(float.fromhex(tolerance)),
                           cutoff=bits(float.fromhex(cutoff)))
        elif key in {"col_basis", "row_basis", "ptr", "idx", "integrality", "order",
                     "columns", "rows", "inferences", "basic_order"}:
            current[key] = list(map(int, values))
        else:
            raise ValueError(f"unknown reference field {key}")
    if current is not None or not events:
        raise ValueError("incomplete reference trace")
    return events


def ordered_csr(ptr, idx, val):
    indices, values = [], []
    for start, end in zip(ptr, ptr[1:]):
        for column, value in sorted(zip(idx[start:end], val[start:end], strict=True)):
            indices.append(column)
            values.append(value)
    return ptr, indices, values


def reference_model(event):
    n, m = event["n"], event["m"]
    assert len(event["lower"]) == len(event["upper"]) == len(event["point"]) == n
    assert len(event["columns"]) == len(event["col_basis"]) == n
    assert len(event["rows"]) == event["model_rows"] <= len(event["row_basis"]) == m
    assert len(event["ptr"]) == m + 1 and event["ptr"][-1] == len(event["idx"]) == len(event["val"])
    assert event["integrality"] and set(event["integrality"]) <= {0, 1}
    ptr, idx, val = ordered_csr(event["ptr"], event["idx"], event["val"])
    return dict(
        sense="minimize", objective_offset=unbits(event["offset"]),
        objective=list(map(unbits, event["cost"])),
        kinds=["integer" if v else "continuous" for v in event["integrality"]],
        variable_lower=list(map(unbits, event["lower"])), variable_upper=list(map(unbits, event["upper"])),
        row_lower=list(map(unbits, event["row_lower"])), row_upper=list(map(unbits, event["row_upper"])),
        matrix=dict(indptr=ptr, indices=idx, values=list(map(unbits, val))),
    )


def execute(exe, model, mode, payload, tolerance, deadline):
    def numbers(items, infinity=None):
        return [bits(infinity if item is None else item) for item in items]

    kind = {"continuous": 0, "integer": 1, "binary": 2}
    matrix = model["matrix"]
    n = len(model["objective"])
    m = len(model["row_lower"])
    lines = [
        ["serial-primal/1"], [mode], [m, n, len(matrix["values"])],
        numbers([model["objective_offset"], tolerance, deadline]), [model["sense"]],
        numbers(model["objective"]), [kind[k] for k in model["kinds"]],
        numbers(model["variable_lower"], -math.inf), numbers(model["variable_upper"], math.inf),
        numbers(model["row_lower"], -math.inf), numbers(model["row_upper"], math.inf),
        matrix["indptr"], matrix["indices"], numbers(matrix["values"]), *payload,
    ]
    result = subprocess.run(
        [str(exe)], input="".join(" ".join(map(str, line)) + "\n" for line in lines),
        capture_output=True, text=True, check=True, timeout=deadline + 2,
    )
    trials, current, stage6_first = [], None, None
    for line in result.stdout.splitlines():
        key, *parts = line.split()
        if key == "stage6_first":
            stage6_first = int(parts[0])
        elif key == "trial":
            side, col, value, outcome, erows, eterms, mrows, mterms, limited = parts
            current = dict(side=side, column=int(col), value=value, outcome=outcome,
                           exact_rows=int(erows), exact_terms=int(eterms), mixed_rows=int(mrows),
                           mixed_terms=int(mterms), limited=limited == "true", change=[])
        elif key == "change":
            col, lower, upper = parts
            current["change"].append([int(col), lower, upper])
        elif key == "learned":
            current["learned_endpoint"] = [int(parts[0]), parts[1]]
        elif key == "end":
            assert current is not None
            trials.append(current)
            current = None
        else:
            raise ValueError(f"unknown Rust event {key}")
    assert current is None
    return trials, stage6_first


def box_difference(lower, upper, reference, tolerance=1e-7):
    differences = []
    for j, (lo, hi, ref_lo, ref_hi) in enumerate(zip(
        lower, upper, reference["lower"], reference["upper"], strict=True,
    )):
        native = [unbits(lo), unbits(hi)]
        other = [unbits(ref_lo), unbits(ref_hi)]
        if any(not math.isclose(a, b, rel_tol=0, abs_tol=tolerance) for a, b in zip(native, other)):
            differences.append(j)
    return differences


def prefix_comparison(start, reference, trials):
    lower, upper = list(start["lower"]), list(start["upper"])
    output = []
    for index, (expected, actual) in enumerate(zip(reference, trials)):
        old_lower, old_upper = lower.copy(), upper.copy()
        for col, lo, hi in actual["change"]:
            lower[col], upper[col] = lo, hi
        if expected["phase"] == "backtrack":
            side, col, value = "lower", reference[index - 1]["column"], bits(
                unbits(reference[index - 1]["value"]) + 1
            )
        else:
            side, col, value = expected["phase"], expected["column"], expected["value"]
        decision_matches = (actual["side"], actual["column"], actual["value"], actual["outcome"]) == (
            side, col, value, "conflict" if expected["conflict"] else "live"
        )
        changed = box_difference(lower, upper, expected)
        output.append(dict(
            step=index + 1, event=expected["phase"], column=col, decision_matches=decision_matches,
            differing_columns=len(changed),
            first_differences=[
                dict(column=j, native=[lower[j], upper[j]],
                     reference=[expected["lower"][j], expected["upper"][j]]) for j in changed[:10]
            ],
            native_fixed=sum(unbits(lo) == unbits(hi) for lo, hi in zip(lower, upper, strict=True)),
            reference_fixed=sum(unbits(lo) == unbits(hi)
                                for lo, hi in zip(expected["lower"], expected["upper"], strict=True)),
        ))
        if actual["outcome"] != "live":
            lower, upper = old_lower, old_upper
    if len(reference) != len(trials):
        output.append(dict(event="event_count", reference=len(reference), native=len(trials),
                           decision_matches=False, differing_columns=0))
    return output


def isolated_conflict(exe, initial, reference, step, deadline):
    expected = reference[step - 1]
    prior = initial if step == 1 else reference[step - 2]
    # Retest the same branch on precisely the preceding reference domain.
    start = dict(initial, lower=prior["lower"], upper=prior["upper"])
    model = reference_model(start)
    col = expected["column"]
    reason = next((change for change in expected["change"]
                   if change[0] == col and change[3] >= 0), None)
    if reason is None:
        return None
    matches = [clause for clause in expected["clauses"]
               if [clause["pool"], clause["clause"]] == reason[3:]]
    if not matches:
        return None
    clause, = matches
    literals = []
    for j, side, value in clause["literals"]:
        integer = unbits(value)
        if not integer.is_integer():
            raise ValueError("fractional threshold in integer conflict replay")
        literals.extend([j, side, int(integer)])
    assert literals
    result = {}
    for mode in ("box", "conflict"):
        payload = [initial["point"], [col]]
        if mode == "conflict":
            payload.append(literals)
        trials, _ = execute(exe, model, mode, payload, unbits(initial["tolerance"]), deadline)
        assert trials and trials[0]["side"] == expected["phase"]
        assert trials[0]["value"] == expected["value"]
        compared, = prefix_comparison(start, [expected], trials[:1])
        result[mode] = dict(compared=compared, trial=trials[0])
    # A portability control: seed the first batch with this one reference
    # clause and find the next divergence. This does not replay learning.
    inherited, _ = execute(exe, reference_model(initial), "conflict",
                           [initial["point"], initial["order"], literals],
                           unbits(initial["tolerance"]), deadline)
    carried = prefix_comparison(initial, reference, inherited)
    # Test whether our row propagator can independently refute the clause's
    # full antecedent on the initial active model. This verdict is separate
    # from the hypothesis that imports the reference clause.
    assumed = reference_model(initial)
    for j, side, value in clause["literals"]:
        bound = unbits(value)
        if side == 0:
            assumed["variable_lower"][j] = max(assumed["variable_lower"][j], bound)
        else:
            assumed["variable_upper"][j] = min(assumed["variable_upper"][j], bound)
    (recheck,), _ = execute(exe, assumed, "check_box", [], unbits(initial["tolerance"]), deadline)
    model_rows = initial["model_rows"]
    matrix = assumed["matrix"]
    terms = matrix["indptr"][model_rows]
    assumed["row_lower"] = assumed["row_lower"][:model_rows]
    assumed["row_upper"] = assumed["row_upper"][:model_rows]
    assumed["matrix"] = dict(indptr=matrix["indptr"][:model_rows + 1],
                             indices=matrix["indices"][:terms], values=matrix["values"][:terms])
    (model_row_recheck,), _ = execute(
        exe, assumed, "check_box", [], unbits(initial["tolerance"]), deadline,
    )
    return dict(
        step=step, column=col, clause=clause, arms=result, scope="captured replay only",
        first_batch_with_clause=carried, recheck_full_antecedent=recheck,
        recheck_on_model_row_prefix=model_row_recheck,
    )


def verify(model, x, tolerance=1e-7):
    if len(x) != len(model["objective"]) or any(not math.isfinite(value) for value in x):
        raise ValueError("invalid point dimension or non-finite value")

    def violation(values, lower, upper):
        return max(0., *(lo - v for v, lo in zip(values, lower, strict=True) if lo is not None),
                   *(v - hi for v, hi in zip(values, upper, strict=True) if hi is not None))

    matrix = model["matrix"]
    activity = [
        math.fsum(matrix["values"][k] * x[matrix["indices"][k]] for k in range(start, end))
        for start, end in zip(matrix["indptr"], matrix["indptr"][1:])
    ]
    residuals = dict(
        bounds=violation(x, model["variable_lower"], model["variable_upper"]),
        rows=violation(activity, model["row_lower"], model["row_upper"]),
        integrality=max(0., *(abs(v - round(v)) for v, k in zip(x, model["kinds"], strict=True)
                             if k != "continuous")),
    )
    return dict(
        objective=math.fsum([model["objective_offset"], *(c * v for c, v in
                            zip(model["objective"], x, strict=True))]),
        residuals=residuals, checked=max(residuals.values()) <= tolerance,
    )


def mapping(path):
    columns, rows = [], []
    for line in text(path).splitlines():
        kind, index, old, *scope = line.split()
        dest = columns if kind == "column" else rows
        assert len(dest) == int(index)
        dest.append(int(old) if kind == "column" else [int(old), scope[0]])
    assert len(set(columns)) == len(columns)
    return columns, rows


def audit_return(capture, original_model, launch_models):
    lift = []
    next_parent = None
    for depth in reversed(range(4)):
        stem = capture / f"lectsched-2-success-level-{depth}"
        colmap, rows = mapping(stem.with_suffix(".map"))
        child = list(map(float.fromhex, text(stem.with_suffix(".prelift")).splitlines()))
        parent = list(map(float, text(stem.with_suffix(".lifted")).splitlines()))
        assert len(colmap) == len(child)
        assert all(0 <= j < len(parent) for j in colmap)
        rewrites = [[i, j, bits(child[i]), bits(parent[j])] for i, j in enumerate(colmap)
                    if abs(child[i] - parent[j]) > 1e-7]
        checked = verify(launch_models[depth], child)
        assert checked["checked"], (depth, checked)
        linked = next_parent is None or all(abs(a - b) <= 1e-7
                                            for a, b in zip(next_parent, child, strict=True))
        lift.append(dict(
            depth=depth, child_columns=len(colmap), parent_columns=len(parent),
            rows_by_scope={scope: sum(s == scope for _, s in rows) for _, scope in rows},
            map_sha256=digest(stem.with_suffix(".map")), vector_sha256=digest(stem.with_suffix(".lifted")),
            child_sha256=digest(stem.with_suffix(".prelift")), retained_coordinate_rewrites=rewrites,
            child_matches_next_return=linked, child_check=checked,
        ))
        next_parent = parent
    compact = list(map(float, text(capture / "lectsched-2-depth4.point").splitlines()))
    deep_check = verify(launch_models[3], compact)
    original_check = verify(original_model, next_parent)
    assert deep_check["checked"] and original_check["checked"]
    return dict(deep=deep_check, original=original_check, map_chain=lift)


def highs_summary(path):
    content = text(path)
    patterns = {
        "status": r"^  Status\s+(.+)$",
        "nodes": r"^  Nodes\s+(\d+)$",
        "pivots": r"^  LP iterations\s+(\d+)$",
        "primal_bound": r"^  Primal bound\s+(\S+)$",
        "dual_bound": r"^  Dual bound\s+(\S+)$",
    }
    report = {}
    for key, pattern in patterns.items():
        match = re.search(pattern, content, re.M)
        report[key] = match[1] if match else None
    return report


def reference_child(exe, capture, output, name, deadline):
    opt = output / "child.options"
    opt.write_text(
        f"threads = 1\nparallel = off\nrandom_seed = 0\nmip_max_nodes = 200\n"
        f"mip_rel_gap = 0\nmip_abs_gap = 0\ntime_limit = {deadline}\n"
    )
    solved = subprocess.run([str(exe), str(capture / (name + ".mps")), "--options_file", str(opt)],
                            capture_output=True, text=True, check=True, timeout=deadline + 3, cwd=output)
    log = output / f"{name}.highs.log"
    log.write_text(solved.stdout)
    return highs_summary(log)


def main():
    ap = argparse.ArgumentParser(description=__doc__)
    ap.add_argument("--capture", type=Path, required=True)
    ap.add_argument("--original", type=Path, required=True)
    ap.add_argument("--native", type=Path, required=True)
    ap.add_argument("--highs", type=Path, required=True, help="ordinary pinned HiGHS binary")
    ap.add_argument("--out", type=Path, required=True)
    ap.add_argument("--case-seconds", type=int, default=15)
    ap.add_argument("--require-match", action="store_true")
    args = ap.parse_args()
    src, out, native, highs = (path.resolve() for path in (args.capture, args.out, args.native, args.highs))
    if args.case_seconds <= 0:
        ap.error("--case-seconds must be positive")
    out.mkdir(parents=True, exist_ok=True)
    records = read_events(src / "domain.txt")
    original_text = text(args.original)
    originals, _ = parse_mps(original_text)
    summary = dict(
        schema="serial-primal/1", native_sha256=digest(native), highs_sha256=digest(highs),
        original_sha256=digest(args.original),
        original_mps_sha256=hashlib.sha256(original_text.encode("ascii")).hexdigest(),
        reference_capture_sha256=digest(src / "domain.txt"),
        case_seconds=args.case_seconds, prefixes={}, child_boxes={}, original_return=None,
        live_reference=highs_summary(src / "highs.log"),
    )
    normalized = out / "reference.jsonl"
    normalized.write_text("".join(json.dumps(event, allow_nan=False) + "\n" for event in records))
    for depth in (0, 4):
        initial, *reference = [event for event in records if event["level"] == depth]
        assert initial["phase"] == "evaluate"
        phases = [event["phase"] for event in reference]
        if depth == 0:
            assert len(phases) == 38 and set(phases) == {"lower", "upper"}
        else:
            assert phases == ["lower", "upper", "backtrack"]
        model = reference_model(initial)
        trials, stage6_first = execute(native, model, "box", [initial["point"], initial["order"]],
                                       unbits(initial["tolerance"]), args.case_seconds)
        comparison = prefix_comparison(initial, reference, trials)
        learned, _ = execute(native, model, "learn", [initial["point"], initial["order"]],
                             unbits(initial["tolerance"]), args.case_seconds)
        learned_comparison = prefix_comparison(initial, reference, learned)
        mutation = dict(reference[0], lower=list(reference[0]["lower"]))
        column = mutation["column"]
        mutation["lower"][column] = bits(unbits(mutation["lower"][column]) + 1.)
        assert box_difference(reference[0]["lower"], reference[0]["upper"], mutation) == [column]
        first_difference = next((item for item in comparison
                                 if not item["decision_matches"] or item["differing_columns"]), None)
        summary["prefixes"][depth] = dict(
            first_stage6_column=stage6_first, first_reference_column=reference[0]["column"],
            columns=initial["n"], rows=initial["m"], comparison=comparison, native_trials=trials,
            corruption_control=dict(event="lower", column=column, detected=True),
            reference_first_ordered_changes=reference[0]["change"][:16],
            first_divergence=first_difference, learned_comparison=learned_comparison,
            learned_endpoints=[
                dict(step=i, column=trial["column"], side=trial["side"], value=trial["value"],
                     anchor=trial["learned_endpoint"])
                for i, trial in enumerate(learned, start=1) if "learned_endpoint" in trial
            ],
            isolated_conflict=isolated_conflict(native, initial, reference, first_difference["step"],
                                      args.case_seconds)
            if first_difference and first_difference["event"] in {"lower", "upper"} else None,
        )
    models = {}
    for name in ("lectsched-2-1", "lectsched-2-2", "lectsched-2-3", "lectsched-2-depth4"):
        path = src / (name + ".mps")
        model, names = parse_mps(text(path))
        models[name] = model
        basis = src / (name + ".bas")
        case = dict(mps_sha256=digest(path), basis_sha256=digest(basis),
                    columns=len(model["objective"]), rows=len(model["row_lower"]),
                    highs=reference_child(highs, src, out, name, args.case_seconds))
        if name != "lectsched-2-depth4":
            col = names["columns"].index("C0000010")
            trials, _ = execute(native, model, "split", [[col]], 1e-7, args.case_seconds)
            stopped, _ = execute(native, model, "stopped_split", [[col]], 1e-7, args.case_seconds)
            assert len(stopped) == 2 and all(trial["outcome"] == "stopped" for trial in stopped)
            case.update(split_column=col, split=trials, both_conflict=all(
                trial["outcome"] == "conflict" for trial in trials
            ))
            expected_reject = name in {"lectsched-2-1", "lectsched-2-2"}
            assert case["both_conflict"] == expected_reject
            case["cancelled_sides_open"] = True
        summary["child_boxes"][name] = case
    middle = [src / f"lectsched-2-success-level-{depth}.mps" for depth in (1, 2)]
    summary["intermediate_launches"] = [
        dict(mps_sha256=digest(path), basis_sha256=digest(path.with_suffix(".bas"))) for path in middle
    ]
    launch_models = [models["lectsched-2-3"], *(parse_mps(text(path))[0] for path in middle),
                     models["lectsched-2-depth4"]]
    summary["original_return"] = audit_return(src, originals, launch_models)
    summary["captured_batch_gate"] = "passed" if all(
        all(item["decision_matches"] and not item["differing_columns"]
            for item in prefix["learned_comparison"])
        for prefix in summary["prefixes"].values()
    ) else "open"
    (out / "result.json").write_text(json.dumps(summary, indent=2, allow_nan=False) + "\n")
    print(f"Captured batch gate {summary['captured_batch_gate']}. Replay evidence in {out / 'result.json'}.")
    if args.require_match and summary["captured_batch_gate"] != "passed":
        sys.exit(1)


if __name__ == "__main__":
    main()
