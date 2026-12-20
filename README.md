<p align="center">
  <img src="https://raw.githubusercontent.com/dietmarwo/LP-IP-craft/main/docs/images/lp-ip-craft.png" alt="LP-IP-craft: linear and mixed-integer optimization in Rust">
</p>

# LP-IP-craft — native Rust LP/MIP solver

> **One of 18 related repositories.** The [repository overview](https://github.com/dietmarwo/fcmaes-rust/blob/main/docs/repositories.md) shows what each one does and how they connect.

Native Rust linear and mixed-integer linear optimization, with Python bindings
and a worker for durable shell or MCP jobs. Solve statuses are numerical
findings under tolerances; use the linked guide to check model limits.

Nine [application tutorials](tutorials/README.md) (LP1–LP9) model allocation,
battery dispatch, Sudoku, rostering, transportation, facility location,
cutting stock, stochastic planning and the SpOC4 matching tables, each with an
independent reference.

The [documentation site](https://dietmarwo.github.io/LP-IP-craft/) renders the
API, the nine tutorials, the AI context and the job interface from this
repository's Markdown.

**Choosing an optimization tool?** Start with the
[shared solver-selection and agent guide](https://github.com/dietmarwo/optimization-jobs/blob/main/ai-context.md) or the
[optimization ecosystem overview](https://dietmarwo.github.io/optimization-jobs/).
The guide compares this solver with Python/Rust black-box optimization
and the other structured solver, then explains library, shell and MCP use.

![Pure Rust solver](https://img.shields.io/badge/solver-100%25%20Rust-brightgreen)
[![unsafe forbidden](https://img.shields.io/badge/unsafe-forbidden-success.svg)
](https://github.com/rust-secure-code/safety-dance/)
![No C/C++ dependencies](https://img.shields.io/badge/C%2FC%2B%2B%20dependencies-none-brightgreen)
[![crates.io](https://img.shields.io/crates/v/lp-ip-craft.svg?cacheSeconds=300)](https://crates.io/crates/lp-ip-craft)
[![docs.rs](https://docs.rs/lp-ip-craft-native/badge.svg)](https://docs.rs/lp-ip-craft-native)
[![PyPI](https://img.shields.io/pypi/v/lp-ip-craft.svg?cacheSeconds=300)](https://pypi.org/project/lp-ip-craft/)
[![AI agent guide](https://img.shields.io/badge/guide-AI%20agents-blue)](ai-context.md)

> **AI agents:** read [ai-context.md](ai-context.md) first (modelling, options, results, the job API);
> [AGENTS.md](AGENTS.md) is the short orientation with build and test commands.

> **Shared agent job API:** this repository builds `lp-ip-job-worker`, a native
> solver worker for the job API of
> [optimization-jobs](https://github.com/dietmarwo/optimization-jobs), at the
> revision that `Cargo.toml` pins. The same build makes the runner `optimization-run`
> and `optimization-mcp`, an MCP server through which agents submit, follow
> and cancel solves. See the [API guide](docs/job-api.md), the
> [runnable tutorial](tutorials/job-api/README.md), the
> [validation report](docs/job-api/VALIDATION.md) and the
> [review](docs/job-api/REVIEW.md). Existing solver APIs remain available.
> The same node also runs the [SQP-craft](https://github.com/dietmarwo/SQP-craft) (smooth NLP) and [fcmaes-rust](https://github.com/dietmarwo/fcmaes-rust) (black-box, multi-objective) workers.
> [experiment-craft](https://github.com/dietmarwo/experiment-craft) runs reproducible campaigns of these jobs (parameter sweeps, dependent steps, budgets and reports); its baseline rebuilds and tests `lp-ip-job-worker` at a pinned revision. It is in early development.

> Native 0.28: explicit 1–8 numerical workers, reusable local Rayon resources, parallel dense-LU/pricing and packing-root phases, improved ordered batch/component/tree/residual orchestration, bounded mixed batches and a fail-closed scaling/oracle harness. See [30 iteration plans](docs/parallel-028/PLAN.md), [execution and numerical contract](docs/parallel-028/VALIDITY.md) and [reproduction](docs/parallel-028/REPRODUCE.md). Default numerical width stays 1; current MIP presolve/coefficient-tightening defaults stay on. See [measured gains and regressions](docs/parallel-028/RESULTS.md) and [the review's corrections](docs/parallel-028/REVIEW.md); raw evidence is included with the delivery archive.

> Default change after 0.27: MIP presolve (bound propagation, probing on binaries, redundant rows) and binary coefficient tightening now run by default. Both keep every feasible point. Dual fixing, cuts and root heuristics stay opt-in. Pass `mip_presolve=False, coefficient_tightening=False` for the previous behaviour. Evidence: [default change](docs/mip-iterations/ITERATIONS.md#default-change).

> Native 0.27: opt-in MIP presolve, exact GMI/MIR root cuts, checked root heuristics and branching experiments, informed by ripsolve. See the [reviewed plan](docs/ripsolve-027/PLAN.md), [API](docs/ripsolve-027/IMPLEMENTATION.md), [validity arguments](docs/ripsolve-027/VALIDITY.md), [results](docs/ripsolve-027/RESULTS.md), [reproduction](docs/ripsolve-027/REPRODUCE.md) and [review changes](docs/ripsolve-027/REVIEW.md). Generic search defaults remain unchanged.

> Native 0.26: compatible repair merging, successive rounds, rejected-transfer/root-price seeds, local residual clique cuts and separate repair/proof budgets. See [plan](docs/spoc4-026/PLAN.md), [API](docs/spoc4-026/IMPLEMENTATION.md), [results](docs/spoc4-026/RESULTS.md), [reproduction](docs/spoc4-026/REPRODUCE.md) and [review changes](docs/spoc4-026/REVIEW.md), which cover 0.25 too.

> Native 0.25: opt-in packing primal-dual root bounds, early weighted incumbents, parallel residual neighborhoods, cross-resource triangle/odd-cycle cuts, work-budgeted scalable branching and disjoint-frontier parallel B&B. See [the plan](docs/spoc4-025/PLAN.md), [implementation/API](docs/spoc4-025/IMPLEMENTATION.md), [results](docs/spoc4-025/RESULTS.md) and [reproduction](docs/spoc4-025/REPRODUCE.md). Existing default search modes remain unchanged.

> Native 0.24: bounded exact rational incumbent witnesses, reliability branching, serial Feasibility Jump, LP-directed lifted covers, and reversible mixed-row node propagation. See [the implementation plan](docs/mip-search-024/PLAN.md), [results](docs/mip-search-024/RESULTS.md), [reproduction instructions](docs/mip-search-024/REPRODUCE.md), and [review changes](docs/mip-search-024/REVIEW.md). Raw benchmark data ships in the delivery archive ([evidence manifest](docs/EVIDENCE.md)).

> Native 0.23: reuse FT output support and captured spike seeds to remove redundant scans; add opt-in bounded MIP search diagnostics and six additional public MIPs. See [the plan](docs/packing-ftran-mip-diagnostics/PLAN.md), [diagnostic contract](docs/packing-ftran-mip-diagnostics/DIAGNOSTICS.md) and [results](docs/packing-ftran-mip-diagnostics/RESULTS.md).

> Native 0.22: sparse-support propagation, broader guarded FT updates, selectable replay/Devex/column pricing, reversible singleton presolve, sound MIP root bounds, exact root cover cuts and ordered Rust/Python batch solving. See [the implementation plan](docs/highs-lessons-implementation/PLAN.md) and [results](docs/highs-lessons-implementation/RESULTS.md).

> Native 0.20: faster packing basis arithmetic and exact block pricing, incremental integer propagation, certified reduced-cost fixing, and broader public/seeded coverage. See [the staged plan](docs/packing-mip/PLAN.md) and [full results](docs/packing-mip/RESULTS.md), including remaining failures and regressions.

> Native 0.19: captured-basis replay, compact indexed elimination, retained blocked dense LU tails, bounded minimum-degree ordering and work-based rebuilds. See [the five plans](docs/irregular-lu/STEPS.md) and [results and validation](docs/irregular-lu/RESULTS.md). The production solver remains pure Rust with no HiGHS or BLAS dependency.

> Native 0.18: measured kernel profiling, Forrest–Tomlin basis updates with checked fallback, and indexed sparse pricing. See [the plan and implementation](docs/basis-updates/PLAN.md) and [benchmarks and validation](docs/basis-updates/RESULTS.md). Choose `basis_update="auto"` (default), `"eta"`, or `"forrest_tomlin"` in Python; Rust uses `BasisUpdate`. The production solver remains pure Rust without HiGHS.

> Native 0.17 performance update: ten measured iterations add integral row strengthening, short-row integer propagation, a direct box-LP path, reachability-based sparse triangular solves, sparse eta work and adaptive refactorization. See [the iteration plans](docs/performance-ten/ITERATIONS.md) and [the complete results](docs/performance-ten/RESULTS.md). The core and native solver remain dependency-free Rust.

Version **0.44.0** adds `lp_ip_craft.perishable_dp.improve` ([guide](docs/perishable.md#single-item-dynamic-programming-since-0440)): a Rust dynamic program that re-optimizes the regular and express orders of one item over the whole demand tree while the other items stay fixed, exact for that item when it completes, with every accepted change replayed independently. It works within stated size limits and keeps the checked start outside them.

Version 0.43.0, which ships with 0.44.0, added a native replay kernel to `lp_ip_craft.perishable` ([guide](docs/perishable.md#batch-evaluation-and-joint-quantities-since-0430)): `perishable.evaluate_batch` checks many policies on one tree in a single call, in input order, with an optional worker count, and is several times faster per policy than scalar replay. The new experimental module `lp_ip_craft.perishable_quantity` searches joint quantity changes across items in small subtrees, keeps supplier activations and express days by default and never returns a costlier plan. `evaluate`, `solve` and the LP functions are unchanged.

0.42.0 extended `lp_ip_craft.perishable` ([guide](docs/perishable.md)): `solve` accepts a checked `starting_plan` and never returns a worse plan, and an `on_incumbent` callback reports each checked improvement. The new opt-in module `lp_ip_craft.perishable_lp` builds LP relaxations of the scenario tree (full, aggregate, stage-projected and conditional subtree models) on the optional HiGHS backend (`highspy`) and reports independently certified lower bounds; the bound from the stage projection is valid but can be weak. `perishable.lp_start` rounds a relaxation into a checked starting policy, and returns the checked fallback when HiGHS or the LP is unavailable; `perishable.lp_fix_and_optimize` improves a policy with MIPs on terminal subtrees. Returned policies remain heuristics. The solver crates are unchanged.

0.41.0 added the opt-in Python module `lp_ip_craft.perishable` ([guide](docs/perishable.md)): contingent replenishment of perishable items on a binary demand scenario tree, with shelf lives, lead times, same-day express orders, pathwise capacities and supplier fees and rebates. `evaluate` replays a policy on every path and returns its exact cost; `solve` enumerates small trees and searches larger ones. It is pure Python, needs no solver package and returns a checked heuristic policy without a bound. The solver crates are unchanged.

0.40.0 added the opt-in Python helper `neighbourhood.repair_backbone` ([card](docs/agent-cards/neighbourhood.md#repair-a-feasible-site-arc-or-setup-backbone)): starting from a feasible plan, it closes costly open sites, arcs or setups one at a time, reassigns the continuous flows under the original rows and reopens neighbouring blocks up to a radius. Every returned point is checked against the original model; the result is a heuristic incumbent without a bound. The solver crates are unchanged.

0.39.0 added graph colouring and sparse cliques to the binary kernels ([guide](docs/kernels.md#graph-colouring)). `solve_assignment(..., mode="colouring")` colours pure conflict graphs with DSATUR, TabuCol and partition crossover, reports a checked clique lower bound and proves the chromatic number when the two meet; `mode="auto"` now also accepts pure colouring models above 2×10⁷ item-bin pairs, which were rejected before. `SelectionModel(..., clique_mode="sparse")` handles graphs up to two million vertices with a degeneracy-ordered exact search, or a restarting tabu search for quadratic edge weights. Kernel searches that end on their own now report the stop reason `completed`, which claims no proof; for Rust users this new enum variant is a breaking change. Other default solves are unchanged.

0.38.0 added the opt-in Python module `lp_ip_craft.neighbourhood` ([card](docs/agent-cards/neighbourhood.md)): relax-and-fix, fix-and-optimize over variable blocks, RINS and kernel search for mixed-integer linear models, on a retained HiGHS model or the native backend. Every returned point is checked against the original model and a checked start is kept. On 504 generated lot-sizing, network-design and facility-location runs it did not beat plain HiGHS (+0.114% at 60 s, interval spanning zero; no gain at 10 s or 300 s), so start with a full-model solve. Default solves are unchanged.

0.37.0 added opt-in local-search kernels for structured binary problems ([guide](docs/kernels.md)): `solve_selection` for knapsack, cover and conflict rows with quadratic profits and an exact maximum-clique mode, and `solve_assignment` for bin packing, colouring, p-median, facility location and grouping, both returning only independently checked points. LP sessions gain appended and retired rows with a carried basis and verified Farkas and primal rays, and `lp_ip_craft.decomposition` adds checked Benders, scenario, robust and bilevel helpers on native sessions or highspy. [Agent cards](docs/agent-cards/README.md) say when to use them in generated FrontierOR solvers. Default solves are unchanged.

0.36.0 added two opt-in interfaces ([guide](docs/sessions-and-policies.md)): persistent LP sessions that keep the simplex state across revision-checked edits of related LPs, and a checked exact-cover (set-partitioning) heuristic whose Rust operations Python can drive directly or through a bounded JSON policy language.

0.35.0 keeps the dual simplex from drifting on fully degenerate LPs (time-indexed schedules ended in `numerical_failure`) and names the failed check of every `numerical_failure` in `diagnostics.failure_site`. It adds the project scheduler `lp_ip_craft.rcpsp.solve`, which, with the benchmark's two-stage prepass, proves 852 of the 960 PSPLIB J30/J60 instances within 15 s ([docs/api.md](docs/api.md#project-scheduling-rcpsp-since-0350)), and a default presolve that closes complete binary multiple subset sum models at the root. Opt-in structural paths prove MILPBench `HEM_mik` and MIPLIB `vpm1` and `vpm2`, and [HiGHS-derived search options](docs/api.md#highs-derived-search-options-since-0350) are opt-in. The unpublished, development-only crate `lp-ip-craft-highs` connects [highs-rust](https://github.com/dietmarwo/highs-rust) 0.1.0, the exact Rust port of HiGHS. 0.34.0 adds opt-in native options for exactly-one scheduling models and proof search from the GTOC12 44-asteroid work: with the measured profile, 150 of 150 runs on 30 fresh generated clusters proved optimal within 15 s, against 145 for HiGHS 1.16.0, and 150 for Gurobi 14.0.0 in a separate matched campaign (see [the benchmark](docs/gtoc12-44/BENCHMARK.md) and [the API](docs/api.md#exactly-one-models-and-proof-search-since-0340)). A node LP whose rounded integral point fails the checks is now repaired or split instead of ending the solve with `numerical_failure`; otherwise default solves do the work of 0.33.0. 0.33.0 reads integer data to the feasibility tolerance in presolve: integer bounds, integer row limits and the integral-objective bound are rounded after allowing the accepted row violation, so decimal data such as `15x + 0.1y = 29.8` keeps the integer point the result check accepts (up to 0.32.0 such a model could be reported `infeasible`); nodes and pivots on the 69 benchmark fixtures are those of 0.32.0 (see [the API](docs/api.md#optional-root-cut-selection-and-integer-equalities-since-0310)). 0.32.0 infers missing MIP bounds along chains against the row order, so such models no longer end in `Unsupported`, indexes long probe trails in the MIP presolve, and adds the opt-in `objective_cutoff_bounds`, which admits MIPs with missing bounds under a certified incumbent (see [the API](docs/api.md#objective-implied-mip-bounds-since-0320) and [the review](docs/performance-thirty/REVIEW.md)); on models with finite bounds, nodes and pivots are those of 0.31.0. 0.31.0 added two opt-in root mechanisms, `adaptive_root` and `integer_equality_presolve` (see [the API](docs/api.md#optional-root-cut-selection-and-integer-equalities-since-0310) and [the comparison with Gurobi](docs/gurobi-gap/REVIEW.md)); with them off, nodes and pivots on the 69 benchmark fixtures are those of 0.30.0. 0.30.0 added optional MIP gap stops (`mip_relative_gap`, `mip_absolute_gap`; see [the API](docs/api.md#mip-gap-stopping-since-0300)). The solver extends the 0.16 architecture, which replaced both 0.15
linear kernels (dense tableau and the sparse revised-simplex pilot) with one **bounded-variable dual revised
simplex on a sparse LU factorization**, and replaces depth-first search with
best-bound search, diving and pseudocost branching. The optimization engine
is owned by this project: the core remains dependency-free; the native scheduler uses pinned pure-Rust Rayon and its dependencies, and no HiGHS, C/C++ solver, CMake, libclang, BLAS or external
numerical library is built or linked. The optional Python extension uses PyO3.

What changed, and why it is faster (details in [docs/simplex](docs/simplex/README.md)):

- **Bounds stay bounds.** Variable bounds are no longer explicit rows and
  branching no longer appends rows: a branch changes a bound in place, and the
  child reoptimizes from the factorized parent basis with the dual simplex.
- **Factorization.** Markowitz LU with threshold pivoting and a dense tail,
  adaptive Forrest–Tomlin / eta updates, and sparse triangular solves in both directions.
- **Dual simplex.** Dual steepest edge, bound-flipping ratio test with Harris
  tolerances, power-of-two scaling, auxiliary dual phase 1 and cost
  perturbation against degeneracy.
- **Search.** Best-bound node selection with diving, pseudocost branching,
  and an incumbent-certification LP that lets conservative pruning work on
  mixed models, where the delivered engine could almost never prune.

Every result is still checked independently: LP optima in original units,
warm infeasibility claims by a Farkas re-check, incumbents by the core
evaluator, bounds by the outward-rounded `safe_dual_bound`. Measured against
the delivered 0.15 build ([docs/simplex](docs/simplex/README.md#performance)):
the LP benchmark families run 2.6–30× faster than the better 0.15 kernel and
solve network-2048, which neither 0.15 kernel could; the small
selection MIPs match dense 0.15 and the warm-start regression of the 0.15
sparse pilot is gone (selection-20: 1,505 → 93 nodes, 51× faster). On
randomized models checked against SciPy, the new engine agrees on all 5,500
cases, where 0.15 failed on up to 2 of 550 per seed, and its MIP search needs
20–29× fewer nodes and 13–27× less time than dense 0.15.

MIPs still require finite bounds on **all** variables, including continuous
variables, of magnitude at most 2^53-1 after justified root inference; unresolved
infinities remain unsupported. Numerical kernels accept a maximum of 1–8 workers through `Options.threads`; small work stays scalar. Independent components, residual neighborhoods and binary frontiers keep their existing worker controls. Explicit numerical width > 1 serializes these outer mechanisms. Ordered batches also support outer × inner ≤ 8; the existing 16-worker serial-inner API remains compatible. The two real SpOC4 matching tables are now application benchmarks; their current quality/bound progress and remaining root bottleneck are documented in [the 0.26 results](docs/spoc4-026/RESULTS.md). GTOC application readiness remains unverified.

The [prompt-driven energy tutorial](https://github.com/dietmarwo/optimization-jobs/tree/main/tutorials/agentic/energy) uses this repository's existing job worker for an independently checked one-hour dispatch LP. The larger energy simulator retains its original microlp backend.

The [prompt-driven LP/MIP tutorial](https://github.com/dietmarwo/optimization-jobs/tree/main/tutorials/agentic/lp-ip) adds a checked agent workflow over the existing `lp-ip-job-worker`.

## Install from source

From 0.29.0, releases go to PyPI and crates.io:
`python -m pip install lp-ip-craft` installs a wheel (CPython 3.10 or newer on
Linux x86_64, Windows x64 and macOS x86_64/arm64) and needs no Rust; the Rust
crates are below. The job worker is source-only
([RELEASING.md](RELEASING.md) describes the releases). To build from source,
for example for changes after the latest release, you need:

- git and Rust 1.85 or newer (`rustup` from https://rustup.rs) for the
  numerical crates; Rust 1.88 or newer for the job worker and the runner.
- For the Python package: CPython 3.10 or newer and `pip`; `pip` installs the
  build backend `maturin` itself.
- No C/C++ compiler, CMake, BLAS or HiGHS: the solver is pure Rust. The
  native crate uses Rayon, serde, serde_json and sha2. The core crate has no
  dependencies.

```sh
git clone https://github.com/dietmarwo/LP-IP-craft
cd LP-IP-craft
cargo test -p lp-ip-craft -p lp-ip-craft-native --locked    # Rust crates
python -m venv .venv && . .venv/bin/activate                 # Windows: .venv\Scripts\activate
python -m pip install .                                      # Python package lp_ip_craft
```

Our own dependency: the job worker `lp-ip-job-worker` depends on the shared
job API of [optimization-jobs](https://github.com/dietmarwo/optimization-jobs)
through git at the revision pinned in `Cargo.toml`. Cargo fetches it on the
first build (network access to GitHub needed; `cargo fetch --locked`
prepares an offline build), so no second checkout is needed:

```sh
cargo build --release --locked -p optimization-runner -p lp-ip-job-worker
```

A Rust project depends on both crates: `lp-ip-craft` has the model, options
and checks, `lp-ip-craft-native` the solver.

```sh
cargo add lp-ip-craft lp-ip-craft-native
```

For changes after the latest release, use git dependencies instead:

```toml
[dependencies]
lp-ip-craft = { git = "https://github.com/dietmarwo/LP-IP-craft" }
lp-ip-craft-native = { git = "https://github.com/dietmarwo/LP-IP-craft" }
```

## Build and use

Rust 1.85 or later. Plain `cargo build` builds only the two Rust numerical
crates; Python is an optional workspace member. Rust-only checks need no
Python installation:

```sh
cargo test -p lp-ip-craft -p lp-ip-craft-native --locked
cargo run --release -p lp-ip-craft-native --example solve --locked
cargo run --release -p lp-ip-craft-native --example benchmark --locked -- 7
cargo run --release -p lp-ip-craft-native --example family_benchmark --locked -- packing 4096
```

Rust API:

```rust,ignore
use lp_ip_craft::{CancellationToken, LpIpSolver, Options};
use lp_ip_craft_native::{NativeOptions, NativeSolver};
let mut solver = NativeSolver::new(NativeOptions::default());
let result = solver.solve(&model, &Options::default(), None,
                          &CancellationToken::default())?;
```

Python 3.10 or later:

```sh
python -m venv .venv
. .venv/bin/activate  # Windows: .venv\Scripts\activate
python -m pip install ".[test]"
python examples/solve_native.py
python -m pytest -q
```

```python
from lp_ip_craft import Model, NativeOptions, solve
m = Model(objective=[3., 2.], sense="maximize",
          lower=[0., 0.], upper=[10., 10.],
          row_lower=[float("-inf"), float("-inf")], row_upper=[4., 5.],
          indptr=[0, 2, 4], indices=[0, 1, 0, 1], values=[1., 1., 2., 1.])
r = solve(m, backend="native", backend_options=NativeOptions())
assert r.status == "optimal"
assert abs(r.evaluation.objective - 9.) < 1e-7
```

### MPS models

The packages read no model files, but `scripts/mps_to_model.py` (Python
standard library only) converts a fixed or free MPS file, optionally
gzipped, into the `lp-ip.model/1` JSON artifact of the job API:

```sh
python3 scripts/mps_to_model.py model.mps -o model.json --names names.json
```

It prints the SHA-256 that a job's `inputs` entry needs, and `--names` keeps
the MPS row and column names in model order. The conventions (objective
constant `-RHS`, RANGES, negative `UP` bounds, infinity at 1e30) are in its
docstring and in [ai-context.md](ai-context.md#import-an-mps-model), which
also shows how to build a Python `Model` from the JSON. Quadratic sections and
`SC` bounds are rejected with the line number.

The default `backend="dummy"` remains for contract compatibility: it evaluates
a point and reports `stub`. Select `native` to optimize. `NativeOptions`
lists only controls the engine honours; 0.16 removed the kernel-selection
fields of 0.15 (`sparse`, `max_tableau_entries`, `fast_pivots`,
`dantzig_pricing`) and renamed the factorization controls to
`max_factor_entries` and `refactor_interval`. Unknown names are rejected.

## Numerical guarantees and limits

LP `optimal` requires independent primal feasibility, stationarity, dual-sign
and relative duality-gap checks in original units. MIP incumbents pass the
independent primal/integrality check. All solve statuses are numerical,
including infeasibility; this is not an exact search-tree certificate.

The outward-rounded `safe_dual_bound` is retained. Returned bounds use this
calculation when available; LP bounds can be absent with infinite variable
bounds. Pruning requires an original-model incumbent whose constraint
activities and objective are enclosed by outward-rounded arithmetic; the
certification LP makes such incumbents available on most mixed models, but
equality rows with continuous variables can still prevent it, and search then
continues without that pruning opportunity. Integer-lattice tightening has
explicit sufficient conditions. Neither mechanism certifies infeasibility or
the whole branch-and-bound tree. Standard IEEE binary64 with gradual
underflow is required; fast-math is unsupported.

Starts are complete primal points. For a MIP they are evaluated as incumbent
candidates; LP starts are explicitly rejected because public basis import is
not implemented. Time/cancellation limits are cooperative and retain an
incumbent when present. Node limits count relaxations; iteration limits apply
across all nodes, phase 1, certification LPs and retries. Parallel components
reserve shares of the global node/iteration limits; unused shares are not
redistributed. Serial component execution shares the remaining budget
instead. Bases with heavy LU fill (random sparse structure) remain
solve-bound; further hypersparse traversal and broader measured coverage of the existing Forrest–Tomlin updates remain priorities.

See [API](docs/api.md), [the dual simplex design, validation and
benchmarks](docs/simplex/README.md) and the still-incomplete [application
target card](docs/target-card.md). Earlier native iterations are under
[docs/native](docs/native) and the superseded 0.15 sparse pilot under
[docs/sparse](docs/sparse); adapter records are under [docs/history](docs/history).

## Layout

| Path | Purpose |
|---|---|
| `crates/core` | Immutable CSR model, contracts and independent checks |
| `crates/native` | Dual simplex (`lp.rs`), sparse LU (`lu.rs`), presolve, components, integer search |
| `crates/python`, `python/lp_ip_craft` | Optional PyO3/Python interface |
| `crates/highs` | `lp-ip-craft-highs`, not published: development-only adapters to [highs-rust](https://github.com/dietmarwo/highs-rust), the exact Rust port of HiGHS (Linux only) |
| `crates/python-ab` | Development only: the Python extension with the simplex A/B hook on highs-rust (`--features simplex-ab`), built from the source of `crates/python` |
| `tests`, `crates/*/tests` | Contract, numeric, exact-oracle and engine tests |
| `examples/validate_native.py` | Optional SciPy/exact oracle on small models; not a package dependency |
| `examples/validate_random.py` | Optional randomized LP/MIP differential check against SciPy |
| `scripts/benchmark_families.py` | Isolated-process family benchmark, optionally against a 0.15 baseline |
| `docs/simplex` | Current kernel and search design, validation and measurements |
| `docs/native`, `docs/sparse` | Earlier plans, results and raw measurements |
| `crates/lp-ip-job-worker` | Job worker; `discovery/` holds the payload and model JSON Schemas and examples of its `describe` |
| `scripts/mps_to_model.py` | MPS (fixed or free) to the `lp-ip.model/1` JSON model |
| [`ai-context.md`](ai-context.md) | Operational context for AI agents: modelling, options, results, parallel layouts, job API |
| [`AGENTS.md`](AGENTS.md) | Short orientation for agents and contributors: what to read, build and test commands |

Project code is MIT. See [dependencies](docs/dependencies.md) and `Cargo.lock`.

### Packing and MIP work (0.20)

The [staged plan](docs/packing-mip/PLAN.md) and
[complete results](docs/packing-mip/RESULTS.md) cover basis-solve arithmetic,
exact block pricing, incremental integer propagation and certified reduced-cost
fixing, with public and seeded coverage cases. Production remains owned Rust.
`NativeOptions.reduced_cost_fixing` defaults to true and can be disabled for
comparison. It fixes only integer bound values whose opposite domain is proved
unable to improve a certified incumbent by the conservative core dual-bound
calculation. `strong_branching` defaults to false: optional bounded root probes
can guide branching, and all probe nodes/pivots consume the global limits.
Public finite-bound restrictions and known numerical failures are documented
alongside the measured gains and regressions.

## Independent-job batches (0.22)

```python
from lp_ip_craft import NativeOptions, solve_batch
results = solve_batch(models, workers=4,
                      backend_options=NativeOptions(time_limit_seconds=30.0))
for result in results:
    if isinstance(result, Exception):
        print(result)  # one failed job does not discard the others
    else:
        print(result.status, result.evaluation)
```

`models` is an iterable of immutable `Model` objects. Results keep input order;
limits apply per job. `workers` is 1–16; each worker owns its numerical state,
and component threading is disabled inside the batch. The interpreter is
released. A shared `Cancellation` stops running and queued jobs at cooperative
checkpoints. There are no warm starts in this batch API. Rust callers use
`NativeSolver::solve_batch(&[&Model], &Options, workers, &CancellationToken)`.

New native controls are `singleton_presolve`, `root_propagation`, `root_cuts`,
`factor_replay`, `adaptive_pricing`, `devex`, and `avoid_dominant_components`.
Replay, approximate Devex weights and root cover cuts default to false. Root
inference can make an initially unbounded MIP box admissible when constraints
prove finite bounds; unresolved infinities and magnitudes beyond 2^53-1 still
return `Unsupported`. Presolve reconstructs singleton LP duals and checks them
against the original model. Root cuts are restricted to verified positive
integer binary covers, inserted before factorization; no dynamic local cuts.

## Eight-worker execution (0.28)

For independent small models use `solve_batch(models, workers=8)` with default `Options(threads=1)`. For a large single LP or packing root use `Options(threads=8)`; scalar reductions, sparse pivot selection, triangular dependencies and independent acceptance remain ordered. To use existing packing residual workers choose numerical width 1 and `NativeOptions(packing_workers=8, ...)`. Do not multiply eight outer workers by eight numerical workers. Mixed batches support 1×8, 2×4, 4×2 and 8×1, with per-job limits and input-order results.

The native implementation remains owned safe Rust; Rayon 1.12 supplies scheduling, not an external LP/MIP algorithm or BLAS. Local pools are owned, compatible live widths share weakly indexed resources, and no global Rayon pool is configured. Separate callers must manage their combined budgets. See the detailed execution contract and benchmark scopes before interpreting 1/8 ratios.
