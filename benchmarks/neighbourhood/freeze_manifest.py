"""Freeze a confirmation plan before collecting paired receipts."""

import argparse
import json
from pathlib import Path

from campaign import validate_manifest
from pilot import CONTROL, MODULES, identify, make_case
import importlib


def freeze(plan, prior):
    family = plan["family"]
    variants = set(importlib.import_module(MODULES[family]).VARIANTS)
    if set(plan["arms"]) - (set(CONTROL) | variants):
        raise ValueError("unknown planned arm")
    prior_seeds = set()
    prior_inputs = set()
    for row in prior:
        if row.get("family") == family:
            prior_seeds.add(row["seed"])
            if row.get("input_sha256"):
                prior_inputs.add(row["input_sha256"])
    pairs = []
    for row in plan["pairs"]:
        if set(row) != {"stratum", "seed", "ordinal"}:
            raise ValueError("plan pair must contain only stratum, seed and ordinal")
        if row["seed"] in prior_seeds:
            raise ValueError("confirmation pair reuses a prior seed")
        _, _, input_hash = make_case(family, row["ordinal"], row["seed"], row["stratum"])
        if input_hash in prior_inputs:
            raise ValueError("confirmation pair reuses a prior input")
        pairs.append({**row, "input_sha256": input_hash})
    manifest = {**plan, "pairs": pairs, "environment": identify(family)}
    validate_manifest(manifest)
    return manifest


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("plan", type=Path)
    parser.add_argument("destination", type=Path)
    parser.add_argument("--prior", nargs="+", type=Path, required=True,
                        help="development/selection receipt directories")
    args = parser.parse_args()
    prior = [json.loads(f.read_text()) for folder in args.prior for f in folder.glob("*.json")]
    if not prior:
        parser.error("prior receipts are required to check development and selection disjointness")
    manifest = freeze(json.loads(args.plan.read_text()), prior)
    with args.destination.open("x") as stream:
        json.dump(manifest, stream, indent=2, sort_keys=True)
        stream.write("\n")


if __name__ == "__main__":
    main()
