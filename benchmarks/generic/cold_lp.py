#!/usr/bin/env python3
"""Compare cold continuous relaxations of the same pinned MPS inputs.

    python benchmarks/generic/cold_lp.py /tmp/miplib3 --logs /tmp/highs-logs
    python benchmarks/generic/cold_lp.py /tmp/miplib3 --mps /tmp/rts-48h.mps \
        --arms native native-sparse highs-raw --repeats 3

Each repeat alternates the order of the requested arms. Native results include
an independent original-model candidate audit. HiGHS's public iteration
counter includes all simplex phases, so its per-phase trace is kept separately.
"""
import argparse
import hashlib
import json
import math
from pathlib import Path
import tempfile
import time

from run import MODELS, banner_to_stderr, mps_text
from mps_to_model import parse_mps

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
    "highs-raw": {"presolve": "off"},
    "highs-raw-unperturbed": {
        "presolve": "off", "dual_simplex_cost_perturbation_multiplier": 0.0,
    },
    "highs-raw-devex": {"presolve": "off", "simplex_dual_edge_weight_strategy": 1},
    "highs-raw-unscaled": {"presolve": "off", "simplex_scale_strategy": 0},
}


def load_native(content):
    import lp_ip_craft as lp

    data, _ = parse_mps(content.decode("ascii"))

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


def native(model, cap, overrides):
    import lp_ip_craft as lp

    settings = lp.NativeOptions(time_limit_seconds=cap, component_threads=1, **overrides)
    began = time.perf_counter()
    result = lp.solve(model, backend="native", options=lp.Options(threads=1),
                      backend_options=settings)
    wall = time.perf_counter() - began
    audit = lp.evaluate(model, result.candidate) if result.candidate is not None else None
    opts = dict(result.backend.effective_options)
    return {
        "status": result.status, "objective": None if audit is None else audit.objective,
        "feasible": None if audit is None else audit.feasible_candidate,
        "bound": result.best_bound, "pivots": result.iterations, "wall": wall,
        "solve_seconds": result.backend.solve_seconds,
        "diagnostics": {key: int(opts[f"diagnostics.{key}"]) for key in NATIVE_STATS
                        if f"diagnostics.{key}" in opts},
    }


def highs(path, cap, overrides, log, model):
    import highspy
    import lp_ip_craft as lp
    import numpy as np

    h = highspy.Highs()
    options = dict(
        threads=1, solver="simplex", simplex_strategy=1,
        time_limit=cap, output_flag=log is not None,
        primal_feasibility_tolerance=1e-8, dual_feasibility_tolerance=1e-8,
    )
    if log is not None:
        options.update(log_to_console=False, log_file=str(log), log_dev_level=2)
    for name, value in (options | overrides).items():
        if h.setOptionValue(name, value) != highspy.HighsStatus.kOk:
            raise ValueError(f"HiGHS rejected {name}={value!r}")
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
    audit = lp.evaluate(model, solution.col_value) if solution.value_valid else None
    return {
        "status": h.modelStatusToString(h.getModelStatus()).lower().replace(" ", "_"),
        "solve_status": str(solve_status), "objective": None if audit is None else audit.objective,
        "feasible": None if audit is None else audit.feasible_candidate,
        "highs_objective": info.objective_function_value if solution.value_valid else None,
        "highs_max_primal_infeasibility": info.max_primal_infeasibility if solution.value_valid else None,
        "pivots": info.simplex_iteration_count, "wall": wall, "solve_seconds": h.getRunTime(),
        "basis_valid": bool(info.basis_validity),
    }


def run_case(name, content, args):
    model, rows, columns, nonzeros = load_native(content)
    digest = hashlib.sha256(content).hexdigest()
    with tempfile.TemporaryDirectory() as temp:
        path = Path(temp) / f"{name}.mps"
        path.write_bytes(content)
        for repeat in range(1, args.repeats + 1):
            order = args.arms if repeat % 2 else reversed(args.arms)
            for arm in order:
                log = None
                if arm.startswith("highs"):
                    if args.logs:
                        log = args.logs / f"{name}-{arm}-{repeat}.log"
                        log.unlink(missing_ok=True)
                    row = highs(path, args.cap, ARMS[arm], log, model)
                else:
                    row = native(model, args.cap, ARMS[arm] | args.native_options)
                row.update(model=name, arm=arm, repeat=repeat, rows=rows, columns=columns,
                           nonzeros=nonzeros, mps_sha256=digest, cap=args.cap)
                print(json.dumps(row, allow_nan=False), flush=True)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("miplib", type=Path)
    parser.add_argument("--models", nargs="+", choices=[m[0] for m in MODELS])
    parser.add_argument("--mps", nargs="*", type=Path, default=[])
    parser.add_argument("--arms", nargs="+", choices=ARMS,
                        default=["native", "highs", "highs-raw", "highs-raw-unperturbed"])
    parser.add_argument("--cap", type=float, default=120.0)
    parser.add_argument("--repeats", type=int, default=1)
    parser.add_argument("--logs", type=Path)
    parser.add_argument("--native-options", type=json.loads, default={},
                        help="additional native options, applied to all native arms")
    args = parser.parse_args()
    if not math.isfinite(args.cap) or args.cap <= 0 or args.repeats < 1:
        parser.error("cap must be finite and positive, and repeats must be at least one")
    if not isinstance(args.native_options, dict):
        parser.error("--native-options must be a JSON object")
    if args.logs is not None:
        args.logs.mkdir(parents=True, exist_ok=True)
    if any(arm.startswith("highs") for arm in args.arms):
        banner_to_stderr()
    names = args.models if args.models is not None else (CASES if not args.mps else ())
    digests = {name: digest for name, digest, _ in MODELS}
    for name in names:
        run_case(name, mps_text(args.miplib, name, digests[name]), args)
    for path in args.mps:
        run_case(path.stem, path.read_bytes(), args)


if __name__ == "__main__":
    main()
