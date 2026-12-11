# Generic MIP panel (MIPLIB 3)

This panel measures general MIP strength, not one model family. It is the
first measurement step of the plan to adopt HiGHS's methods, and the gate
for the HiGHS-derived search options in
[docs/api.md](../../docs/api.md#highs-derived-search-options-since-0350):
an option becomes a default only if it wins here, on the test split.

- **Models.** The 65 MIPLIB 3 models of
  [coin-or-tools/Data-Miplib3](https://github.com/coin-or-tools/Data-Miplib3)
  at revision `36c786b3`. `run.py fetch` downloads them and refuses any file
  whose SHA-256 differs from the pinned value. No data is committed.
- **Split.** The five models that earlier rounds tuned on (`pp08a`,
  `pp08aCUTS`, `set1ch`, `vpm1`, `vpm2`) are `control`. Each of the other 60
  is assigned once, by the first byte of SHA-256 of its name, to `tuning`
  (26 models, for development) or `test` (34 models, reported once per
  change and never tuned on).
- **Runs.** One thread per solve and a 20 s cap. Native time covers MPS
  parsing, model construction and the solve, with `node_limit` and
  `iteration_limit` off. HiGHS time covers its MPS reader and the solve, with
  relative and absolute gaps of 1e-9. Every native point is checked with
  `lp_ip_craft.evaluate`.
- **Scores.** A proof is an `optimal` or `infeasible` status within the cap
  whose objective agrees with every other proof of the model to a relative
  1e-6. The shifted geometric mean uses a shift of 1 s and counts unproved
  runs at the cap.

```sh
python benchmarks/generic/run.py fetch /tmp/miplib3
python benchmarks/generic/run.py solve /tmp/miplib3 --split tuning --arm native \
    --profile benchmarks/generic/profiles/existing.json --label existing > existing.jsonl
python benchmarks/generic/run.py solve /tmp/miplib3 --split tuning --arm native \
    --profile benchmarks/generic/profiles/existing.json --set '{"path_cuts": true}' \
    --label existing+path > path.jsonl
python benchmarks/generic/run.py solve /tmp/miplib3 --split tuning --arm highs \
    --highs '{"mip_allow_restart": false}' --label highs-norestart > highs-norestart.jsonl
python benchmarks/generic/run.py summary existing.jsonl path.jsonl highs-norestart.jsonl
```

`--all-diagnostics` keeps every native diagnostic in the records.
Use `--metrics` on a native run to record root bounds and incumbent
progress. With a matching HiGHS proof, `summary` reports the median root
gap closed and normalized primal integral for each cap and label. It also
reports the number of usable cases and median node count on proofs. A
custom independent comparison label can be selected with `--reference-arm`.
The primal integral averages the relative incumbent-to-reference gap over
the whole cap, using one before the first incumbent. Traces with dropped
incumbent events are omitted from this measure.

## MIPLIB 2017 transfer panel

The foundation follow-up runner accepts a panel configuration with named
arms, solve cap and split. `root_only` finishes each checked root relaxation
and any requested root cut reoptimization before stopping at a pending
branch. `node_limit` still applies to the whole solve, including root work.
Root-only components report their own root stages and a checked aggregate
bound when every component root completes.

Set `root_cut_time_share` to cap the general cut phase against a bounded
solve. `root_cut_smooth_progress` bases stall detection on certified bounds.
`zero_half_cuts` tries exact two- and three-row rounding on eligible binary rows.
`submip_backoff` spaces adaptive RENS and RINS attempts after consecutive
misses. It schedules on parent search nodes and keeps the existing pivot
and global limits in force.

The follow-up runner checks each input digest and independently evaluates
returned candidates. Preserve its raw stage records and compare proof count,
incumbent coverage, and matched root closure before changing defaults.

`feasibility_jump_sweep` selects the sampled breakpoint search when
`feasibility_jump` is enabled. The main solve can spend up to one percent
of its time cap in each root attempt. `preroot_trivial_points` checks
four deterministic starts and `root_random_rounds` limits sampled LP
rounding after the root. Candidates from these methods pass the
original-model check. Sub-MIPs and separately solved components do not
reuse the main solve's experimental heuristic allowances.

`miplib2017-manifest.json` pins 59 models with optima checked by HiGHS
1.16.0 within a 1–60 second window. The benchmark-v2 panel has 14 tuning
and 20 held-out cases. The Easy supplement has 10 tuning and 15 held-out
cases from different published groups. The manifest records the archive,
list and member hashes. Benchmark data is downloaded separately.

```sh
python benchmarks/generic/miplib2017.py fetch /tmp/miplib2017
python benchmarks/generic/miplib2017.py solve /tmp/miplib2017 \
    --arms default large_lp stock stock_large_lp highs > modern.jsonl
python benchmarks/generic/miplib2017.py solve /tmp/miplib2017 --split tuning \
    --arms highs highs_no_restart highs_no_presolve > modern-ablations.jsonl
```

`default` and `large_lp` use the native defaults and the named profile,
respectively. The two `stock` arms also enable one-sided MIP admission,
matching the earlier transfer runs. Native records include root LP status,
time and bound, the first accepted candidate, the independently checked
final incumbent, and the final bound. HiGHS incumbents use the same
independent check on the original MPS, with check time outside solver
timings. Shards isolate each solve in a subprocess with its own memory
and wall limits. The built-in arms run one solver thread.

## Cold LP diagnosis

`cold_lp.py` relaxes the integrality of the original MPS models. It records
LP solve time after parsing, objective agreement, original-model candidate
feasibility and the native simplex counters. Repeats alternate solve order
within each model. Optional logs record HiGHS's presolved dimensions and
simplex phases.

```sh
python benchmarks/generic/cold_lp.py /tmp/miplib3 --logs /tmp/cold-lp-highs
python benchmarks/generic/cold_lp.py /tmp/miplib3 \
    --arms native native-sparse highs-raw --repeats 3
```

## Profiles

For the supported solver configurations, see
[HiGHS-derived search options](../../docs/api.md#highs-derived-search-options-since-0350).
The table records the profiles used in the MIPLIB experiments.

| Profile | Contents |
|---|---|
| `stock.json` | Defaults plus `one_sided_mip`, which 10 of the 65 models need (they have unbounded continuous columns) |
| `existing.json` | `stock` plus options that existed before this round: GMI, MIR and flow-cover cuts with the family quota, root heuristics, Feasibility Jump, reliability branching at threshold 8, cutoff pseudocosts, estimated diving with 100 dive nodes |
| `highs_like.json` | `existing` plus all new options: `clique_cuts`, `path_cuts`, `branching_score = "highs"`, `node_selection = "hybrid"`, `plunge_limit = 100`, `rins_interval = 50` (it keeps the 100 dive nodes but not estimated diving) |
| `highs_search.json` | `existing` plus the new search options that helped on the tuning split one at a time: `branching_score = "highs"`, `node_selection = "hybrid"`, `plunge_limit = 100` |
| `probe_path.json` | `highs_search` with transformed path c-MIR and probing-derived affine bounds |
| `retained_root.json` | `highs_search` with retained root reduced-cost fixing |
| `combined_methods.json` | `probe_path` with affine GMI, one-sided Farkas repair, scaled parallel columns, and retained root fixing |

Certified-bound stagnation and the 15% root phase are the main stopping
criteria. The 50-round cap bounds the loop even when the bound keeps
improving. `root_cut_yield` reports offered, selected, reoptimized, tight
and priced rows for the five generic separator families. The reoptimized,
tight and priced counts come from each phase's last accepted LP, before
slack rows are pruned.

The profiles in this table leave estimated diving disabled. The historical
results below used the profile versions pinned with each experiment.

`highs_search` was put together from the tuning-split ablations below
before its test-split run. Its measured runs also set
`restart_fixing_rate = 0.025`, which never fired (0 restarts on all 60
models, see "Restart" below); the committed profile leaves it out.

The after-#74 checks isolated `branching_score = "highs"`. With the
PSPLIB pulse formulation and its shared prepass, it proved 16 of 21
cases in all three 15-second repeats, compared with 14 for stock. It
also increased the Test 4 control time by 44% and missed one stock proof
on the held-out MIPLIB 2017 panel at 60 seconds. The score remains an
explicit setting for search profiles.

## Results, December 2026

LP-IP-craft at the branch of this round, HiGHS 1.16.0 (`highspy`). One run
per cell on a 2-core Intel Xeon at 2.1 GHz, two solves in parallel.
Differences below about 10 % in the geometric mean are within run-to-run
noise. No proof disagreed with any other proof.

### Measurements after pull request #72

The recorded comparator was HiGHS 1.16.0 on one solver thread. Each row gives
the number of verified outcomes within the cap. The original source MPS
knapsack results used generic profiles with the integral-slack reduction
disabled.

| Cases | Cap | Previous profile | Best native profile | HiGHS |
|---|---:|---:|---:|---:|
| MIPLIB 3 held out (34) | 15 s | 14 | 15 | 21 |
| MIPLIB 3 held out (34) | 60 s | 16 | 18 | 26 |
| Fixed-charge LP files (20) | 60 s | 4 | 7 | 20 |
| Transportation LP files (32) | 60 s | 11 | 13 | 15 |
| Mixed-integer knapsack MPS files (90) | 60 s | 30 | 32 | 90 |

On the held-out panel at 60 seconds, `probe_path` reduced the shifted
geometric mean from 14.38 to 13.48 seconds. HiGHS recorded 5.66 seconds.
`retained_root` proved seven fixed-charge LPs. The combined profile
proved three. Column order affected the fixed-charge outcomes, so
the MILPBench driver can report the median over three fixed column orders.
On the exact `HEM_mik` LPs at 15 seconds, the generic baseline proved 18,
the transformed path profile proved 26, and HiGHS proved 88. The
separately measured integral-slack reduction proved all 90.

### Held-out test split (34 models)

| Arm | Proofs | Shifted geomean (s) | Faster / slower than `existing` |
|---|---:|---:|---:|
| HiGHS 1.16.0 | 21 | 3.58 | 17 / 3 |
| native `stock` | 13 | 7.81 | 8 / 6 |
| native `existing` | 14 | 7.84 | — |
| native `highs_like` | 15 | 7.46 | 10 / 5 |
| native `highs_search` | 15 | **7.00** | 10 / 3 |

"Faster" and "slower" mean a 10 % difference, with unproved runs counted at
twice the cap.

### Tuning split (26 models)

| Arm | Proofs | Shifted geomean (s) | Faster / slower than `existing` |
|---|---:|---:|---:|
| HiGHS 1.16.0 | 18 | 3.28 | 14 / 5 |
| native `stock` | 11 | 8.26 | 5 / 9 |
| native `existing` | 14 | 6.53 | — |
| native `highs_like` | 15 | 6.56 | 5 / 8 |
| native `highs_search` | 14 | **6.12** | 6 / 5 |
| `existing` + `path_cuts` | 14 | 6.70 | 3 / 5 |
| `existing` + `clique_cuts` | 14 | 6.99 | 2 / 7 |
| `existing` + hybrid selection, `plunge_limit` 100 | 14 | 6.24 | 5 / 3 |
| `existing` + `branching_score = "highs"` | 14 | 6.13 | 6 / 5 |
| `existing` + `rins_interval` 50 | 14 | 7.45 | 1 / 8 |
| `existing` + `restart_fixing_rate` 0.025, `mixed_root_rounds` 2 | 14 | 6.38 | 2 / 4 |

Models that HiGHS proves within 20 s and no native arm does: `10teams`,
`gesa2_o`, `mitre` and `rentacar` (tuning); `cap6000`, `dsbmip`, `gesa2`,
`misc06` and `rout` (test). Native arms prove `stein45` (tuning) and
`misc07` (test), which HiGHS does not within the cap.

### HiGHS ablations (tuning split)

Each arm switches off one HiGHS method; the slowdown shows what that method
is worth on this panel.

| HiGHS arm | Proofs | Shifted geomean (s) |
|---|---:|---:|
| defaults | 18 | 3.28 |
| `mip_allow_restart = false` | 18 | 3.01 |
| `mip_detect_symmetry = false` | 18 | 3.24 |
| `presolve = "off"` | 17 | 3.42 |
| heuristics off (effort 0, no FJ, RINS, RENS, root reduced cost) | 17 | 3.22 |
| `mip_allow_cut_separation_at_nodes = false` | 18 | 3.39 |
| `mip_pscost_minreliable = 0` | 18 | 3.25 |

No single method explains HiGHS's lead on MIPLIB 3: switching any one off
costs at most one proof and about 5 % of the geometric mean, and restarts
are slightly negative here. The roughly twofold gap to the best native arm
is spread across the whole pipeline.

## Findings by option

- **Branching score and hybrid selection** are the two options that help on
  the tuning split, and together (`highs_search`) they gave the best native
  result on the test split: one more proof than `existing` (`p2756`) and
  6 % (tuning) and 11 % (test) lower geometric means.
- **Path cuts** strengthen root bounds (for example `10teams` 917 → 921 at
  the cap) but do not yet pay for their work at 20 s.
- **Clique cuts** are slower on this panel. On `gen` they move the root LP
  to a fractional vertex of an optimal plateau whose value lies 2.5e-9 below
  the checked incumbent; without a gap limit the tree cannot prune that
  plateau (with `mip_relative_gap = 1e-9` it closes in 24 nodes). This is
  the exact-pruning behaviour of the solver, not a wrong cut.
- **RINS** at interval 50 costs more than it finds on this panel.
- **Restart** acts only after root fixings, which come from `mixed_root_rounds`
  or `root_probe_limit` (see [docs/api.md](../../docs/api.md#highs-derived-search-options-since-0350)).
  These require finite bounds, so the four tuning models that need
  `one_sided_mip` (`arki001`, `pk1`, `rentacar`, `swath`) refuse that arm.
  It restarted only `mod008` (1.2 s → 0.2 s).

Other statuses worth knowing:

- `harp2` ends with `numerical_failure` (a node LP rejected by the checks)
  under hybrid selection, `highs_like` and `highs_search`. The same failure
  occurs on `main` with other node orders (`existing` with
  `dive_node_limit` 0 or 5, or without estimated diving), so it predates this
  round.
- `arki001` ends `unknown` after 1.5 s under `highs_search`: the one-sided
  tree empties with 11 nodes whose infeasibility it could not certify, so it
  claims nothing. Best-bound search does not reach them within 20 s.

## Oracle

`validate_search.py` solves random small MIPs (binary, general integer and
continuous columns, equalities, and near ties just inside or outside the
feasibility tolerance) with HiGHS and with each new option, and fails on any
disagreement. HiGHS solves each model with and without presolve; an optimum
is the reference only if its point passes `lp_ip_craft.evaluate`, and of two
such optima the better one wins. This referee was needed twice in 3,000
cases: HiGHS's presolve reported 3 where a point of value 7 − 3e-6
satisfies every row exactly (seed 2, case 663), and HiGHS without presolve
returned an integer column at 0.999999 (seed 1, case 51).

| Run | Wrong |
|---|---:|
| Seeds 1, 2, 3, 1,000 cases each, 9 arms | 0 |
| Mutation: clique margin with the wrong sign (seed 1) | 214 |
| Mutation: clique margin zero (seed 1) | 2 |
| Development bug, before its fix: path aggregation side multiplied by the sign twice | 7 |

CI runs seed 1 with 1,000 cases (about 10 s).
