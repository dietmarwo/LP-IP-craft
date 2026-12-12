#!/usr/bin/env python3
"""Run pinned, independently checked transfer trials under hard wall deadlines."""

import argparse
from concurrent.futures import ProcessPoolExecutor
import fcntl
import fnmatch
import itertools
import math
import os
from pathlib import Path
import platform
import random
import re
import resource
import selectors
import shlex
import shutil
import signal
import subprocess
import sys
import tempfile
import threading
import time

from evaluation import (
    BENCH, PROJECT, SCHEMA, THREAD_LIMITS, Model, check_prior, decode, file_hash, observe,
    require, score, write_json, write_jsonl, write_trials,
)

GIB = 1024 ** 3
RETURN_RESERVE_MS = 35
DEFAULT_CPUS = tuple(range(8))
SEEDS = (31001, 31002, 31003)
PATH_FIELDS = {"path": "sha256", "semantic_path": "semantic_sha256",
               "prior_path": "prior_sha256", "damaged_prior_path": "damaged_prior_sha256"}
PROFILES = {"arms", "backends", "seeds", "budgets_ms", "caps_ms", "starts"}
SAFE_NAME = re.compile(r"[A-Za-z0-9][A-Za-z0-9_.-]*\Z")
PINNED = {"lpip": "e9f48b1ea5564c3272cdb7982e0c912da769262c"}


def tokens(value):
    return [token.strip() for token in value.split(",") if token.strip()]


def parse_cpus(value):
    if value is None:
        requested = [cpu for cpu in DEFAULT_CPUS if cpu in os.sched_getaffinity(0)]
    else:
        requested = []
        for token in tokens(value):
            ends = token.split("-", 1)
            if len(ends) == 1:
                requested.append(int(ends[0]))
            else:
                requested.extend(range(int(ends[0]), int(ends[1]) + 1))
    allowed = os.sched_getaffinity(0)
    require(requested and len(set(requested)) == len(requested) and set(requested) <= allowed,
            f"choose distinct CPUs from {sorted(allowed)}")
    return requested


def unique(items, label, valid=None):
    require(items and len(items) == len(set(items)), f"provide distinct {label}")
    require(valid is None or all(valid(item) for item in items), f"invalid {label}: {items}")
    return items


def base_inputs(manifest_path, split, families, patterns):
    manifest = decode(manifest_path.read_bytes())
    require(isinstance(manifest.get("cases"), list), "workload manifest needs a cases list")
    cases = {}
    for case in manifest["cases"]:
        case_id = case["id"]
        if split != "all" and case["split"] != split:
            continue
        if families and case["family"] not in families:
            continue
        if patterns and not any(fnmatch.fnmatchcase(case_id, pattern) for pattern in patterns):
            continue
        require(SAFE_NAME.fullmatch(case_id) and case_id not in cases, f"invalid or duplicate case ID {case_id}")
        require(isinstance(case["lineage"], str) and case["lineage"] and case["formulation"],
                f"case {case_id} needs lineage and formulation")
        require(type(case["scale"]) in (int, float) and math.isfinite(case["scale"]) and case["scale"] > 0,
                f"case {case_id} needs a positive objective scale")
        require(case.get("path") and case.get("sha256"), f"case {case_id} needs an identified model")
        cases[case_id] = case
    require(cases, "no cases matched workload selection")
    for pattern in patterns:
        require(any(fnmatch.fnmatchcase(case_id, pattern) for case_id in cases), f"no matched case for {pattern}")
    return cases


def inputs(source, cases, output, resume):
    result = {}
    for case_id, original in sorted(cases.items()):
        snapshot = {**original}
        for key, digest_key in PATH_FIELDS.items():
            if not original.get(key):
                continue
            path = (source / original[key]).resolve()
            sha256 = original.get(digest_key)
            require(path.is_file() and sha256 and file_hash(path) == sha256,
                    f"workload checksum mismatch for {case_id} {key}: {path}")
            name = Path("inputs") / case_id / ("model.csr" if key == "path" else f"{key[:-5]}.json")
            target = output / name
            if resume:
                require(target.is_file() and file_hash(target) == sha256, f"snapshot checksum mismatch: {target}")
            else:
                target.parent.mkdir(exist_ok=True, parents=True)
                shutil.copyfile(path, target)
            snapshot[key] = str(name)
        result[case_id] = snapshot
    return result


def command_prefix(text):
    arguments = shlex.split(text)
    require(arguments, "external worker command is empty")
    executable = shutil.which(arguments[0])
    require(executable, f"worker executable not available: {arguments[0]}")
    # Python wrappers can live outside the project. Preserve paths and digests for every file token.
    return [str(Path(executable).absolute()), *(str(Path(arg).absolute()) if Path(arg).is_file() else arg
                                              for arg in arguments[1:])]


def keyed_values(values, label):
    result = {}
    for value in values:
        key, separator, body = value.partition("=")
        require(separator and key and body and key not in result, f"invalid or duplicate {label}: {value}")
        result[key] = body
    return result


def parse_arguments():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--manifest", required=True, type=Path, help="generated workload manifest")
    parser.add_argument("--output", required=True, type=Path)
    parser.add_argument("--cohort", required=True, help="name of this independently scheduled comparison")
    parser.add_argument("--split", choices=("dev", "holdout", "control", "all"), default="dev")
    parser.add_argument("--families", default="", help="comma-separated family names")
    parser.add_argument("--cases", default="", help="comma-separated case IDs or shell-style globs")
    parser.add_argument("--arms", default="A,F")
    parser.add_argument("--backends", default="lpip")
    parser.add_argument("--seeds", default=",".join(map(str, SEEDS)))
    parser.add_argument("--budgets-ms", default="1000")
    parser.add_argument("--caps-ms", default="20", help="comma-separated caps of 5, 20, or 50 ms")
    parser.add_argument("--starts", default="cold", help="cold, prior, damaged, or a comma-separated subset")
    parser.add_argument("--case-profiles", type=Path, help="JSON mapping case IDs to per-case option subsets")
    parser.add_argument("--driver", type=Path, default=PROJECT / "target/release/transfer-driver")
    parser.add_argument("--external", action="append", default=[], metavar="BACKEND=COMMAND")
    parser.add_argument("--unavailable", action="append", default=[], metavar="BACKEND:ARM=REASON",
                        help="declare a comparison unavailable before scheduling processes")
    parser.add_argument("--cpus", help="CPU IDs and ranges such as 0-7. Defaults to available CPUs in 0-7.")
    parser.add_argument("--order-seed", default=20261212, type=int)
    parser.add_argument("--build-info", type=Path, help="optional JSON with revisions, patches, and build options")
    parser.add_argument("--resume", action="store_true", help="reuse verified trial records in an identical run")
    return parser, parser.parse_args()


def selection(args):
    return {
        "arms": unique(tokens(args.arms), "arms", lambda item: item in tuple("ABCDEFG")),
        "backends": unique(tokens(args.backends), "backends", SAFE_NAME.fullmatch),
        "seeds": unique([int(seed) for seed in tokens(args.seeds)], "seeds", lambda seed: 0 <= seed < 2**64),
        "budgets_ms": unique([int(value) for value in tokens(args.budgets_ms)], "budgets", lambda ms: ms > 0),
        "caps_ms": unique([int(value) for value in tokens(args.caps_ms)], "caps", lambda ms: ms in (5, 20, 50)),
        "starts": unique(tokens(args.starts), "starts", lambda start: start in ("cold", "prior", "damaged")),
    }


def planned_trials(cohort, cases, options, profiles, unavailable, cpus, order_seed):
    rng = random.Random(order_seed)
    specs = []
    block = 0
    for case_id, case in sorted(cases.items()):
        local = profiles.get(case_id, {})
        require(isinstance(local, dict) and local.keys() <= PROFILES, f"invalid profile for {case_id}")
        for key, subset in local.items():
            require(isinstance(subset, list) and subset and all(value in options[key] for value in subset),
                    f"case profile {case_id}.{key} must select from CLI options")
        selected = {key: [value for value in values if key not in local or value in local[key]]
                    for key, values in options.items()}
        require(case["split"] == "dev" or selected["caps_ms"] == [20],
                f"case {case_id} needs the fixed 20 ms cap outside development")
        for seed, budget, cap, start in itertools.product(selected["seeds"], selected["budgets_ms"],
                                                           selected["caps_ms"], selected["starts"]):
            prior_key = {"prior": "prior_path", "damaged": "damaged_prior_path"}.get(start)
            require(prior_key is None or case.get(prior_key), f"case {case_id} lacks a {start} input")
            combinations = list(itertools.product(selected["backends"], selected["arms"]))
            rng.shuffle(combinations)
            for order, (backend, arm) in enumerate(combinations, 1):
                spec = {"cohort": cohort, "trial_id": f"{case_id}-{seed}-{budget}-{cap}-{start}-{backend}-{arm}",
                        "case_id": case_id, "backend": backend, "arm": arm, "seed": seed,
                        "budget_ms": budget, "cap_ms": cap, "start": start, "cpu": cpus[block % len(cpus)],
                        "block": block, "order": order, "prior_key": prior_key,
                        "address_space_bytes": (1 if case["family"] == "cvrp" else 2) * GIB}
                reason = unavailable.get(f"{backend}:{arm}")
                if reason is not None:
                    spec["unavailable_reason"] = reason
                specs.append(spec)
            block += 1
    return specs


def capture_command(command):
    try:
        return subprocess.check_output(command, text=True, stderr=subprocess.DEVNULL).strip()
    except (OSError, subprocess.CalledProcessError):
        return None


def host_metadata(cpus):
    system = Path("/proc/cpuinfo").read_text()
    name = next((line.partition(":")[2].strip() for line in system.splitlines()
                 if line.startswith("model name")), None)
    return {"uname": platform.uname()._asdict(), "cpu_model": name, "cpus": cpus,
            "concurrency": len(cpus), "load_start": os.getloadavg(), "python": sys.version,
            "rustc": capture_command(["rustc", "-vV"]), "utc_started": time.time(),
            "boot_id": Path("/proc/sys/kernel/random/boot_id").read_text().strip()}


def source_hashes():
    # Include the runner/checker, solver-facing code, patches, manifests, and lockfile.
    patterns = ("bench/transfer/campaign.py", "bench/transfer/evaluation.py", "bench/transfer/semantics.py",
                "bench/golden/common.py", "crates/*/src/**/*.rs",
                "crates/*/Cargo.toml", "patches/*", "Cargo.toml", "Cargo.lock")
    return {str(path.relative_to(PROJECT)): file_hash(path) for pattern in patterns
            for path in sorted(PROJECT.glob(pattern)) if path.is_file()}


def prepare(args, output):
    require(SAFE_NAME.fullmatch(args.cohort), "cohort name can contain letters, numbers, underscores, dots, and hyphens")
    manifest_path = args.manifest.resolve()
    cpus = parse_cpus(args.cpus)
    options = selection(args)
    source_cases = base_inputs(manifest_path, args.split, tokens(args.families), tokens(args.cases))
    profiles = decode(args.case_profiles.read_bytes()) if args.case_profiles else {}
    require(isinstance(profiles, dict) and set(profiles) <= set(source_cases), "profile includes unselected case IDs")
    unavailable = keyed_values(args.unavailable, "unavailable comparison")
    require(set(unavailable) <= {f"{backend}:{arm}" for backend in options["backends"] for arm in options["arms"]},
            "unavailable declarations must refer to selected backends and arms")
    trials = planned_trials(args.cohort, source_cases, options, profiles, unavailable, cpus, args.order_seed)
    external = keyed_values(args.external, "external backend")
    require(set(external) <= set(options["backends"]) and not (set(external) & {"highs", "lpip"}),
            "external backend names must be selected and distinct from highs and lpip")
    commands = {backend: command_prefix(external[backend]) if backend in external
                else [str(args.driver.resolve())]
                for backend in sorted({spec["backend"] for spec in trials if "unavailable_reason" not in spec})}
    for backend, prefix in commands.items():
        require(backend in external or backend == "lpip", f"specify --external for backend {backend}")
        require(Path(prefix[0]).is_file() and os.access(prefix[0], os.X_OK), f"worker missing: {prefix[0]}")
    build = decode(args.build_info.read_bytes()) if args.build_info else {}
    identity = {
        "workload_sha256": file_hash(manifest_path), "cohort": args.cohort, "split": args.split,
        "options": options, "case_profiles": profiles, "order_seed": args.order_seed, "cpus": cpus,
        "schedule": trials, "commands": commands, "external_backends": sorted(external),
        "command_file_sha256": {argument: file_hash(argument) for prefix in commands.values()
                                for argument in prefix if Path(argument).is_file()},
        "source_sha256": source_hashes(), "build_info": build, "pinned_revisions": PINNED,
        "clock": "Linux CLOCK_MONOTONIC, absolute nanoseconds", "return_reserve_ms": RETURN_RESERVE_MS,
        "thread_env": THREAD_LIMITS,
    }
    config_path = output / "manifest.json"
    if args.resume:
        require(config_path.is_file(), f"no existing run at {output}")
        config = decode(config_path.read_bytes())
        require(config["schema"] == SCHEMA, "unknown run manifest schema")
        changed = [key for key, value in identity.items() if config["identity"].get(key) != value]
        require(not changed, f"resume requires an identical campaign; changed: {', '.join(changed)}")
        require(config["cases"] == inputs(manifest_path.parent, source_cases, output, True),
                "case snapshot differs from original run")
        check_hashes(output, config["files_sha256"])
        return config
    require(not config_path.exists(), f"run already exists at {output}; use --resume")
    require(not any(path.name != ".run.lock" for path in output.iterdir()), f"output is not empty: {output}")
    (output / "trials").mkdir()
    cases = inputs(manifest_path.parent, source_cases, output, False)
    shutil.copyfile(PROJECT / "Cargo.lock", output / "Cargo.lock")
    config = {"schema": SCHEMA, "identity": identity, "host": host_metadata(cpus),
              "cases": cases, "files_sha256": {"Cargo.lock": file_hash(output / "Cargo.lock")}}
    write_json(config_path, config)
    return config


def check_hashes(directory, hashes):
    for relative, wanted in hashes.items():
        file = directory / relative
        require(file.is_file() and file_hash(file) == wanted, f"checksum mismatch: {file}")


class Deadline:
    """Kill the worker process group independently of the reader and original-space checker."""

    def __init__(self, process, cutoff):
        self.process = process
        self.cutoff = cutoff
        self.done = threading.Event()
        self.killed_ns = None
        self.thread = threading.Thread(target=self.wait, daemon=True)
        self.thread.start()

    def wait(self):
        remaining = max(0, (self.cutoff - time.monotonic_ns()) / 1e9)
        if not self.done.wait(remaining):
            self.kill()

    def kill(self):
        try:
            os.killpg(self.process.pid, signal.SIGKILL)
            self.killed_ns = time.monotonic_ns()
        except ProcessLookupError:
            pass

    def close(self):
        self.done.set()
        self.thread.join()


def launch(command, config, spec, case, output, stderr):
    env = dict(os.environ, **config["identity"]["thread_env"])
    for key in tuple(env):
        if key.startswith(("CVRP_", "TRANSFER_")) and key != "TRANSFER_RETURN_RESERVE_MS":
            del env[key]
    env["TRANSFER_RETURN_RESERVE_MS"] = str(RETURN_RESERVE_MS)
    if spec["backend"] in config["identity"]["external_backends"]:
        env.update(TRANSFER_COHORT=spec["cohort"], TRANSFER_CASE_ID=spec["case_id"])
        if case.get("semantic_path"):
            env["TRANSFER_SEMANTIC_PATH"] = str(output / case["semantic_path"])
    soft, hard = resource.getrlimit(resource.RLIMIT_AS)
    limit = spec["address_space_bytes"]
    require(hard == resource.RLIM_INFINITY or hard >= limit, "existing hard virtual-memory limit is below the cohort limit")
    resource.setrlimit(resource.RLIMIT_AS, (limit, hard))
    try:
        return subprocess.Popen(command, stdout=subprocess.PIPE, stderr=stderr, start_new_session=True, env=env)
    finally:
        resource.setrlimit(resource.RLIMIT_AS, (soft, hard))


def collect(process, deadline, model, spec, clock, cutoff, prior, trace):
    events, observations = [], []
    pending = b""
    try:
        with selectors.DefaultSelector() as selector:
            selector.register(process.stdout, selectors.EVENT_READ)
            while True:
                selector.select()
                chunk = os.read(process.stdout.fileno(), 65536)
                observed = time.monotonic_ns()
                if not chunk:
                    break
                trace.write(chunk)
                complete = (pending + chunk).split(b"\n")
                pending = complete.pop()
                for raw in complete:
                    entry, event = observe(model, spec, raw, len(observations) + 1, observed, clock, cutoff, prior)
                    observations.append(entry)
                    if event is not None:
                        events.append(event)
        _, status, usage = os.wait4(process.pid, 0)
        process.returncode = os.waitstatus_to_exitcode(status)
    except BaseException:
        deadline.kill()
        if process.returncode is None:
            _, status, _ = os.wait4(process.pid, 0)
            process.returncode = os.waitstatus_to_exitcode(status)
        raise
    finally:
        deadline.close()
        process.stdout.close()
    return observations, events, len(pending), usage.ru_maxrss


def run_trial(spec, output, config, model, case):
    parent = output / "trials"
    final = parent / spec["trial_id"]
    directory = Path(tempfile.mkdtemp(prefix=f".{spec['trial_id']}.", dir=parent))
    prior_file = output / case[spec["prior_key"]] if spec["prior_key"] else None
    command = [*config["identity"]["commands"][spec["backend"]], spec["backend"], spec["arm"], str(model.path)]
    outcomes = {"exit_code": None, "peak_worker_rss_kib": None, "hard_cutoff_ns": None,
                "launch_error": None, "pid": None}
    observations, events, tail_size = [], [], 0
    with (directory / "worker.jsonl").open("wb") as trace, (directory / "stderr.txt").open("wb") as stderr:
        load_start = os.getloadavg()
        clock = time.monotonic_ns()
        cutoff = clock + spec["budget_ms"] * 1_000_000
        prior = check_prior(model, prior_file, clock, cutoff)
        command.extend(map(str, (cutoff, spec["seed"], spec["cap_ms"])))
        if prior_file:
            command.append(str(prior_file))
        try:
            process = launch(command, config, spec, case, output, stderr)
        except OSError as error:
            outcomes["launch_error"] = str(error)
        else:
            deadline = Deadline(process, cutoff)
            observations, events, tail_size, peak = collect(process, deadline, model, spec, clock, cutoff, prior, trace)
            outcomes.update(exit_code=process.returncode, peak_worker_rss_kib=peak,
                            hard_cutoff_ns=deadline.killed_ns, pid=process.pid)
        end = time.monotonic_ns()
    record = {**spec, **outcomes, "clock_ns": clock, "cutoff_ns": cutoff, "end_ns": end,
              "load_start": load_start, "worker_command": command, "worker_tail_bytes": tail_size,
              "protocol_errors": sum(entry["event"] == "protocol_error" for entry in observations)}
    write_jsonl(directory / "parent.jsonl", ([prior] if prior is not None else []) + observations)
    record["files_sha256"] = {path.name: file_hash(path) for path in sorted(directory.iterdir())}
    record["summary"] = score(record, case, model, prior, observations, events)
    write_json(directory / "record.json", record)
    directory.rename(final)
    return record["summary"]["status"]


def complete(output, spec):
    directory = output / "trials" / spec["trial_id"]
    if not directory.exists():
        return False
    record = decode((directory / "record.json").read_bytes())
    require(all(record.get(key) == value for key, value in spec.items()), f"resumed trial differs: {directory}")
    check_hashes(directory, record["files_sha256"])
    return True


def run_cpu(cpu, specs, output, config):
    os.sched_setaffinity(0, {cpu})
    if sys.stdout.isatty():
        print(f"CPU {cpu}: {len(specs)} trials", flush=True)
    current_case = None
    for spec in specs:
        if current_case != spec["case_id"]:
            current_case = spec["case_id"]
            case = config["cases"][current_case]
            model = Model(output, case)
        status = run_trial(spec, output, config, model, case)
        if status in ("launch_error", "worker_error", "missing_final"):
            print(f"{spec['trial_id']}: {status}", file=sys.stderr, flush=True)
    return len(specs)


def write_unavailable(output, specs):
    import csv

    fields = ("cohort", "trial_id", "case_id", "backend", "arm", "seed", "budget_ms", "cap_ms", "start",
              "unavailable_reason")
    with (output / "unavailable.csv.tmp").open("w", newline="") as stream:
        writer = csv.DictWriter(stream, fieldnames=fields, extrasaction="ignore")
        writer.writeheader()
        writer.writerows(spec for spec in specs if "unavailable_reason" in spec)
    (output / "unavailable.csv.tmp").replace(output / "unavailable.csv")


def run_campaign(output, args):
    config = prepare(args, output)
    identity = config["identity"]
    schedule, cpus = identity["schedule"], identity["cpus"]
    scheduled = [spec for spec in schedule if "unavailable_reason" not in spec]
    todo = [spec for spec in scheduled if not complete(output, spec)]
    print(f"{args.cohort}: {len(todo)} to run, {len(scheduled) - len(todo)} complete, "
          f"{len(schedule) - len(scheduled)} unavailable on CPUs {cpus}", flush=True)
    write_unavailable(output, schedule)
    try:
        with ProcessPoolExecutor(max_workers=len(cpus)) as pool:
            batches = [[spec for spec in todo if spec["cpu"] == cpu] for cpu in cpus]
            futures = [pool.submit(run_cpu, batch[0]["cpu"], batch, output, config) for batch in batches if batch]
            for future in futures:
                future.result()
    finally:
        write_trials(output, scheduled)
    check_hashes(Path("/"), identity["command_file_sha256"])
    write_json(output / "finished.json", {"utc_finished": time.time(), "load_end": os.getloadavg(),
                                          "measured": len(scheduled), "unavailable": len(schedule) - len(scheduled)})


def main():
    parser, args = parse_arguments()
    output = args.output.resolve()
    try:
        output.mkdir(parents=True, exist_ok=True)
        with (output / ".run.lock").open("a") as lock:
            fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
            run_campaign(output, args)
    except (ValueError, KeyError, OSError) as error:
        parser.error(str(error))


if __name__ == "__main__":
    main()
