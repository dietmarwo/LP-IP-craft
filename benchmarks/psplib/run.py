"""Run a paired PSPLIB experiment using explicitly selected profiles."""
import argparse
from concurrent.futures import ThreadPoolExecutor
from hashlib import sha256
import json
import os
from pathlib import Path
from random import Random
import resource
from math import isfinite
import subprocess
import sys
from time import perf_counter, process_time
from zipfile import ZipFile

from model import build, checked_makespan, parse, serial, verified_bound
import reference


def import_refs(arm):
    # Own imports are outside the per-instance measurement for every engine.
    if arm in ("schedule", "native"):
        import lp_ip_craft
        return lp_ip_craft.__version__
    if arm == "highs":
        import highspy
        import numpy
        return f"{highspy.HIGHS_VERSION_MAJOR}.{highspy.HIGHS_VERSION_MINOR}.{highspy.HIGHS_VERSION_PATCH}"
    import gurobipy
    import numpy
    import scipy.sparse
    return ".".join(map(str, gurobipy.gurobi.version()))


def schedule_call(project, budget, start, settings):
    from lp_ip_craft.rcpsp import solve

    answer = solve(*project.arguments(), start=start, time_limit_seconds=max(0., budget), **settings)
    structural = verified_bound(project, answer)
    found = answer["starts"]
    objective = checked_makespan(project, found) if found is not None else None
    lower = answer["lower_bound"]
    if objective != answer["makespan"] or not structural <= lower or (objective is not None and lower > objective):
        raise ValueError("inconsistent scheduling result")
    if lower > structural and (not answer["infeasible_deadlines"] or max(answer["infeasible_deadlines"]) + 1 != lower):
        raise ValueError("missing deadline result")
    if answer["status"] == "optimal" and lower != objective:
        raise ValueError("nonclosing scheduling result")
    return answer


def vector_result(matrix, project, answer, lp):
    point = answer.pop("point", None)
    if point is None:
        return None
    if any(not isfinite(x) or not -1e-7 <= x <= 1+1e-7 for x in point):
        raise ValueError("variable bound violation")
    arrays = matrix.arrays
    objective = arrays["objective_offset"] + sum(x * c for x, c in zip(point, arrays["objective"]))
    if len(point) != len(arrays["objective"]) or abs(objective - answer["objective"]) > 1e-5:
        raise ValueError("objective mismatch")
    for i, (a, b) in enumerate(zip(arrays["row_lower"], arrays["row_upper"])):
        first, end = arrays["indptr"][i:i + 2]
        value = sum(arrays["values"][j] * point[arrays["indices"][j]] for j in range(first, end))
        if a is not None and value < a - 1e-6 or b is not None and value > b + 1e-6:
            raise ValueError(f"original row {i} violated")
    if lp:
        return None
    starts = matrix.schedule(point)
    starts[0] = 0  # normalize the zero-duration, resource-free dummy source
    if abs(checked_makespan(project, starts) - objective) > 1e-5:
        raise ValueError("decoded objective mismatch")
    return starts


def one(job):
    arm, track, formulation, mode = (job[k] for k in ("arm", "track", "formulation", "mode"))
    version = import_refs(arm)
    presolver = job.get("shared_prepass")
    if arm == "schedule" or presolver is not None:
        # Import cost is excluded consistently for all engines and preprocessors.
        import lp_ip_craft.rcpsp
    end_to_end = track == "end"
    raw = Path(job["member"]).read_bytes()
    cap = job["cap"]
    begin, process = perf_counter(), process_time()
    project = parse(raw)
    parsed = perf_counter()
    warm = serial(project) if mode == "warm" else None
    if warm is not None:
        checked_makespan(project, warm)
    pre = None
    arrays = None
    prepass_metrics = {}
    if presolver is not None:
        pre = schedule_call(project, cap - (perf_counter() - begin), warm, dict(node_limit=0) | presolver)
        if job.get("j60_profile"):
            initial = pre["makespan"]
            lower = pre["lower_bound"]
            triggered = initial is not None and 1 <= initial - lower <= 2
            extra = 0.
            if triggered and job["j60_profile"] in ("adaptive", "adaptive-pairs"):
                before = perf_counter()
                pre = schedule_call(project, cap - (before - begin), pre["starts"],
                                    dict(node_limit=0, heuristic="justify", trials=4096))
                extra = perf_counter() - before
            prepass_metrics = dict(pre256=initial, prelb=lower, prebest=pre["makespan"],
                                   trigger=triggered, extra_sec=extra)
    if arm == "schedule" and (pre is None or pre["status"] != "optimal"):
        start = pre["starts"] if pre is not None else warm
        before = perf_counter()
        schedule = schedule_call(project, cap - (before - begin), start, job.get("settings", {}))
        answer = dict(seconds=perf_counter()-before, status=schedule["status"], bound=schedule["lower_bound"],
                      nodes=schedule["nodes"], objective=schedule["makespan"], starts=schedule["starts"],
                      details=schedule, version=version)
        preparation = before
    elif pre is not None and pre["status"] == "optimal":
        answer = dict(seconds=0., status="optimal", bound=pre["lower_bound"], nodes=0,
                      objective=pre["makespan"], starts=pre["starts"], details=pre, version=version)
        preparation = perf_counter()
    else:
        incumbent = pre["starts"] if pre is not None else (warm if warm is not None else serial(project))
        if incumbent is None:
            return job | dict(status="time_limit", objective=None, bound=None, proof=False, elapsed=perf_counter()-begin)
        horizon = checked_makespan(project, incumbent)
        # Hints derived from actual schedules are intentionally identical in the
        # end-to-end control. Cold identical-MIP inputs only share the horizon.
        use_start = warm is not None or (pre is not None and job.get("feed_prepass", False))
        matrix = build(project, horizon, formulation)
        arrays = matrix.arrays
        vector = matrix.point(incumbent) if use_start else None
        if mode == "lp":
            arrays = arrays | dict(kinds=["continuous"] * len(arrays["objective"]))
        dimensions = [len(arrays["row_upper"]), len(arrays["objective"]), len(arrays["values"])]
        if not dimensions[1]:
            answer = dict(seconds=0., status="optimal", objective=horizon, bound=horizon,
                          point=[], nodes=0, version=version)
        else:
            deadline = begin + cap if end_to_end else None
            answer = getattr(reference, arm)(
                arrays, vector, cap, job.get("settings", {}), job.get("log"), deadline=deadline,
            )
        solver_done = perf_counter()
        try:
            answer["starts"] = vector_result(matrix, project, answer, mode == "lp")
        except ValueError as exc:
            answer.update(status="invalid_result", validation_error=str(exc),
                          reported_objective=answer["objective"], reported_bound=answer["bound"],
                          objective=None, bound=None, starts=None)
        answer["dimensions"] = dimensions
        preparation = solver_done - answer["seconds"]
        if pre is not None:
            if answer["bound"] is None or answer["bound"] < pre["lower_bound"]:
                answer["bound"] = pre["lower_bound"]
            if answer["objective"] is None or horizon < answer["objective"]:
                answer["objective"], answer["starts"] = horizon, incumbent
            if (answer["status"] == "time_limit" and answer["objective"] == pre["lower_bound"]):
                answer["status"] = "optimal"
    elapsed = perf_counter() - begin
    cpu_seconds = process_time() - process
    if arrays is not None:
        answer["model_sha256"] = sha256(json.dumps(arrays, separators=(",", ":")).encode()).hexdigest()
    measured = elapsed if end_to_end else answer["seconds"]
    lower, upper = answer["bound"], answer["objective"]
    if lower is not None and upper is not None and lower > upper + 1e-6:
        raise ValueError("lower bound exceeds upper bound")
    # LP feasibility has a different witness contract from integer scheduling.
    proof = (mode != "lp" and answer["status"] == "optimal" and upper is not None
             and answer["starts"] is not None and lower is not None and abs(upper-lower) <= 1e-6
             and measured <= cap)
    return job | answer | prepass_metrics | dict(proof=proof, parse_seconds=parsed-begin, prepare_seconds=preparation-parsed,
                               elapsed=elapsed, measured=measured, cpu_seconds=cpu_seconds,
                               peak_rss_kib=resource.getrusage(resource.RUSAGE_SELF).ru_maxrss,
                               input_sha256=sha256(raw).hexdigest())


def freeze(source, output):
    expected = {}
    data = output / "instances"
    data.mkdir(parents=True, exist_ok=True)
    for n in (30, 60):
        manifest = json.loads((source / f"j{n}_sm_merged.json").read_bytes())
        with ZipFile(source / f"j{n}.sm.zip") as archive:
            for item in manifest["solutions"]:
                name = f"j{n}{item['parameter']}_{item['instance']}"
                member = data / (name + ".sm")
                member.write_bytes(archive.read(member.name))
                expected[name] = item
    (output / "reference.json").write_text(json.dumps(expected, sort_keys=True))


def table(path, column=2):
    """(parameter, instance) -> integer value of `column` in a PSPLIB table."""
    values = {}
    for line in path.read_text(encoding="latin-1").splitlines():
        parts = line.split()
        if len(parts) > column and all(p.isdigit() for p in parts[:column + 1]):
            values[int(parts[0]), int(parts[1])] = int(parts[column])
    return values


def tabled_references(data):
    """References from the PSPLIB tables that benchmarks/scheduling/fetch.py
    keeps, in the fields of the merged JSON files. J60 instances without an
    entry in the lower-bound table have an open optimum."""
    opt = table(data / "j30opt.sm")
    hrs, lb = table(data / "j60hrs.sm"), table(data / "j60lb.sm")
    out = {f"j30{p}_{i}": dict(upper_bound=v, optimal_makespan=v) for (p, i), v in opt.items()}
    for (p, i), upper in hrs.items():
        item = dict(upper_bound=upper, optimal_makespan=None)
        if (p, i) in lb:
            item["lower_bound"] = lb[p, i]
            if lb[p, i] == upper:
                item["optimal_makespan"] = upper
        out[f"j60{p}_{i}"] = item
    return out


def freeze_data(data, output):
    """Freeze instances and references from the pinned download."""
    expected = tabled_references(data)
    target = output / "instances"
    target.mkdir(parents=True, exist_ok=True)
    for name in expected:
        (target / f"{name}.sm").write_bytes((data / name[:3] / f"{name}.sm").read_bytes())
    (output / "reference.json").write_text(json.dumps(expected, sort_keys=True))


# The race profile: a shared 256-trial prepass for every engine, then the
# scheduler's deadline search with overload-cover branching.
PREPASS = {"heuristic": "justify", "trials": 256}
# Pair branching is pinned off: the recorded races predate it.
SCHEDULE = {"node_limit": 30_000_000, "heuristic": "index", "trials": 0, "disjunctive_pairs": False,
            "branching": "conflict", "descending": False}
SPLITS = {"holdout": range(7, 11), "tuning": range(1, 7), "all": range(1, 11)}


def race_jobs(split, arms, cap, j60_profile=None):
    """Instances 7-10 of every parameter group are the held-out split."""
    families = (60,) if j60_profile else (30, 60)
    names = [f"j{n}{p}_{i}" for n in families for p in range(1, 49) for i in SPLITS[split]]
    Random(0).shuffle(names)
    settings = SCHEDULE | {"disjunctive_pairs": True} if j60_profile == "adaptive-pairs" else SCHEDULE
    jobs = [dict(name=name, arm=arm, track="end", formulation="pulse", mode="cold", cap=cap,
                 shared_prepass=PREPASS, settings=settings if arm == "schedule" else {}, rep=0)
            for name in names for arm in arms]
    if j60_profile:
        for job in jobs:
            job["j60_profile"] = j60_profile
    return jobs


def adjudicate(record, expected):
    obj, lower, status = (record.get(k) for k in ("objective", "bound", "status"))
    optimum = expected.get("optimal_makespan")
    known_upper = expected["upper_bound"]
    known_lower = expected.get("lower_bound")
    if status == "invalid_result":
        return record["validation_error"]
    if record["mode"] == "lp":
        return None
    if status in ("infeasible", "unbounded") or (lower is not None and lower > known_upper + 1e-6):
        return "termination or bound contradicts published feasible value"
    if obj is not None and (record.get("starts") is None or
                            optimum is not None and obj < optimum - 1e-6 or
                            known_lower is not None and obj < known_lower - 1e-6):
        return "invalid or contradicted original-coordinate incumbent"
    if status == "optimal" and (obj is None or obj > known_upper + 1e-6):
        return "optimal response contradicts reference"
    return None


def run_jobs(output, jobs, cpus, tag):
    refs = json.loads((output / "reference.json").read_text())
    path = output / (tag + ".jsonl")
    results = output / (tag + "-records")
    results.mkdir(exist_ok=True)
    # Prevent accidental reuse of records from an earlier job list.
    manifest = results / "jobs.sha256"
    digest = sha256(json.dumps(jobs, sort_keys=True).encode()).hexdigest()
    if manifest.exists() and manifest.read_text() != digest:
        raise ValueError("this tag already belongs to a different job list")
    manifest.write_text(digest)
    known = {int(p.stem) for p in results.glob("*.json")}
    env = dict(os.environ, OPENBLAS_NUM_THREADS="1", OMP_NUM_THREADS="1", MKL_NUM_THREADS="1")

    def lane(cpu, entries):
        for i, spec in entries:
            if i in known:
                continue
            job = dict(spec, member=str(output / "instances" / (spec["name"] + ".sm")), cpu=cpu)
            try:
                proc = subprocess.run([sys.executable, __file__, "--worker"], env=env,
                                      input=json.dumps(job), capture_output=True, text=True,
                                      timeout=job["cap"] + 6, check=False)
                if proc.returncode:
                    raise RuntimeError(proc.stderr[-3500:])
                result = json.loads(proc.stdout.splitlines()[-1])
            except (subprocess.TimeoutExpired, RuntimeError, ValueError, IndexError) as exc:
                result = job | dict(status="runner_error", proof=False, error=str(exc))
            result["issue"] = adjudicate(result, refs[spec["name"]])
            (results / f"{i}.tmp").write_text(json.dumps(result, allow_nan=False))
            (results / f"{i}.tmp").replace(results / f"{i}.json")

    with ThreadPoolExecutor(max_workers=len(cpus)) as pool:
        pairs = list(enumerate(jobs))
        for pending in [pool.submit(lane, cpu, pairs[i::len(cpus)]) for i, cpu in enumerate(cpus)]:
            pending.result()
    with path.open("w") as handle:
        for i in range(len(jobs)):
            handle.write((results / f"{i}.json").read_text() + "\n")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--worker", action="store_true")
    parser.add_argument("--source", type=Path, help="directory with the ZIPs and merged JSON files")
    parser.add_argument("--data", type=Path, help="benchmarks/scheduling/data after fetch.py")
    parser.add_argument("--output", type=Path)
    parser.add_argument("--jobs", type=Path)
    parser.add_argument("--split", choices=sorted(SPLITS), help="generate the race job list")
    parser.add_argument("--j60-profile", choices=("fixed", "adaptive", "adaptive-pairs"),
                        help="generate only J60 with the selected prepass and native proof search")
    parser.add_argument("--arms", nargs="+", default=["schedule", "highs", "gurobi"])
    parser.add_argument("--cap", type=float, default=15.0)
    parser.add_argument("--tag", default="results")
    parser.add_argument("--cpus", nargs="+", type=int)
    args = parser.parse_args()
    if args.j60_profile and (not args.split or args.jobs):
        parser.error("--j60-profile requires --split and generates its own job list")
    if args.worker:
        job = json.load(sys.stdin)
        if hasattr(os, "sched_setaffinity"):
            os.sched_setaffinity(0, {job["cpu"]})
        print(json.dumps(one(job), allow_nan=False))
        return
    if args.source:
        freeze(args.source, args.output)
    if args.data:
        freeze_data(args.data, args.output)
    jobs = json.loads(args.jobs.read_text()) if args.jobs else None
    if args.split:
        jobs = race_jobs(args.split, args.arms, args.cap, args.j60_profile)
    if jobs is not None:
        run_jobs(args.output.resolve(), jobs, args.cpus or sorted(os.sched_getaffinity(0)), args.tag)


if __name__ == "__main__":
    main()
