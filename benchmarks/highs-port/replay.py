"""Compare frozen LP-IP-craft and HiGHS decision traces in original units."""

import argparse
import hashlib
from itertools import zip_longest
import json
import math
import os
from pathlib import Path
import re
import signal
import struct
import subprocess
import sys
import time


SCHEMA = "lpip-highs-decision/1"
HERE = Path(__file__).resolve().parent
HEX = re.compile(r"[0-9a-f]{16}")
SHA256 = re.compile(r"[0-9a-f]{64}")
NUMBERS = ("objective", "bound", "cutoff")
INPUT = ("model_sha256", "start_sha256", "sense", "offset", "candidate", "node_domain")
# Region/row labels must be stable across producers before being added here.
CATEGORIES = ("kind", "decision", "cutoff_scope")


def bits(number):
    return struct.pack(">d", number).hex()


def number(value):
    if not isinstance(value, str) or not HEX.fullmatch(value):
        raise ValueError(f"expected 16 lower-case hex digits, received {value!r}")
    decoded = struct.unpack(">d", bytes.fromhex(value))[0]
    if math.isnan(decoded):
        raise ValueError("NaN cannot represent a replay quantity")
    return decoded


def digest(path):
    result = hashlib.sha256()
    with Path(path).open("rb") as handle:
        for block in iter(lambda: handle.read(65536), b""):
            result.update(block)
    return result.hexdigest()


def vector(value):
    if not isinstance(value, list) or not value:
        raise ValueError("expected a nonempty bit vector")
    return [number(x) for x in value]


def read_trace(path):
    cases = {}
    with Path(path).open() as handle:
        for line, text in enumerate(handle, 1):
            try:
                rec = json.loads(text)
                if not isinstance(rec, dict) or rec.get("schema") != SCHEMA:
                    raise ValueError(f"expected schema {SCHEMA}")
                case = rec["case"]
                if not isinstance(case, str) or not case:
                    raise ValueError("case must be a nonempty string")
                events = cases.setdefault(case, [])
                if type(rec["sequence"]) is not int or rec["sequence"] != len(events):
                    raise ValueError(f"{case} expected sequence {len(events)}")
                if rec["sense"] not in ("minimize", "maximize"):
                    raise ValueError("unknown objective sense")
                kinds = {"candidate": ("accepted", "rejected"), "prune": ("pruned", "kept")}
                kind = rec["kind"]
                if not isinstance(kind, str) or kind not in kinds:
                    raise ValueError("unknown event kind")
                if rec["decision"] not in kinds[kind]:
                    raise ValueError("decision is incompatible with event kind")
                for key in ("model_sha256", "start_sha256"):
                    value = rec[key]
                    if key == "start_sha256" and value is None:
                        continue
                    if not isinstance(value, str) or not SHA256.fullmatch(value):
                        raise ValueError(f"invalid {key}")
                if not math.isfinite(number(rec["offset"])):
                    raise ValueError("objective offset must be finite")
                if rec["cutoff_scope"] not in ("exact", "numerical", "none"):
                    raise ValueError("unknown cutoff scope")
                for key in NUMBERS:
                    if rec[key] is not None:
                        number(rec[key])
                if (rec["cutoff_scope"] == "none") != (rec["cutoff"] is None):
                    raise ValueError("cutoff presence disagrees with cutoff scope")
                if kind == "candidate":
                    values = vector(rec["candidate"])
                    if not all(math.isfinite(x) for x in values):
                        raise ValueError("candidate must be finite")
                    if "node_domain" in rec:
                        raise ValueError("candidate event cannot include a prune domain")
                    if rec["decision"] == "accepted" and rec["objective"] is None:
                        raise ValueError("accepted candidate lacks checked objective")
                else:
                    domain = rec["node_domain"]
                    if not isinstance(domain, dict) or set(domain) != {"lower", "upper"}:
                        raise ValueError("expected node domain with lower and upper vectors")
                    lower, upper = vector(domain["lower"]), vector(domain["upper"])
                    if len(lower) != len(upper) or any(a > b for a, b in zip(lower, upper)):
                        raise ValueError("invalid node domain")
                    if "candidate" in rec:
                        raise ValueError("prune event cannot include a submitted candidate")
                    if rec["decision"] == "pruned" and (rec["bound"] is None or rec["cutoff"] is None):
                        raise ValueError("pruned node lacks bound or cutoff")
                events.append(rec)
            except (ValueError, KeyError) as exc:
                raise ValueError(f"{path}:{line}: {exc}") from exc
    if not cases:
        raise ValueError(f"{path}: no decision events")
    return cases


def field_differences(left, right, absolute, relative):
    for key in INPUT + CATEGORIES:
        a, b = left.get(key), right.get(key)
        if a != b:
            yield key, a, b
    for key in NUMBERS:
        a, b = left[key], right[key]
        if a == b:
            continue
        if a is None or b is None:
            yield key, a, b
        elif not math.isclose(number(a), number(b), abs_tol=absolute, rel_tol=relative):
            yield key, a, b


def compare(left, right, absolute=0.0, relative=0.0):
    """Align frozen events by case and report all differing fields."""
    differences = []
    for case in dict.fromkeys((*left, *right)):
        lhs, rhs = left.get(case, []), right.get(case, [])
        for sequence, (a, b) in enumerate(zip_longest(lhs, rhs)):
            if a is None or b is None:
                deltas = [("event", a["kind"] if a else None, b["kind"] if b else None)]
            else:
                deltas = field_differences(a, b, absolute, relative)
            differences.extend(dict(case=case, sequence=sequence, field=field, left=x, right=y)
                               for field, x, y in deltas)
    return differences


def reconcile(differences, expected):
    if not isinstance(expected, list) or not all(isinstance(delta, dict) for delta in expected):
        raise ValueError("expected differences must be a JSON array of mismatch objects")
    remaining = expected.copy()
    unexpected = []
    for delta in differences:
        if delta in remaining:
            remaining.remove(delta)
        else:
            unexpected.append(delta)
    return unexpected, remaining


def mutation_checks(cases):
    experiment = {}
    for field, kind in (("offset", "candidate"), ("decision", "prune")):
        target = next(
            (rec for events in cases.values() for rec in events if rec["kind"] == kind), None
        )
        if target is None:
            raise ValueError(f"cannot test a {field} mutation without a {kind} event")
        altered = {case: [rec.copy() for rec in events] for case, events in cases.items()}
        mutant = altered[target["case"]][target["sequence"]]
        if field == "offset":
            offset = number(mutant["offset"])
            mutant["offset"] = bits(math.nextafter(offset, 0.0 if offset else 1.0))
        else:
            mutant["decision"] = "kept" if mutant["decision"] == "pruned" else "pruned"
        found = compare(cases, altered)
        if len(found) != 1 or found[0] != dict(
            case=target["case"], sequence=target["sequence"], field=field,
            left=target[field], right=mutant[field],
        ):
            raise ValueError(f"{field} mutation escaped at {target['case']}: {found}")
        experiment[field] = found[0]
    return experiment


def audit_history():
    """Recheck the original verifier's frozen independent certificate results."""
    exact = HERE.parent / "exact-decisions"
    sys.path.insert(0, str(exact))
    import verify

    record_id = "A-gtoc12-feasible#8"
    check = next(entry for entry in verify.all_checks() if entry["id"] == record_id)
    archive = exact / "fixtures" / "regions.json"
    fixtures = json.loads(archive.read_text())
    model_file = exact / "models" / "A.json"
    model = verify.load_model(model_file)
    verdict = verify.judge(check, fixtures, model, verify.full_optima(fixtures)["A"][0])
    if verdict["verdict"] != "sound" or verdict["structural"] or verdict.get("bound_overstated"):
        raise ValueError(f"historical prune failed independent adjudication: {verdict}")
    if verdict["certificates"] != "verified":
        raise ValueError("historical prune lacks an archived verified certificate")
    capture = exact / "decisions" / "A-gtoc12-feasible.jsonl"
    return dict(verdict, model_sha256=digest(model_file), capture_sha256=digest(capture),
                archived_oracle_sha256=digest(archive), path="after_optimum",
                bound=verify.struct_hex(float(check["claimed_bound"])),
                cutoff=verify.struct_hex(float(check["incumbent_upper"])))


def json_digest(value, *, sorted_keys=False):
    data = json.dumps(value, sort_keys=sorted_keys, separators=(",", ":")).encode()
    return hashlib.sha256(data).hexdigest()


def fixture_inputs():
    exact = HERE.parent / "exact-decisions"
    model = json.loads((exact / "models" / "A.json").read_text())
    start = model.pop("start")
    rejected = start.copy()
    rejected[0] = 2.0
    raw = (exact / "decisions" / "A-gtoc12-feasible.jsonl").read_text().splitlines()
    archived = json.loads(raw[2])
    result = {}
    for case, point, offset, kind, decision in (
        ("accepted-start", start, 16.0, "candidate", "accepted"),
        ("rejected-start", rejected, 16.0, "candidate", "rejected"),
        ("historical-prune", start, 0.0, "prune", "pruned"),
    ):
        problem = dict(model, objective_offset=offset)
        expected = dict(kind=kind, decision=decision, sense=model["sense"], offset=bits(offset),
                        model_sha256=json_digest(problem, sorted_keys=True),
                        start_sha256=json_digest(point))
        if kind == "candidate":
            expected["candidate"] = [bits(x) for x in point]
            objective = offset + math.fsum(c * x for c, x in zip(model["objective"], point))
            expected["objective"] = bits(objective)
        else:
            expected.update(node_domain=archived["node_box"], bound=archived["bound"],
                            cutoff=archived["incumbent_upper"], cutoff_scope="exact")
        result[case] = expected
    return result


def verify_fixture(cases, label):
    expected = fixture_inputs()
    if list(cases) != list(expected):
        raise ValueError(f"{label}: expected ordered fixture cases {list(expected)}, got {list(cases)}")
    for case, fields in expected.items():
        events = cases[case]
        if len(events) != 1:
            raise ValueError(f"{label}:{case}: expected one event, got {len(events)}")
        for key, value in fields.items():
            if events[0].get(key) != value:
                raise ValueError(f"{label}:{case}: {key} differs from frozen input or expected outcome")


def producer(command, output, deadline):
    argv = json.loads(command)
    if not isinstance(argv, list) or not argv or not all(isinstance(x, str) and x for x in argv):
        raise ValueError("producer command must be a JSON array of nonempty strings")
    remaining = deadline - time.monotonic()
    if remaining <= 0:
        raise ValueError("wall deadline exhausted before next producer")
    with output.open("wb") as handle, subprocess.Popen(
        argv, stdout=handle, start_new_session=True
    ) as process:
        try:
            status = process.wait(timeout=remaining)
        except subprocess.TimeoutExpired:
            os.killpg(process.pid, signal.SIGKILL)
            process.wait()
            raise
        if status:
            raise subprocess.CalledProcessError(status, argv)
    return dict(argv=argv, trace_sha256=digest(output))


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    sub = parser.add_subparsers(dest="command", required=True)
    audit = sub.add_parser("history", help="reapply exact verifier to one frozen historical prune")
    audit.add_argument("--out", type=Path)
    for command in ("compare", "run"):
        cmd = sub.add_parser(command)
        cmd.add_argument("--absolute", type=float, default=0.0)
        cmd.add_argument("--relative", type=float, default=0.0)
        cmd.add_argument("--expected-differences", type=Path)
        cmd.add_argument("--mutations", action="store_true")
        cmd.add_argument("--history", action="store_true")
        cmd.add_argument("--stage0-fixture", action="store_true",
                         help="bind both traces to the archived A model, starts, and node box")
        cmd.add_argument("--out", type=Path)
        if command == "compare":
            cmd.add_argument("left", type=Path)
            cmd.add_argument("right", type=Path)
        else:
            cmd.add_argument("--left-command", required=True)
            cmd.add_argument("--right-command", required=True)
            cmd.add_argument("--trace-dir", type=Path, required=True)
            cmd.add_argument("--wall-seconds", type=float, required=True)
    args = parser.parse_args()
    try:
        if args.command == "history":
            result, good = audit_history(), True
        else:
            if any(not math.isfinite(v) or v < 0 for v in (args.absolute, args.relative)):
                raise ValueError("comparison tolerances must be finite and nonnegative")
            processes = None
            if args.command == "run":
                if not math.isfinite(args.wall_seconds) or args.wall_seconds <= 0:
                    raise ValueError("wall limit must be positive and finite")
                args.trace_dir.mkdir(parents=True, exist_ok=True)
                args.left = args.trace_dir / "left.jsonl"
                args.right = args.trace_dir / "right.jsonl"
                deadline = time.monotonic() + args.wall_seconds
                left_run = producer(args.left_command, args.left, deadline)
                right_run = producer(args.right_command, args.right, deadline)
                processes = dict(left=left_run, right=right_run, wall_seconds=args.wall_seconds)
            left, right = read_trace(args.left), read_trace(args.right)
            if args.stage0_fixture:
                verify_fixture(left, "left")
                verify_fixture(right, "right")
            differences = compare(left, right, args.absolute, args.relative)
            expected = json.loads(args.expected_differences.read_text()) if args.expected_differences else []
            unexpected, missing = reconcile(differences, expected)
            good = not unexpected and not missing
            first_by_case = {}
            for delta in differences:
                first_by_case.setdefault(delta["case"], delta)
            result = dict(schema=SCHEMA, matched_expectations=good,
                          trace_sha256=dict(left=digest(args.left), right=digest(args.right)),
                          first_difference=differences[0] if differences else None,
                          first_unexpected_difference=unexpected[0] if unexpected else None,
                          first_difference_per_case=list(first_by_case.values()),
                          differences=differences, unexpected_differences=unexpected,
                          missing_expected_differences=missing, expected_differences=expected,
                          counts=dict(left=sum(map(len, left.values())), right=sum(map(len, right.values()))),
                          absolute_tolerance=args.absolute, relative_tolerance=args.relative)
            if processes is not None:
                result["processes"] = processes
            if args.mutations:
                result["mutations"] = mutation_checks(left)
            if args.history:
                result["history"] = audit_history()
        report = json.dumps(result, indent=2) + "\n"
        if args.out:
            args.out.write_text(report)
        print(report, end="")
        return 0 if good else 1
    except (OSError, ValueError, subprocess.SubprocessError) as exc:
        print(f"replay: {exc}", file=sys.stderr)
        return 2


if __name__ == "__main__":
    sys.exit(main())
