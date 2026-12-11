# Stage 0 differential replay

The replay tests three frozen decisions against a native capture build and a subprocess probe linked to the pinned HiGHS 1.16.0 library.

| Case | Input | Expected outcome |
| --- | --- | --- |
| `accepted-start` | Archived model A, objective offset 16, archived feasible start | Both accept. Original objective 25 and zero feasibility residuals. Native publishes an exact incumbent cutoff of 25. HiGHS publishes its numerical improvement threshold. |
| `rejected-start` | Same model with the first start coordinate set to 2 | Both reject. Original objective 31, maximum primal residual 9 and no incumbent cutoff. |
| `historical-prune` | Archived model A and node 3 from `A-gtoc12-feasible#8` | Native reproduces the archived region and bound bits in live search. Both prune on the same frozen bound and certified cutoff. Both independently reoptimize the matched nine-row LP and obtain 1. HiGHS obtains the same value using the original rows. |

The first two cases exercise native start admission and HiGHS candidate admission through `HighsMipSolverData::trySolution`. The third feeds the archived scalar proof operands to the native after-optimum comparison and HiGHS queue. The cutoff's exact scope comes from the supplied historical certified incumbent. The ordinary HiGHS incumbent path produces the numerical cutoff in the first case.

The historical archive gives the generated-row count and the dual proof. The native replay captures the full active model with its generated row. The harness matches the checked-in nine-row reference reconstruction to the live native active model and its node box. Both solvers optimize this relaxation independently. HiGHS also solves the eight original rows to assess whether the historical prune needs the generated row in this box. Its dual multipliers yield an exact boxed lower bound sufficient for the prune on both relaxations. The historical audit reuses the committed exact SCIP/VIPR results and reapplies their structural and bound checks.

## Run

Build this checkout's native package with the `decision-capture` feature and its standalone replay example. Install the wheel in the Python environment that runs Stage 0. The HiGHS source checkout must match `f3f113d230429a8c0014b12ab0dd1a3847e58c55`.

From the repository root:

```sh
maturin build --release --locked --features decision-capture -o /tmp/stage0-wheels
python -m pip install --force-reinstall --no-deps /tmp/stage0-wheels/lp_ip_craft-*.whl
cargo build --release --locked -p lp-ip-craft-native --features decision-capture --example stage0_cutoff
bash benchmarks/highs-port/reference/build.sh /path/to/HiGHS /tmp/stage0-highs
```

Replay, check the exact archive, apply an executed objective-offset mutation in the HiGHS probe, and save the traces and verdict with one command:

```sh
python benchmarks/highs-port/stage0.py \
  --native-cutoff target/release/examples/stage0_cutoff \
  --highs-probe /tmp/stage0-highs/decision_probe \
  --wall-seconds 60 --out /tmp/stage0-result
```

The command shares one wall deadline across the three subprocess runs. It expects the deliberate scope/cutoff differences in `stage0-expected.json`. A new discrepancy or a missing expected discrepancy fails the replay. The offset control changes the transported offset from 16 to 17, so the original checked objective changes from 25 to 26. The first differing event must be `accepted-start`. The harness also flips the recorded historical prune outcome and confirms detection at `historical-prune`. The recorded-event test is a comparator control.

For comparison without the approved differences, run the following command. Its exit status is 1 when the replay finds any differences and 2 for invalid inputs or producer failures.

```sh
python benchmarks/highs-port/replay.py compare /tmp/stage0-result/native.jsonl \
  /tmp/stage0-result/highs.jsonl --stage0-fixture --history
python -m unittest discover -s benchmarks/highs-port -v
```

## Trace format

[Decision schema](decision.schema.json) describes the portable JSONL fields. Floating-point fields are big-endian IEEE-754 binary64 in lowercase hex. Comparisons align on frozen case and sequence, check input identity and decisions, then compare quantities in original objective units. Numerical tolerance defaults to zero. Signed zeros compare equal for objective, bound and cutoff values. Offset, point and box inputs retain bit identity.

The fixture verifier independently binds the complete ordered event inventory and its model, start, point and node box to the archive. The hash inputs are compact JSON. Model keys are sorted, the start field is removed, and the original objective offset is explicit. Native reads the model back from its search snapshot. HiGHS echoes its decoded original data after a sparse orientation round-trip and the adapter verifies the echo. Each trace carries arm-specific details such as tolerances, the working rows and solver provenance where recorded. Equivalent alternate LP bases are allowed. An unknown ancestry or generated-row scope stays arm-specific.

Run artifacts include the two normalized traces, the mutated reference trace, the raw native snapshots and `result.json`. The report records the approved differences, first unexpected difference, historical adjudication and both mutation outcomes. It fingerprints the imported native extension, both probe binaries, the live historical trace and its active model, and the frozen nine-row fixture. A failed repeat records a new failure verdict. This fixture command covers the Stage 0 decision replay. Broader witness benchmarks and the pinned build/work-limit controls use separate commands.

## Stage 2 incumbent-conditioned root

Use the MIPLIB archive files named in `benchmarks/generic/miplib2017-manifest.json`.
`stage2.py prepare` hashes each compressed original, converts it, and checks
both named HiGHS starts in original coordinates. The tolerances are 0.1
objective units on `neos-914441` and 1e-5 on the other witnesses.

```sh
python benchmarks/highs-port/stage2.py prepare \
  --corpus /path/to/miplib --starts /path/to/reference-starts --out /tmp/stage2-inputs
python benchmarks/highs-port/stage2.py native \
  --inputs /tmp/stage2-inputs --model neos-914441 --arm enabled --out /tmp/live.json
```

The paired native arms use the same input and start hashes. The live root
arms disable decomposition and use one solver thread. The default budgets
are 45 seconds, 20,000 nodes, and 300,000 pivots. Benchmark reports record
both the options submitted and the backend's effective options, including
conditions that prevent a root resolve or consume the budget. Use
`--cold` to omit the start and `--full` for the capped work controls.
Use `taskset -c CPU` for pinned repeats on Linux. A public build without
the foundation-only `root_only` option uses a one-node limit.

Build the frozen deduction executable separately from the Python wheel.

```sh
cargo build --release --locked --manifest-path benchmarks/Cargo.toml \
  --bin stage2-deduction-replay
```

`stage2_frozen.py` imports the original row and column maps from the traced
HiGHS snapshot, verifies the active matrix and objective, and feeds those
prices, bounds and sides through the native deduction path. The replay
compares the ordered retained changes and runs a neutral-price mutation
at the same cutoff. It reoptimizes both boxes using HiGHS 1.16.0
(`f3f113d`) with presolve off. `stage2_scope.py` checks the loaded bounds
and ordered deductions exactly over the original binary64 model and
verifies any claimed original-coordinate lower bound. Its secondary
witness check can replay the first local conflict prefix and remove its
last restriction as a mutation.

For live auditing, build a wheel with `--features decision-capture` and
set `LPIP_ROOT_INCUMBENT_FILE` to a fresh JSONL path. Pass that trace,
the original model JSON, and the solve report to `stage2_live.py`.
It verifies all first-round bound changes and independently solves the
exact first post-restart box on the original rows. If the root LP is
infeasible, it checks the separation ray using exact binary64 arithmetic.
The final lower bound includes the scope of points excluded by the
cutoff. For the original single-carrier witness, the audit verifies the
objective's integer representative before lifting the bound.

`stage2_summary.py` reports closure percentages from a common
original LP objective and the published MIP optimum. Its separate
reference gain fraction requires a strictly positive gain beyond the
model tolerance. Unavailable or time-capped results remain visible.

## Rust simplex comparisons

The opt-in adapter `lp-ip-craft-highs` uses a single solver thread.
`HighsRustSolver` uses presolve off. With the pinned highs-rust (Phase 9a),
`HighsRustSolver::with_presolve_limit(-1)` selects unlimited presolve for
cold calls through `LpIpSolver`. Limit `0` runs the initial sweep. Calls
with a submitted warm start keep the existing presolve-off behavior.

```sh
cargo build --locked --release -p lp-ip-craft-highs --example cold_lp
python -m pip install highspy==1.16.1
python benchmarks/generic/cold_lp.py /path/to/miplib3 \
    --miplib2017 /path/to/frozen-miplib2017 \
    --arms native highs-matched highs-rust
```

The matched arms both take the CSR matrix read by LP-IP-craft. The report
contains the original-model audit, the simplex pivot count and the solve
time. Use `--highs-pivots` to investigate a mismatch under the same work limit.
Add `highs-rust-sweep`, `highs-rust-full`, and `highs-cpp-full` to compare
presolve. To test a local highs-rust checkout instead of the pin, use a
disposable LP-IP-craft checkout for the local dependency override, which
updates its lockfile for the local build.

```sh
cargo --config 'patch."https://github.com/dietmarwo/highs-rust".highs-rust.path="/absolute/path/highs-rust/crates/highs-rust"' \
  build --release -p lp-ip-craft-highs --example cold_lp
```

For the node comparison, build a development wheel from the development-only
manifest `crates/python-ab` and unpack it to a separate directory. That
manifest builds the same source as `crates/python` with the A/B hook on the
HiGHS Rust port; the published package has no such feature. The smoke test
calls the native search driver using each simplex implementation.

```sh
maturin build --release --locked -m crates/python-ab/Cargo.toml --features simplex-ab -o /tmp/simplex-ab
unzip /tmp/simplex-ab/lp_ip_craft-*.whl -d /tmp/simplex-ab/binding
PYTHONPATH=/tmp/simplex-ab/binding python benchmarks/highs-port/simplex_ab_smoke.py
```

Use `simplex_ab.py` with the qualification manifest and its digest-matched
model JSON to run a panel. It records work and time by LP engine, including
basis reuse and warnings about match quality in the resulting statuses.
Use `summarize_simplex_ab.py` on the generated run directory.

`route_baseline.py` takes the original qualification manifests and pinned
inputs to price the C++ wrapper, remeasure the C++ reference, and compare
native MIP proof results with and without C++ presolve and postsolve. It
requires `highspy==1.16.1` and uses SciPy for reduced CSC-to-CSR conversion.

### Replay the same warm LP requests

Build the Python extension from `crates/python-ab` with both `simplex-ab` and
`decision-capture`.
Set `LPIP_SIMPLEX_AB_NODE_FILE` to a new JSONL file and capture one serial
A/B run with the native engine. The file records the admitted LP matrix,
objective, bounds, and starting basis for each warm tree solve. Capture runs
add I/O and should be excluded from panel timings.

Build the replayer with the same HiGHS Rust source as the candidate.

```sh
cargo build --release --locked -p lp-ip-craft-highs \
    --features simplex-node-replay --example simplex_node_replay
target/release/examples/simplex_node_replay node-requests.jsonl 5
```

The two replay arms use the same matrix, ordered bound boxes and basic
membership. Each solver maintains its own numerical factors. The native
arm also imports its captured pricing weights. The replay reports LP solve
time and pivots, and performs a separate feasibility and dual-bound or
Farkas check. The original six-model panel is needed to evaluate differences
in branching, presolve and proof progress.
