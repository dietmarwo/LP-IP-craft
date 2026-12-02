#!/usr/bin/env python3
"""Fetch the pinned MILPBench archives and solve their original LP files.

    python benchmarks/milpbench/run.py fetch /tmp/milpbench HEM_knapsack HEM_mik
    python benchmarks/milpbench/run.py solve /tmp/milpbench/HEM_knapsack.zip --limit 500 > knapsack.jsonl
    python benchmarks/milpbench/run.py solve /tmp/milpbench/HEM_mik.zip --arms native highs > mik.jsonl
    python benchmarks/milpbench/run.py summary knapsack.jsonl

`fetch` downloads the archives that the MILPBench catalog at revision
9379501f links (Google Drive) and refuses any whose size or SHA-256
differs from the pinned values. Nothing is extracted into the repository.

`solve` reads each LP member straight from the archive (or from a folder of
`.lp` files), checks its SHA-256 against the committed member manifest,
parses it with HiGHS's LP reader, solves it with one thread and a 15 s cap,
checks the returned point on the parsed model and compares the objective
with the committed scorecard. The `native` arm uses the family's settings:
the default for `HEM_knapsack` (the multiple subset sum presolve runs by
default) and `integral_slack_reduction` for `HEM_mik`. `wall` covers
parsing with HiGHS's reader, model construction and the solve, not the hash
check or the audit; `solve_seconds` is the solve call alone. The contributed
campaign used its own faster LP reader, so its end-to-end times are lower.
"""
import argparse
import csv
import gzip
import hashlib
import json
import math
import os
import statistics
import sys
import tempfile
import time
import urllib.request
from pathlib import Path
from zipfile import ZipFile

HERE = Path(__file__).resolve().parent
ARCHIVES = {  # drive id, bytes, sha256 (MILPBench README at 9379501f)
    "HEM_knapsack": ("1vxYgRQn64DQIXJ850CUJba2kWZW6leJd", 73433665,
                     "087fd7b6750cd8402a34d25724055a62caf1423b20154e8735b002440554bf35"),
    "HEM_mik": ("1kCHyqZR7spWRozpqIAz1NyLOs9VBiEW7", 6457966,
                "8c0ed9360de37cff69471bbbd457b542db5397eeac0445469ab495ef4d5efc4f"),
    "fc.data": ("1D9I4y4ubn-3DUJng-xxO1-ncHxfgcQMu", 169194,
                "ed9619bcc7c1a8ea09855b987825d5122e2e6e95a4c3a0e593fe65048b423d6d"),
    "Transportation": ("1_3r2ZJglurOn_PoJjIE7OoMldXp_bRJ1", 2233119,
                       "2500a15a30a4c644cf232cf382517e88ad13b68b43a475072ce9f76d46c77003"),
}
SETTINGS = {"HEM_knapsack": {}, "HEM_mik": {"integral_slack_reduction": True}}


def fetch(args):
    args.dest.mkdir(parents=True, exist_ok=True)
    for family in args.families:
        drive, size, digest = ARCHIVES[family]
        target = args.dest / f"{family}.zip"
        if not target.exists():
            url = f"https://drive.usercontent.google.com/download?id={drive}&export=download&confirm=t"
            part = target.with_suffix(".part")
            request = urllib.request.Request(url, headers={"User-Agent": "Mozilla/5.0"})
            with urllib.request.urlopen(request, timeout=120) as response, part.open("wb") as out:
                while chunk := response.read(1 << 20):
                    out.write(chunk)
            part.replace(target)
        data = target.read_bytes()
        if len(data) != size or hashlib.sha256(data).hexdigest() != digest:
            target.rename(target.with_suffix(".rejected"))
            raise SystemExit(f"{family}: size or SHA-256 differs from the pinned archive")
        print(f"{family}: {size} bytes, sha256 {digest}")


def manifest():
    members = {}
    for path in sorted((HERE / "results").glob("*-members.jsonl.gz")):
        for line in gzip.decompress(path.read_bytes()).decode().splitlines():
            row = json.loads(line)
            members[row["sha256"]] = row
    return members


def references():
    refs = {}
    with gzip.open(HERE / "results" / "knapsack-scorecard.csv.gz", "rt") as source:
        for row in csv.DictReader(source):
            value = None if row["native_status"] == "infeasible" else float(row["integer_upper"])
            refs[row["lp_sha256"]] = dict(status=row["native_status"], objective=value,
                                          highs_wall=float(row["highs_time"] or "nan"),
                                          native_wall=float(row["native_time"] or "nan"))
    with open(HERE / "results" / "mixed-scorecard.csv") as source:
        for row in csv.DictReader(source):
            proved = row["highs_proof"] == "True"
            refs[row["sha256"]] = dict(status=row["highs_status"],
                                       objective=float(row["highs_objective"]) if proved else None,
                                       highs_wall=float(row["highs_wall"] or "nan"),
                                       native_wall=float(row["native_wall"] or "nan"))
    return refs


def members(source):
    if source.is_dir():
        for path in sorted(source.glob("*.lp")):
            yield path.name, path.read_bytes()
        return
    with ZipFile(source) as archive:
        for info in sorted(archive.infolist(), key=lambda i: i.filename):
            if info.filename.endswith(".lp"):
                yield info.filename, archive.read(info)


def parse(content):
    """Original LP through HiGHS's reader; some MILPBench files omit `end`."""
    import highspy
    import numpy as np

    h = highspy.Highs()
    h.setOptionValue("output_flag", False)
    h.setOptionValue("threads", 1)
    with tempfile.NamedTemporaryFile(suffix=".lp") as tmp:
        body = content.rstrip()
        tmp.write(body if body.lower().endswith(b"end") else body + b"\nend\n")
        tmp.flush()
        if h.readModel(tmp.name) != highspy.HighsStatus.kOk:
            raise ValueError("HiGHS could not read the LP file")
    lp = h.getLp()
    big = lambda v: v if abs(v) < 1e30 else math.copysign(math.inf, v)
    n, m = lp.num_col_, lp.num_row_
    a = lp.a_matrix_
    # highspy exposes each property as an array copy. Read each once
    # before traversing the sparse matrix in Python.
    offsets, locations, coefficients = a.start_, a.index_, a.value_
    rows = [[] for _ in range(m)]
    if a.format_ == highspy.MatrixFormat.kColwise:
        for j in range(n):
            for k in range(offsets[j], offsets[j + 1]):
                rows[locations[k]].append((j, coefficients[k]))
    else:
        for i in range(m):
            rows[i] = [(locations[k], coefficients[k]) for k in range(offsets[i], offsets[i + 1])]
    integrality = list(lp.integrality_) or [highspy.HighsVarType.kContinuous] * n
    lower, upper = [big(v) for v in lp.col_lower_], [big(v) for v in lp.col_upper_]
    kinds = ["continuous" if t == highspy.HighsVarType.kContinuous else
             "binary" if lower[j] == 0 and upper[j] == 1 else "integer" for j, t in enumerate(integrality)]
    indptr, indices, values = [0], [], []
    for terms in rows:
        for j, v in sorted(terms):
            indices.append(j)
            values.append(v)
        indptr.append(len(indices))
    return dict(sense="maximize" if lp.sense_ == highspy.ObjSense.kMaximize else "minimize",
                objective=list(np.asarray(lp.col_cost_, dtype=float)), objective_offset=lp.offset_,
                lower=lower, upper=upper, kinds=kinds, row_lower=[big(v) for v in lp.row_lower_],
                row_upper=[big(v) for v in lp.row_upper_], indptr=indptr, indices=indices, values=values), h


def solve_native(content, settings, seconds):
    import lp_ip_craft as lp

    began = time.perf_counter()
    data, _ = parse(content)
    model = lp.Model(**data)
    options = lp.NativeOptions(time_limit_seconds=max(0., seconds - (time.perf_counter() - began)),
                               component_threads=1, node_limit=None, iteration_limit=None, **settings)
    solving = time.perf_counter()
    result = lp.solve(model, backend="native", options=lp.Options(threads=1), backend_options=options)
    wall = time.perf_counter() - began
    solve_seconds = time.perf_counter() - solving
    audit = None if result.candidate is None else lp.evaluate(model, result.candidate)
    effective = dict(result.backend.effective_options)
    return dict(status=result.status, objective=None if audit is None else audit.objective,
                feasible=None if audit is None else audit.feasible_candidate, bound=result.best_bound,
                nodes=result.nodes, wall=wall, solve_seconds=solve_seconds,
                algorithm=effective.get("algorithm"),
                version=result.backend.version)


def solve_highs(content, seconds):
    import highspy

    began = time.perf_counter()
    _, h = parse(content)
    h.setOptionValue("time_limit", max(0., seconds - (time.perf_counter() - began)))
    h.setOptionValue("mip_rel_gap", 0.)
    h.setOptionValue("mip_abs_gap", 0.)
    solving = time.perf_counter()
    h.run()
    wall = time.perf_counter() - began
    solve_seconds = time.perf_counter() - solving
    status = h.getModelStatus()
    info = h.getInfo()
    optimal = status == highspy.HighsModelStatus.kOptimal
    return dict(status="optimal" if optimal else h.modelStatusToString(status).lower(),
                objective=info.objective_function_value if optimal else None,
                bound=info.mip_dual_bound if optimal else None, wall=wall, solve_seconds=solve_seconds)


def banner_to_stderr():
    """HiGHS prints its banner once per process on stdout; keep stdout JSON."""
    import ctypes
    import highspy

    sys.stdout.flush()
    saved = os.dup(1)
    os.dup2(2, 1)
    try:
        highspy.Highs()
        ctypes.CDLL(None).fflush(None)
    finally:
        os.dup2(saved, 1)
        os.close(saved)


def solve(args):
    banner_to_stderr()
    known = manifest()
    refs = references()
    count = 0
    for name, content in members(args.source):
        digest = hashlib.sha256(content).hexdigest()
        member = known.get(digest)
        if member is None:
            raise SystemExit(f"{name}: not a pinned MILPBench member")
        family = member["family"]
        reference = refs.get(digest, {})
        for arm in args.arms:
            record = dict(family=family, member=member["member"], sha256=digest, arm=arm, cap=args.seconds)
            if arm == "native":
                record.update(solve_native(content, SETTINGS.get(family, {}), args.seconds))
            else:
                record.update(solve_highs(content, args.seconds))
            expected = reference.get("objective")
            record["reference_status"] = reference.get("status")
            record["reference_objective"] = expected
            record["agrees"] = (record["status"] == "infeasible" if reference.get("status") == "infeasible"
                                else expected is not None and record["status"] == "optimal"
                                and record.get("feasible", True) is not False
                                and abs(record["objective"] - expected) <= 1e-6 * (1 + abs(expected)))
            record["proof"] = record["status"] in ("optimal", "infeasible") and record["wall"] <= args.seconds
            print(json.dumps(record), flush=True)
        count += 1
        if args.limit and count >= args.limit:
            break


def summary(args):
    rows = [json.loads(line) for path in args.files for line in path.read_text().splitlines() if line]
    groups = {}
    for row in rows:
        groups.setdefault((row["family"], row["arm"]), []).append(row)
    for (family, arm), items in sorted(groups.items()):
        walls = [r["wall"] for r in items]
        print(json.dumps(dict(family=family, arm=arm, models=len(items),
                              proofs=sum(r["proof"] for r in items),
                              agree=sum(r["agrees"] for r in items),
                              median_seconds=statistics.median(walls), max_seconds=max(walls),
                              median_solve_seconds=statistics.median(r["solve_seconds"] for r in items))))


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    sub = parser.add_subparsers(dest="command", required=True)
    f = sub.add_parser("fetch")
    f.add_argument("dest", type=Path)
    f.add_argument("families", nargs="+", choices=sorted(ARCHIVES))
    s = sub.add_parser("solve")
    s.add_argument("source", type=Path, help="archive .zip or a folder of .lp files")
    s.add_argument("--arms", nargs="+", choices=("native", "highs"), default=["native"])
    s.add_argument("--seconds", type=float, default=15.)
    s.add_argument("--limit", type=int, default=0)
    m = sub.add_parser("summary")
    m.add_argument("files", nargs="+", type=Path)
    args = parser.parse_args()
    if args.command == "fetch":
        fetch(args)
    elif args.command == "solve":
        solve(args)
    else:
        summary(args)


if __name__ == "__main__":
    sys.exit(main())
