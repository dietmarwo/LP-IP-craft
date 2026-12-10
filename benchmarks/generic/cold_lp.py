#!/usr/bin/env python3
"""Compare cold continuous relaxations of the same pinned MPS inputs.

    python benchmarks/generic/cold_lp.py /tmp/miplib3 --logs /tmp/highs-logs
    python benchmarks/generic/cold_lp.py /tmp/miplib3 --mps /tmp/rts-48h.mps \
        --arms native native-sparse highs-raw --repeats 3

Use --arms native highs-matched highs-rust to compare the two HiGHS
implementations on the same row-wise matrix with presolve off. Build the Rust
runner with cargo build --release --locked -p lp-ip-craft-highs --example cold_lp.
Compare the initial sweep using highs-rust-sweep and highs-cpp-sweep.
Use highs-rust-full and highs-cpp-full to compare unlimited presolve.
The Rust presolve arms need highs-rust e4dad2f (the pinned revision) or later.

The order of the requested arms rotates across repeats and cases. Native results include
an independent original-model candidate audit. HiGHS's public iteration
counter includes all simplex phases, so its per-phase trace is kept separately.
"""
import argparse
import gzip
import hashlib
import json
import math
from pathlib import Path
import subprocess
import tempfile
import time

from run import MODELS, banner_to_stderr, mps_text
from mps_to_model import parse_mps

CPP_PIN = "ae2dc9ee986af5687dc9c0bf2759f3d5e8b558da"
CASES = ("10teams", "mitre", "rentacar", "cap6000", "dsbmip")
NATIVE_STATS = (
    "factor_peak_entries", "refactorizations", "phase_one_pivots", "phase_one_cost_carries",
    "degenerate_pivots", "weight_resets", "row_pricings", "column_pricings",
    "basis_updates", "forrest_tomlin_updates", "bound_flips", "basis_repairs",
    "cost_perturbations", "cost_shifts", "presolve_removed_rows",
    "presolve_removed_columns",
)
SPARSE = {"seeded_ftran_limit": 12, "seeded_update_solve_limit": 12}
ARMS = {
    "native": {},
    "native-sparse": SPARSE,
    "native-ftran": {"seeded_ftran_limit": 12},
    "native-update": {"seeded_update_solve_limit": 12},
    "native-raw": {"presolve": False},
    "native-devex": {"devex": True},
    "native-perturbed": {"cold_start_perturbation": True},
    "native-perturbed-sparse": SPARSE | {"cold_start_perturbation": True},
    "native-product": {"basis_update": "eta"},
    "highs": {},
    "highs-matched": {"presolve": "off"},
    "highs-rust": {},
    "highs-rust-sweep": {},
    "highs-rust-full": {},
    "highs-cpp-sweep": {"presolve": "on", "presolve_reduction_limit": 0},
    "highs-cpp-full": {"presolve": "on"},
    "highs-raw": {"presolve": "off"},
    "highs-raw-unperturbed": {
        "presolve": "off", "dual_simplex_cost_perturbation_multiplier": 0.0,
    },
    "highs-raw-devex": {"presolve": "off", "simplex_dual_edge_weight_strategy": 1},
    "highs-raw-unscaled": {"presolve": "off", "simplex_scale_strategy": 0},
}
RUST_ARMS = {"highs-rust", "highs-rust-sweep", "highs-rust-full"}
MATCHED_CPP_ARMS = {"highs-matched", "highs-cpp-sweep", "highs-cpp-full"}


def load_native(data):
    import lp_ip_craft as lp

    def bounds(values, infinity):
        return [infinity if value is None else value for value in values]

    return lp.Model(
        sense=data["sense"], objective=data["objective"],
        objective_offset=data["objective_offset"],
        lower=bounds(data["variable_lower"], -math.inf),
        upper=bounds(data["variable_upper"], math.inf),
        row_lower=bounds(data["row_lower"], -math.inf),
        row_upper=bounds(data["row_upper"], math.inf), **data["matrix"],
    ), len(data["row_lower"]), len(data["variable_lower"]), len(data["matrix"]["indices"])


def native(model, cap, overrides, tolerance=None):
    import lp_ip_craft as lp

    settings = lp.NativeOptions(time_limit_seconds=cap, component_threads=1, **overrides)
    began = time.perf_counter()
    options = lp.Options(threads=1, **(
        {} if tolerance is None else {"feasibility_tolerance": tolerance}
    ))
    result = lp.solve(model, backend="native", options=options, backend_options=settings)
    wall = time.perf_counter() - began
    audit = (lp.evaluate(model, result.candidate, feasibility_tolerance=options.feasibility_tolerance)
             if result.candidate is not None else None)
    opts = dict(result.backend.effective_options)
    return {
        "status": result.status, "objective": None if audit is None else audit.objective,
        "feasible": None if audit is None else audit.feasible_candidate,
        "bound": result.best_bound, "pivots": result.iterations, "wall": wall,
        "solve_seconds": result.backend.solve_seconds,
        "diagnostics": {key: int(opts[f"diagnostics.{key}"]) for key in NATIVE_STATS
                        if f"diagnostics.{key}" in opts},
    }


def highs_model(highspy, data, *, mixed=False):
    """Populate HiGHS from the same original-order CSR model as LP-IP-craft."""
    source = data["matrix"]
    lp_model = highspy.HighsLp()
    lp_model.num_col_ = len(data["objective"])
    lp_model.num_row_ = len(data["row_lower"])
    lp_model.sense_ = (highspy.ObjSense.kMinimize if data["sense"] == "minimize"
                       else highspy.ObjSense.kMaximize)
    lp_model.offset_ = data["objective_offset"]
    lp_model.col_cost_ = data["objective"]
    for prefix, destination in (("variable", "col"), ("row", "row")):
        for side, infinity in (("lower", -math.inf), ("upper", math.inf)):
            setattr(lp_model, f"{destination}_{side}_", [
                infinity if value is None else value for value in data[f"{prefix}_{side}"]
            ])
    lp_model.a_matrix_.format_ = highspy.MatrixFormat.kRowwise
    lp_model.a_matrix_.num_col_ = lp_model.num_col_
    lp_model.a_matrix_.num_row_ = lp_model.num_row_
    lp_model.a_matrix_.start_ = source["indptr"]
    lp_model.a_matrix_.index_ = source["indices"]
    lp_model.a_matrix_.value_ = source["values"]
    if mixed:
        lp_model.integrality_ = [
            highspy.HighsVarType.kContinuous if kind == "continuous" else highspy.HighsVarType.kInteger
            for kind in data["kinds"]
        ]
    return lp_model


def highs(path, cap, overrides, log, model, data=None, pivots=None, tolerance=1e-8):
    import highspy
    import lp_ip_craft as lp
    import numpy as np

    h = highspy.Highs()
    options = dict(
        threads=1, solver="simplex", simplex_strategy=1,
        time_limit=cap, output_flag=log is not None,
        primal_feasibility_tolerance=tolerance, dual_feasibility_tolerance=tolerance,
    )
    if pivots is not None:
        options["simplex_iteration_limit"] = pivots
    if log is not None:
        options.update(log_to_console=False, log_file=str(log), log_dev_level=2)
    for name, value in (options | overrides).items():
        if h.setOptionValue(name, value) != highspy.HighsStatus.kOk:
            raise ValueError(f"HiGHS rejected {name}={value!r}")
    if data is not None:
        lp_model = highs_model(highspy, data)
        status = h.passModel(lp_model)
        if status == highspy.HighsStatus.kError:
            raise ValueError(f"HiGHS could not admit {path}: {status}")
        if h.getNumNz() != sum(value != 0. for value in data["matrix"]["values"]):
            return {"status": "adapter_error", "message": "HiGHS removed nonzero matrix coefficients"}
    else:
        if h.readModel(str(path)) != highspy.HighsStatus.kOk:
            raise ValueError(f"HiGHS could not read {path}")
        columns = h.getNumCol()
        if h.getLp().integrality_:
            indices = np.arange(columns, dtype=np.int32)
            continuous = np.full(columns, highspy.HighsVarType.kContinuous, dtype=np.uint8)
            if h.changeColsIntegrality(columns, indices, continuous) != highspy.HighsStatus.kOk:
                raise ValueError(f"HiGHS could not relax {path}")
    began = time.perf_counter()
    solve_status = h.run()
    wall = time.perf_counter() - began
    info = h.getInfo()
    solution = h.getSolution()
    audit = lp.evaluate(model, solution.col_value, feasibility_tolerance=tolerance) if (
        solution.value_valid and h.getModelStatus() not in (
            highspy.HighsModelStatus.kInfeasible, highspy.HighsModelStatus.kUnboundedOrInfeasible,
        )
    ) else None
    record = {
        "status": h.modelStatusToString(h.getModelStatus()).lower().replace(" ", "_"),
        "version": h.version(), "solve_status": str(solve_status),
        "objective": None if audit is None else audit.objective,
        "feasible": None if audit is None else audit.feasible_candidate,
        "highs_objective": info.objective_function_value if solution.value_valid else None,
        "highs_max_primal_infeasibility": info.max_primal_infeasibility if solution.value_valid else None,
        "pivots": info.simplex_iteration_count, "wall": wall, "solve_seconds": h.getRunTime(),
        "basis_valid": bool(info.basis_validity),
    }
    if data is not None and overrides.get("presolve") == "on":
        # Separate presolve for the IR footprint. It is outside solve timing.
        probe = highspy.Highs()
        for key in ("threads", "solver", "presolve", "presolve_reduction_limit",
                    "primal_feasibility_tolerance", "dual_feasibility_tolerance",
                    "time_limit"):
            value = (options | overrides).get(key)
            if value is not None and probe.setOptionValue(key, value) != highspy.HighsStatus.kOk:
                raise ValueError(f"presolve probe rejected {key}={value!r}")
        probe.setOptionValue("output_flag", False)
        if probe.passModel(lp_model) == highspy.HighsStatus.kError:
            raise ValueError("presolve probe could not admit the LP")
        if probe.presolve() == highspy.HighsStatus.kError:
            raise ValueError("presolve probe failed")
        ir = probe.getPresolvedLp()
        matrix = ir.a_matrix_
        vectors = ir.num_col_ if matrix.format_ == highspy.MatrixFormat.kColwise else ir.num_row_
        record["presolve"] = {
            "presolve_status": str(probe.getModelPresolveStatus()),
            "presolved_rows": ir.num_row_, "presolved_columns": ir.num_col_,
            "presolved_nonzeros": int(matrix.start_[vectors]) if vectors else 0,
        }
    return record


def run_case(name, content, args, index):
    data, _ = parse_mps(content.decode("ascii"))
    model, rows, columns, nonzeros = load_native(data)
    serialized = (json.dumps(data, allow_nan=False).encode()
                  if RUST_ARMS.intersection(args.arms) else None)
    digest = hashlib.sha256(content).hexdigest()
    with tempfile.TemporaryDirectory() as temp:
        path = Path(temp) / f"{name}.mps"
        path.write_bytes(content)
        for repeat in range(1, args.repeats + 1):
            offset = (index + repeat - 1) % len(args.arms)
            order = args.arms[offset:] + args.arms[:offset]
            for arm in order:
                log = None
                if arm in RUST_ARMS:
                    try:
                        command = [str(args.highs_rust_runner.resolve()), str(args.cap)]
                        if args.highs_pivots is not None:
                            command.append(str(args.highs_pivots))
                        if arm == "highs-rust-sweep":
                            command.append("--initial-sweep")
                        elif arm == "highs-rust-full":
                            command.extend(("--presolve-reduction-limit", "-1"))
                        if args.feasibility_tolerance is not None:
                            command.extend(("--feasibility-tolerance", str(args.feasibility_tolerance)))
                        result = subprocess.run(command, input=serialized, capture_output=True,
                                                timeout=args.cap + 30)
                        row = (json.loads(result.stdout) if result.returncode == 0 else
                               {"status": "runner_error", "message": result.stderr.decode(errors="replace")})
                    except subprocess.TimeoutExpired:
                        row = {"status": "runner_error", "message": "Rust process watchdog expired"}
                elif arm.startswith("highs"):
                    if args.logs:
                        log = args.logs / f"{name}-{arm}-{repeat}.log"
                        log.unlink(missing_ok=True)
                    row = highs(path, args.cap, ARMS[arm],
                                log if arm not in MATCHED_CPP_ARMS else None, model,
                                data if arm in MATCHED_CPP_ARMS else None, args.highs_pivots,
                                args.feasibility_tolerance or 1e-8)
                else:
                    row = native(model, args.cap, ARMS[arm] | args.native_options,
                                 args.feasibility_tolerance)
                tolerance = args.feasibility_tolerance or (1e-8 if arm.startswith("highs") else 1e-7)
                row.update(model=name, arm=arm, repeat=repeat, rows=rows, columns=columns,
                           nonzeros=nonzeros, mps_sha256=digest, cap=args.cap,
                           feasibility_tolerance=tolerance)
                print(json.dumps(row, allow_nan=False), flush=True)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("miplib", type=Path)
    parser.add_argument("--models", nargs="+", choices=[m[0] for m in MODELS])
    parser.add_argument("--mps", nargs="*", type=Path, default=[])
    parser.add_argument("--miplib2017", type=Path, help="directory of verified frozen MIPLIB 2017 inputs")
    parser.add_argument("--highs-rust-runner", type=Path,
                        default=Path(__file__).resolve().parents[2] / "target/release/examples/cold_lp")
    parser.add_argument("--arms", nargs="+", choices=ARMS,
                        default=["native", "highs", "highs-raw", "highs-raw-unperturbed"])
    parser.add_argument("--cap", type=float, default=120.0)
    parser.add_argument("--repeats", type=int, default=1)
    parser.add_argument("--highs-pivots", type=int,
                        help="matched simplex pivot limit for the HiGHS arms")
    parser.add_argument("--feasibility-tolerance", type=float,
                        help="absolute original-space tolerance shared by all arms")
    parser.add_argument("--logs", type=Path)
    parser.add_argument("--native-options", type=json.loads, default={},
                        help="additional native options, applied to all native arms")
    args = parser.parse_args()
    if not math.isfinite(args.cap) or args.cap <= 0 or args.repeats < 1:
        parser.error("cap must be finite and positive, and repeats must be at least one")
    if args.highs_pivots is not None and not 0 <= args.highs_pivots <= 2**31 - 1:
        parser.error("--highs-pivots must be within the 32-bit HiGHS simplex limit")
    if args.feasibility_tolerance is not None and not (
        math.isfinite(args.feasibility_tolerance) and args.feasibility_tolerance > 0
    ):
        parser.error("--feasibility-tolerance must be finite and positive")
    if not isinstance(args.native_options, dict):
        parser.error("--native-options must be a JSON object")
    if args.logs is not None:
        args.logs.mkdir(parents=True, exist_ok=True)
    if RUST_ARMS.intersection(args.arms) and not args.highs_rust_runner.is_file():
        parser.error(f"build the Rust runner first: {args.highs_rust_runner}")
    if any(arm.startswith("highs") and arm not in RUST_ARMS for arm in args.arms):
        banner_to_stderr()
    if MATCHED_CPP_ARMS.intersection(args.arms):
        import highspy

        reference = highspy.Highs()
        commit = reference.githash()
        if reference.version() != "1.16.1" or len(commit) < 7 or not CPP_PIN.startswith(commit):
            parser.error(f"the matched comparison requires HiGHS 1.16.1 at {CPP_PIN}")
    names = args.models if args.models is not None else (CASES if not args.mps and not args.miplib2017 else ())
    digests = {name: digest for name, digest, _ in MODELS}
    index = 0
    for name in names:
        run_case(name, mps_text(args.miplib, name, digests[name]), args, index)
        index += 1
    if args.miplib2017:
        from miplib2017 import CASES as FROZEN_2017

        for name, case in FROZEN_2017.items():
            raw = (args.miplib2017 / f"{name}.mps.gz").read_bytes()
            if hashlib.sha256(raw).hexdigest() != case["sha256"]:
                raise ValueError(f"frozen MIPLIB 2017 input digest differs: {name}")
            run_case(name, gzip.decompress(raw), args, index)
            index += 1
    for path in args.mps:
        name = path.name.removesuffix(".gz").removesuffix(".mps")
        raw = path.read_bytes()
        run_case(name, gzip.decompress(raw) if path.suffix == ".gz" else raw, args, index)
        index += 1


if __name__ == "__main__":
    main()
