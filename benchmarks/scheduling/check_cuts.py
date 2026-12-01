"""Check the group conflict cuts of PSPLIB cases against the original model.

Needs a wheel built with the `decision-capture` feature, which records every
root cut (`group_conflict_cut`), and exact SCIP (see
`benchmarks/exact-decisions/generator/build.sh`).

Two exact checks, on the original model's rationals:

1. Pairwise: every pair of cut columns from different exactly-one groups
   violates some original row whose columns lie in those two groups (with
   the other columns of the two groups at zero). Then at most one cut column
   can be one, so the cut is valid.
2. Exact SCIP: maximize the cut's left-hand side over the original MILP; the
   exact optimum must not exceed 1. This runs for every cut the pairwise
   check cannot certify (root reductions may have tightened its row) and
   for a sample of the others.

    python check_cuts.py --scip /opt/exact-scip/build/scip/bin/scip > cut-check.json
"""
import argparse
from fractions import Fraction
import json
import os
from pathlib import Path
import random
import sys
import tempfile

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))
sys.path.insert(0, str(HERE.parent / "exact-decisions"))
import psplib  # noqa: E402
from exact import INF, write_mps  # noqa: E402
from generator.exact_scip import solve as scip_solve  # noqa: E402

CASES = ["j301_3", "j306_3", "j3038_3"]


def capture(m, path):
    from lp_ip_craft import Model, NativeOptions, Options, solve
    if path.exists():
        path.unlink()
    os.environ["LPIP_DECISION_FILE"] = str(path)
    try:
        model = Model(objective=m["objective"], lower=m["lower"], upper=m["upper"],
                      row_lower=m["row_lower"], row_upper=m["row_upper"], indptr=m["indptr"],
                      indices=m["indices"], values=m["values"], kinds=["binary"] * len(m["columns"]))
        solve(model, backend="native", options=Options(threads=1),
              backend_options=NativeOptions(time_limit_seconds=2.0, component_threads=1,
                                            group_conflict_cuts=True))
    finally:
        del os.environ["LPIP_DECISION_FILE"]
    records = [json.loads(line) for line in path.read_text().splitlines()]
    return [r["columns"] for r in records if r["kind"] == "group_conflict_cut"]


def pairwise(m, cut):
    group = {k: j for k, (j, _) in enumerate(m["columns"])}
    members = {}
    for k, (j, _) in enumerate(m["columns"]):
        members.setdefault(j, []).append(k)
    rows = []
    for i in range(len(m["row_lower"])):
        lo, hi = m["indptr"][i], m["indptr"][i + 1]
        rows.append({m["indices"][e]: Fraction(m["values"][e]) for e in range(lo, hi)})
    jobs = sorted({group[k] for k in cut})
    if len(jobs) != 2:
        return False
    g, h = jobs
    linking = [i for i, row in enumerate(rows) if {group[k] for k in row} <= {g, h}
               and {group[k] for k in row} == {g, h}]
    for p in (k for k in cut if group[k] == g):
        for q in (k for k in cut if group[k] == h):
            if not any(violated(rows[i], p, q, m["row_lower"][i], m["row_upper"][i]) for i in linking):
                return False
    return True


def violated(row, p, q, lo, hi):
    activity = row.get(p, Fraction(0)) + row.get(q, Fraction(0))
    return (lo != float("-inf") and activity < Fraction(lo)) or (
        hi != float("inf") and activity > Fraction(hi))


def scip_max(m, cut, scip, work):
    n = len(m["columns"])
    cols = set(cut)
    model = dict(
        objective=[Fraction(1) if k in cols else Fraction(0) for k in range(n)],
        lower=[Fraction(0)] * n, upper=[Fraction(1)] * n,
        row_lower=[Fraction(v) if v != float("-inf") else -INF for v in m["row_lower"]],
        row_upper=[Fraction(v) if v != float("inf") else INF for v in m["row_upper"]],
        indptr=m["indptr"], indices=m["indices"], values=[Fraction(v) for v in m["values"]],
        kinds=["binary"] * n, sign=-1)
    return scip_solve(scip, model, model["lower"], model["upper"], 600, work)


def main():
    parser = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
    parser.add_argument("--scip", required=True)
    parser.add_argument("--cases", default=",".join(CASES))
    parser.add_argument("--sample", type=int, default=10, help="SCIP checks per case among pairwise-certified cuts")
    args = parser.parse_args()
    out = {}
    with tempfile.TemporaryDirectory() as tmp:
        work = Path(tmp)
        for name in args.cases.split(","):
            m = psplib.build(name)
            cuts = capture(m, work / f"{name}.jsonl")
            certified = [pairwise(m, c) for c in cuts]
            rng = random.Random(name)
            others = [k for k, ok in enumerate(certified) if ok]
            chosen = sorted(set(k for k, ok in enumerate(certified) if not ok)
                            | set(rng.sample(others, min(args.sample, len(others)))))
            checks = []
            for k in chosen:
                r = scip_max(m, cuts[k], args.scip, work)
                ok = r["status"] == "optimal" and Fraction(r["primal"]) <= 1
                checks.append(dict(cut=k, terms=len(cuts[k]), pairwise=certified[k], status=r["status"],
                                   primal=r.get("primal"), dual=r.get("dual"), valid=ok,
                                   seconds=r["seconds"]))
                print(name, checks[-1], file=sys.stderr, flush=True)
            out[name] = dict(cuts=len(cuts), pairwise_certified=sum(certified),
                             scip_checked=len(checks), scip_valid=sum(c["valid"] for c in checks),
                             checks=checks)
    ok = all(v["scip_valid"] == v["scip_checked"] and v["cuts"] > 0 for v in out.values())
    print(json.dumps(dict(valid=ok, cases=out), indent=1))
    sys.exit(0 if ok else 1)


if __name__ == "__main__":
    main()
