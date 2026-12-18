"""Cold worker, checked incumbent retention and resumable P1.2 experiments."""

import argparse
import dataclasses
import fcntl
import hashlib
import importlib
import importlib.metadata
import json
import math
import platform
import os
from pathlib import Path
import random
import resource
import subprocess
import sys
import time
from contextlib import contextmanager

import lp_ip_craft as lp

from lp_ip_craft.decomposition import HighsBackend

from campaign import IDENTITY_FIELDS, digest as manifest_digest, pair_key, validate_manifest, validate_receipt

# The released wheel provides the native model/evaluator. Benchmark the
# checked-out neighborhood policy, including controls added after release.
policy = Path(__file__).resolve().parents[2] / "python/lp_ip_craft/neighbourhood.py"
spec = importlib.util.spec_from_file_location("lp_ip_craft.neighbourhood", policy)
nb = importlib.util.module_from_spec(spec)
sys.modules[spec.name] = nb
lp.neighbourhood = nb
spec.loader.exec_module(nb)

CONTROL = ("H0", "H1", "H2_RF", "H2_FO", "H3_32", "H3_EARLY", "H4_FO")
MODULES = {"facility_location": "facility_challenger", "lot_sizing": "inventory_challenger",
           "network_design": "network_challenger"}


def digest(value):
    return hashlib.sha256(repr(value).encode()).hexdigest()


def make_case(family, ordinal, seed, stratum):
    from run import FAMILIES

    factory, sizes = FAMILIES[family]
    dims = sizes[ordinal % len(sizes)]
    case = factory(seed, *dims, **({} if stratum == "source" else {"stratum": stratum}))
    model = case.model
    fields = ("objective", "lower", "upper", "kinds", "indptr", "indices", "values",
              "row_lower", "row_upper", "sense", "objective_offset")
    return case, dims, digest(tuple(getattr(model, field) for field in fields))


class PhaseClock:
    """Exclusive wall time per phase, with nested callbacks charged once."""

    def __init__(self):
        self.start = time.monotonic()
        self.values = dict(load=0., solve=0., check=0., edit=0., cleanup=0., preprocessing=0.)
        self.frames = []

    @contextmanager
    def charge(self, key):
        begin = time.monotonic()
        frame = [0.]
        self.frames.append(frame)
        try:
            yield
        finally:
            duration = time.monotonic() - begin
            self.values[key] += duration - frame[0]
            self.frames.pop()
            if self.frames:
                self.frames[-1][0] += duration

    def finish(self):
        total = time.monotonic() - self.start
        return total, {**self.values, "other": max(0., total - sum(self.values.values()))}


class TimedHighsBackend(HighsBackend):
    def __init__(self, model, clock, *, mip):
        self.clock = clock
        with clock.charge("load"):
            super().__init__(model, mip=mip)
            self.h.setOptionValue("threads", 1)

    def solve(self, *args, **kwargs):
        with self.clock.charge("solve"):
            return super().solve(*args, **kwargs)

    def set_column_bounds(self, *args):
        with self.clock.charge("edit"):
            return super().set_column_bounds(*args)

    def set_integrality(self, *args):
        with self.clock.charge("edit"):
            return super().set_integrality(*args)

    def close(self):
        with self.clock.charge("cleanup"):
            return super().close()


def solve(family, ordinal, seed, budget, arm, share, stratum):
    module = importlib.import_module(MODULES[family])
    clock = PhaseClock()
    start = clock.start
    with clock.charge("preprocessing"):
        case, dims, input_digest = make_case(family, ordinal, seed, stratum)
    model = case.model
    checked = best = dual = first = last = None
    first_status = None
    seed_objective = None
    structured_stop = None
    trace = []
    charge = clock.charge
    reserve = max(.2, budget * .05)
    deadline = start + budget - reserve

    def backend(model, *, mip=True):
        return TimedHighsBackend(model, clock, mip=mip)

    def legacy(operation, **kwargs):
        # Charge the library's original-model evaluations independently of
        # native solve time, including the checked start and rejected points.
        evaluate = nb.evaluate

        def timed_evaluate(*args, **options):
            with charge("check"):
                return evaluate(*args, **options)

        nb.evaluate = timed_evaluate
        try:
            with charge("preprocessing"):
                return operation(**kwargs)
        finally:
            nb.evaluate = evaluate

    def publish(point, _objective=None):
        nonlocal checked, best, dual, first, last
        if point is None or len(point) != model.n:
            return False
        with charge("check"):
            value = lp.evaluate(model, point)
            if not value.feasible_candidate:
                return False
            independent = module.validate(case, point)
            if independent is None or not math.isclose(value.objective, independent, rel_tol=1e-9, abs_tol=1e-6):
                raise ValueError("original model and independent checker disagree")
            if checked is None or value.objective < checked - 1e-8:
                checked, dual, best = value.objective, independent, tuple(point)
                last = time.monotonic() - start
                if first is None:
                    first = last
                return True
        return False

    def full(until, first_only=False, point=None):
        if time.monotonic() >= until:
            return None
        solver = backend(model)
        try:
            if first_only:
                solver.h.setOptionValue("mip_max_improving_sols", 1)
            solver.h.cbMipImprovingSolution.subscribe(lambda event: publish(event.data_out.mip_solution))
            result = solver.solve(max(0., until - time.monotonic()), start=point)
            publish(result.x)
            return result
        finally:
            solver.close()

    def read_legacy(result):
        trace.extend(dataclasses.asdict(row) for row in result.trace)
        publish(result.x)
        return result.stop_reason

    status = "budget_exhausted"
    bound = None
    initial = None
    if arm == "H2_RF":
        stopped = legacy(nb.relax_and_fix, model=model, blocks=case.blocks, window=3, overlap=1,
                                   deadline=min(deadline, start + budget * .4), reserve=.05,
                                   slice_seconds=max(.12, budget / 9), backend=backend, on_incumbent=publish)
        status = read_legacy(stopped)
    if arm != "H0" and best is None:
        seed_end = start + budget * .72 if arm == "H2_RF" else deadline
        initial = full(min(seed_end, deadline), first_only=True)
        if initial is not None:
            first_status = initial.status
    seed_objective = checked
    full_start = None
    if arm in ("H2_RF", "H2_FO"):
        if best is not None and first_status != "optimal":
            status = read_legacy(legacy(nb.fix_and_optimize,
                model=model, blocks=case.blocks, start=best, deadline=deadline, reserve=0,
                slice_seconds=max(.25, budget / 20), seed=seed, backend=backend, on_incumbent=publish))
        else:
            status = first_status or status
    else:
        structured_until = min(deadline, time.monotonic() + share * max(0., deadline - time.monotonic()))
        if best is not None and first_status != "optimal" and arm in ("H3_32", "H3_EARLY"):
            max_slices = 32
            structured_stop = read_legacy(legacy(nb.repair_backbone,
                model=model, blocks=case.blocks, start=best, deadline=structured_until, reserve=0.,
                max_slices=max_slices, max_stale_slices=4 if arm == "H3_EARLY" else None, slice_seconds=max(.1, budget * share / max_slices),
                backend=backend, on_incumbent=publish))
        elif best is not None and first_status != "optimal" and arm == "H4_FO":
            structured_stop = read_legacy(legacy(nb.fix_and_optimize,
                model=model, blocks=case.blocks, start=best, deadline=structured_until, reserve=0.,
                slice_seconds=max(.25, budget * share / 20), seed=seed,
                backend=backend, on_incumbent=publish))
        elif best is not None and first_status != "optimal" and arm in module.VARIANTS:
            rng = random.Random(seed)
            editor = nb._Editor(model, backend)
            stale = 0
            sweep = 0
            try:
                kwargs = {}
                if hasattr(module, "prepare"):
                    with charge("preprocessing"):
                        kwargs["prepared"] = module.prepare(case, arm, structured_until, backend)
                while stale < 2 and time.monotonic() < structured_until:
                    improved = False
                    neighborhoods = iter(module.neighborhoods(case, best, arm, rng, sweep, structured_until, **kwargs))
                    while time.monotonic() < structured_until:
                        with charge("preprocessing"):
                            block = next(neighborhoods, None)
                        if block is None:
                            break
                        label, active, *rest = block
                        if not active or not set(active) <= editor.integer_set:
                            raise ValueError("neighborhood requires explicit integer blocks")
                        forced = rest[0] if rest else {}
                        if family == "lot_sizing":
                            forced = {col: best[col] if col not in editor.integer_set else value
                                      for col, value in forced.items()}
                        matching = all(abs(best[col] - value) <= 1e-7 for col, value in forced.items())
                        fixed = {col: round(best[col]) for col in editor.integers if col not in active}
                        fixed.update(forced)
                        before = time.monotonic()
                        editor.change(fixed)
                        result = editor.backend.solve(
                            max(0., min(structured_until - time.monotonic(), budget * share / 12)),
                            start=best if matching else None, cutoff=checked)
                        accepted = publish(result.x)
                        trace.append(dict(kind=label, size=len(active), seconds=time.monotonic() - before,
                                          improved=accepted, status=result.status, elapsed=time.monotonic()-start))
                        improved |= accepted
                        if accepted and forced and family == "facility_location":
                            break
                    stale = 0 if improved else stale + 1
                    sweep += 1
                structured_stop = "two_stale_sweeps" if stale == 2 else "deadline"
            finally:
                try:
                    editor.change()
                finally:
                    editor.backend.close()
        if first_status == "optimal":
            final = initial
        elif time.monotonic() < deadline:
            full_start = time.monotonic() - start
            final = full(deadline, point=best)
        else:
            final = None
        if final is not None:
            status, bound = final.status, final.best_bound
    publish(best)
    elapsed, timings = clock.finish()
    return dict(family=family, dimensions=dims, ordinal=ordinal, seed=seed, budget=budget, arm=arm,
                share=share, stratum=stratum, input_sha256=input_digest, status=status, bound=bound,
                contract=getattr(module, "CONTRACT", family), objective=checked, domain_objective=dual,
                elapsed=elapsed, late=elapsed > budget, first_improvement=first, last_improvement=last,
                start_seconds=first, seed_status=first_status, seed_objective=seed_objective,
                structured_stop=structured_stop, full_start_seconds=full_start,
                after_last_improvement=None if last is None else elapsed - last, trace=trace,
                peak_rss_kib=resource.getrusage(resource.RUSAGE_SELF).ru_maxrss, timings=timings,
                columns=model.n, rows=model.m, nnz=len(model.indices))


def identify(family):
    # Imported here so the tests of the launcher and clock run without highspy.
    import highspy

    here = Path(__file__).resolve().parent
    sources = [here / name for name in ("pilot.py", "campaign.py", "freeze_manifest.py", "pilot_gate.py", "generators.py", "run.py", MODULES[family] + ".py")]
    package = Path(lp.__file__).resolve().parent
    sources.extend(f for f in sorted(package.glob("*.py")) if f.name != policy.name)
    sources.append(policy)
    binaries = sorted(package.glob("*.so"))
    binaries.extend(sorted(Path(highspy.__file__).resolve().parent.glob("*.so")))
    return dict(repository="LP-IP-craft",
                tree=subprocess.check_output(["git", "-C", str(here), "rev-parse", "HEAD^{tree}"], text=True).strip(),
                source_hashes={f.name: hashlib.sha256(f.read_bytes()).hexdigest() for f in sources},
                binary_hashes={f.name: hashlib.sha256(f.read_bytes()).hexdigest() for f in binaries},
                wheel_version=importlib.metadata.version("lp-ip-craft"), backend_version=highspy.Highs().version(),
                python_version=platform.python_version())


def main(argv):
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--family", choices=MODULES, required=True)
    parser.add_argument("--arms", nargs="+", required=True)
    parser.add_argument("--cpu", type=int, required=True)
    parser.add_argument("--out", type=Path, required=True)
    parser.add_argument("--seed", type=int, required=True)
    parser.add_argument("--budget", type=float, required=True)
    parser.add_argument("--cold-limit", type=float)
    parser.add_argument("--manifest", type=Path)
    parser.add_argument("--ordinals", type=int, nargs="+", required=True)
    parser.add_argument("--share", type=float, default=.25)
    parser.add_argument("--split", default="development")
    parser.add_argument("--stratum", default="source")
    parser.add_argument("--worker", action="store_true")
    args = parser.parse_args(argv)
    family = args.family
    module = importlib.import_module(MODULES[family])
    cold_limit = args.budget if args.cold_limit is None else args.cold_limit
    if (set(args.arms) - {*CONTROL, *module.VARIANTS} or not 0 < args.share < 1
            or not math.isfinite(args.budget) or not math.isfinite(cold_limit)
            or not 0 < args.budget <= cold_limit
            or any(i < 0 for i in args.ordinals)
            or not args.stratum.replace("_", "").isalnum()):
        parser.error("invalid arms, structured share, stratum or budget")
    if args.worker:
        os.sched_setaffinity(0, {args.cpu})
        print(json.dumps(solve(family, args.ordinals[0], args.seed, args.budget,
                               args.arms[0], args.share, args.stratum), allow_nan=False))
        return
    environment = identify(family)
    if (args.split == "confirmation") != (args.manifest is not None):
        parser.error("confirmation requires a frozen manifest")
    manifest = json.loads(args.manifest.read_text()) if args.manifest else None
    expected = validate_manifest(manifest) if manifest else {}
    args.out.mkdir(parents=True, exist_ok=True)
    for ordinal in args.ordinals:
        for arm in args.arms:
            config = dict(family=family, ordinal=ordinal, seed=args.seed + ordinal, budget=args.budget,
                          arm=arm, share=args.share, stratum=args.stratum, split=args.split,
                          cold_limit=cold_limit, cpu=args.cpu, threads=1)
            if manifest:
                config["manifest_sha256"] = manifest_digest(manifest)
                if (any(config[k] != manifest[k] for k in IDENTITY_FIELDS)
                        or environment != manifest["environment"] or arm not in manifest["arms"]
                        or pair_key(config) not in expected):
                    parser.error("run arguments differ from frozen manifest")
            key = digest((environment, config))
            path = args.out / f"{args.budget:g}s-{args.stratum}-{args.seed}-{ordinal:02d}-{arm}-{key[:12]}.json"
            with path.with_suffix(".lock").open("a") as lock:
                fcntl.flock(lock, fcntl.LOCK_EX)
                if path.exists():
                    previous = json.loads(path.read_text())
                    if previous.get("resume_key") == key and (manifest or "failure" not in previous):
                        if manifest:
                            validate_receipt(manifest, previous, expected)
                        continue
                    path.rename(path.with_name(f"{path.stem}-{time.time_ns()}.failed.json"))
                cmd = ["taskset", "-c", str(args.cpu), sys.executable, __file__, "--family", family, "--arms", arm, "--cpu", str(args.cpu),
                       "--out", str(args.out), "--seed", str(args.seed + ordinal), "--budget", str(args.budget),
                       "--ordinals", str(ordinal), "--share", str(args.share), "--stratum", args.stratum,
                       "--worker"]
                before = time.monotonic()
                env = dict(os.environ, OMP_NUM_THREADS="1", OPENBLAS_NUM_THREADS="1")
                try:
                    run = subprocess.run(cmd, capture_output=True, text=True, check=True,
                                         timeout=cold_limit, env=env, pass_fds=(lock.fileno(),))
                    process_seconds = time.monotonic() - before
                    row = json.loads(run.stdout)
                    row["late"] = row["late"] or process_seconds > cold_limit
                    if manifest:
                        validate_receipt(manifest, {**row, **config, **environment}, expected)
                    if run.stderr:
                        row["stderr"] = run.stderr
                except (OSError, subprocess.SubprocessError, ValueError) as error:
                    process_seconds = time.monotonic() - before
                    error_text = getattr(error, "stderr", None)
                    if isinstance(error_text, bytes):
                        error_text = error_text.decode(errors="replace")
                    row = dict(failure=type(error).__name__, stderr=error_text, objective=None,
                               late=isinstance(error, subprocess.TimeoutExpired) or process_seconds > cold_limit,
                               error=str(error))
                    if path.exists():
                        path = path.with_name(f"{path.stem}-{time.time_ns()}.failed.json")
                row.update(config, **environment, resume_key=key, evidence=path.name,
                           process_seconds=process_seconds)
                if "elapsed" in row:
                    row["cold_overhead_s"] = max(0., process_seconds - row["elapsed"])
                tmp = path.with_suffix(".tmp")
                tmp.write_text(json.dumps(row, allow_nan=False, sort_keys=True) + "\n")
                tmp.replace(path)
                print(path.stem, row.get("status", row.get("failure")), row["objective"], flush=True)


if __name__ == "__main__":
    main(sys.argv[1:])
