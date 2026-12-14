"""Fresh train, validation and sealed-test exact-cover matrices.

    python manifest.py build --output manifest.json
    python manifest.py check manifest.json

The original 60 fixtures stay as regression tests. This generator makes 180
new feasible matrices, 60 per family, split 90 / 36 / 54. Row count, cost
spread and singleton support are chosen independently, so singleton support
no longer moves together with size and density as it does in `fixtures.py`.
Every split balances full singleton support within each family and draws
from its own disjoint seed range. The structural digest ignores column order
and stable IDs. Duplicates within the manifest or with the original fixtures
are rejected before the manifest is written.
"""

from __future__ import annotations

import argparse
import hashlib
import json
import random
from pathlib import Path

from fixtures import FAMILIES, Case, check_cover, fixtures

GENERATOR_REVISION = "partition-split/1"
SPLITS = {"train": 30, "validation": 12, "test": 18}
SEED_BASE = {"train": 51_000_000, "validation": 62_000_000, "test": 73_000_000}
ROWS = (24, 40, 56, 72, 88)
SPREADS = ("standard", "narrow", "ties")
DENSITY = {"sparse": 2, "clustered": 5, "overlapping": 10}
# Solver seeds, declared before any run on the new splits. Evaluation seeds
# differ from the tuning seeds 7, 41 and 109.
EVALUATION_SEEDS = {"train": (7, 41, 109), "validation": (11, 53, 131), "test": (17, 67, 151)}


def structural_digest(rows, columns, costs):
    """Digest of the multiset of (support, cost) pairs: IDs and order are incidental."""
    canonical = sorted(zip((tuple(column) for column in columns), costs))
    return hashlib.sha256(json.dumps((rows, canonical)).encode()).hexdigest()


def generate(name, family, split, rows, singletons, spread, seed):
    """One feasible matrix with a planted cover of 2-row and 4-row-block columns."""
    rng = random.Random(seed)
    blocks = [tuple(range(start, min(start + 4, rows))) for start in range(0, rows, 4)]
    entries = []
    for block in blocks:
        if len(block) < 4:
            entries.append((block, 12 * len(block)))
        else:
            entries.extend(((block[:2], 23), (block[2:], 24)))
    planted_count = len(entries)
    if singletons:
        entries.extend(((row,), rng.randint(10, 20)) for row in range(rows))
    for _ in range(rows * DENSITY[family]):
        candidates = list(range(rows))
        max_width = 3
        if family == "clustered":
            if rng.randrange(8):
                start = (rng.randrange(len(blocks)) // 2) * 8
                candidates = list(range(start, min(start + 8, rows)))
            max_width = 5
        if family == "overlapping":
            max_width = 8
            if rng.randrange(3):
                pivot = rng.randrange(rows)
                candidates = list(range(max(0, pivot - 5), min(rows, pivot + 6)))
        width = rng.randint(2, min(max_width, len(candidates)))
        support = tuple(sorted(rng.sample(candidates, width)))
        if spread == "ties":
            cost = 12 * width
        elif spread == "narrow":
            cost = rng.randint(10 * width, 13 * width)
        else:
            cost = rng.randint(6 * width, 16 * width)
        entries.append((support, cost))
    order = list(range(len(entries)))
    rng.shuffle(order)
    columns, costs = zip(*(entries[index] for index in order))
    planted = tuple(2003 + 17 * index for index, source in enumerate(order) if source < planted_count)
    case = Case(name, family, split, rows, columns, costs, planted)
    check_cover(case, planted)
    return case


def plan():
    """Deterministic parameters: singleton support alternates independently of size."""
    for split, per_family in SPLITS.items():
        for family_index, family in enumerate(FAMILIES):
            for ordinal in range(per_family):
                yield {
                    "split": split, "family": family, "ordinal": ordinal,
                    "rows": ROWS[(ordinal // 2) % len(ROWS)],
                    "singletons": ordinal % 2 == 0,
                    "spread": SPREADS[(ordinal // 2 + family_index) % len(SPREADS)],
                    "seed": SEED_BASE[split] + 10_000 * family_index + ordinal,
                }


def build():
    seen = {
        structural_digest(case.rows, case.columns, case.costs): case.name
        for case in fixtures()
    }
    entries = []
    for item in plan():
        name = f"{item['family']}-{item['split']}-{item['ordinal']:02}"
        # Seeds within a split's range are retried until the structure is new.
        for attempt in range(100):
            seed = item["seed"] + 1_000 * attempt
            case = generate(name, item["family"], item["split"], item["rows"], item["singletons"],
                            item["spread"], seed)
            digest = structural_digest(case.rows, case.columns, case.costs)
            if digest not in seen:
                break
        else:
            raise RuntimeError(f"{name}: no new structure in 100 attempts")
        seen[digest] = name
        entries.append({
            "name": name, "split": item["split"], "family": item["family"], "rows": case.rows,
            "columns": len(case.columns), "singletons": item["singletons"], "spread": item["spread"],
            "seed": seed, "structural_digest": digest, "case_digest": case.digest(),
            "planted_cost": check_cover(case, case.planted),
        })
    split_digests = {
        split: hashlib.sha256("".join(
            entry["structural_digest"] for entry in entries if entry["split"] == split
        ).encode()).hexdigest()
        for split in SPLITS
    }
    return {
        "kind": "partition_manifest", "generator": GENERATOR_REVISION, "seed_base": SEED_BASE,
        "evaluation_seeds": EVALUATION_SEEDS,
        "splits": {split: 3 * count for split, count in SPLITS.items()},
        "split_digests": split_digests, "entries": entries,
    }


def load(path, split=None):
    """Regenerate the cases of a manifest and verify every digest."""
    manifest = json.loads(Path(path).read_text(encoding="utf-8"))
    if manifest["generator"] != GENERATOR_REVISION:
        raise ValueError("manifest generator revision differs from this generator")
    cases = []
    for entry in manifest["entries"]:
        if split is not None and entry["split"] != split:
            continue
        case = generate(entry["name"], entry["family"], entry["split"], entry["rows"],
                        entry["singletons"], entry["spread"], entry["seed"])
        if structural_digest(case.rows, case.columns, case.costs) != entry["structural_digest"]:
            raise ValueError(f"{entry['name']}: structural digest changed")
        if case.digest() != entry["case_digest"]:
            raise ValueError(f"{entry['name']}: case digest changed")
        cases.append(case)
    return cases


def audit(manifest):
    entries = manifest["entries"]
    digests = [entry["structural_digest"] for entry in entries]
    report = {"entries": len(entries), "unique_structures": len(set(digests)), "balance": {}}
    for split in SPLITS:
        for family in FAMILIES:
            chosen = [e for e in entries if e["split"] == split and e["family"] == family]
            report["balance"][f"{split}/{family}"] = {
                "count": len(chosen), "singletons": sum(e["singletons"] for e in chosen),
                "rows": sorted({e["rows"] for e in chosen}),
                "spreads": sorted({e["spread"] for e in chosen}),
            }
    ranges = {
        split: (min(e["seed"] for e in entries if e["split"] == split),
                max(e["seed"] for e in entries if e["split"] == split))
        for split in SPLITS
    }
    ordered = sorted(ranges.values())
    report["seed_ranges"] = ranges
    report["seed_ranges_disjoint"] = all(a[1] < b[0] for a, b in zip(ordered, ordered[1:]))
    originals = {structural_digest(c.rows, c.columns, c.costs) for c in fixtures()}
    report["overlap_with_original_fixtures"] = len(originals & set(digests))
    return report


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    sub = parser.add_subparsers(dest="mode", required=True)
    make = sub.add_parser("build")
    make.add_argument("--output", type=Path, required=True)
    check = sub.add_parser("check")
    check.add_argument("path", type=Path)
    args = parser.parse_args()
    if args.mode == "build":
        manifest = build()
        with args.output.open("x", encoding="utf-8") as stream:
            json.dump(manifest, stream, indent=1)
            stream.write("\n")
        print(json.dumps(audit(manifest)["balance"]["test/overlapping"]))
    else:
        manifest = json.loads(args.path.read_text(encoding="utf-8"))
        load(args.path)
        print(json.dumps(audit(manifest), indent=1))


if __name__ == "__main__":
    main()
