# Lot-sizing proof campaign

1 December 2026 · LP-IP-craft 0.34.0 · Original MIPLIB 3 inputs

The opt-in lot-sizing profiles retained all 30 original-model proofs and reduced native median elapsed time by 182 ms on `pp08a`, 57 ms on `pp08aCUTS` and 52 ms on `set1ch`. The native profile beat HiGHS on all three inputs. It beat Gurobi on `pp08a` in the paired comparison and closed more than half of the original Gurobi median time difference on `set1ch`. The `pp08aCUTS` median remained 87 ms above Gurobi.

## Cold comparison

| Original MPS | Audited optimum | Archived profile | Candidate | HiGHS 1.16.0 | Gurobi 14.0.0 | Candidate proofs |
|---|---:|---:|---:|---:|---:|---:|
| `pp08a` | 7,350 | 492.1 ms | 310.3 ms | 1,108.4 ms | 399.1 ms | 10/10 |
| `pp08aCUTS` | 7,350 | 357.2 ms | 300.5 ms | 979.5 ms | 213.0 ms | 10/10 |
| `set1ch` | 54,537.75 | 138.1 ms | 86.4 ms | 301.6 ms | 74.0 ms | 10/10 |

The ten fresh rotations included the archived profile, candidate, candidate with shrink-first disabled, HiGHS and Gurobi. All 150 solves reached numerically optimal status within the 15 s cap. An independent original-coordinate audit used absolute primal and integrality tolerances of 10⁻⁷. Each reported bound and checked objective agreed with the expected optimum within 10⁻⁵. Every arm started cold. Each arm ran in a fresh process on the same pinned core with one solver thread. The wall clock starts at rereading the original uncompressed MPS and includes model construction and the full solve. External reference imports, Gurobi environment initialization and the independent audit are outside that clock. Seed 0–9 is used for each reference. Native exact-proof search ran without a positive gap stop.

| Original MPS | Candidate / archived | Candidate / HiGHS | Candidate / Gurobi | Half-gap threshold | Gate |
|---|---:|---:|---:|---:|---|
| `pp08a` | 0.617 [0.595, 0.669] | 0.290 [0.257, 0.378] | 0.795 [0.673, 0.938] | 445.6 ms | Pass |
| `pp08aCUTS` | 0.852 [0.832, 0.864] | 0.310 [0.278, 0.347] | 1.435 [1.299, 1.667] | 285.1 ms | 15.4 ms above |
| `set1ch` | 0.651 [0.551, 0.696] | 0.304 [0.271, 0.341] | 1.228 [0.726, 1.790] | 106.1 ms | Pass |

Ratios are medians of within-repeat ratios. Brackets are 95% percentile bootstrap intervals over ten pairs with 20,000 resamples. The `set1ch` candidate/Gurobi time ratio interval includes one. These samples characterize run-to-run variation on the three original inputs. All arms met their deadline, so PAR-2 equals the timed results for these rotations. The `pp08a`, `pp08aCUTS`, and `set1ch` candidate elapsed ranges were 289.7–354.0 ms, 295.6–312.4 ms and 85.0–115.0 ms respectively. The primary raw file retains process CPU time, peak memory, complete points, solver statuses, bounds and the audit. Cold rotations (`campaign/lotsizing/evidence/confirmation-v2.jsonl` in the evidence archive)

## Root and tree changes

| Case | Interval cut limit | Tight zero-price rows retained at most | Shrink-first | Root cuts offered | Root model rows entering tree, before → after | Nodes, before → after | Pivots, before → after |
|---|---:|---:|---|---:|---:|---:|---:|
| `pp08a` | 192 | 16 | On | 544 | 341 → 259 | 1,647 → 1,334 | 21,133 → 15,311 |
| `pp08aCUTS` | 96 | 32 | On | 366 | 424 → 358 | 867 → 898 | 12,926 → 13,143 |
| `set1ch` | 96 | 256 | Off | 1,411 | 1,532 → 926 | 194 → 200 | 3,047 → 2,561 |

The existing root retained every tight generated row regardless of final dual price. The optional cap preserves source rows and every generated row with a nonzero final price, then keeps up to the specified count of shortest tight zero-price rows. Dropping an inequality keeps every feasible integer point. A dual certificate with zero multiplier on that row still applies after removal. Changing the interval batch size uses the same interval inequality derivation, efficacy order and warm basis extension.

The control window pass took 8.2 ms, 11.4 ms and 39.8 ms in separate traced runs on the three cases in table order. The window relaxations ended at 6,694.46, 6,709.91 and 54,517.68. Subsequent native MIR on the pp cases raised the control search-root objectives to 7,116.66 and 7,158.75. GMI raised `set1ch` to 54,521.90. `pp08a` had already reached the optimum incumbent roughly 0.15 s into its diagnostic tree and continued to 1,647 total nodes. The pp controls ran 1,599 and 819 blend attempts after the original price check and two cached-price candidates were available. The opt-in shrink-first path tries the existing small blend toward zero before those checks when every open endpoint permits it. It uses the existing conservative verification and accepts only a near-LP bound. The original verification path remains available after a failed attempt.

On `pp08aCUTS`, isolating the shrink-first option reduced the median further from 326.6 to 300.5 ms with identical nodes and pivots. Its paired ratio was 0.940 [0.894, 0.967]. The same isolation on plain `pp08a` had a ratio of 0.997 [0.917, 1.077]. Removing every zero-price row grew the plain pp tree to 3,166 nodes under the original cut batch cap. Capping rounds too aggressively caused several 4 s screen misses. Keeping a small budget of tight zero-price rows recovered stronger descendants at similar row size. First screen (`campaign/lotsizing/evidence/screen-pp08a.jsonl` in the evidence archive) · Retention screen (`campaign/lotsizing/evidence/followup-pp08a.jsonl` in the evidence archive) · Control trace (`campaign/lotsizing/evidence/trace-control-pp08a.jsonl` in the evidence archive)

## Supplied rows and path formulation

The two pp models have identical columns, objective and 136 shared rows. The `pp08aCUTS` input adds finite production column bounds and 110 inequalities. All 110 were reproduced as 55 single-period inequalities, each supplied both directly and after subtracting its balance equality. For a period demand `d`, the direct form is `S_in + R_out + d Y ≥ d`. The alternate form is `X − R_in − S_out − d Y ≤ 0`. With `Y=0`, the setup link gives `X=0`. With `Y=1`, the balance and nonnegative entering stock and leaving backlog give the alternate form. Their exact equivalence under the balance row establishes redundancy of either copy when both are present. Each 55-row batch raises the plain LP objective from 2,748.3452 to 5,480.6062, with or without the supplied variable bounds. Adding both copies stays at 5,480.6062. The solve-only MIP replay gave a useful counterexample to removal. The full formulation took 0.302 s and 898 nodes. Keeping only the direct or alternate form increased the runtime to 0.513 or 0.460 s and the node count to 1,786 or 1,650. Each one-off replay reached the primal and bound target. The alternate root formulation changed the generated cuts and the tree despite its equivalent LP feasible region. Supplied-row LP replay (`campaign/lotsizing/evidence/supplied-cuts.jsonl` in the evidence archive) · Supplied-row MIP replay (`campaign/lotsizing/evidence/supplied-cut-mips.jsonl` in the evidence archive)

A separate `set1ch` diagnostic recognizes stock-only chains, checks all variables and rows, and requires each setup cap to cover the remaining demand of its product. The path LP reproduced the native window bound of 54,517.6765 in 11.1 ms including parsing, construction, solve and lifting. Two products had fractional path weights. Adding the original binary setup indicators in a 512-row, 1,770-column extended MIP produced ten independently checked cold proofs of 54,537.75. The median elapsed time including parsing, construction, solve and lift was 62.6 ms, with a 60.3–67.3 ms range. It returned a bound of 54,537.7499999974 and used 160 nodes. This separate formulation diagnostic used ten fresh native processes and did not rotate reference arms. The original MPS comparison above uses the native root-cut implementation.

For each fixed setup schedule, the single-product flow polytope has an extreme point in which positive production starts a period with zero entering stock. If earlier stock and a new production quantity are both positive, a sufficiently small amount can move in either direction between overlapping supply periods. Neither setup cap binds below remaining demand. This variation contradicts extremality. Acyclic path flows express the convex combinations of these extreme points. A binary setup permits positive departure flow only at its own period, so projecting the path mixtures preserves the original balances, links, resource rows and objective. The model checks all row patterns and domains before using this formulation. LP diagnostic (`campaign/lotsizing/evidence/path-lp.jsonl` in the evidence archive) · Ten MIP diagnostics (`campaign/lotsizing/evidence/path-mip-repeats.jsonl` in the evidence archive) · Formulation code (`campaign/lotsizing/path_probe.py` in the evidence archive)

## Correctness and transfer

- Exact rational replay verified 2,304 new one-sided tree certificates from the retained models, including 2,148 blend certificates. An independent structural replay identified all 2,321 added interval rows as valid instances of the recognized balance-chain derivation. The archived 1,076 root and child checks and 3,060 additional checked bounds and infeasibilities cover the prior implementation. New exact replay (`campaign/lotsizing/evidence/exact-replay.jsonl` in the evidence archive) · Compressed audit records (`campaign/lotsizing/evidence/replay` in the evidence archive)
- Three independent row and column reorderings per case, including two power-of-two rescalings, kept all optima. One perturbed demand and cost instance per case also proved with both profiles and agreed with an audited HiGHS optimum. All 24 solves passed. The tuned profile took 0.674 s versus 0.531 s on one permuted `pp08aCUTS` variant. Timings for individual variants carry no repeated performance claim. Transfer runs (`campaign/lotsizing/evidence/transfer.jsonl` in the evidence archive)
- Rust formatting, workspace Clippy with warnings denied, and workspace tests including the job worker passed. Python reported 479 passed and one skipped. Rust log (`campaign/lotsizing/evidence/rust-tests.log` in the evidence archive) · Python log (`campaign/lotsizing/evidence/python-tests.log` in the evidence archive)

## Reproduction

The patch applies after the archived eight-hour patch, which starts at commit `7a4c4e3f51a3bb217105566e82fb1657d992c444` and produces staged tree `bfbfeb3afcaca9e78b478abd49077d7776fea5c4`. Use the archived release binding as the control. Apply `lot-sizing-proof.patch` and build the candidate with `cargo build --release --locked -p lp-ip-craft-python`. Copy the Python package and built extension into separate import directories, with `lib_native.so` installed as `lp_ip_craft/_native.abi3.so`. Set `PYTHONPATH` to include the reference packages and pass the separate binding directories to the runner. The source input archive is COIN-OR Data-Miplib3 at `36c786b3274f75d9a0062471589813b92d3da91b`. Patch (`campaign/lotsizing/lot-sizing-proof.patch` in the evidence archive) · Profiles (`campaign/lotsizing/profiles.json` in the evidence archive) · Manifest (`campaign/lotsizing/manifest.json` in the evidence archive) · [Pinned MPS archive](https://github.com/coin-or-tools/Data-Miplib3/tree/36c786b3274f75d9a0062471589813b92d3da91b)

```bash
taskset -c 0 python confirm.py --repo "$LPIP_CONTROL" --data "$MIPLIB3" \
  --control-bind "$CONTROL_BIND" --candidate-bind "$CANDIDATE_BIND" \
  --repeats 10 > confirmation.jsonl
taskset -c 0 python cuts_replay.py --repo "$LPIP_CONTROL" --data "$MIPLIB3"
taskset -c 0 python path_probe.py --repo "$LPIP_CONTROL" --data "$MIPLIB3" --mip
```

Use the candidate binding compiled with `--features decision-capture` for `replay.py` and the regular release build for timings. Further `pp08aCUTS` work can target the generated cuts and tree informed by the supplied-row replay. Additional flow-cover lifting and presolve changes would need separate experiments.
