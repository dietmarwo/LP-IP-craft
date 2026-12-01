# LP-IP-craft and Gurobi MIP comparison

This driver solves the same original-model coefficient arrays in LP-IP-craft
and Gurobi. Gurobi is optional. The release extension provides headline
timings. The same builds produce additional diagnostics in separate runs.

The recorded campaign, its figures and their review are in
[docs/gurobi-gap](../../docs/gurobi-gap/RESULTS.md); the raw records ship in
the archive named in [docs/EVIDENCE.md](../../docs/EVIDENCE.md).

## Reproduction

The harness compares two builds of the Python package: a baseline, called
`stock`, and the build under test, called `candidate`. The campaign's
baseline is `bcc4af35c66c2afe00066f50d736b2a06da48c72`, the last commit
before `adaptive_root` and `integer_equality_presolve` existed (version
0.30.0); only its default arm can run there. Build both packages into
separate locations and use one Python environment to run the harness. The
example assumes Linux and an available Rust toolchain.

```bash
git worktree add --detach ../lp-gap-stock bcc4af35c66c2afe00066f50d736b2a06da48c72
python -m pip install maturin scipy highspy pytest jsonschema
python -m pip install gurobipy==14.0.0
for tree in . ../lp-gap-stock; do
  (cd "$tree" && PYO3_BUILD_EXTENSION_MODULE=1 cargo build --release --locked -p lp-ip-craft-python)
done
mkdir -p ../gap-builds/{stock,candidate}/lp_ip_craft
cp ../lp-gap-stock/python/lp_ip_craft/* ../gap-builds/stock/lp_ip_craft/
cp python/lp_ip_craft/* ../gap-builds/candidate/lp_ip_craft/
cp ../lp-gap-stock/target/release/lib_native.so ../gap-builds/stock/lp_ip_craft/_native.abi3.so
cp target/release/lib_native.so ../gap-builds/candidate/lp_ip_craft/_native.abi3.so
git clone https://github.com/coin-or-tools/Data-Miplib3.git ../gap-public
git -C ../gap-public checkout --detach 36c786b3274f75d9a0062471589813b92d3da91b
python benchmarks/gurobi-gap/freeze.py --public ../gap-public --output ../gap-data
python benchmarks/gurobi-gap/verify_inputs.py ../gap-data/manifest.json ../gap-public
```

Set `--cpus` to any available CPU for a serial comparison. Omit it to use
the process's existing affinity. Each observation has a fresh model and
process. The reported solve time excludes model construction and imports.
For local timing use a release build with no profiling features. The
fixed GMI/MIR profile uses 16 rounds. The adaptive profile uses the ordinary
round ceiling and the bounded policy.

```bash
python benchmarks/gurobi-gap/run.py --manifest ../gap-data/manifest.json \
  --output ../gap-builds/final.jsonl --group development blind regression lp \
  --stock ../gap-builds/stock --candidate ../gap-builds/candidate \
  --arms stock:default candidate:adaptive+lattice stock:gmi+mir gurobi:default \
  --repeats 5 --seconds 10
python benchmarks/gurobi-gap/audit.py ../gap-data/manifest.json ../gap-builds/final.jsonl
python benchmarks/gurobi-gap/summarize.py ../gap-builds/final.jsonl \
  --output ../gap-builds/blind-summary.json
```

Use `--observe` for native search timing and Gurobi callback events.
`--presolve-report` adds a separate Gurobi presolve call before solve timing.
Native diagnostics may be absent when an instance is decomposed. Add
`+serial` to the native arm to observe the single-tree path. The diagnostics
include distinct root LP objectives and global or conservative bounds. The
clock history is sampled and its reported checkpoint is the last available
observation at or before the requested time. Callback candidates are
checked against the original arrays. The final raw result includes the
original-coordinate vector and both feasibility residuals.

```bash
python benchmarks/gurobi-gap/run.py --manifest ../gap-data/manifest.json \
  --output ../gap-builds/diagnostics.jsonl --group development \
  --stock ../gap-builds/stock --candidate ../gap-builds/candidate \
  --arms candidate:adaptive+lattice+serial stock:gmi+mir+serial gurobi:default \
  --repeats 1 --observe --presolve-report
python benchmarks/gurobi-gap/trace_summary.py ../gap-builds/diagnostics.jsonl
python benchmarks/gurobi-gap/equalities.py ../equality-data
python benchmarks/gurobi-gap/run.py --manifest ../equality-data/manifest.json \
  --output ../gap-builds/equalities.jsonl --group equality \
  --stock ../gap-builds/stock --candidate ../gap-builds/candidate \
  --arms stock:default candidate:lattice gurobi:default --repeats 3
```

Without Gurobi, leave `gurobi:default` out of `--arms` and score with
`--no-reference`: the summary then holds the native arms and their paired
ratio and omits the Gurobi ratios.

The existing comparison runner also accepts `--solvers gurobi`. Its
default reference set does not require Gurobi. The Gurobi adapter reports
license-size refusals directly. Native regression cases with unsupported
bounds stay in the results. The shifted time score applies twice the
time limit to every run without validated optimal termination by the cap.

## Test 2: open continuous domains

[`test2.py`](test2.py) solves the original MIPLIB 3 models `pp08a`,
`pp08aCUTS` and `set1ch` with their infinite continuous sides retained
(`one_sided_mip`). `--data` names a directory with `pp08a.gz`,
`pp08aCUTS.gz` and `set1ch.gz` from the pinned
[Data-Miplib3](https://github.com/coin-or-tools/Data-Miplib3/tree/36c786b3274f75d9a0062471589813b92d3da91b)
revision; the runner checks their SHA-256. The arms `highs` and `gurobi`
need `highspy` and `gurobipy`. `--end-to-end` charges every arm the reread
and conversion of the same uncompressed MPS. A row counts as `checked` only
with optimal status, an independently checked original-model candidate, and
objective and bound within 10⁻⁵ of the known optimum.

```bash
python benchmarks/gurobi-gap/test2.py --data "$MIPLIB3" --cases pp08a --arms interval-mir-20 highs gurobi --seconds 15 --repeats 10 --end-to-end
python benchmarks/gurobi-gap/test2.py --data "$MIPLIB3" --cases pp08aCUTS --arms interval-mir-12 highs gurobi --seconds 15 --repeats 10 --end-to-end
python benchmarks/gurobi-gap/test2.py --data "$MIPLIB3" --cases set1ch --arms interval-gmi2 highs gurobi --seconds 15 --repeats 10 --end-to-end
```

The three profiles are tuned per model: `lot_sizing_cut_rounds` 5 with 20
MIR cuts on `pp08a`, 7 with 12 MIR cuts on `pp08aCUTS`, 16 with two GMI
rounds on `set1ch`. They do not transfer: at 15 s the six-round MIR profile
misses the `set1ch` proof, and the `set1ch` profile needs 9–14 s on the pp
models.

| Model | Native profile | Native median | HiGHS 1.16.0 | Gurobi 14.0.0 | Native nodes |
|---|---|---:|---:|---:|---:|
| `pp08a` | `interval-mir-20` | 0.496 s | 1.116 s | 0.398 s | 1,647 |
| `pp08aCUTS` | `interval-mir-12` | 0.361 s | 0.956 s | 0.219 s | 867 |
| `set1ch` | `interval-gmi2` | 0.138 s | 0.299 s | 0.073 s | 194 |

Ten cold repeats per cell, one thread, all 90 runs checked. The records,
the reproduced earlier baselines, held-out lot-sizing problems, renamed and
rescaled controls and the contributed execution log are in
[results/test2](results/test2/execution-log.md).

The `*-retain` profiles of the MILPBench round add `lot_sizing_cut_limit`,
`lot_sizing_zero_dual_limit` and `one_sided_shrink_first` to the three
profiles above. In ten fresh rotations they proved every run in medians of
0.310 s (`interval-mir-20-retain`, 1,334 nodes), 0.300 s
(`interval-mir-12-retain`, 898 nodes) and 0.086 s (`interval-gmi2-retain`,
200 nodes), against HiGHS at 1.108/0.980/0.302 s and Gurobi at
0.399/0.213/0.074 s. The summary is
[milpbench/results/lotsizing.md](../milpbench/results/lotsizing.md).

[`validate_one_sided.py`](validate_one_sided.py) checks the option against
HiGHS on random models with open continuous sides: lot-sizing chains,
single-node flow structures and general rows, each with four option
profiles. It fails on a wrong optimal, infeasible or unbounded claim or a
bound beyond the optimum; an unresolved node or an `unknown` status is
reported but not counted as wrong.

## Verification

```bash
cargo fmt --all --check
cargo test --workspace --locked
cargo clippy --workspace --all-targets --all-features --locked -- -D warnings
PYTHONPATH=../gap-builds/candidate python -m pytest -q tests benchmarks/gurobi-gap/test_reference.py
PYTHONPATH=../gap-builds/candidate python benchmarks/gurobi-gap/validate_profiles.py exact
PYTHONPATH=../gap-builds/candidate python benchmarks/gurobi-gap/validate_profiles.py scipy
```

## Comparing two revisions that both have the options

Set `--stock` to the preceding build and `--candidate` to the revision under
review. Use `--arms stock:adaptive+lattice candidate:adaptive+lattice gurobi:default`
to compare the same options. Score an audited journal with
`summarize.py JOURNAL --group GROUP --baseline stock:adaptive+lattice --no-static --output SCORE.json`.
The `+no_obj_lattice` modifier disables integral-objective bound tightening,
including the returned bound on eligible mixed models. A Gurobi `--pivots` limit is
passed as `IterationLimit`. Solver iteration accounting can differ.

New freezes use the verified `noswot` MIP objective of −41. The runner and
auditor also recognize the preceding frozen payload by SHA-256 and check
its stored −43 target before applying the correction. The original fixture
bytes stay usable. The audit independently checks recorded callback points
and the final candidate.

## Test 4 unit commitment

Use the PGLib-UC checkout at `39a7f38cf4703de92f0291f0c873c2e98c789301`
and Pyomo to generate the original formulation and its variable map. Run the
generic benchmark directly on the exported MPS. The optional short-horizon
benchmark constructs an equivalent unit-count formulation and lifts the
solution back to the original generator schedule. Its clock includes reading
the MPS and map, constructing the formulation, solving and lifting.

```sh
python benchmarks/gurobi-gap/test4_inputs.py /path/to/pglib-uc data 2020-01-27 1 2
python benchmarks/gurobi-gap/test4.py data/rts-gmlc-2020-01-27-2h.mps native \
  --settings '{"block_symmetry_bits":2,"mir_cuts":true,"mip_cut_rounds":8,"mip_cut_limit":4,"dual_cutoff_interval":2,"dive_node_limit":32}'
python benchmarks/gurobi-gap/test4_hull.py data/rts-gmlc-2020-01-27-2h.mps native
```

The reference arms are `highs` and `gurobi`. The native arms work with the
LP-IP-craft binding. Pyomo is needed only for exporting inputs. The full
January RTS-GMLC source uses 48 hourly periods.

### Eight-hour RTS-GMLC case

The 27 January eight-hour model and two held-out dates are in
[data/test4](data/test4/README.md) (CC BY 4.0, with attribution and
hashes). `test4_inputs.py` regenerates them. Use the same MPS in both arms.

```sh
gunzip -c benchmarks/gurobi-gap/data/test4/rts-gmlc-2020-01-27-8h.mps.gz > /tmp/rts-gmlc-2020-01-27-8h.mps
model=/tmp/rts-gmlc-2020-01-27-8h.mps
settings='{"block_symmetry_bits":2,"dual_cutoff_interval":2,"dive_node_limit":32,"root_refit_sweeps":1}'
python benchmarks/gurobi-gap/test4.py "$model" native --settings "$settings" --cap 15
python benchmarks/gurobi-gap/test4.py "$model" highs --cap 15
```

The native arm adds `one_sided_mip` to these settings. `--require-proof`
makes the exit status fail unless the run is a checked proof; CI runs the
native command that way with a 60 s cap.

| Model | Native | HiGHS 1.16.0 stock | HiGHS, reduced heuristics | Native nodes |
|---|---:|---:|---:|---:|
| 27 January | 0.399 s (10/10) | 1.239 s (10/10) | 0.489 s (10/10) | 95 |
| 9 February (held out) | 2.893 s (3/3) | 3.606 s (3/3) | – | 1,550 |
| 5 March (held out) | 0.335 s (3/3) | 0.367 s (3/3) | – | 51 |

Each cell is a median of end-to-end times, cold, one thread, 15 s cap. The
count is the number of checked proofs. The reduced-heuristic arm turns off
six HiGHS heuristics and sets `mip_heuristic_effort` to 0. It is sensitive
to the remaining options: with `parallel` and the feasibility tolerance left
at their defaults it took 51 nodes and was slower than stock. Before this
change, the same settings without `block_symmetry_bits` ended at the 15 s
limit holding the optimal schedule. The exact witness refused the model
size, so that schedule never became a certified upper bound for pruning.
The contributed ablation shows the same for the earlier patch that already
had `block_symmetry_bits`. The profile is tuned on 27 January. With it
the 12 h model was not proved in 30 s (HiGHS: 4.9 s), and neither solver
proved 24 or 48 h. Records and the contributed execution log are in
[results/test4](results/test4/execution-log.md).

[`validate_block_symmetry.py`](validate_block_symmetry.py) checks
`block_symmetry_bits` against HiGHS. Each random model holds copies of one
block: binaries, setup-linked continuous columns, a local row and two
linking rows. Some copies are exact. Others have one changed objective,
local or linking coefficient, shuffled columns, or local rows scaled by a
power of two. Every model is solved with 0, 1, 2, 4 and 8 bits. The check
fails on a wrong optimum or infeasibility claim, or a bound beyond the
optimum. A build whose block signature ignored the objective failed it.

The eight-hour profile uses the existing root refit option to narrow the
improving domain after the first certified incumbent. It keeps zero requested
MIP gap. Enable `--diagnostic` to see the witness outcome and the terminal
frontier in minimization orientation, including unknown pending bounds.
