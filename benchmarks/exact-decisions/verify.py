"""Turn captured decisions into exact checks, and judge them.

    python verify.py regions > regions.json      # regions exact SCIP must solve
    python verify.py report [--fixtures fixtures/regions.json] [--json report.json]

`regions` runs the structural checks (pure rational arithmetic, no solver)
and lists every region whose exact optimum is needed: the region each
decision discarded, the box its proof covered when that differs, the two
controls, and each full model. `report` reads the exact results written by
`generator/exact_scip.py` and gives each decision a verdict:

- `sound-infeasible`: the discarded region has no feasible point;
- `sound`: its exact optimum z* is above the recorded incumbent value U;
- `sound-tie`: z* equals U (the rules compare with `>=`, so a tying region
  may be discarded);
- `refuted`: z* is below U, with a witness rechecked here in rationals;
- `inconclusive`: a time limit or error; never counted as a pass.

U is `pool.upper`: an upper bound on the objective of an exactly feasible
point the solver has certified (an exact rational witness on mixed models,
whose rounded display point need not be exactly feasible). Every rule
discards a region only after proving a bound b >= U, so z* < U contradicts
the proof. Separately, `bound-overstated` marks a decision whose claimed
bound exceeds the exact optimum of the box the proof covered, and each
record's U is checked against the full model's exact optimum (U below it
would claim a point better than any feasible one).
"""
import argparse
from fractions import Fraction
import hashlib
import json
from pathlib import Path
import sys

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))
from exact import INF, from_hex, hex_list, load_model, oriented_objective, sha256, violations  # noqa: E402

RUNS = sorted((HERE / "decisions").glob("*.jsonl"))


def text(v):
    return "inf" if v == INF else "-inf" if v == -INF else str(v)


def region_key(model_sha, lower, upper):
    blob = json.dumps([model_sha, [text(v) for v in lower], [text(v) for v in upper]])
    return hashlib.sha256(blob.encode()).hexdigest()[:20]


def clip(model, lower, upper):
    """The box intersected with the model's own bounds."""
    lo = [max(a, b) for a, b in zip(lower, model["lower"])]
    hi = [min(a, b) for a, b in zip(upper, model["upper"])]
    return lo, hi


def contains(outer, inner):
    (ol, ou), (il, iu) = outer, inner
    return all(a <= b for a, b in zip(ol, il)) and all(a >= b for a, b in zip(ou, iu))


def complement(lo, hi, keep_lo, keep_hi, integral):
    """Parts of [lo, hi] outside [keep_lo, keep_hi] for an integral column."""
    assert integral, "fixings are only applied to integral columns"
    parts = []
    if keep_lo > lo:
        parts.append((lo, min(hi, keep_lo - 1)))
    if keep_hi < hi:
        parts.append((max(lo, keep_hi + 1), hi))
    return [(a, b) for a, b in parts if a <= b]


def with_column(box, j, lo, hi):
    lower, upper = list(box[0]), list(box[1])
    lower[j], upper[j] = lo, hi
    return lower, upper


def decisions(run, model):
    """Yield one check per decision in a run, with structural findings."""
    records = [json.loads(line) for line in run.read_text().splitlines()]
    integral = [k != "continuous" for k in model["kinds"]]
    for rec in records:
        if rec["kind"] == "search":
            continue
        node_box = (hex_list(rec["node_box"]["lower"]), hex_list(rec["node_box"]["upper"]))
        base = dict(run=run.stem, node=rec["node"], depth=rec["depth"],
                    incumbent_upper=from_hex(rec["incumbent_upper"]),
                    incumbent=hex_list(rec["incumbent"]) if rec["incumbent"] else None,
                    rows=rec["rows"], node_box=node_box)
        proofs = rec["proofs"]
        if rec["kind"] == "cutoff":
            proof = proofs[-1] if proofs else None
            issues = []
            if proof is None:
                issues.append("no proof captured")
            else:
                pbox = (hex_list(proof["box"]["lower"]), hex_list(proof["box"]["upper"]))
                if pbox != node_box:
                    issues.append("proof box differs from the node box")
            yield dict(base, kind="cutoff_prune", path=rec["path"], lattice=rec["lattice"],
                       claimed_bound=from_hex(rec["bound"]), discarded=[node_box],
                       proof_box=node_box, structural=issues)
        elif rec["kind"] == "fixings":
            kept = node_box
            rc = rec["reduced_cost_count"]
            for i, a in enumerate(rec["applied"]):
                j, lo, hi = a["j"], from_hex(a["lower"]), from_hex(a["upper"])
                before = kept
                parts = complement(before[0][j], before[1][j], lo, hi, integral[j])
                discarded = [with_column(before, j, p, q) for p, q in parts]
                kept = with_column(before, j, max(before[0][j], lo), min(before[1][j], hi))
                issues = []
                if i < rc:
                    match = [p for p in proofs if p["source"] == "reduced_cost" and p.get("sequence") == i]
                    if len(match) != 1:
                        issues.append(f"{len(match)} reduced-cost proofs with sequence {i}")
                        yield dict(base, kind="reduced_cost_fixing", sequence=i, column=j,
                                   kept_range=[lo, hi], claimed_bound=-INF, discarded=discarded,
                                   proof_box=before, structural=issues, lattice=False)
                        continue
                    p = match[0]
                    pbox = (hex_list(p["box"]["lower"]), hex_list(p["box"]["upper"]))
                    if p["j"] != j or from_hex(p["value"]) != lo or lo != hi:
                        issues.append("applied fixing differs from the proved one")
                    if discarded != [pbox]:
                        issues.append("discarded region differs from the proof box")
                    kind = "reduced_cost_fixing"
                else:
                    side = "down" if lo > before[0][j] else "up"
                    match = [p for p in proofs if p["source"] == "probe" and p["j"] == j and p["side"] == side]
                    if not match:
                        issues.append(f"no {side} probe proof for column {j}")
                        yield dict(base, kind="probe_fixing", sequence=i, column=j,
                                   kept_range=[lo, hi], claimed_bound=-INF, discarded=discarded,
                                   proof_box=before, structural=issues, lattice=False)
                        continue
                    p = match[-1]
                    pbox = (hex_list(p["box"]["lower"]), hex_list(p["box"]["upper"]))
                    if not all(contains(pbox, d) for d in discarded):
                        issues.append("discarded region not inside the proof box")
                    kind = "probe_fixing"
                yield dict(base, kind=kind, sequence=i, column=j, kept_range=[lo, hi],
                           claimed_bound=from_hex(p["bound"]), discarded=discarded,
                           proof_box=pbox, structural=issues, lattice=False)
        elif rec["kind"] == "probe_prune":
            j = rec["j"]
            kept = node_box
            for a in rec["applied"]:
                c = a["j"]
                kept = with_column(kept, c, max(kept[0][c], from_hex(a["lower"])),
                                   min(kept[1][c], from_hex(a["upper"])))
            child = with_column(kept, j, max(kept[0][j], from_hex(rec["child_lower"])),
                                min(kept[1][j], from_hex(rec["child_upper"])))
            b = from_hex(rec["bound"])
            node_bound = from_hex(rec["node_bound"]) if rec["node_bound"] else -INF
            issues = []
            side = list(proofs)
            side_bound = from_hex(side[-1]["bound"]) if side else -INF
            if b != max(node_bound, side_bound):
                issues.append("claimed bound is not max(node bound, side bound)")
            if side_bound >= node_bound and side:
                pbox = (hex_list(side[-1]["box"]["lower"]), hex_list(side[-1]["box"]["upper"]))
            else:
                pbox = node_box
            if not contains(pbox, child):
                issues.append("pruned child not inside the proof box")
            yield dict(base, kind="probe_prune", column=j, side=rec["side"], claimed_bound=b,
                       discarded=[child], proof_box=pbox, structural=issues, lattice=False)


def all_checks():
    checks = []
    for run in RUNS:
        name = run.stem.split("-")[0]
        path = HERE / "models" / f"{name}.json"
        model = load_model(path)
        msha = sha256(path)
        for k, c in enumerate(decisions(run, model)):
            c["id"] = f"{run.stem}#{k}"
            c["model"] = name
            c["model_sha"] = msha
            c["discarded"] = [clip(model, *d) for d in c["discarded"]]
            c["proof_box"] = clip(model, *c["proof_box"])
            checks.append(c)
    return checks


def controls(checks, optima):
    """Regions that must come back refuted if the harness can fail.

    Both come from the feasible-start fixing whose incumbent is furthest
    above the exact optimum, at a node whose kept side holds that optimum:
    the kept side submitted as if discarded (flipped side), and the whole
    node box (kept region).
    """
    best = None
    for c in checks:
        if not c["run"].endswith("feasible") or c["kind"] not in ("reduced_cost_fixing", "probe_fixing"):
            continue
        if c["model"] not in optima:
            continue
        model = load_model(HERE / "models" / f"{c['model']}.json")
        z, x = optima[c["model"]]
        j, (lo, hi) = c["column"], c["kept_range"]
        lower = list(c["discarded"][0][0])
        upper = list(c["discarded"][0][1])
        lower[j], upper[j] = max(model["lower"][j], lo), min(model["upper"][j], hi)
        margin = c["incumbent_upper"] - z
        if margin > 0 and not violations(model, x, (lower, upper)) and (best is None or margin > best[0]):
            best = (margin, c, (lower, upper), clip(model, *c["node_box"]))
    if best is None:
        return []
    _, c, flipped, node_box = best
    base = dict(model=c["model"], model_sha=c["model_sha"], incumbent_upper=c["incumbent_upper"],
                incumbent=c["incumbent"])
    return [dict(base, id=f"control:flipped:{c['id']}", kind="flipped_side", discarded=[flipped]),
            dict(base, id=f"control:kept:{c['id']}", kind="kept_region", discarded=[node_box])]


def regions_command(args):
    checks = all_checks()
    regions = {}

    def add(model, msha, box):
        key = region_key(msha, *box)
        regions[key] = dict(key=key, model=model, lower=[text(v) for v in box[0]],
                            upper=[text(v) for v in box[1]])
        return key

    for name in sorted({c["model"] for c in checks}):
        path = HERE / "models" / f"{name}.json"
        model = load_model(path)
        add(name, sha256(path), (model["lower"], model["upper"]))
    for c in checks:
        for d in c["discarded"]:
            add(c["model"], c["model_sha"], d)
        add(c["model"], c["model_sha"], c["proof_box"])
    optima = {}
    if args.fixtures and Path(args.fixtures).exists():
        optima = full_optima(json.loads(Path(args.fixtures).read_text()))
    for c in controls(checks, optima):
        for d in c["discarded"]:
            add(c["model"], c["model_sha"], d)
    structural = [dict(id=c["id"], issues=c["structural"]) for c in checks if c["structural"]]
    print(json.dumps(dict(regions=list(regions.values()), decisions=len(checks),
                          structural_failures=structural), indent=1))


def full_optima(fixtures):
    out = {}
    for name in sorted({r["model"] for r in fixtures["results"].values()}):
        path = HERE / "models" / f"{name}.json"
        model = load_model(path)
        key = region_key(sha256(path), model["lower"], model["upper"])
        r = fixtures["results"].get(key)
        if r and r["status"] == "optimal":
            n = len(model["objective"])
            x = [Fraction(0)] * n
            for j, v in r["x"].items():
                x[int(j)] = Fraction(v)
            out[name] = (oriented_objective(model, x), x)
    return out


def exact_min(c, boxes, fixtures, model):
    """(status, z, witness) over a union of boxes."""
    best, status, witness = None, "infeasible", None
    for box in boxes:
        if any(a > b for a, b in zip(*box)):
            continue  # empty box
        r = fixtures["results"].get(region_key(c["model_sha"], *box))
        if r is None or r["status"] not in ("optimal", "infeasible"):
            return ("inconclusive", None, None)
        if r["status"] == "infeasible":
            continue
        x = [Fraction(0)] * len(model["objective"])
        for j, v in r["x"].items():
            x[int(j)] = Fraction(v)
        bad = violations(model, x, box)
        z = oriented_objective(model, x)
        if bad:
            return ("inconclusive", None, None)
        if best is None or z < best:
            best, witness, status = z, x, "optimal"
    return (status, best, witness)


def judge(c, fixtures, model, optimum):
    u = c["incumbent_upper"]
    x_inc = c["incumbent"]
    out = dict(id=c["id"], model=c["model"], kind=c["kind"], path=c.get("path"),
               depth=c.get("depth"), node=c.get("node"), structural=c.get("structural", []))
    out["display_point_exactly_feasible"] = not violations(model, x_inc) if x_inc else None
    out["display_point_objective"] = str(oriented_objective(model, x_inc)) if x_inc else None
    out["upper_not_below_optimum"] = None if optimum is None else bool(optimum <= u)
    status, z, witness = exact_min(c, c["discarded"], fixtures, model)
    certs = [fixtures["results"].get(region_key(c["model_sha"], *box), {}).get("certificate", {}).get("result")
             for box in c["discarded"] if not any(a > b for a, b in zip(*box))]
    out["certificates"] = "verified" if certs and all(r == "verified" for r in certs) else \
        "none" if all(r is None for r in certs) else "not all verified"
    out["status"] = status
    out["z"] = None if z is None else str(z)
    out["incumbent_upper"] = str(u)
    if "claimed_bound" in c:
        b = c["claimed_bound"]
        out["claimed_bound"] = text(b)
        out["margin"] = None if b == INF else float(b - u)
    if status == "inconclusive":
        out["verdict"] = "inconclusive"
    elif status == "infeasible":
        out["verdict"] = "sound-infeasible"
    elif z < u:
        out["verdict"] = "refuted"
        out["witness"] = [str(v) for v in witness]
    elif z == u:
        out["verdict"] = "sound-tie"
    else:
        out["verdict"] = "sound"
    if "claimed_bound" in c and out["verdict"].startswith("sound"):
        pstatus, pz, _ = exact_min(c, [c["proof_box"]], fixtures, model)
        out["proof_box_z"] = None if pz is None else str(pz)
        if pstatus == "optimal" and pz < c["claimed_bound"]:
            out["bound_overstated"] = True
        elif pstatus == "inconclusive":
            out["bound_check"] = "inconclusive"
    return out


def mutations():
    """Tamper with recorded decisions; the structural check must object.

    Returns (name, issues found) for: a reduced-cost fixing applied at the
    other end of its column, a proof box widened by one unit, and a probe
    fixing that keeps the side its proof removed.
    """
    import tempfile
    out = []
    for run in RUNS:
        name = run.stem.split("-")[0]
        model = load_model(HERE / "models" / f"{name}.json")
        lines = run.read_text().splitlines()
        for k, line in enumerate(lines):
            rec = json.loads(line)
            if rec["kind"] != "fixings":
                continue
            rc = rec["reduced_cost_count"]
            cases = []
            if rc:
                a = rec["applied"][0]
                j = a["j"]
                lo, hi = from_hex(rec["node_box"]["lower"][j]), from_hex(rec["node_box"]["upper"][j])
                other = hi if from_hex(a["lower"]) == lo else lo
                tampered = json.loads(line)
                tampered["applied"][0]["lower"] = tampered["applied"][0]["upper"] = \
                    struct_hex(float(other))
                cases.append(("reduced-cost fixing at the other end", tampered))
                tampered = json.loads(line)
                proof = [p for p in tampered["proofs"] if p["source"] == "reduced_cost"][0]
                c = proof["j"]
                proof["box"]["upper"][c] = struct_hex(float(from_hex(proof["box"]["upper"][c]) + 1))
                cases.append(("proof box wider than the discarded region", tampered))
            if len(rec["applied"]) > rc:
                tampered = json.loads(line)
                a = tampered["applied"][rc]
                j = a["j"]
                lo, hi = from_hex(rec["node_box"]["lower"][j]), from_hex(rec["node_box"]["upper"][j])
                if from_hex(a["lower"]) > lo:  # kept up side: keep the down side instead
                    a["lower"], a["upper"] = struct_hex(float(lo)), struct_hex(float(from_hex(a["lower"]) - 1))
                else:
                    a["lower"], a["upper"] = struct_hex(float(from_hex(a["upper"]) + 1)), struct_hex(float(hi))
                cases.append(("probe fixing keeps the side its proof removed", tampered))
            for label, tampered in cases:
                if any(label == o[0] for o in out):
                    continue
                with tempfile.TemporaryDirectory() as tmp:
                    path = Path(tmp) / run.name
                    path.write_text("\n".join(lines[:k] + [json.dumps(tampered)]) + "\n")
                    issues = [i for c in decisions(path, model) for i in c["structural"]]
                out.append((label, issues))
    return out


def struct_hex(v):
    import struct
    return struct.pack(">d", v).hex()


def report_command(args):
    fixtures = json.loads(Path(args.fixtures).read_text())
    checks = all_checks()
    optima = full_optima(fixtures)
    rows = []
    models = {}
    for c in checks + controls(checks, optima):
        model = models.setdefault(c["model"], load_model(HERE / "models" / f"{c['model']}.json"))
        optimum = optima.get(c["model"], (None,))[0]
        rows.append(judge(c, fixtures, model, optimum))
    summary = {}
    for r in rows:
        key = f"{r['kind']}/{r['verdict']}"
        summary[key] = summary.get(key, 0) + 1
        for flag in ("bound_overstated", "bound_check"):
            if r.get(flag):
                summary[f"flag/{flag}"] = summary.get(f"flag/{flag}", 0) + 1
        summary[f"certificates/{r['certificates']}"] = summary.get(f"certificates/{r['certificates']}", 0) + 1
        if r["structural"]:
            summary["flag/structural"] = summary.get("flag/structural", 0) + 1
        if r["upper_not_below_optimum"] is False:
            summary["flag/upper_below_optimum"] = summary.get("flag/upper_below_optimum", 0) + 1
        if r["display_point_exactly_feasible"] is False:
            summary["info/display_point_not_exactly_feasible"] = \
                summary.get("info/display_point_not_exactly_feasible", 0) + 1
    result = dict(summary=summary, optima={k: str(v[0]) for k, v in optima.items()},
                  scip=fixtures.get("scip"), decisions=rows)
    result["mutations"] = [dict(case=label, issues=issues) for label, issues in mutations()]
    text_out = json.dumps(result, indent=1)
    if args.json:
        Path(args.json).write_text(text_out + "\n")
    print(json.dumps(dict(summary=summary, mutations=result["mutations"]), indent=1))
    if args.check:
        problems = []
        for r in rows:
            control = r["id"].startswith("control:")
            if control and r["verdict"] != "refuted":
                problems.append(f"{r['id']}: control not refuted")
            if not control and not r["verdict"].startswith("sound"):
                problems.append(f"{r['id']}: {r['verdict']}")
            if r["structural"] or r.get("bound_overstated") or r["upper_not_below_optimum"] is False:
                problems.append(f"{r['id']}: flagged")
            if r["certificates"] not in ("verified", "none"):
                problems.append(f"{r['id']}: certificates {r['certificates']}")
        if len(result["mutations"]) != 3 or not all(m["issues"] for m in result["mutations"]):
            problems.append("a tampered record passed the structural check")
        if problems:
            raise SystemExit("\n".join(problems))


def main():
    parser = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
    sub = parser.add_subparsers(dest="command", required=True)
    r = sub.add_parser("regions")
    r.add_argument("--fixtures", default=str(HERE / "fixtures" / "regions.json"))
    p = sub.add_parser("report")
    p.add_argument("--fixtures", default=str(HERE / "fixtures" / "regions.json"))
    p.add_argument("--json")
    p.add_argument("--check", action="store_true",
                   help="fail unless every decision is sound, both controls are refuted, "
                        "certificates verify and every tampered record is caught")
    args = parser.parse_args()
    {"regions": regions_command, "report": report_command}[args.command](args)


if __name__ == "__main__":
    main()
