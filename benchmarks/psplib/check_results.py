"""Replay race records against the original PSPLIB instances and references.

Every schedule is rechecked in original coordinates, every bound against the
published feasible makespan, and every proof against the published optimum
and, for the scheduler, against its structural bound or the last refuted
deadline. It also recomputes each arm's proof count and PAR-2 time.

    python check_results.py --data ../scheduling/data results/hold15.jsonl.gz
    python check_results.py --source DIR results/*.jsonl.gz   # ZIPs + merged JSON
"""
import argparse
from collections import defaultdict
import gzip
from hashlib import sha256
import json
from pathlib import Path
from zipfile import ZipFile

from model import checked_makespan, parse, verified_bound
from run import tabled_references


def load(args):
    ref, instances = {}, {}
    if args.data:
        ref = tabled_references(args.data)
        for name in ref:
            raw = (args.data / name[:3] / f"{name}.sm").read_bytes()
            instances[name] = (parse(raw), sha256(raw).hexdigest())
        return ref, instances
    for family in ("j30", "j60"):
        for item in json.loads((args.source / f"{family}_sm_merged.json").read_bytes())["solutions"]:
            ref[f"{family}{item['parameter']}_{item['instance']}"] = item
        with ZipFile(args.source / f"{family}.sm.zip") as archive:
            for member in archive.namelist():
                raw = archive.read(member)
                instances[Path(member).stem] = (parse(raw), sha256(raw).hexdigest())
    return ref, instances


def audit(paths, ref, instances):
    seen, outcomes = set(), {}
    for path in paths:
        with gzip.open(path, "rt") if path.suffix == ".gz" else path.open() as handle:
            for line in handle:
                row = json.loads(line)
                name = row["name"]
                project, digest = instances[name]
                assert row["input_sha256"] == digest, name
                uid = row["arm"], name
                assert uid not in seen, uid
                seen.add(uid)
                expected = ref[name]
                assert not row["issue"], (uid, row["issue"])
                starts = row.get("starts")
                upper, lower = row.get("objective"), row.get("bound")
                if starts is not None:
                    assert abs(checked_makespan(project, starts) - upper) <= 1e-6, uid
                if lower is not None:
                    assert upper is None or lower <= upper + 1e-6, uid
                    assert lower <= expected["upper_bound"] + 1e-6, uid
                if row["proof"]:
                    assert starts is not None and abs(upper - lower) <= 1e-6, uid
                    assert row["measured"] <= row["cap"], uid
                    optimum = expected.get("optimal_makespan")
                    assert optimum is None or abs(upper - optimum) <= 1e-6, uid
                    if "details" in row:
                        result = row["details"]
                        if not result["infeasible_deadlines"]:
                            assert verified_bound(project, result) == upper, uid
                        else:
                            assert max(result["infeasible_deadlines"]) + 1 == upper, uid
                outcomes[uid] = (row["proof"], row["measured"] if row["proof"] else 2 * row["cap"],
                                 row["status"].startswith("license"))
    return len(seen), outcomes


def pairs(outcomes, reference):
    """Proof counts and PAR-2 of the scheduler against `reference` on the
    cases both ran; license refusals leave the pair."""
    totals = defaultdict(lambda: [0, 0, 0, 0.0, 0.0])
    for (arm, name), (proof, par2, refused) in outcomes.items():
        mine = outcomes.get(("schedule", name))
        if arm != reference or mine is None or refused:
            continue
        t = totals[name[:3]]
        t[0] += 1
        t[1] += mine[0]
        t[2] += proof
        t[3] += mine[1]
        t[4] += par2
    return totals


def main():
    parser = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
    origin = parser.add_mutually_exclusive_group(required=True)
    origin.add_argument("--data", type=Path, help="benchmarks/scheduling/data after fetch.py")
    origin.add_argument("--source", type=Path, help="directory with the ZIPs and merged JSON")
    parser.add_argument("results", nargs="+", type=Path)
    args = parser.parse_args()
    records, outcomes = audit(args.results, *load(args))
    print(f"{records} records checked")
    for reference in sorted({arm for arm, _ in outcomes} - {"schedule"}):
        for family, (n, mine, theirs, a, b) in sorted(pairs(outcomes, reference).items()):
            print(f"{family} schedule vs {reference}: {n} pairs, proofs {mine} / {theirs}, "
                  f"PAR-2 {a / n:.3f} / {b / n:.3f} s, ratio {a / b:.3f}")


if __name__ == "__main__":
    main()
