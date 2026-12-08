# Serial HiGHS domain and primal replay

This experimental entry point uses the `decision-capture` feature. It compares
native Rust domain transitions with captured responses from HiGHS 1.16.0 at
`f3f113d230429a8c0014b12ab0dd1a3847e58c55`. The Stage 6 Rust solve remains
the ordinary controller used by the cold and warm controls.

| HiGHS anchor | Rust destination | Status and fixture |
| --- | --- | --- |
| `HighsPrimalHeuristics::RENS` first interval batch | `decision_capture::serial_primal::box_prefix` | Translated. Uses the frozen LP point and column order, branches the lower side first, applies propagation, and retains the compatible sibling after a conflict. Compared on the first root and depth-four batches. |
| `HighsDomain::propagate`, `ConflictPoolPropagation::propagateConflict` | `propagate::Domain`, `mixed::Domain`, `proof_conflicts::Pool` inside the replay | Native analogue. The learned arm probes pairs of integer endpoints against the active model. The supplied-clause arm remains a diagnostic control. |
| `HighsPrimalHeuristics::RENS` fractional fallback and halved retries | `stage6_primal::dive` | Native analogue. The reference fallback, retry stack, and recursive state transfer remain to be translated. |
| `HighsPrimalHeuristics::solveSubMip` | `submip::solve_primal_portfolio` | Native analogue. The replay checks the two private bilateral conflicts and the archived candidate return sequence. Launch and continuation are observed in HiGHS. |
| `HighsLpRelaxation::flushDomain`, `recoverBasis` and `HighsSearch::evaluateNode`, `branch`, `backtrack` | `lp::Lp`, `frontier`, local replay | Native analogues. The trace retains basis statuses and the relaxed primal and dual state. The successive-LP replay compares a cold basis, the parent basis and the target basis on the same restricted box. It can also import ordered parent pricing weights when present. |
| `HighsMipSolverData::addIncumbent` | native incumbent admission and proof policy | Native analogue. The replay checks feasibility and objective in original coordinates. Cold and warm baseline controls report candidate and certified cutoff separately. |
| `HighsMipSolver::run` and root, presolve, and restart callbacks | Native solve, `root`, `mip_presolve`, `postsolve`, `restart_progress` | Native analogues for later comparison. The live serial reference driver remains unmapped as a Rust execution order. |

Translated behavior uses the included [HiGHS MIT notice](../../crates/native/LICENSE-HiGHS).
Capture files preserve binary64 values. A reduced-coordinate row can be an original
model row in its launch scope or a parent LP cut. Presolve maps and postsolve
vectors are separate because a retained original column can receive a different
value during reconstruction.

## Replay

From the reconstructed Stage 6 checkout with the stage patch applied, build the
fixture executable and pass the extracted capture directory, original MPS, and
stock reference binary.

```sh
cargo build --locked -p lp-ip-craft-native --features decision-capture --example serial_primal_replay
taskset -c 0 python benchmarks/highs-port/serial_primal.py \
  --capture /path/to/evidence/capture \
  --original /path/to/lectsched-2.mps.gz \
  --native target/debug/examples/serial_primal_replay \
  --highs /path/to/pinned/stock/highs \
  --out /tmp/lpip-serial-primal
```

Use a CPU allowed by the host. The learned arm should pass
`captured_batch_gate` and the fixture should pass bilateral, rollback,
cancelled-probe and original-coordinate controls. Add `--require-match` to require matching
domains. Replay uses fixed captured sides and integer row work caps.
Individual stock HiGHS child controls use a 200-node ceiling and wall backstop.

For a fresh reference capture, start with clean HiGHS at the pin and apply
`highs-serial-primal-trace.patch` from the handoff. Build the trace executable
as a distinct Release build with `-DZLIB=ON`. The ordinary timing build uses
the pinned source before the trace patch. The capture option file is in the
handoff. Run with a linearized MPS input and a fresh output directory.

```sh
export HIGHS_SERIAL_PRIMAL_REPLAY="$capture_dir/domain.txt"
export HIGHS_STAGE6_TRACE=1 HIGHS_STAGE6_TRACE_BATCH=1 HIGHS_STAGE6_TRACE_NESTED=1
export HIGHS_STAGE6_SNAPSHOT="$capture_dir/lectsched-2"
export HIGHS_STAGE6_CAPTURE_DEPTH4="$capture_dir/lectsched-2-depth4"
taskset -c 0 "$traced_highs" "$lectsched_mps" --options_file "$capture_dir/historical.options" \
  > "$capture_dir/highs.log" 2> "$capture_dir/highs.trace"
```

To compare successive LPs, add `HIGHS_SERIAL_RENS_EVALUATIONS=1` with the
follow-up reference trace patch. Use a fresh replay file for this mode.

```sh
python benchmarks/highs-port/serial_primal_lp.py \
  --capture /path/to/child-entry-weights.txt \
  --native target/release/serial-proof-replay \
  --out /tmp/lpip-successive-lps.json
```

HiGHS pricing weights are expressed in its scaled coordinates. Their import is
a sensitivity test. Production LP scaling and pricing remain native.

For the initial pivot, `HIGHS_SERIAL_LP_PIVOTS=1` records the reference's
initialized basis order, edge weights and first eight pivots at the root's
second LP. The replay input accepts those fields as `basic_order` and
`edge_weights` next to the parent basis. Set `LPIP_SERIAL_LP_PIVOTS=1` and
`LPIP_DECISION_FILE=/path/to/native-pivots.jsonl` to collect the native pivots.
