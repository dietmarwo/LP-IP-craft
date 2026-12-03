#!/usr/bin/env python3
"""Generic MIP panel: MIPLIB 3 from coin-or-tools/Data-Miplib3, pinned.

The panel measures general MIP strength, not one family. Each model is
assigned once, by the first byte of SHA-256 of its name, to ``tuning`` (for
development) or ``test`` (reported once per change, never tuned on). The five
MIPLIB 3 models that earlier rounds tuned on are ``control``.

    python benchmarks/generic/run.py fetch /tmp/miplib3
    python benchmarks/generic/run.py solve /tmp/miplib3 --split tuning --arm native \
        --profile benchmarks/generic/profiles/stock.json --cap 20 > stock.jsonl
    python benchmarks/generic/run.py solve /tmp/miplib3 --split tuning --arm highs \
        --highs '{"mip_allow_restart": false}' --cap 20 > highs-norestart.jsonl
    python benchmarks/generic/run.py summary stock.jsonl highs.jsonl

``fetch`` downloads the gzipped MPS files and refuses any whose SHA-256
differs. ``solve`` runs one thread per solve with the given cap. Native wall
time covers MPS parsing (``scripts/mps_to_model.py``), model construction and
the solve; HiGHS wall time covers its own MPS reader and solve. Every native
point is checked on the model with ``lp_ip_craft.evaluate``. A proof is an
``optimal`` (or ``infeasible``) status within the cap whose objective agrees
with every other proof of the same model to a relative 1e-6.

``summary`` reports, per arm: proofs, shifted geometric mean time (shift 1 s,
unproved runs at the cap), wins against the first arm and disagreements.
"""
import argparse
import gzip
import hashlib
import json
import math
import os
import statistics
import sys
import time
import urllib.request
from collections import defaultdict
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
ALL_DIAGNOSTICS = False
sys.path.insert(0, str(ROOT / "scripts"))
REVISION = "36c786b3274f75d9a0062471589813b92d3da91b"
URL = "https://raw.githubusercontent.com/coin-or-tools/Data-Miplib3/{rev}/{name}.gz"
MODELS = [
    ("10teams", "56b0cfa6f8f1de771e8db5290d72eeb0f18747a76aa6ba22850e5782fa1625c6", "tuning"),
    ("air03", "2c3c59fc008f06638b4ce34c86a183d31351a6aea4d101370ea1aedc9dbfe579", "test"),
    ("air04", "7f878ddbc4f923a853f2a2e5d1cfbadd9f1cb53c1ae0f9cbb0f9be0311524349", "test"),
    ("air05", "b64882d67e1f2c92e7fffed3cb22dc6cda62afa8c1596f3a07426274d99f169d", "test"),
    ("arki001", "8524e57ae2668eaaf78ac57025e89c05500caaede297407dcceb95e6b42e2919", "tuning"),
    ("bell3a", "02ea3f4da43acd6a59210255b74dc7400413d2387b95a8630ca6c1ba8261e5b2", "tuning"),
    ("bell5", "bfb303ee2bf2f0587631b93fddd2e63dec640aaf1aeec1a6fc86d9fd4ec83972", "test"),
    ("blend2", "27edde949190905819091892773d2b33769cec9ad86f3440f558bcce1e738bac", "test"),
    ("cap6000", "6d85ec3c28834e085a170691f1d75c8956ad7459fa53dbe6bf399c25d319016c", "test"),
    ("dano3mip", "28ba2d7822c96ceb1b64f769d5a521e5a87eb07465f0580b6dd1e349ae7f0156", "test"),
    ("danoint", "c3b741ecc245626d667f52a6af0a56bb650019cbdd09033f05439ce56bed2dda", "test"),
    ("dcmulti", "f4165e73c809238d6fd258b84c92cb7d6cd302ebf9a41d91c7b0e2c2660a317f", "test"),
    ("dsbmip", "df39a144d6ee38f39765c635a710de7ec9cc109d567bcdf3ec603a14fb062b17", "test"),
    ("egout", "dc0502c0699d287c6f57f2769897b3aa603645b6d6266bd0a60e38a87f49bd96", "tuning"),
    ("enigma", "2cd57ad9c0b32b6b13a91c6c61211a00cbf47568bb8f0da01f969c1442c503dc", "test"),
    ("fast0507", "e08601b6c346c03e2f7471cffe2f02239d5cdf3491d0fb510045453024c6b848", "test"),
    ("fiber", "ced9c0266fc99b9326b3be5f41ce1b87e9d58a39069e61f54c58d7cad30d25aa", "test"),
    ("fixnet6", "b849e412984a3be161d7bfdf268df16291196cc315ca5b878450d308e5f96c19", "tuning"),
    ("flugpl", "69e6bd80fbf91ba6c7156d88280c4a9680434ff357fa3101225712cf485834df", "test"),
    ("gen", "fe8a0d1c66ef573d9456d3f31613a4d43d87b28dd150581aa8a6517a0c534b2a", "test"),
    ("gesa2", "a79dce4f527bcb8f89ce331d0d51c150fd751c77e267b97d1518f0b3442562c8", "test"),
    ("gesa2_o", "30347d09ceb9821309c926804543f78a9c8d2eac810af5266fb983580bbf2629", "tuning"),
    ("gesa3", "7646c983d00eb58c5c0d3d3b0a3e0c8da73c16dcc21c55112881ec545e010341", "tuning"),
    ("gesa3_o", "c808891c6384bad6080332064f298969f5d5c208eda1217412b0da8f240fda2d", "tuning"),
    ("gt2", "7583bd6eec8c743f9338e108c03217463972bb32762e518cec59fd2672978b4a", "test"),
    ("harp2", "d1dff6532bcaa2d346431c74f478b47c0c5a4f59bb733d2ad9205c5dc21f82bc", "tuning"),
    ("khb05250", "c475e750850aea01c6947a4015e23bc79a81c4c5d9660dd59e7abbd64c65a730", "tuning"),
    ("l152lav", "d862de41f2f3cf69a46048dda6c3d7d6b68d37d3af14c03e29a1bed05d504ff5", "tuning"),
    ("lseu", "a65806a868cdb9bb472aaec7fbcc1a50b7d30b7103c123c771a34bcce8179ee4", "tuning"),
    ("markshare1", "6646d11fab6082a5be65e70ddbddc80f65985ad26cac039b130dd67fed7bacff", "test"),
    ("markshare2", "660b6298c82833c725f1c69da2e1ea6864a27eda0e491d0e8b39cd9b44654864", "test"),
    ("mas74", "e7b89b8021a750fad9e6241ced7fe8a80cf399857a7da1af45b760b17ec28be0", "tuning"),
    ("mas76", "fbcb6d6e6f8b68fa1badd4bbcaa96a34400639be82389f2a553090beca556259", "test"),
    ("misc03", "c5506404d8e1036dcad892baa7e0a5aae56ebc952449352cd5038db3a9c11587", "test"),
    ("misc06", "434950331051dcc025d8c552688c2c0c6773e87d5a84ff604f07936129100685", "test"),
    ("misc07", "7ca9864827e3d0f7e890e68676ef2b4a65f370567b64a32fde89452e0db22c8f", "test"),
    ("mitre", "9ef810b820c6711f140845409e3aa7513337938f2fecd4699bea21ebbaeeb173", "tuning"),
    ("mkc", "820ed23f7501578acac2bff52347d68c10ec894e5519c0338824f83438a30390", "test"),
    ("mod008", "71e4592509bcdfccdb57df170cf6ce04fb40eec0262a8fa3fa7b3afe5474ca43", "tuning"),
    ("mod010", "9face0297a1bef4c51cb37adfe66a99ddb44fee6072f5dac6f987350711dc6ea", "tuning"),
    ("mod011", "e18f9dc4d1eb5cc70ee351f2dc67a01863861680f2f23cb6106ec88de0c162f7", "test"),
    ("modglob", "44bfd17de6246a7ce24103ff086baad83420acdba599279cb134dfd91f4d5b3b", "tuning"),
    ("noswot", "fb2f7ca8c77b33b9a472d2e560f021e0c1c4975b345ee4df336a218930f7eae6", "test"),
    ("nw04", "24a24751b2132b7fbdca8d4ca94149aad00f0d4dff7c62eb3f12916073de375d", "tuning"),
    ("p0033", "815a50e5129884f15817deb9642fec1be4784d6ed58c71f72dd545a27b96e072", "test"),
    ("p0201", "375733347f3fe1e4e67480da43b72c6a4992c26e0c576d83136dcff8382208ee", "tuning"),
    ("p0282", "bb13533196905571395d406c985993b9b0bdb7a07474b5d1dc3cabb6961992d1", "test"),
    ("p0548", "e53df2fff8cc2f1b8982cea27212f0196f02f1f9bf49e2883ac50a90f832b09a", "tuning"),
    ("p2756", "0c83396fd99c843e861c49ccfffb933e7b3035c48b40094c776d28152d091b94", "test"),
    ("pk1", "6c262ed750be9885fc38f4c6cb3ad2299c788aa8db0d9c120573c58fd056a14f", "tuning"),
    ("pp08a", "6c92dc85a1cf84985e68561bd8ebce1e3b821aeda326418414be4f6a19985321", "control"),
    ("pp08aCUTS", "19e5579d18f6fed2f012e7eed2529e7057a603d95862c241d9464949e12140ba", "control"),
    ("qiu", "6a4e48cdd2cc71c6de522d2a19b14c5cdd2978db3da8b3caad8fbe37f70e1bc9", "test"),
    ("qnet1", "a0173fb3eb673a091d7dcbd7c603948b62f2fb27e543aa6b879b89abe4abd30f", "test"),
    ("qnet1_o", "890da44257787f7622e9dabbb90ab8f06a36035f49ce2e5f0f43cb721474ebf6", "tuning"),
    ("rentacar", "94c753a7cd25352b021ed1438921264ae273db8f19188973d9c836d74e998491", "tuning"),
    ("rgn", "3a17307ee231a583f540bb3c50d82919f751eb7205c756ae6f1f0f43cb7eb6cb", "test"),
    ("rout", "937539dcc646bdfb09f14fce86014c22a3dee99bcc766959de342ff5ecc4c7cc", "test"),
    ("set1ch", "b4be692a9952bf9bf4c93e3794a4fe548bce48debbc4cbe8175fac366d4a594c", "control"),
    ("seymour", "cb13bd3fb113071593f1e21e5f20672ed29dc1bf2754822bf1bc8042ec913539", "tuning"),
    ("stein27", "fea07a38e2eed889ef4c6a8d6fee2ae2c63b09c1c9b9fe1d066498b1aaecb941", "test"),
    ("stein45", "ae20a108ca34d80e85f7f754c95a53581c2b38471564784cfd571481b10065a2", "tuning"),
    ("swath", "4d753b33cad307543827303e5b88815ffe3e1424395f79105d54c6f0db20db86", "tuning"),
    ("vpm1", "874c9feec26862e4ed75a24bda9620c703378a99055498e8dd00a7af2d0e7e93", "control"),
    ("vpm2", "f78f7be394712b11d62605badbbb875352599935d9f9e73f13b458bd1438767f", "control"),
]


def selected(split, names):
    for name, digest, part in MODELS:
        if names and name not in names:
            continue
        if not names and split != "all" and part != split:
            continue
        yield name, digest, part


def fetch(args):
    args.dest.mkdir(parents=True, exist_ok=True)
    for name, digest, _ in selected("all", args.models):
        target = args.dest / f"{name}.gz"
        if not target.exists():
            with urllib.request.urlopen(URL.format(rev=REVISION, name=name), timeout=120) as r:
                target.write_bytes(r.read())
        if hashlib.sha256(target.read_bytes()).hexdigest() != digest:
            target.rename(target.with_suffix(".rejected"))
            raise SystemExit(f"{name}: SHA-256 differs from the pinned file")
    print(f"{len(list(selected('all', args.models)))} files verified")


def mps_text(folder, name, digest):
    raw = (folder / f"{name}.gz").read_bytes()
    if hashlib.sha256(raw).hexdigest() != digest:
        raise SystemExit(f"{name}: SHA-256 differs from the pinned file")
    return gzip.decompress(raw)


def load_native_model(content):
    import lp_ip_craft as lp
    from mps_to_model import parse_mps

    data, names = parse_mps(content.decode("ascii"))
    fix = lambda v, s: s * math.inf if v is None else v
    model = lp.Model(sense=data["sense"], objective=data["objective"],
                     objective_offset=data["objective_offset"],
                     lower=[fix(v, -1) for v in data["variable_lower"]],
                     upper=[fix(v, 1) for v in data["variable_upper"]],
                     row_lower=[fix(v, -1) for v in data["row_lower"]],
                     row_upper=[fix(v, 1) for v in data["row_upper"]],
                     kinds=data["kinds"], **data["matrix"])
    return model, names["columns"]


def native(content, profile, cap):
    import lp_ip_craft as lp

    began = time.perf_counter()
    model, _ = load_native_model(content)
    settings = dict(profile)
    settings.setdefault("component_threads", 1)
    settings.setdefault("node_limit", None)
    settings.setdefault("iteration_limit", None)
    input_seconds = time.perf_counter() - began
    options = lp.NativeOptions(time_limit_seconds=max(0.01, cap - input_seconds), **settings)
    result = lp.solve(model, backend="native", options=lp.Options(threads=1), backend_options=options)
    wall = time.perf_counter() - began
    audit = None if result.candidate is None else lp.evaluate(model, result.candidate)
    effective = dict(result.backend.effective_options)
    diagnostics = {k[len("diagnostics."):]: v for k, v in effective.items() if k.startswith("diagnostics.")}
    keep = ("restarts", "restart_fixed_columns", "clique_cuts", "path_cuts", "rins_calls", "rins_found",
            "node_selections_hybrid", "node_selections_plunge", "failure_site",
            "node_separation_active", "node_cut_rounds", "node_cuts_added",
            "node_cuts_from_root", "node_cuts_expired", "node_cut_exact_work",
            "node_cut_extend_failures")
    if settings.get("mip_diagnostics"):
        keep += ("mip_search", "mip_search.preprocessing_seconds", "root_stages",
                 "presolve_removed_rows", "presolve_removed_columns",
                 "lp_singleton_columns", "lp_singleton_fallback")
    return dict(status=result.status, objective=None if audit is None else audit.objective,
                feasible=None if audit is None else audit.feasible_candidate,
                bound=result.best_bound, nodes=result.nodes, pivots=result.iterations, wall=wall,
                input_seconds=input_seconds,
                conversion_seconds=result.backend.conversion_seconds,
                solve_seconds=result.backend.solve_seconds, check_seconds=result.backend.check_seconds,
                diagnostics=diagnostics if ALL_DIAGNOSTICS else {k: diagnostics[k] for k in keep if k in diagnostics})


def highs(content, overrides, cap):
    import highspy
    import tempfile

    began = time.perf_counter()
    h = highspy.Highs()
    h.setOptionValue("output_flag", False)
    h.setOptionValue("threads", 1)
    h.setOptionValue("mip_rel_gap", 1e-9)
    h.setOptionValue("mip_abs_gap", 1e-9)
    for key, value in overrides.items():
        h.setOptionValue(key, value)
    with tempfile.NamedTemporaryFile(suffix=".mps") as tmp:
        tmp.write(content)
        tmp.flush()
        h.setOptionValue("time_limit", max(0.01, cap - (time.perf_counter() - began)))
        h.readModel(tmp.name)
        h.run()
    wall = time.perf_counter() - began
    status = h.getModelStatus()
    info = h.getInfo()
    name = h.modelStatusToString(status).lower()
    optimal = status == highspy.HighsModelStatus.kOptimal
    return dict(status="optimal" if optimal else "infeasible" if status == highspy.HighsModelStatus.kInfeasible
                else name, objective=info.objective_function_value if info.primal_solution_status else None,
                bound=info.mip_dual_bound, nodes=info.mip_node_count, wall=wall)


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
    global ALL_DIAGNOSTICS
    ALL_DIAGNOSTICS = args.all_diagnostics
    if args.arm == "highs":
        banner_to_stderr()
    profile = json.loads(args.profile.read_text()) if args.profile else {}
    profile.update(json.loads(args.set or "{}"))
    if args.metrics and args.arm == "native":
        profile.update(mip_diagnostics=True)
        profile.setdefault("mip_trace_limit", 4)
    overrides = json.loads(args.highs or "{}")
    for name, digest, part in selected(args.split, args.models):
        content = mps_text(args.folder, name, digest)
        record = dict(model=name, split=part, arm=args.label or args.arm, backend=args.arm, cap=args.cap)
        try:
            record.update(native(content, profile, args.cap) if args.arm == "native"
                          else highs(content, overrides, args.cap))
        except Exception as error:  # an unsupported model is a result, not a crash
            record.update(status="error", message=str(error)[:200], wall=args.cap)
        record["proof"] = record["wall"] <= args.cap and (
            record["status"] == "infeasible" or
            (record["status"] == "optimal" and (args.arm == "highs" or record["feasible"]))
        )
        print(json.dumps(record), flush=True)


def quality_metrics(row, reference):
    """Root gap closed and the primal integral against an independent optimum."""
    diagnostics = row.get("diagnostics", {})
    trace = json.loads(diagnostics.get("mip_search", "{}"))
    sense = trace.get("sense")
    if sense not in ("minimize", "maximize") or reference is None:
        return None, None
    direction = 1 if sense == "minimize" else -1
    optimum = direction * reference
    stages = json.loads(diagnostics.get("root_stages", "[]"))
    bounds = [direction * row["bound"] for row in stages
              if row.get("bound") is not None and math.isfinite(row["bound"])]
    root_gap_closed = None
    if bounds and optimum - bounds[0] > 1e-7 * (1 + abs(optimum)):
        root_gap_closed = max(0., min(1., (max(bounds) - bounds[0]) / (optimum - bounds[0])))
    cap = row["cap"]
    if cap <= 0. or trace.get("incumbent_progress_dropped", 0):
        return root_gap_closed, None
    points = [entry["point"] for entry in trace.get("incumbent_progress", ()) if "point" in entry]
    if trace.get("first_accepted_candidate") is not None:
        points.append(trace["first_accepted_candidate"])
    prefix = row.get("input_seconds", 0.) + float(diagnostics.get("mip_search.preprocessing_seconds", 0.))
    area, previous, best = 0., 0., None

    def gap():
        if best is None:
            return 1.
        return max(0., min(1., (best - optimum) / max(1., abs(optimum), abs(best))))

    for point in sorted(points, key=lambda event: event["elapsed_seconds"]):
        current = min(cap, max(previous, prefix + point["elapsed_seconds"]))
        area += (current - previous) * gap()
        previous = current
        value = direction * point["objective"]
        best = value if best is None else min(best, value)
    return root_gap_closed, (area + (cap - previous) * gap()) / cap


def summary(args):
    rows = [json.loads(line) for path in args.files for line in path.read_text().splitlines() if line.strip()]
    groups, values, reference = defaultdict(dict), defaultdict(list), defaultdict(list)
    baselines = {}
    for r in rows:
        cap, arm, model = r["cap"], r["arm"], r["model"]
        groups[cap, arm][model] = r
        baselines.setdefault(cap, arm)
        if r["proof"] and r["status"] == "optimal" and r["objective"] is not None:
            values[model].append(r["objective"])
            if (arm == args.reference_arm if args.reference_arm else r.get("backend", arm) == "highs"):
                reference[model].append(r["objective"])
    optimum = {m: statistics.median(candidates) for m, candidates in values.items()}
    reference = {m: statistics.median(candidates) for m, candidates in reference.items()
                 if max(candidates) - min(candidates) <= 1e-6 * (1 + abs(candidates[0]))}
    for (cap, arm), by_model in groups.items():
        items = list(by_model.values())
        times = [r["wall"] if r["proof"] else cap for r in items]
        sgm = math.exp(sum(math.log(t + 1.) for t in times) / len(times)) - 1.
        wrong = [r["model"] for r in items if r["proof"] and r["status"] == "optimal" and r["model"] in optimum
                 and abs(r["objective"] - optimum[r["model"]]) > 1e-6 * (1 + abs(optimum[r["model"]]))]
        faster = slower = 0
        base = baselines[cap]
        for r in items:
            other = groups[cap, base].get(r["model"])
            if arm == base or other is None:
                continue
            a = r["wall"] if r["proof"] else 2 * cap
            b = other["wall"] if other["proof"] else 2 * cap
            faster += a < 0.9 * b
            slower += a > 1.1 * b
        metrics = [quality_metrics(r, reference.get(r["model"])) for r in items]
        root = [v for v, _ in metrics if v is not None]
        primal = [v for _, v in metrics if v is not None]
        nodes = [r["nodes"] for r in items if r["proof"] and r.get("nodes") is not None]
        print(json.dumps(dict(
            arm=arm, cap=cap, models=len(items), proofs=sum(r["proof"] for r in items),
            shifted_geomean=round(sgm, 3), faster_than_first=faster, slower_than_first=slower,
            disagreements=wrong, median_proof_nodes=statistics.median(nodes) if nodes else None,
            root_gap_closed=statistics.median(root) if root else None, root_gap_cases=len(root),
            primal_integral=statistics.median(primal) if primal else None, primal_integral_cases=len(primal),
        )))


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    sub = parser.add_subparsers(dest="command", required=True)
    f = sub.add_parser("fetch")
    f.add_argument("dest", type=Path)
    f.add_argument("--models", nargs="*", default=[])
    s = sub.add_parser("solve")
    s.add_argument("folder", type=Path)
    s.add_argument("--arm", choices=("native", "highs"), required=True)
    s.add_argument("--label")
    s.add_argument("--split", choices=("tuning", "test", "control", "all"), default="tuning")
    s.add_argument("--models", nargs="*", default=[])
    s.add_argument("--profile", type=Path, help="native options JSON")
    s.add_argument("--set", help="native option overrides as JSON")
    s.add_argument("--highs", help="HiGHS option overrides as JSON")
    s.add_argument("--cap", type=float, default=20.)
    s.add_argument("--all-diagnostics", action="store_true", help="keep every native diagnostic")
    s.add_argument("--metrics", action="store_true", help="record root bounds and incumbent progress")
    m = sub.add_parser("summary")
    m.add_argument("files", nargs="+", type=Path)
    m.add_argument("--reference-arm", help="label of the independent reference solver; defaults to HiGHS")
    args = parser.parse_args()
    {"fetch": fetch, "solve": solve, "summary": summary}[args.command](args)


if __name__ == "__main__":
    main()
