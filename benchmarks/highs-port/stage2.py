#!/usr/bin/env python3
"""Stage 2 inputs, matched native arms, and independent LP bound checks."""
import argparse
import gzip
import hashlib
import json
import math
import os
from pathlib import Path
from time import perf_counter

ROOT = Path(__file__).resolve().parents[2]
MODELS = ("neos-914441", "neos-911970", "neos18", "swath1", "neos22",
          "piperout-08", "drayage-25-23", "lectsched-4-obj")
TOLERANCE = {name: 0.1 if name == "neos-914441" else 1e-5 for name in MODELS}
PRIMARY = MODELS[:2]
ARMS = ("default", "enabled", "enabled-with-conflicts", "fixing-off", "restart-off", "presolve-rule-off",
        "probing-off", "probing-on", "neighborhood-off", "neighborhood-on",
        "conflict-off", "conflict-on", "conflict-and-neighborhood")


def digest(data):
    return hashlib.sha256(data).hexdigest()


def dump(path, value):
    path.write_text(json.dumps(value, allow_nan=False, sort_keys=True,
                               separators=(",", ":")) + "\n")


def finite(values, sign):
    return [sign * math.inf if value is None else value for value in values]


def native_model(model):
    import lp_ip_craft as lp
    return lp.Model(objective=model["objective"], objective_offset=model["objective_offset"],
                    sense=model["sense"], kinds=model["kinds"],
                    lower=finite(model["variable_lower"], -1),
                    upper=finite(model["variable_upper"], 1),
                    row_lower=finite(model["row_lower"], -1),
                    row_upper=finite(model["row_upper"], 1), **model["matrix"])


def read_start(path, names):
    lines = path.read_text().splitlines()
    begin = next(i for i, line in enumerate(lines) if line.startswith("# Columns "))
    size = int(lines[begin].split()[-1])
    pairs = [line.split() for line in lines[begin + 1:begin + 1 + size]]
    values = {name: float(value) for name, value in pairs}
    if len(values) != size or set(values) != set(names):
        raise ValueError(f"{path} does not cover the original columns exactly")
    return [values[name] for name in names]


def prepare(args):
    import sys
    from dataclasses import asdict
    import lp_ip_craft as lp

    sys.path.insert(0, str(ROOT / "scripts"))
    from mps_to_model import parse_mps
    manifest = json.loads((ROOT / "benchmarks/generic/miplib2017-manifest.json").read_text())
    entries = {e["model"]: e for e in manifest["models"]}
    args.out.mkdir(parents=True, exist_ok=True)
    records = {}
    for name in MODELS:
        raw = (args.corpus / f"{name}.mps.gz").read_bytes()
        entry = entries[name]
        if digest(raw) != entry["sha256"]:
            raise ValueError(f"source hash mismatch for {name}")
        text = gzip.decompress(raw)
        model, names = parse_mps(text.decode("utf-8"))
        target = args.out / f"{name}.json"
        dump(target, model)
        dump(args.out / f"{name}.names.json", names)
        (args.out / f"{name}.mps").write_bytes(text)
        record = dict(source_sha256=digest(raw), mps_sha256=digest(text),
                      model_sha256=digest(target.read_bytes()),
                      objective_tolerance=TOLERANCE[name],
                      published_optimum=entry["published_optimum"])
        if name in PRIMARY:
            path = args.starts / f"{name}-start.sol"
            start = read_start(path, names["columns"])
            evaluation = lp.evaluate(native_model(model), start)
            if not evaluation.feasible_candidate or abs(evaluation.objective - entry["objective"]) > TOLERANCE[name]:
                raise ValueError(f"invalid start for {name}: {evaluation}")
            dump(args.out / f"{name}.start.json", start)
            record.update(start_sha256=digest(path.read_bytes()),
                          start_vector_sha256=digest((args.out / f"{name}.start.json").read_bytes()),
                          evaluation=asdict(evaluation))
        records[name] = record
    dump(args.out / "manifest.json", records)


def settings(args):
    opts = dict(root_only=not args.full, time_limit_seconds=args.seconds,
                node_limit=args.nodes, iteration_limit=args.pivots, mip_diagnostics=True,
                root_cuts=False, root_separation=False, mip_relative_gap=0.0,
                mip_absolute_gap=0.0, incumbent_policy=args.policy)
    if not args.full:
        opts["decompose"] = False
    if args.arm != "default":
        if args.arm.startswith("probing"):
            opts["root_probe_limit"] = 500 if args.arm == "probing-on" else 0
        elif args.arm.startswith("neighborhood"):
            opts.update(root_reduced_cost_submip=args.arm == "neighborhood-on",
                        root_incumbent_rounds=4)
        elif args.arm.startswith("conflict"):
            opts.update(root_incumbent_rounds=4, root_incumbent_fixing=False,
                        root_incumbent_restart=False,
                        root_reduced_cost_conflicts=args.arm != "conflict-off",
                        root_reduced_cost_submip=args.arm == "conflict-and-neighborhood")
        else:
            opts.update(root_incumbent_rounds=4,
                        root_incumbent_fixing=args.arm != "fixing-off",
                        root_incumbent_restart=args.arm != "restart-off",
                        root_incumbent_presolve_rule=args.arm != "presolve-rule-off")
            if args.arm == "fixing-off":
                opts.update(reduced_cost_fixing=False, retained_root_fixing=False)
            if args.arm == "enabled-with-conflicts":
                opts["root_reduced_cost_conflicts"] = True
    if args.extra:
        opts.update(json.loads(args.extra))
    return opts


def native(args):
    from dataclasses import asdict
    import lp_ip_craft as lp
    import lp_ip_craft._native as ext

    raw = (args.inputs / f"{args.model}.json").read_bytes()
    model = native_model(json.loads(raw))
    path = args.inputs / f"{args.model}.start.json"
    source = path.read_bytes() if not args.cold and path.exists() else None
    start = json.loads(source) if source is not None else None
    opts = settings(args)
    supported = lp.NativeOptions.__dataclass_fields__.keys()
    if "root_only" not in supported:
        if opts.pop("root_only"):
            opts["node_limit"] = min(opts["node_limit"], 1)
    backend_options = lp.NativeOptions(**opts) if set(opts) <= supported else opts
    t = perf_counter()
    result = lp.solve(model, backend="native", options=lp.Options(threads=1),
                      start=start, backend_options=backend_options)
    record = asdict(result)
    record.update(model=args.model, arm=args.arm, seconds=perf_counter() - t,
                  policy=args.policy, options=opts, root_only_requested=not args.full,
                  affinity=sorted(os.sched_getaffinity(0)),
                  start_sha256=None if source is None else digest(source),
                  model_sha256=digest(raw), native_extension=str(ext.__file__),
                  native_sha256=digest(Path(ext.__file__).read_bytes()))
    args.out.parent.mkdir(parents=True, exist_ok=True)
    dump(args.out, record)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    sub = parser.add_subparsers(required=True)
    prep = sub.add_parser("prepare")
    for arg in ("corpus", "starts", "out"):
        prep.add_argument(f"--{arg}", type=Path, required=True)
    prep.set_defaults(run=prepare)
    sol = sub.add_parser("native")
    sol.add_argument("--inputs", type=Path, required=True)
    sol.add_argument("--out", type=Path, required=True)
    sol.add_argument("--model", choices=MODELS, required=True)
    sol.add_argument("--arm", choices=ARMS, required=True)
    sol.add_argument("--policy", choices=("certified", "numerical"), default="certified")
    sol.add_argument("--seconds", type=float, default=45.0)
    sol.add_argument("--nodes", type=int, default=20_000)
    sol.add_argument("--pivots", type=int, default=300_000)
    sol.add_argument("--full", action="store_true")
    sol.add_argument("--cold", action="store_true")
    sol.add_argument("--extra", help="extra native options as a JSON object")
    sol.set_defaults(run=native)
    args = parser.parse_args()
    args.run(args)


if __name__ == "__main__":
    main()
