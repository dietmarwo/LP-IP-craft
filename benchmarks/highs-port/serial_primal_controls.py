#!/usr/bin/env python3
"""Run ordinary Stage 6 controls on the original and supplied depth-four box."""
import argparse
import json
import math
from pathlib import Path

import lp_ip_craft as lp
from serial_primal import digest, parse_mps, text, verify


def read_start(path, columns):
    body = text(path).splitlines()
    if body and body[0].startswith("=obj="):
        entries = dict(line.split() for line in body[1:] if line.strip())
        return [float(entries[name]) for name in columns]
    lines = iter(body)
    size = len(columns)
    for line in lines:
        if line == f"# Columns {size}":
            entries = dict(next(lines).split() for _ in range(size))
            return [float(entries[name]) for name in columns]
    raise ValueError(f"no primal section with {size} columns in {path}")


def run(model_file, start_file, native_options, cap, nodes, pivots):
    data, names = parse_mps(text(model_file))
    if start_file and start_file.suffix == ".sol":
        start = read_start(start_file, names["columns"])
    else:
        start = list(map(float, text(start_file).splitlines())) if start_file else None
    if start is not None:
        assert verify(data, start)["checked"]
    matrix = data["matrix"]

    def bounds(values, infinity):
        return [infinity if value is None else value for value in values]

    model = lp.Model(
        sense=data["sense"], objective=data["objective"], objective_offset=data["objective_offset"],
        kinds=data["kinds"], lower=bounds(data["variable_lower"], -math.inf),
        upper=bounds(data["variable_upper"], math.inf), row_lower=bounds(data["row_lower"], -math.inf),
        row_upper=bounds(data["row_upper"], math.inf), **matrix,
    )
    effective = dict(native_options, time_limit_seconds=cap, node_limit=nodes,
                     iteration_limit=pivots, mip_diagnostics=True)
    outcome = lp.solve(
        model, backend="native", options=lp.Options(threads=1),
        backend_options=lp.NativeOptions(**effective), start=start,
    )
    options = outcome.backend.effective_options
    search = json.loads(options.get("diagnostics.mip_search", "{}"))
    def finite(value):
        return value if value is not None and math.isfinite(value) else None

    return dict(
        model=str(model_file.name), model_sha256=digest(model_file), binding_sha256=digest(Path(lp._native.__file__)),
        start_sha256=digest(start_file) if start_file else None, options=effective, status=outcome.status,
        start_status=outcome.backend.start_status, nodes=outcome.nodes, pivots=outcome.iterations,
        bound=finite(outcome.best_bound), seconds=outcome.backend.total_seconds,
        original_candidate=verify(data, outcome.candidate) if outcome.candidate is not None else None,
        first_candidate=search.get("first_accepted_candidate"), first_cutoff=search.get("first_certified_incumbent"),
        search_totals=search.get("totals"), root=search.get("root"),
        portfolio={k: v for k, v in options.items() if k.startswith("diagnostics.stage6_rens.")},
        checked_root={k: v for k, v in options.items() if k.startswith("diagnostics.serial_root_")},
        one_sided={k: v for k, v in options.items() if k.startswith("diagnostics.one_sided_")},
    )


def main():
    ap = argparse.ArgumentParser(description=__doc__)
    ap.add_argument("--model", type=Path, required=True)
    ap.add_argument("--start", type=Path)
    ap.add_argument("--profile", type=Path, required=True)
    ap.add_argument("--cap", type=int, default=60)
    ap.add_argument("--nodes", type=int, default=1_000_000)
    ap.add_argument("--pivots", type=int, default=300_000)
    ap.add_argument("--out", type=Path, required=True)
    args = ap.parse_args()
    profile = json.loads(args.profile.read_text())
    options = profile["base_native_options"] | profile["measured_stage6"]["option_overrides"]
    result = run(args.model, args.start, options, args.cap, args.nodes, args.pivots)
    args.out.write_text(json.dumps(result, allow_nan=False, indent=2) + "\n")


if __name__ == "__main__":
    main()
