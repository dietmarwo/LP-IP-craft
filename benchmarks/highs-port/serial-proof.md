# Serial root and proof replay

The `serial-proof` benchmark exercises the checked-start setup, the first
improving LP, a fixed-row retry, and the frozen tree continuations through the
Rust `decision-capture` feature. The HiGHS pin is
`f3f113d230429a8c0014b12ab0dd1a3847e58c55`. All certificate calculations
use original units and the domain that was active at the checked decision.

| Pinned reference anchor | Rust implementation | Status |
| --- | --- | --- |
| `HighsMipSolverData::runSetup` and `HighsDomain::ObjectivePropagation::propagate` | `serial_proof::setup` and `RootDeductions` | Translated for a certified, unit-cost monotone objective carrier. Compared on the `neos-914441` cutoff and pre-LP deductions. |
| `HighsMipSolverData::evaluateRootLp` | `serial_proof::root_proof`, `Lp::solve`, independent Farkas margin | Replay-verified for the checked-start improving region on `neos-914441`. A rejected ray keeps this region open. |
| `performRestart`, `basisTransfer` | `serial_proof::root_lp`, fixed-row folding and diagnostic basis import | Native analogues. The retry rechecks its ray on original rows. The captured HiGHS reduced model and map are reoptimized separately. |
| `HighsSearch::branch`, `backtrack` and LP domain flush | `serial_proof::tree`, `Lp::set_bounds`, `Lp::restore` | Replay-verified on nine original-row `swath1` states and four backtracks. Common and native LP prices each go through the strict verifier. |
| `HighsLpRelaxation::computeDualProof` | `safe_dual_bound_with_bounds`, `safe_farkas_margin` | Native analogues. Their stricter acceptance and the independent dyadic audits are visible in the results. |

The matching script verifies the root input row and column maps and checks
the transferred reduced matrix, offset, sense and objective. It compares
the ordered effective domain changes and rejects a corrupted domain and
an open-column price perturbation. The `neos` certificate and returned
point are independently checked over exact binary64 values. The Rust
candidate's restart is a fixed-row retry in stable coordinates. The
reference's full restart also removes rows and columns. The opt-in
`checked_start_root_proof` drives the fixed-row retry from the ordinary
serial solve and debits inconclusive work from the remaining budget.

The `swath1` comparison requires a checked bound on all nine states from
both native basis variants. It sends the perturbed prices through the strict
checker and repair path and checks that neither accepts a bound.

See the crate's [HiGHS MIT notice](../../crates/native/LICENSE-HiGHS).

## Reproduce

Build the benchmark and link the standalone reference LP probe against clean
static libraries from the HiGHS pin. Paths below are absolute.

```sh
cargo build --release --locked --manifest-path benchmarks/Cargo.toml \
  --bin serial-proof-replay --features serial-proof --target-dir target
c++ -O2 -std=c++17 -I"$highs_source/highs" -I"$highs_source/extern" -I"$highs_build" \
  benchmarks/highs-port/reference/serial_proof_probe.cpp \
  -Wl,--start-group "$highs_build/lib/libhighs.a" "$highs_build/lib/libhighs_extras.a" \
  -Wl,--end-group -pthread -ldl -lz -o /tmp/serial_proof_probe
taskset -c 0 python benchmarks/highs-port/serial_proof.py \
  --native target/release/serial-proof-replay --probe /tmp/serial_proof_probe \
  --neos "$bundle/fixtures/neos-914441.mps" --start "$bundle/fixtures/neos-914441.start.json" \
  --root-traces "$bundle/fixtures/root" --swath "$bundle/fixtures/swath1.mps" \
  --swath-trace "$bundle/fixtures/swath1.frozen.tsv.gz" --out /tmp/lpip-root-proof
```

The default frozen comparison shares a 15,000-pivot ceiling across the
native tree and uses a 30-second wall backstop per subprocess. The
experimental root proof shares these budgets across setup, first LP and
retry. Use an available CPU in place of CPU 0.

The panel comparator reruns the 25 exact-input cases listed in
`panel-cases.json`. The manifest records model and start digests. The
ordinary native and pinned HiGHS arms have configurable, matched zero
gap and a 60-second solve cap. The experimental root-only arm is
independently eligible per model and never substitutes for the full
native arm.

```sh
PYTHONPATH=/absolute/path/to/native-binding \
python benchmarks/highs-port/serial_equal_start.py \
  --cases "$bundle/panel-cases.json" --models "$miplib_corpus" \
  --starts "$bundle/panel-starts" --profile "$bundle/historical-stage6-profile.json" \
  --highs "$highs_build/bin/highs" --out /tmp/lpip-equal-start --cpus 0 1 2 3 \
  --experimental-root target/release/serial-proof-replay
```
