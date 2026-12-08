#!/usr/bin/env python3
"""Capture live native decisions and replay the archived after-optimum cutoff."""
import argparse
from contextlib import contextmanager
import hashlib
import json
import math
import os
from pathlib import Path
import struct
import subprocess
import tempfile

from lp_ip_craft import Model, NativeOptions, Options, _native, solve


BENCHMARKS = Path(__file__).resolve().parents[2]
EXACT = BENCHMARKS / "exact-decisions"
HISTORICAL = EXACT / "decisions/A-gtoc12-feasible.jsonl"
PROFILE = BENCHMARKS / "gtoc12/profiles/suggestions.json"
BASELINE = "181e4cb5e042c4c44ef1e39f31cc321ed0adde98"
MODEL_FIELDS = (
    "sense", "objective_offset", "objective", "lower", "upper", "kinds",
    "row_lower", "row_upper", "indptr", "indices", "values",
)


def bits(value):
    return struct.pack(">d", value).hex()


def from_bits(value):
    return struct.unpack(">d", bytes.fromhex(value))[0]


def hashes(value):
    return hashlib.sha256(
        json.dumps(value, sort_keys=True, separators=(",", ":"), allow_nan=False).encode()
    ).hexdigest()


def load_model(source, offset):
    problem = {**source, "objective_offset": offset}
    problem.pop("start")
    data = {key: problem[key] for key in MODEL_FIELDS}
    for side, inf in (("row_lower", -math.inf), ("row_upper", math.inf)):
        data[side] = [inf if value is None else value for value in data[side]]
    model = Model(**data)
    observed = {key: getattr(model, key) for key in MODEL_FIELDS}
    if data != observed:
        raise ValueError("native model boundary changed the input")
    for side in ("row_lower", "row_upper"):
        observed[side] = [value if math.isfinite(value) else None for value in observed[side]]
    return model, hashes({**problem, **observed})


@contextmanager
def trace_to(path):
    variable = "LPIP_STAGE0_FILE"
    old = os.environ.pop(variable, None)
    if path is not None:
        os.environ[variable] = str(path)
    try:
        yield
    finally:
        os.environ.pop(variable, None)
        if old is not None:
            os.environ[variable] = old


def records(path):
    return [json.loads(line) for line in path.read_text().splitlines()]


def run(model, point, raw, wall, pivot_limit, options):
    with trace_to(raw):
        result = solve(
            model, backend="native", start=point, options=options,
            backend_options=NativeOptions(
                **json.loads(PROFILE.read_text()), iteration_limit=pivot_limit,
                time_limit_seconds=wall, component_threads=1, mip_absolute_gap=0.0,
            ),
        )
    return {
        "status": result.status, "stop_reason": result.message, "nodes": result.nodes,
        "pivots": result.iterations, "start_status": result.backend.start_status,
        "point": [bits(v) for v in result.candidate] if result.candidate is not None else None,
        "objective": bits(result.evaluation.objective) if result.evaluation else None,
        "best_bound": bits(result.best_bound) if result.best_bound is not None else None,
    }


def metadata(case, kind, source, model_sha, start, offset, tolerances):
    return {
        "schema": "lpip-highs-decision/1", "case": case, "sequence": 0, "kind": kind,
        "model_sha256": model_sha, "start_sha256": hashes(start),
        "sense": source["sense"], "offset": bits(offset), "tolerances": tolerances,
        "producer": "native", "producer_baseline": BASELINE,
        "original_to_reduced_columns": list(range(len(start))),
    }


def original_model_matches(snapshot, model):
    def vector(values):
        return [bits(value) for value in values]

    expected = {
        "kind": "original", "sense": model.sense, "objective": vector(model.objective),
        "offset": bits(model.objective_offset),
        "box": {"lower": vector(model.lower), "upper": vector(model.upper)},
        "rows": {"lower": vector(model.row_lower), "upper": vector(model.row_upper)},
        "indptr": model.indptr, "indices": model.indices, "values": vector(model.values),
        "kinds": model.kinds,
    }
    if snapshot != expected:
        raise ValueError("native search snapshot does not match the transported model")


def active_rows_lp(snapshot, domain, options, wall):
    def decode(vector):
        return [from_bits(value) for value in vector]

    model = Model(
        sense=snapshot["sense"], objective_offset=from_bits(snapshot["offset"]),
        objective=decode(snapshot["objective"]), lower=decode(domain["lower"]),
        upper=decode(domain["upper"]), kinds=["continuous"] * len(domain["lower"]),
        row_lower=decode(snapshot["rows"]["lower"]), row_upper=decode(snapshot["rows"]["upper"]),
        indptr=snapshot["indptr"], indices=snapshot["indices"], values=decode(snapshot["values"]),
    )
    result = solve(model, backend="native", options=options,
                   backend_options=NativeOptions(presolve=False, time_limit_seconds=wall))
    if result.status != "optimal":
        raise ValueError(f"frozen active relaxation: native returned {result.status}")
    return {"status": result.status, "objective": bits(result.evaluation.objective),
            "iterations": result.iterations}


def replay(args, capture_dir):
    source = json.loads((EXACT / "models/A.json").read_text())
    start = source["start"]
    invalid = start.copy()
    invalid[0] = 2.0
    options = Options(threads=1, feasibility_tolerance=1e-7, integrality_tolerance=1e-7)
    extension = Path(_native.__file__).resolve()
    summary = {"native_extension": {
        "path": str(extension), "sha256": hashlib.sha256(extension.read_bytes()).hexdigest(),
    }}
    for case, point, offset in (
        ("accepted-start", start, 16.0),
        ("rejected-start", invalid, 16.0),
        ("historical-prune", start, 0.0),
    ):
        model, model_sha = load_model(source, offset)
        raw = capture_dir / f"{case}.raw.jsonl"
        if raw.exists():
            raw.unlink()
        result = run(model, point, raw, args.wall, args.pivots, options)
        trace = records(raw)
        searches = [record for record in trace if record["kind"] == "search"]
        if len(searches) != 1:
            raise ValueError(f"{case}: expected one native search")
        search = searches[0]
        original_model_matches(search["original_model"], model)
        working = search["model"]
        original = search["original_model"]
        if any(working[field] != original[field] for field in ("objective", "kinds", "offset", "sense")):
            raise ValueError(f"{case}: native search changed the column space or orientation")
        summary[case] = result
        common = metadata(
            case, "prune" if case == "historical-prune" else "candidate",
            source, model_sha, point, offset, search["tolerances"],
        )
        if case == "historical-prune":
            archived = records(HISTORICAL)[2]
            if archived["path"] != "after_optimum":
                raise ValueError("archived event is not the verified after-optimum cutoff")
            decision = subprocess.check_output(
                [str(args.cutoff_replay), archived["bound"], archived["incumbent_upper"]],
                text=True,
            ).strip()
            live = next(event for event in trace if event["kind"] == "prune")
            for current, previous in (
                ("node", "node"), ("depth", "depth"), ("path", "path"), ("bound", "bound"),
                ("cutoff", "incumbent_upper"), ("node_domain", "node_box"), ("proofs", "proofs"),
            ):
                if live[current] != archived[previous]:
                    raise ValueError(f"historical prune reconstruction diverged on {current}")
            if len(live["model"]["rows"]["lower"]) != archived["rows"]:
                raise ValueError("historical prune reconstruction changed the active row count")
            live["active_rows"] = {
                "original_or_strengthened": list(range(model.m)), "generated": [model.m],
                "scope": "recorded search state",
            }
            relaxation = active_rows_lp(live["model"], live["node_domain"], options, args.wall)
            yield {
                **common, "decision": decision, "objective": None,
                "bound": archived["bound"], "cutoff": archived["incumbent_upper"],
                "cutoff_scope": "exact", "node_domain": archived["node_box"],
                "bound_provenance": "verified LP dual bound after optimum",
                "archived_index": 2, "archived_rows": archived["rows"],
                "historical_proofs": archived["proofs"], "live_event": live,
                "frozen_active_relaxation": relaxation,
                "cutoff_provenance": "certified primal upper bound from archived search",
            }
        else:
            event = next(
                record for record in trace
                if record["kind"] == "candidate" and record["source"] == "start"
            )
            if event["candidate"] != [bits(value) for value in point]:
                raise ValueError(f"{case}: candidate arrived in a different coordinate space")
            cutoff = event["new_search_limit"]
            yield {
                **common, **event, "objective": event["original_evaluation"]["objective"],
                "bound": None, "cutoff": cutoff,
                "cutoff_scope": "exact" if cutoff is not None else "none",
                "cutoff_provenance": "verified primal upper bound" if cutoff else None,
                "original_check": "admission_gate" if event["original_admission_gate"] else "diagnostic",
                "optimality_limit_policy": "computed from incumbent and frontier when testing a requested gap",

                "active_rows": {"index": list(range(model.m)), "scope": "original"},
            }
    work_raw = capture_dir / "work-limited.raw.jsonl"
    if work_raw.exists():
        work_raw.unlink()
    work_cap = min(12, args.pivots)
    with_trace = run(model, start, work_raw, args.wall, work_cap, options)
    without_trace = run(model, start, None, args.wall, work_cap, options)
    if with_trace != without_trace or with_trace["status"] != "iteration_limit":
        raise ValueError("trace-on/off work-limited native results differ or missed the pivot cap")
    summary["trace_work_equivalence"] = {
        "pivot_cap": work_cap, "with_trace": with_trace, "without_trace": without_trace,
    }
    if args.capture_dir is not None:
        (capture_dir / "solve-summary.json").write_text(json.dumps(summary, indent=2) + "\n")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--cutoff-replay", required=True, type=Path)
    parser.add_argument("--capture-dir", type=Path)
    parser.add_argument("--out", type=Path)
    parser.add_argument("--wall", type=float, default=20.0)
    parser.add_argument("--pivots", type=int, default=10_000)
    args = parser.parse_args()
    args.cutoff_replay = args.cutoff_replay.resolve()
    with tempfile.TemporaryDirectory() as temporary:
        capture_dir = args.capture_dir or Path(temporary)
        capture_dir.mkdir(parents=True, exist_ok=True)
        output = "".join(json.dumps(record, allow_nan=False) + "\n"
                         for record in replay(args, capture_dir))
    if args.out:
        args.out.write_text(output)
    else:
        print(output, end="")


if __name__ == "__main__":
    main()
