"""Solve each listed region exactly with SCIP and write the fixture file.

    python generator/exact_scip.py regions.json --scip /path/to/scip \
        --out fixtures/regions.json [--time-limit 1800]

The SCIP binary must be the pinned build in `lock.json` (exact solving mode
with SoPlex). Each region is the original model with its column bounds
intersected with the region's box, written as MPS with exact decimals. SCIP
runs with `exact/enable = TRUE` set before the file is read. A result keeps
SCIP's status, its exact primal and dual bounds, and the rational solution;
the verifier rechecks every solution in rational arithmetic.

Existing results with the same key and SCIP version line are reused.

With `--viprchk`, every region is solved a second time with presolving and
separation off and a VIPR certificate written (`certificate/filename`), and
the certificate is checked with `viprchk` (after `viprcomp` fills in the
derivations SCIP writes as incomplete, when there are any). Before the check, the problem
stated in the certificate is compared, in exact arithmetic, with the region
that was written: the same integer columns, objective, rows and bounds. The
certificate's claimed range or infeasibility must match the first solve.
"""
import argparse
from fractions import Fraction
import json
from pathlib import Path
import re
import subprocess
import sys
import tempfile
import time

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE.parent))
from exact import INF, load_model, write_mps  # noqa: E402


def value(s):
    return INF if s == "inf" else -INF if s == "-inf" else Fraction(s)


def scip_version(scip):
    out = subprocess.run([scip, "-v"], capture_output=True, text=True).stdout
    return out.splitlines()[0].strip()


def solve(scip, model, lower, upper, time_limit, work):
    mps, sol = work / "region.mps", work / "region.sol"
    sol.unlink(missing_ok=True)
    write_mps(model, lower, upper, mps)
    commands = ["set exact enable TRUE", f"set limits time {time_limit}",
                "set presolving milp threads 1", f"read {mps}", "optimize",
                f"write solution {sol}", "quit"]
    started = time.perf_counter()
    run = subprocess.run([scip, "-c", " ".join(commands)], capture_output=True, text=True)
    seconds = time.perf_counter() - started
    log = run.stdout
    status = re.search(r"SCIP Status\s*:\s*(.*)", log)
    status = status.group(1).strip() if status else f"no status (exit {run.returncode})"
    result = dict(scip_status=status, seconds=round(seconds, 3),
                  exact_mode="exact solving mode" in log)
    for name, key in (("Exact Primal Bound", "primal"), ("Exact Dual Bound", "dual")):
        m = re.search(rf"{name}\s*:\s*(\S+)", log)
        if m:
            result[key] = m.group(1)
    if not result["exact_mode"]:
        result["status"] = "error"
    elif "[optimal solution found]" in status:
        x = {}
        for line in sol.read_text().splitlines():
            m = re.match(r"x(\d+)\s+(\S+)", line)
            if m:
                x[m.group(1)] = str(Fraction(m.group(2)))
        result.update(status="optimal", x=x)
    elif "[infeasible]" in status:
        result["status"] = "infeasible"
    elif "time limit" in status:
        result["status"] = "time_limit"
    else:
        result["status"] = "error"
        result["log_tail"] = log.splitlines()[-15:]
    return result


def stated_problem(path):
    """(integer columns, objective, constraints) as stated in a VIPR file."""
    tokens = iter(path.read_text().split())
    head = {}
    integers, objective, constraints, rtp = set(), {}, [], None
    for tok in tokens:
        if tok == "VAR":
            n = int(next(tokens))
            names = [next(tokens) for _ in range(n)]
            head["names"] = names
        elif tok == "INT":
            integers = {int(next(tokens)) for _ in range(int(next(tokens)))}
        elif tok == "OBJ":
            head["sense"] = next(tokens)
            k = int(next(tokens))
            for _ in range(k):
                j = int(next(tokens))
                objective[j] = Fraction(next(tokens))
        elif tok == "CON":
            m, _ = int(next(tokens)), next(tokens)
            for _ in range(m):
                next(tokens)  # name
                sense, rhs = next(tokens), Fraction(next(tokens))
                coefs = {}
                for _ in range(int(next(tokens))):
                    j = int(next(tokens))
                    coefs[j] = Fraction(next(tokens))
                constraints.append((sense, rhs, tuple(sorted(coefs.items()))))
        elif tok == "RTP":
            kind = next(tokens)
            rtp = (kind, None, None) if kind == "infeas" else (kind, next(tokens), next(tokens))
            break
    return head, integers, objective, constraints, rtp


def expected_problem(model, lower, upper):
    """The region as VIPR states it: rows, then one constraint per finite bound."""
    from exact import rows
    cons = []
    for i, row in enumerate(rows(model)):
        coefs = tuple(sorted((j, c) for j, c in row if c != 0))
        lo, hi = model["row_lower"][i], model["row_upper"][i]
        if lo == hi:
            cons.append(("E", lo, coefs))
            continue
        if lo != -INF:
            cons.append(("G", lo, coefs))
        if hi != INF:
            cons.append(("L", hi, coefs))
    for j in range(len(model["objective"])):
        lo, hi = max(lower[j], model["lower"][j]), min(upper[j], model["upper"][j])
        if lo == hi:
            cons.append(("E", lo, ((j, Fraction(1)),)))
            continue
        if lo != -INF:
            cons.append(("G", lo, ((j, Fraction(1)),)))
        if hi != INF:
            cons.append(("L", hi, ((j, Fraction(1)),)))
    integers = {j for j, k in enumerate(model["kinds"]) if k != "continuous"}
    objective = {j: c for j, c in enumerate(model["objective"]) if c != 0}
    return integers, objective, cons


def split_equalities(constraints):
    """Sorted constraints with each equality written as a G and an L side."""
    out = []
    for sense, rhs, coefs in constraints:
        out += [("G", rhs, coefs), ("L", rhs, coefs)] if sense == "E" else [(sense, rhs, coefs)]
    return sorted(out)


def certify(scip, viprchk, model, lower, upper, time_limit, work, first):
    mps, cert = work / "region.mps", work / "region.vipr"
    cert.unlink(missing_ok=True)
    write_mps(model, lower, upper, mps)
    commands = ["set exact enable TRUE", f"set limits time {time_limit}",
                f"set certificate filename {cert}", "set presolving emphasis off",
                "set separating emphasis off", f"read {mps}", "optimize", "quit"]
    subprocess.run([scip, "-c", " ".join(commands)], capture_output=True, text=True)
    if not cert.exists():
        return dict(result="missing")
    head, integers, objective, constraints, rtp = stated_problem(cert)
    names = head.get("names", [])
    index = {name: k for k, name in enumerate(names)}
    order = [index.get(f"t_x{j}") for j in range(len(model["objective"]))]
    if None in order or len(names) != len(order):
        return dict(result="problem mismatch", detail="columns")
    back = {k: j for j, k in enumerate(order)}
    stated = split_equalities((s, b, tuple(sorted((back[k], c) for k, c in co))) for s, b, co in constraints)
    exp_int, exp_obj, exp_cons = expected_problem(model, lower, upper)
    exp_cons = split_equalities(exp_cons)
    issues = []
    if {back[k] for k in integers} != exp_int:
        issues.append("integer columns")
    if {back[k]: c for k, c in objective.items()} != exp_obj or head.get("sense") != "min":
        issues.append("objective")
    if stated != exp_cons:
        issues.append("constraints")
    want = ("infeas", None, None) if first["status"] == "infeasible" else \
        ("range", first["primal"], first["primal"])
    if rtp is None or (rtp[0], *(None if v is None else Fraction(v) for v in rtp[1:])) != \
            (want[0], *(None if v is None else Fraction(v) for v in want[1:])):
        issues.append(f"claim {rtp} differs from the first solve")
    checked = cert
    completed = False
    if " weak " in cert.read_text() or " incomplete " in cert.read_text():
        # Derivations SCIP leaves incomplete are filled in by viprcomp, which
        # sits next to viprchk; the completed file is what gets checked.
        complete = cert.with_name(cert.stem + "_complete.vipr")
        complete.unlink(missing_ok=True)
        subprocess.run([str(Path(viprchk).with_name("viprcomp")), str(cert)],
                       capture_output=True, text=True, cwd=work)
        checked, completed = complete, True
    run = subprocess.run([viprchk, str(checked)], capture_output=True, text=True)
    verified = "Successfully verified" in run.stdout
    out = dict(result="verified" if verified and not issues else "failed" if not verified else "problem mismatch",
               claim=list(rtp) if rtp else None, size=cert.stat().st_size, completed=completed)
    if issues:
        out["issues"] = issues
    if not verified:
        out["checker_tail"] = run.stdout.splitlines()[-5:] + run.stderr.splitlines()[-5:]
    return out


def main():
    parser = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
    parser.add_argument("regions")
    parser.add_argument("--scip", required=True)
    parser.add_argument("--out", required=True)
    parser.add_argument("--time-limit", type=int, default=1800)
    parser.add_argument("--viprchk", help="path to viprchk; adds a checked certificate per region")
    args = parser.parse_args()
    version = scip_version(args.scip)
    out = Path(args.out)
    old = json.loads(out.read_text()) if out.exists() else {}
    keep = old.get("results", {}) if old.get("scip") == version else {}
    if args.viprchk:
        keep = {k: v for k, v in keep.items() if "certificate" in v or v.get("scip_status") == "empty box"}
    regions = json.loads(Path(args.regions).read_text())["regions"]
    models = {}
    results = dict(keep)
    with tempfile.TemporaryDirectory() as tmp:
        for k, r in enumerate(regions):
            if r["key"] in results:
                continue
            model = models.setdefault(r["model"], load_model(HERE.parent / "models" / f"{r['model']}.json"))
            lower = [value(v) for v in r["lower"]]
            upper = [value(v) for v in r["upper"]]
            if any(a > b for a, b in zip(lower, upper)):
                results[r["key"]] = dict(model=r["model"], status="infeasible", scip_status="empty box",
                                         seconds=0.0, exact_mode=True)
                continue
            res = solve(args.scip, model, lower, upper, args.time_limit, Path(tmp))
            if args.viprchk and res["status"] in ("optimal", "infeasible"):
                res["certificate"] = certify(args.scip, args.viprchk, model, lower, upper,
                                             args.time_limit, Path(tmp), res)
            results[r["key"]] = dict(model=r["model"], **res)
            print(f"{k + 1}/{len(regions)} {r['model']} {r['key']} {res['status']} "
                  f"{res.get('primal', '')} {res['seconds']}s", file=sys.stderr)
    out.parent.mkdir(parents=True, exist_ok=True)
    out.write_text(json.dumps(dict(scip=version, time_limit=args.time_limit,
                                   results=dict(sorted(results.items()))), indent=1) + "\n")


if __name__ == "__main__":
    main()
