"""Run the native solver with decision capture on frozen models.

Needs an `lp_ip_craft` build with the `decision-capture` feature:

    maturin build --release --locked --features decision-capture -o wheels
    pip install --force-reinstall --no-deps wheels/lp_ip_craft-*.whl

    python capture.py scan --seeds 1-300 > scan.json
    python capture.py run models/A.json --profile gtoc12 --start feasible --out decisions/A-gtoc12-feasible.jsonl

A run fails unless the records describe exactly one search over the model's
own columns (no component split, no column removal).
"""
import argparse
from collections import Counter
import json
import os
from pathlib import Path
import sys


HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))
sys.path.insert(0, str(HERE.parent / "gtoc12"))
import models  # noqa: E402

PROFILES = {
    "default": {},
    "gtoc12": json.loads((HERE.parent / "gtoc12" / "profiles" / "suggestions.json").read_text()),
}


def profile(name):
    if name == "all":
        import validate_proofs
        return dict(validate_proofs.ALL)
    return dict(PROFILES[name])


def start_point(model, mode, optimum=None):
    if mode == "feasible":
        return list(model["start"])
    x = list(optimum if optimum is not None else models.scipy_optimum(model)[1])
    return [float(round(v)) if k != "continuous" else float(v) for v, k in zip(x, model["kinds"])]


def solve(model, settings, start, out):
    from lp_ip_craft import NativeOptions, Options, solve as native_solve
    if out.exists():
        out.unlink()
    os.environ["LPIP_DECISION_FILE"] = str(out)
    try:
        options = NativeOptions(**dict(settings, time_limit_seconds=60.0, component_threads=1,
                                       node_limit=None, mip_absolute_gap=0.0))
        result = native_solve(models.native_model(model), backend="native", start=start,
                              options=Options(threads=1), backend_options=options)
    finally:
        del os.environ["LPIP_DECISION_FILE"]
    records = [json.loads(line) for line in out.read_text().splitlines()] if out.exists() else []
    headers = [r for r in records if r["kind"] == "search"]
    n = len(model["objective"])
    if len(headers) != 1 or headers[0]["n"] != n or headers[0]["original_n"] != n:
        raise SystemExit(f"{out}: expected one search over {n} columns, got {headers}")
    return result, records


def tally(records):
    c = Counter()
    for r in records:
        if r["kind"] == "fixings":
            c["reduced_cost_fixing"] += r["reduced_cost_count"]
            c["probe_fixing"] += len(r["applied"]) - r["reduced_cost_count"]
        elif r["kind"] == "cutoff":
            c[f"cutoff_{r['path']}"] += 1
        elif r["kind"] == "probe_prune":
            c["probe_prune"] += 1
    return dict(c)


def scan(args):
    lo, hi = map(int, args.seeds.split("-"))
    tmp = Path(args.tmp)
    rows = []
    for seed in range(lo, hi + 1):
        model = models.instance(seed, args.integer_only)
        reference, xopt = models.scipy_optimum(model)
        for mode in ("feasible", "optimal"):
            result, records = solve(model, profile(args.profile), start_point(model, mode, xopt),
                                    tmp / f"scan-{seed}-{mode}.jsonl")
            rows.append(dict(seed=seed, mode=mode, n=len(model["objective"]),
                             m=len(model["row_lower"]), status=result.status, nodes=result.nodes,
                             objective=result.evaluation.objective if result.evaluation else None,
                             reference=reference, decisions=tally(records)))
        print(json.dumps(rows[-2]), json.dumps(rows[-1]), file=sys.stderr)
    print(json.dumps(rows, indent=1))


def run(args):
    model = json.loads(Path(args.model).read_text())
    optimum = None
    if args.start == "optimal":
        frozen = Path(args.model).with_name(Path(args.model).stem + "-optimal-start.json")
        source = Path(args.optimum) if args.optimum else frozen if frozen.exists() else None
        optimum = json.loads(source.read_text())["x"] if source else None
    start = start_point(model, args.start, optimum)
    out = Path(args.out)
    out.parent.mkdir(parents=True, exist_ok=True)
    result, records = solve(model, profile(args.profile), start, out)
    summary = dict(model=args.model, profile=args.profile, start=args.start, status=result.status,
                   nodes=result.nodes,
                   objective=result.evaluation.objective if result.evaluation else None,
                   decisions=tally(records))
    print(json.dumps(summary))


def main():
    parser = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
    sub = parser.add_subparsers(dest="command", required=True)
    s = sub.add_parser("scan")
    s.add_argument("--seeds", default="1-200")
    s.add_argument("--profile", default="gtoc12")
    s.add_argument("--integer-only", action="store_true")
    s.add_argument("--tmp", default="/tmp")
    r = sub.add_parser("run")
    r.add_argument("model")
    r.add_argument("--profile", default="gtoc12")
    r.add_argument("--start", choices=("feasible", "optimal"), default="feasible")
    r.add_argument("--optimum", help="JSON with key x to start from; default models/NAME-optimal-start.json")
    r.add_argument("--out", required=True)
    args = parser.parse_args()
    {"scan": scan, "run": run}[args.command](args)


if __name__ == "__main__":
    main()
