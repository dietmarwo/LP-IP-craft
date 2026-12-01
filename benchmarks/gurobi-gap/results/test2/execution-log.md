> Contributed execution log, kept as evidence for `one_sided_mip`,
> `lot_sizing_cut_rounds` and the incumbent repair. A link into a private
> library was removed. The archive's patches, diagnostic scripts and full
> evidence are not in the repository; the confirmation and baseline records
> of the tables below are in this directory.

# LP-IP-craft Test 2 speed execution log

1 December 2026 · Original MIPLIB3 inputs · One thread

**The tuned native solver beat HiGHS on all three Test 2 models.** LP-IP-craft proved each model in all ten cold confirmation runs with the original open continuous domains. Gurobi retained the lower median time on each model. The largest gains came from making verified incumbents available to the tree earlier and separating interval-demand cuts in the native root LP.

## Cold proof results

| Model | Reproduced prior native | Tuned native | HiGHS | Gurobi | Native nodes, prior → tuned |
|---|---:|---:|---:|---:|---:|
| `pp08a` | 0/5 · 15 s limit | **10/10 · 0.496 s** | 10/10 · 1.116 s | 10/10 · 0.398 s | 29,418 → 1,647 |
| `pp08aCUTS` | 5/5 · 9.618 s | **10/10 · 0.361 s** | 10/10 · 0.956 s | 10/10 · 0.219 s | 25,525 → 867 |
| `set1ch` | 5/5 · 4.458 s | **10/10 · 0.138 s** | 10/10 · 0.299 s | 10/10 · 0.073 s | 12,224 → 194 |

The table uses elapsed time from rereading the same uncompressed MPS to the end of the solve. Native time charges parsing, model construction, root preprocessing and search. Each repeat used one pinned core, a 15 s limit, no supplied start and a rotating solver order. HiGHS 1.16.0 (`f3f113d`) and Gurobi 14.0.0 used seed 0 through 9, one thread and zero MIP gap targets. The release build used Rust 1.88.0 and CPython 3.12.14 on AMD EPYC 9V45. A checked proof requires numerical optimal status, an independently checked original-model candidate, and objective and bound within 10⁻⁵ of the expected value. The optima are 7,350 on both pp cases and 54,537.75 on `set1ch`.

| Model | Native / HiGHS | Native / Gurobi | Native PAR-2 at 15 s, prior → tuned |
|---|---:|---:|---:|
| `pp08a` | 0.45 [0.42, 0.59] | 1.23 [1.11, 1.60] | 30.000 s → 0.499 s |
| `pp08aCUTS` | 0.37 [0.34, 0.45] | 1.64 [1.60, 1.89] | 9.622 s → 0.365 s |
| `set1ch` | 0.48 [0.46, 0.52] | 2.04 [1.26, 2.63] | 4.667 s → 0.143 s |

The ratio is the median of within-repeat native/reference ratios. The brackets give a 95% percentile bootstrap interval over the ten paired repeats. Those repeats estimate timing variation on these instances. Across the three cases, all three solvers finished 30/30. Reference settings and timings apply to the specific binaries and inputs in this campaign.

## What moved the timings

### Earlier verified incumbents

- The reproduced `set1ch` baseline took **12,224 nodes**. At node 881 the reported objective was already 54,537.75. Exact replay found a small negative value in `S1902` and a residual around 10⁻¹² in an original equality. Rounding every coordinate to its nearby integer moved the largest coordinate by **1.50 × 10⁻¹¹**, satisfied every original side exactly, and gave objective **218151/4**. The certified cutoff in use at that node was about 84,637.
- Supplying the independently checked node-881 point at the start of the old profile reduced a diagnostic run from **12,224 to 187 nodes** and from **4.96 to 0.56 s**. The matched-node event supplied the assignment for this offline exercise. The warm run used it at the root. The cold production path derives any repair from its own candidate.
- Running the same historical windows and GMI schedule with the integer-point check reduced the tree to **295 nodes** in the first pilot. The incumbent verifier tries interval arithmetic first and can evaluate a rounded point with exact rational arithmetic when a scaled equality defeats the enclosure. It checks the original model and the working model before accepting the upper bound. The exact fallback uses the existing rational work budget.
- A rescaled and permuted `set1ch` control exposed the exact-arithmetic issue. Its first version returned time limit with the optimal objective and a matching displayed bound, so it counted as a failed proof. The exact fallback restored a checked proof in **0.184 s** at **358 nodes**.

### Root cuts and basis reuse

The root recognizes unit-coefficient production balances and setup links from the sparse matrix, including exact power-of-two row scalings. For each interval it combines production, entering stock and departing backlog. It can replace a production term with a setup-capacity term or a remaining-demand term. The earliest discounted period supplies the validity argument when a replacement is smaller than production. Chains with stock and backlog are considered in both directions. The separator retains the combinatorial basis, refactors the enlarged relaxation and drops slack root cuts before the tree.

| Model | Separated windows | Slack cuts dropped | Cold batch replay, ms / pivots | Warm window stage, ms / pivots |
|---|---:|---:|---:|---:|
| `pp08a` | 434 | 270 | 16.4 / 1,305 | 11.8 / 497 |
| `pp08aCUTS` | 366 | 231 | 39.5 / 2,340 | 11.2 / 519 |
| `set1ch` | 1,411 | 375 | 142.8 / 10,265 | 31.5 / 1,322 |

The cold replay rebuilt the root LP from the same presolved arrays at each captured cut batch. It used the same rows and row orientations and skipped separation. Warm time includes separation and capture. The main timing avoided capture. With only the legacy Python windows, the archived `set1ch` pass took about 0.336 s and 12,780 pivots before search. The native window stage ran in about 0.032 s with 1,322 pivots in the frozen-batch audit.

The 49-configuration MIR grid on each pp model varied window rounds and generic cut slots. The common six-round MIR profile gave approximately 0.54 s on each. Five alternating confirmations favored five rounds with 20 MIR slots on plain `pp08a` and seven rounds with 12 slots on `pp08aCUTS`. On `set1ch`, sixteen window rounds with two GMI rounds gave the best retained profile. In a cross-profile screen the common MIR profile missed `set1ch` at 3 s and the `set1ch` profile missed both pp cases at 3 s. The explicit profiles remain the documented entry points.

### Dual checks and search experiments

- Cached row prices now retain their checked residual enclosures and the constant term. Rechecking a sibling or descendant box reevaluates the variable terms in the same order as a fresh check. The one-sided tree has fixed rows and objective. The solver keeps the option of an inherited bound and still verifies blends, margin-LP advice, Farkas multipliers and improving rays independently.
- A one-repeat factorial pilot held the old 275-row `pp08aCUTS` window set fixed. The old build, integer repair alone, prepared duals alone and both took **9.95, 9.82, 9.41 and 9.25 s** at **25,525 nodes** each. This isolates a modest per-node benefit from the cache. The cut policy accounts for the much larger reduction in tree work.
- The drop/swap setup pilot used fixed-setup native LPs and charged their time. Its best starts cost 7,650 on `pp08a` and 7,640 on `pp08aCUTS`. Nodes stayed at 1,499 and 1,257 with the six-round MIR profile. These starts gave no end-to-end gain. With a checked optimum supplied, the older reverse-window `pp08a` arm still missed its 15 s proof. A stronger bound mattered on that model even when the optimum was available.
- The screen varied the original rational repair, rounding, root heuristics, reliability and strong branching, mixed propagation, early dual cutoffs, conflict learning, Devex, basis refactor settings, and GMI/MIR/flow-cover scheduling. Reliability helped some `set1ch` settings and slowed both pp cases under the shared profile. Root probe/refit and objective-directed dual presolve were rejected by the existing open-domain admission contract. The checked positive-gap diagnostics remained gap stops. The general flow-cover arm had little effect after the interval rows.

## What the reference solvers did

| Original MPS | HiGHS one-node diagnostic | Gurobi default diagnostic | Gurobi with cuts off at 3 s |
|---|---|---|---|
| `pp08a` | Optimum found. Lower bound 7,259.46 at one node. | 0.289 s, 480 nodes | Incumbent 7,490, bound 5,401.55 |
| `pp08aCUTS` | Optimum found. Lower bound 7,263.76 at one node. | 0.233 s, 481 nodes | Incumbent 7,360, bound 6,561.60 |
| `set1ch` | Checked optimum and bound at one node. | 0.056 s, one node | Incumbent 54,588, bound 39,460.28 |

These are individual diagnostics with seed 0. HiGHS spends substantial work at the root. The two pp root-limited runs already had the optimum incumbent and lower bounds stronger than the final native search-root bounds. HiGHS 1.16.0 explicitly interleaves implied-bound and clique separation, propagation, reduced-cost fixing, cut-pool selection, LP reoptimization and aging. Its additional separators include tableau, path and modular cuts. The source identifies the available mechanisms. The logs measure their combined result. Gurobi reported 89 and 61 flow-cover cuts on the two pp cases, alongside 33 and 29 MIR cuts. Its `set1ch` run used 783 simplex iterations and closed at the root. Disabling its cuts caused timeouts on all three. Disabling its heuristics still allowed all three proofs in this screen. The logs and switches show the impact of cut strength without identifying proprietary individual cut derivations. [HiGHS separation source at the tested revision](https://github.com/ERGO-Code/HiGHS/blob/f3f113d230429a8c0014b12ab0dd1a3847e58c55/highs/mip/HighsSeparation.cpp) · [HiGHS root processing](https://github.com/ERGO-Code/HiGHS/blob/f3f113d230429a8c0014b12ab0dd1a3847e58c55/highs/mip/HighsMipSolverData.cpp)

The shared-formulation diagnostic supplied the same frozen interval rows to all three solvers. It appended the rows to the original MPS arrays and charged import/setup where applicable. Every solver found and proved all three optima. One solve per cell was used. The cost of generating the frozen rows is in the root audit.

| Model | Frozen rows | Native solve-only | HiGHS solve-only | Gurobi solve-only |
|---|---:|---:|---:|---:|
| `pp08a` | 434 | 0.893 s | 1.852 s | 0.422 s |
| `pp08aCUTS` | 366 | 0.735 s | 1.356 s | 0.404 s |
| `set1ch` | 1,411 | 0.165 s | 0.243 s | 0.115 s |

## Correctness and transfer

- **Certificates.** The 1,076 raw root/child certificates replayed in exact rational arithmetic. The final strengthened search trees contributed **3,060** additional checked lower bounds and infeasibility records. The frozen repository exact-decision report passed. The small Rust regression enumerates setup and production combinations with simultaneous stock and backlog and checks all emitted rows, including a reordered balance chain. Additional checks compare cached and fresh bounds across sibling boxes and verify exact incumbent repair on a scaled equality.
- **Held-out inputs.** The four development and four held-out 24-period lot-sizing problems retained their expected optimum with 16 window rounds and the same settings for every case. The held-out baseline used 1,067–8,354 nodes, versus 5–23 with windows. All runs used bounded models and included a terminal stock variable. All 12 renamed and permuted runs, including one power-of-two rescaling per model, returned checked proofs with the repaired verifier.
- **Transfer checks.** `vpm1` retained its root proof of 20. The pure LP retained objective and bound 9. The separator selected zero interval rows on `vpm2`, `bell5`, fixed-charge transportation and the 1 h/2 h unit-commitment views. The 2 h unit-commitment control returned `numerical_failure` at the same 643 nodes with the option off and on. The one-second controls are status and incumbent checks with limited timing evidence.
- **Automated checks.** Rust formatting and workspace Clippy with decision capture passed. **280 Rust tests** passed. Python passed **453** tests with one existing skip.

The first six experiments ran through confirmation. The large formulation and decomposition projects, extensive new cut lifting, an objective lattice proof for continuous recourse, and parallel search remain follow-up experiments. The finite-domain-only presolve and probing flags would need separate one-sided proof work. Given the measured HiGHS result, the next speed gap on these cases is Gurobi's smaller tree and stronger root LP, especially on the two pp cases. The native profiles are tuned on the three original models.

## Apply and reproduce

The cumulative patch applies to LP-IP-craft `daaa3ecc30bc54291bf406dae0b8ab7883d45fe5`. The incremental patch applies after the prior Test 2 admission patch with SHA-256 `8b1aedaf2e0708c8e1c4b85786b03f0f7d3df3f4e1fe4a716d623b4ab90f4ca8`. Both routes were checked against clean copies and produce the same source tree. The archive contains both patches, raw results and the diagnostic scripts. [Source base](https://github.com/dietmarwo/LP-IP-craft/tree/daaa3ecc30bc54291bf406dae0b8ab7883d45fe5) · [Pinned Data-Miplib3](https://github.com/coin-or-tools/Data-Miplib3/tree/36c786b3274f75d9a0062471589813b92d3da91b)

```sh
git apply LP-IP-craft-Test-2-speed-cumulative.patch
maturin develop --release --locked
python benchmarks/gurobi-gap/test2.py --data "$MIPLIB3" --cases pp08a --arms interval-mir-20 highs gurobi --seconds 15 --repeats 10 --end-to-end
python benchmarks/gurobi-gap/test2.py --data "$MIPLIB3" --cases pp08aCUTS --arms interval-mir-12 highs gurobi --seconds 15 --repeats 10 --end-to-end
python benchmarks/gurobi-gap/test2.py --data "$MIPLIB3" --cases set1ch --arms interval-gmi2 highs gurobi --seconds 15 --repeats 10 --end-to-end
```

The new Rust, Python and worker setting is `lot_sizing_cut_rounds` with a supported range of 0–32. It defaults to 0 and uses the existing presolve switch. For open Test 2 domains, enable `one_sided_mip`. The pp profiles add MIR, with the cap set by `mip_cut_limit`. `set1ch` uses GMI with `mip_cut_rounds=2`. The native solver has no additional numerical dependency.
