"""Independent original-space evaluation and transfer-trial scoring."""

import csv
import json
import math
from pathlib import Path
import sys
import time

BENCH = Path(__file__).resolve().parents[1]
PROJECT = BENCH.parent
sys.path.insert(0, str(BENCH / "golden"))
from common import file_hash, require, unpack_model, vector_hash

TOLERANCE = 1e-6
SCHEMA = "structure-transfer-run/1"
THREAD_LIMITS = dict.fromkeys((
    "OMP_NUM_THREADS", "OPENBLAS_NUM_THREADS", "MKL_NUM_THREADS", "NUMEXPR_NUM_THREADS",
    "BLIS_NUM_THREADS", "VECLIB_MAXIMUM_THREADS", "RAYON_NUM_THREADS",
), "1")
STAGES = (
    "model_ready", "scan_start", "scan_end", "block_detected", "candidate_built",
    "original_verified", "published", "start_submitted", "start_accepted", "start_rejected",
    "solve_start", "native_solve_enter", "native_solve_exit", "first_backend_improvement", "solve_end",
)
CSV_FIELDS = (
    "cohort", "trial_id", "case_id", "family", "split", "lineage", "formulation",
    "sense", "scale", "model_sha256", "backend", "arm", "seed", "budget_ms", "cap_ms",
    "start", "cpu", "block", "order", "eligible", "dispatch_hit", "first_check_ms",
    "capped_first_check_ms", "objective", "selected_origin", "selected_candidate_id",
    "selected_vector_sha256", "prior_verified", "prior_input_state", "prior_objective",
    "prior_retained", "constructor_verified", "constructor_checked", "solver_checked", "fallback_hit",
    "prior_only", "constructor_only", "solver_improved", "first_checked_solver_improvement_ms",
    "start_submitted", "start_source", "start_accepted", "accepted_source",
    *(f"{phase}_ms" for phase in STAGES), "scan_ms", "loaded_solver_ms", "parent_check_ms",
    "parent_checks", "invalid_publications", "late_publications", "protocol_errors",
    "exit_code", "status", "worker_status", "unavailable_reason", "timed_out",
    "bound", "gap", "peak_worker_rss_kib", "dispatch_wall_ms", "worker_tail_bytes",
)


def reject_constant(value):
    raise ValueError(f"nonfinite JSON value {value}")


def decode(payload):
    return json.loads(payload, parse_constant=reject_constant)


def write_json(path, value):
    temporary = path.with_suffix(path.suffix + ".tmp")
    temporary.write_text(json.dumps(value, indent=2, allow_nan=False) + "\n")
    temporary.replace(path)


def write_jsonl(path, records):
    with path.open("w") as stream:
        for record in records:
            stream.write(json.dumps(record, separators=(",", ":"), allow_nan=False) + "\n")


def milliseconds(duration):
    return duration / 1_000_000


def finite_number(value):
    return type(value) in (int, float) and math.isfinite(value)


def close(first, second):
    return math.isclose(first, second, rel_tol=1e-12, abs_tol=TOLERANCE)


def better(objective, incumbent, sense):
    if close(objective, incumbent):
        return False
    return objective < incumbent if sense == "minimize" else objective > incumbent


class Model:
    def __init__(self, base, case):
        self.sha256 = case["sha256"]
        self.path = base / case["path"]
        self.model = unpack_model(self.path.read_bytes())
        self.sense = self.model["sense"]
        self.semantic = None
        if case.get("semantic_path"):
            from semantics import check_semantic
            self.semantic = decode((base / case["semantic_path"]).read_bytes())
            self.check_semantic = check_semantic
        self.columns = tuple(zip(self.model["kinds"], self.model["variable_lower"],
                                 self.model["variable_upper"], strict=True))
        matrix = self.model["matrix"]
        bounds = zip(self.model["row_lower"], self.model["row_upper"], strict=True)
        starts = matrix["indptr"]
        self.rows = tuple((lower, upper, starts[i], starts[i+1])
                          for i, (lower, upper) in enumerate(bounds))
        self.terms = tuple(zip(matrix["indices"], matrix["values"], strict=True))

    def check(self, point):
        require(isinstance(point, list) and len(point) == len(self.columns),
                f"expected a full vector of {len(self.columns)} original columns")
        bound = integrality = row = 0.0
        for value, (kind, lower, upper) in zip(point, self.columns, strict=True):
            require(finite_number(value), "nonfinite or nonnumeric column")
            if lower is not None:
                bound = max(bound, lower - value)
            if upper is not None:
                bound = max(bound, value - upper)
            if kind in ("binary", "integer"):
                integrality = max(integrality, abs(value - round(value)))
        require(bound <= TOLERANCE and integrality <= TOLERANCE,
                f"original column violations bounds={bound}, integrality={integrality}")
        for lower, upper, start, end in self.rows:
            activity = math.fsum(coefficient * point[col] for col, coefficient in self.terms[start:end])
            require(math.isfinite(activity), "nonfinite row activity")
            if lower is not None:
                row = max(row, lower - activity)
            if upper is not None:
                row = max(row, activity - upper)
        require(row <= TOLERANCE, f"original row violation {row}")
        objective = math.fsum((self.model["objective_offset"], math.fsum(
            coeff * value for coeff, value in zip(self.model["objective"], point, strict=True))))
        require(math.isfinite(objective), "nonfinite original objective")
        if self.semantic is not None:
            self.check_semantic(self.semantic, point, TOLERANCE)
        return {"objective": objective, "vector_sha256": vector_hash(point),
                "violations": {"bounds": bound, "integrality": integrality, "rows": row}}


def check_prior(model, prior, clock, cutoff, finish=None):
    if prior is None:
        return None
    observation = {"event": "parent_checked", "source": "prior", "checkpoint": "input",
                   "candidate_id": None, "observed_ns": clock}
    try:
        data = decode(prior.read_bytes())
        require(data.get("model_fingerprint") == model.sha256, "prior model identity mismatch")
        observation.update(model.check(data["point"]))
        observation["state"] = "checked"
    except (ValueError, KeyError, TypeError, AttributeError, ArithmeticError) as error:
        observation.update(state="rejected", reason=str(error))
    observation["finished_ns"] = time.monotonic_ns() if finish is None else finish
    if observation["state"] == "checked" and observation["finished_ns"] >= cutoff:
        observation["state"] = "check_deadline"
    return observation


def validate_channel(spec, event):
    source, checkpoint = event.get("source"), event.get("checkpoint")
    if source == "prior":
        require(spec["start"] != "cold", "cold trial emitted a prior")
        require(checkpoint == "publication", "unknown prior checkpoint")
    elif source == "portfolio":
        require(checkpoint == "publication" and spec["arm"] in "CDF",
                "portfolio point outside the arm's publication policy")
    else:
        require(source == "solver" and checkpoint == "return" and spec["arm"] != "D",
                "solver point outside the arm's return policy")


def observe(model, spec, raw_line, line, observed, clock, cutoff, prior, finish=None):
    entry = {"line": line, "observed_ns": observed}
    try:
        event = decode(raw_line)
        require(type(event) is dict and type(event.get("event")) is str, "invalid JSONL event")
    except (ValueError, UnicodeError) as error:
        entry.update(event="protocol_error", reason=str(error))
        return entry, None
    kind = event["event"]
    try:
        stamp = event.get("ts_ns")
        elapsed = event.get("elapsed_ns")
        require(type(stamp) is int and clock <= stamp <= observed, "event outside parent clock interval")
        require(type(elapsed) is int and 0 <= elapsed <= stamp - clock, "invalid worker elapsed clock")
        if kind == "phase":
            require(type(event.get("phase")) is str, "missing phase name")
        if kind == "final":
            require(type(event.get("status")) is str, "missing final status")
            require(event.get("model_fingerprint") == model.sha256 or (
                event["status"] == "unavailable" and event.get("model_fingerprint") is None),
                "final model identity mismatch")
            require(all(event.get(metric) is None or finite_number(event[metric])
                        for metric in ("bound", "gap", "best_bound", "mip_gap")),
                    "nonfinite final quality metric")
    except ValueError as error:
        if kind != "point":
            entry.update(event="protocol_error", reason=str(error))
            return entry, None
        entry.update(event="parent_checked", state="invalid", reason=str(error))
        entry["finished_ns"] = time.monotonic_ns() if finish is None else finish
        return entry, event
    entry["event"] = kind
    if kind != "point":
        return entry, event

    entry.update(event="parent_checked", source=event.get("source"), checkpoint=event.get("checkpoint"),
                 candidate_id=event.get("candidate_id"), published_ns=stamp)
    try:
        validate_channel(spec, event)
        candidate = event.get("candidate_id")
        require(type(candidate) is int and candidate >= 0, "invalid candidate ID")
        payload = model.check(event.get("point"))
        claimed = event.get("objective")
        require(finite_number(claimed) and close(claimed, payload["objective"]),
                f"published objective {claimed} differs from checked objective {payload['objective']}")
        require(event.get("vector_digest") == payload["vector_sha256"], "published vector digest differs")
        if entry["source"] == "prior":
            require(prior is not None and prior.get("vector_sha256") == payload["vector_sha256"],
                    "published prior differs from the verified prior input")
        entry.update(payload)
        entry["state"] = "checked"
    except (ValueError, KeyError, TypeError, ArithmeticError) as error:
        entry.update(state="invalid", reason=str(error))
    entry["finished_ns"] = time.monotonic_ns() if finish is None else finish
    if entry["state"] == "checked":
        if observed >= cutoff:
            entry["state"] = "late_receipt"
        elif entry["finished_ns"] >= cutoff:
            entry["state"] = "check_deadline"
    return entry, event


def first_phase(events, phase, cutoff):
    return min((event for event in events if event["event"] == "phase" and
                event["phase"] == phase and event["ts_ns"] < cutoff),
               key=lambda event: event["ts_ns"], default=None)


def score(record, case, model, prior, observations, events):
    clock, cutoff = record["clock_ns"], record["cutoff_ns"]
    observations = [obs for obs in observations if obs["event"] == "parent_checked"]
    checked = [obs for obs in [prior, *observations] if obs is not None and obs["state"] == "checked"]
    best = None
    for point in checked:
        if best is None or better(point["objective"], best["objective"], model.sense):
            best = point
    first = checked[0] if checked else None
    phases = {name: first_phase(events, name, cutoff) for name in STAGES}
    final = next((event for event in reversed(events) if event["event"] == "final"), {})
    timed_out = record["hard_cutoff_ns"] is not None and record["exit_code"] == -9
    status = final.get("status")
    eligible = status != "unavailable"
    selected_origin = best["source"] if best is not None else None
    non_solver = [point for point in checked if point["source"] != "solver"]
    checked_improvement = next((point for point in checked if point["source"] == "solver" and non_solver and
                                all(better(point["objective"], fallback["objective"], model.sense)
                                    for fallback in non_solver)), None)
    prior_on_time = prior is not None and prior["state"] == "checked"
    start_submit = phases["start_submitted"]
    start_accept = phases["start_accepted"]
    start_reject = phases["start_rejected"]
    constructor_verified = any(event["event"] == "phase" and event["phase"] == "original_verified"
                               and event.get("source", "portfolio") == "portfolio" and event["ts_ns"] < cutoff
                               for event in events)
    scan_begin = phases["scan_start"] or first_phase(events, "scan_begin", cutoff)
    solve_begin = phases["solve_start"] or first_phase(events, "solve_begin", cutoff)
    scan_end, solve_end = phases["scan_end"], phases["solve_end"]
    native_enter, native_exit = phases["native_solve_enter"], phases["native_solve_exit"]
    scan_duration = scan_end.get("duration_ns") if scan_end else None
    if scan_duration is None and scan_end and scan_begin:
        scan_duration = scan_end["ts_ns"] - scan_begin["ts_ns"]
    solve_duration = None
    if native_enter and native_exit:
        solve_duration = native_exit["ts_ns"] - native_enter["ts_ns"]
    elif solve_begin and solve_end and record["backend"] not in ("highs", "lpip"):
        solve_duration = solve_end["ts_ns"] - solve_begin["ts_ns"]
    first_ms = milliseconds(first["finished_ns"] - clock) if first is not None else None
    result = {key: record[key] for key in ("cohort", "trial_id", "case_id", "backend", "arm", "seed",
                                          "budget_ms", "cap_ms", "start", "cpu", "block", "order")}
    result.update({key: case[key] for key in ("family", "split", "lineage", "formulation", "scale")})
    result.update({
        "sense": model.sense, "model_sha256": model.sha256, "eligible": int(eligible),
        "dispatch_hit": int(best is not None and eligible), "first_check_ms": first_ms if eligible else None,
        "capped_first_check_ms": (first_ms if first_ms is not None else record["budget_ms"]) if eligible else None,
        "objective": best["objective"] if best else None, "selected_origin": selected_origin,
        "selected_candidate_id": best["candidate_id"] if best else None,
        "selected_vector_sha256": best["vector_sha256"] if best else None,
        "prior_verified": int(prior_on_time), "prior_input_state": prior["state"] if prior else None,
        "prior_objective": prior.get("objective") if prior else None,
        "prior_retained": int(prior_on_time and best is not None and
                              (best["vector_sha256"] == prior["vector_sha256"] or
                               better(best["objective"], prior["objective"], model.sense))) if prior else None,
        "constructor_verified": int(constructor_verified),
        "constructor_checked": int(any(point["source"] == "portfolio" for point in checked)),
        "solver_checked": int(any(point["source"] == "solver" for point in checked)),
        "fallback_hit": int(bool(non_solver)),
        "prior_only": int(selected_origin == "prior"), "constructor_only": int(selected_origin == "portfolio"),
        "solver_improved": int(checked_improvement is not None),
        "first_checked_solver_improvement_ms": (milliseconds(checked_improvement["finished_ns"] - clock)
                                                if checked_improvement else None),
        "start_submitted": int(start_submit is not None),
        "start_source": start_submit.get("source") if start_submit else None,
        "start_accepted": 1 if start_accept else 0 if start_reject else None,
        "accepted_source": start_accept.get("source") if start_accept else None,
        "scan_ms": milliseconds(scan_duration) if scan_duration is not None else None,
        "loaded_solver_ms": milliseconds(solve_duration) if solve_duration is not None else None,
        "parent_check_ms": milliseconds(first["finished_ns"] - first["observed_ns"]) if first else None,
        "parent_checks": len(observations) + int(prior is not None),
        "invalid_publications": sum(obs["state"] == "invalid" for obs in observations),
        "late_publications": sum(obs["state"] in ("late_receipt", "check_deadline") for obs in observations),
        "protocol_errors": record["protocol_errors"], "exit_code": record["exit_code"],
        "status": ("launch_error" if record.get("launch_error") else
                   "timeout" if timed_out else "worker_error" if record["exit_code"] != 0
                   else status or "missing_final"),
        "worker_status": status, "unavailable_reason": final.get("unavailable_reason"),
        "timed_out": int(timed_out), "bound": final.get("bound", final.get("best_bound")),
        "gap": final.get("gap", final.get("mip_gap")), "peak_worker_rss_kib": record["peak_worker_rss_kib"],
        "dispatch_wall_ms": milliseconds(record["end_ns"] - clock),
        "worker_tail_bytes": record["worker_tail_bytes"],
    })
    phases["scan_start"] = scan_begin
    phases["solve_start"] = solve_begin
    result.update({f"{name}_ms": milliseconds(event["ts_ns"] - clock) if event else None
                   for name, event in phases.items()})
    return result


def write_trials(output, schedule):
    target = output / "trials.csv"
    temporary = output / "trials.csv.tmp"
    with temporary.open("w", newline="") as stream:
        writer = csv.DictWriter(stream, fieldnames=CSV_FIELDS)
        writer.writeheader()
        for spec in schedule:
            filename = output / "trials" / spec["trial_id"] / "record.json"
            if filename.exists():
                writer.writerow(decode(filename.read_bytes())["summary"])
    temporary.replace(target)
