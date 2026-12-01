# LP-IP-craft, HiGHS and Gurobi on MILPBench and four project benchmarks

1 December 2026 · Results through the accompanying execution log · Single-thread CPU comparisons · LP-IP-craft 0.34.0, HiGHS 1.16.0 and Gurobi 14.0.0

**LP-IP-craft now matches HiGHS proof coverage on every original in the four MILPBench collections.** It also returned a cheaper 48-hour schedule and a stronger bound in the same call. At 24 hours the latest native schedule ties the HiGHS cost while the native bound remains weaker. Network proof times and ten large transportation bounds remain open. Several results use opt-in structural formulations; the tables describe the timed entry points.

## Official archive scorecard

All 10,142 original LPs in the four priority collections in the comparison plan have a native and a HiGHS outcome. Gurobi used the restricted license included with gurobipy. It admitted 10,127 original models and refused 15 on size. A refusal is excluded from solver-time and proof-rate comparisons between eligible runs. The complete upstream catalog at the pinned revision contains 63 named families and 59,463 listed instances; this campaign measures the four named below. Checksum manifests identify each input, including the 200 knapsacks duplicated inside the Git repository.

| Official benchmark | Inputs | LP-IP-craft proved | HiGHS proved | Gurobi proved / eligible | Result |
|---|---:|---:|---:|---:|---|
| HEM_knapsack | 10,000 | 10,000 | 10,000 | 10,000 / 10,000 | Includes four proved infeasible. Native median 0.558 ms, HiGHS 359.7 ms, Gurobi 12.112 ms. |
| HEM_mik | 90 | 90 | 90 | 90 / 90 | All 90 native runs faster than HiGHS. Medians 0.0232, 2.357 and 0.149 s. |
| fc.data | 20 | 20 | 20 | 20 / 20 | Previously 0/20. Conditional network purchase cuts and an original-coordinate cold start recovered additional proofs. |
| Transportation | 32 | 15 | 15 | 15 / 17 | Previously 8/32. Fifteen large n370 inputs exceeded Gurobi's license limits. Both other solvers proved the same 15 smaller originals. |

The two solvers proved the **same 10,125 originals** within the nominal 15-second proof budget. Both left 17 without proof: the fifteen large n370 transportation problems plus `ran14x18` and `ran16x16`. The latest two network-family runs recovered all six earlier missing proofs. The individual timing and quality comparisons below show which cases still trail HiGHS.

Across the four official collections, LP-IP-craft proved **10,125/10,142**, HiGHS **10,125/10,142**, and Gurobi **10,125/10,127 eligible**. Knapsack accounts for 10,000 of these instances, so the family results give a clearer account of the remaining work.

A proof is counted once per original, in the 15-second end-to-end budget. For numerical MILP arms the original-coordinate point must pass the audit, the solver must close the original gap to the stated tolerance. On fc.60.20.1 the decision tree returned a gap-limit status with the raw native lower bound exactly 487, equal to the checked integer objective 487. The cutoff admitted that objective. On fc.60.20.4 the family call reported a time limit but supplied a raw lower bound equal to the independently checked cost of 442 before 15 seconds. Two independent confirmations reported optimal status. Infeasibility in the four knapsacks has a direct integer certificate. The scorecards keep one-pass proof times, even when a short timing result changes order in repeated rotations. Where neither solver proves optimality the two quantities are the audited incumbent and the reported bound. Models, certificate strength and timer boundaries are documented below.

## Results of the next ten iterations

LP-IP-craft and HiGHS each proved **10,125 of 10,142**, on exactly the same original model files. LP-IP-craft added six proofs since the previous report. Four of its 10,000 knapsack proofs certify infeasibility. Restricted Gurobi proved 10,125 of 10,127 eligible originals; its size limit excluded all 15 n370 cases.

| Official collection | Previous native proofs | New native proofs | HiGHS | Restricted Gurobi |
|---|---:|---:|---:|---:|
| HEM_knapsack | 10,000 | 10,000 / 10,000 | 10,000 | 10,000 / 10,000 |
| HEM_mik | 90 | 90 / 90 | 90 | 90 / 90 |
| fc.data | 18 | 20 / 20 | 20 | 20 / 20 |
| Transportation | 11 | 15 / 32 | 15 | 15 / 17 |

**Proof time still matters.** On the latest full-family single runs, native was faster on 2/20 common directed-network proofs and slower on 18; on transportation it was faster on 6/15 and slower on 9. On all 15 large transportation models native had cheaper plans. Five also had stronger native bounds, while HiGHS had stronger bounds on ten. The native 48 h schedule and its lower bound both beat HiGHS. The January 24 h native schedule matched HiGHS, but its same-run lower bound was 883.63 below the archived reference and 911.09 below the new reference. These are separate remaining performance gaps.

| Project benchmark | Outcome in this round |
|---|---|
| RTS-GMLC unit commitment | Same cold policy at 24 h and 48 h. At 24 h native returned 513,292.29 / 511,120.57 in 28.676 s. At 48 h it returned 1,243,706.67 / 1,226,351.62 in 29.213 s, beating the HiGHS cost/bound of 1,243,863.82 / 1,225,990.69. These are feasible costs and safe lower bounds, not claims of optimality. The 2 h normal application now beats HiGHS across three dates. |
| Disaggregated fixed-charge transport | At 15 s the 6.6 s primal allocation matched or beat both eligible HiGHS endpoints on 10/10 development and 10/10 previously unused seeds; another three comparisons reproduced that behavior. Exact pruning starts and numerical candidate costs are audited separately. Gurobi retained stronger lower bounds. |
| vpm2 | The newly merged release re-proved 13.75. The earlier 20-run comparison remains the timing evidence: it was faster than HiGHS on all ten cold and ten warm pairs. Gurobi remains faster. |
| pp08a, pp08aCUTS, set1ch | Three fresh rotations across the three original inputs and three solvers gave 27/27 checked proofs. Earlier ten-run native medians were 0.310, 0.300 and 0.086 s. The new native / HiGHS medians were 0.316 / 0.843, 0.310 / 0.853 and 0.094 / 0.329 s, respectively. |

The two generated 44-asteroid GTOC12 cases and four PSPLIB controls also passed on the new merged binding. There were 24 audited solver runs across the controls. These controls remain separate from the official MILPBench denominator.

### Transfer and robustness checks

- The fixed-work 30-node network speed trial beat HiGHS on eight of ten per-input medians and the earlier compact solver on all ten. The two remaining cases were `fc.30.50.7` at 0.190 vs 0.145 s and `fc.30.50.8` at 0.572 vs 0.570 s. The separate frozen all-20 family pass is the source for headline proof counts and times.
- The final small transportation rule proved `ran12x21` on seeds 0, 1, 2 and 3 in 11.695, 11.103, 11.717 and 11.206 s. Every call generated its own feasible start. The earlier seed-2 miss remains in the record. The final rules recovered all four original proof deficits and kept all eleven earlier proofs.
- The horizon-specific 48-hour experiment returned a still cheaper audited schedule at 1,236,392.61 and the same certified lower bound of 1,226,351.62 in 28.086 s. The common policy in the main table is the one also tested on the 24-hour and held-out cases.
- On the held-out **February 24-hour** schedule, the frozen common rule returned 1,270,392.70 / 1,254,086.42 in 7.207 s. HiGHS returned 1,262,859.24 / 1,254,917.99 in 30.015 s. Both native endpoints trail on this date. The native call had about 22.8 s of unused wall budget, which makes continued repair after the initial class split a concrete next experiment. This held-out date is additional to the two January scale controls.
- The latest complete directed-network policy reached all 20 objectives. On .4, its independent audit checked the original vector, raw lower bound and elapsed time. Independent support enumeration checked 733 real pair-price rows and 2,160 conditional prices; synthetic checks covered 5,213 inequalities and 3,616 prices on 72 networks. Original-model proof coverage is reproducible even though the earlier broad-pair screen was sensitive to the clock.


The cumulative and incremental solver patches both applied cleanly from their published starting points and produced Git tree `6ff3f991ea18989c07bd20442aa2eacea1b2ea1e`. The release binding SHA-256 is `38e09754a53ec3fd803ec88318b24d096182cea5f9e6efaf3727f2b39a136e3f`. Rust formatting and Clippy with warnings denied passed. The workspace passed 298 tests, the decision-capture configuration passed, and Python passed 479 tests with one skip. The merged binary was also rerun on all 10,000 HEM_knapsack inputs (9,996 exact optima and four exact infeasibilities), all 90 HEM_mik inputs with zero residual and objective disagreement, vpm2, the three lot-sizing controls and all six GTOC12 / PSPLIB controls. Family-specific experiments identify their actual timed binding. No GitHub branch was published.

The authoritative current per-model results are `campaign/review/knapsack-final-scorecard.csv` and `campaign/review/mixed-final-scorecard.csv` in the evidence ZIP. `campaign/ten-rounds/refresh.py` constructs each current panel from a whole frozen policy for its structural cohort. The large-policy developer report and small-policy developer report each preserve the predecessor rows for their other cohort; use the combined scorecard for current comparisons. The earlier 18/20 and 11/32 controlled results are kept under `campaign/ten-rounds/control/`.

### HEM_knapsack

For these multiple subset-sum instances, a bin's independent subset-sum upper bound is inexpensive to compute. The solver groups identical weights and searches for **one assignment of real items to bins** that achieves the overall bound. This equality proves optimality while respecting the shared item constraints. A first version missed six cases. Changing the order of pattern search to preserve scarce weights closed all six. The high-level recognizer falls through to general MIP on unsupported input. A strict reader for this original LP grammar also reduced input time. Both are included in the reproduction kit.

The independent checker parsed each original LP and verified the three engines' recorded binary assignments or negative-capacity rows. Native and Gurobi each recorded 9,996 optimal points and four infeasibilities. HiGHS results are included in the per-instance table. Four infeasibility cases repeated in 31 same-core randomized rotations took a native median of 0.546–0.558 ms, against 0.890–0.904 ms for HiGHS. The full first-pass score was 9,997 native proofs at least as fast as HiGHS and 3 slower, with 0 additional native proofs. These one-shot comparisons include OS scheduling and input overhead. The reference library and Gurobi environment were already loaded. Archive access, cold single-model preparation and solving are timed as documented in the runner. The stock native control was sampled from the Git bundle. It was not rerun over all 10,000 archived LPs.

### HEM_mik

The previous native configuration timed out in all 90 cases. It reached the optimum incumbent in 21, which still left proof work. The new opt-in kernel precomputes values for each row's local integer decisions, proves dominance for the shared integer variables where the conditions hold, then exactly enumerates the remaining common slack. It reconstructs the full original vector and computes the bound in integer arithmetic. Independent Python arithmetic reproduced all 90 answers. A second LP reader rechecked every native vector with residual and objective disagreement both zero.

The native solver kernel took a median 0.000639 s. The longer 0.0232 s median in the table includes reading the LP and creating the model. The median **paired** HiGHS/native time ratio was 113.66. Native was faster on 89 of the 90 one-shot Gurobi pairs. In the two closest cases five repetitions gave native medians of 0.0240 and 0.0291 s and Gurobi medians of 0.0351 and 0.0437 s. The benchmark's general integer upper bounds were preserved throughout.

### Fixed-charge directed networks

The retained baseline for subsequent iterations canonicalizes exact demand, drops arcs that cannot improve a nonnegative-cost optimum, computes a feasible integer flow and separates purchase/flow cuts before invoking the native tree. On the first frozen all-20 pass it proved **13/20** at 15 s. Of the 13 common proofs, HiGHS was faster on 12 and native on one. The median paired native/HiGHS time ratio on these common proofs was 2.50. Gurobi and HiGHS proved the other seven as well. The native-only constructive heuristic by itself improved the previous native incumbent on 19/20 and matched the reference optimum on three. These results distinguish improved solution quality from proof.

| Remaining 60-node case, first frozen profile | Native lower bound | Native checked cost | HiGHS/Gurobi optimum |
|---|---:|---:|---:|
| fc.60.20.1 | 471 | 519 | 487 |
| fc.60.20.2 | 578 | 587 | 584 |
| fc.60.20.3 | 480 | 507 | 493 |
| fc.60.20.4 | 436 | 443 | 442 |
| fc.60.20.6 | 476 | 481 | 480 |
| fc.60.20.7 | 491 | 492 | 492 |
| fc.60.20.8 | 497 | 500 | 500 |

The frozen size-based follow-up used a different policy on larger networks and proved 12/20. One promising pilot proof failed to reproduce. A longer allowance for a stronger primal start proved none of the seven misses. A subsequent 20-case cold iteration with conditional purchase cuts superseded this initial policy on proof count. Both complete records remain available. Its timeout endpoints returned 7–29 ms after the clock, so they describe the final returned quality. No late bound is credited as an in-budget proof.

### Transportation

The first complete frozen policy proved ten original models in-budget, up from eight for stock native. It improved the returned objective on 23/32 and the bound on 24/32 relative to stock, with ties on the rest. Against HiGHS it returned a better incumbent on 17/32, an equal one on 11 and a worse one on four. HiGHS returned a stronger lower bound on 22, and bounds matched on ten. On the ten commonly proved cases native was faster in three single runs. The five HiGHS-only proofs at this stage were `ran8x32`, `ran10x26`, `ran12x12`, `ran12x21` and `ran13x13`.

The five holdouts explicitly listed in the archive are below. Every entry is from that complete first policy run. Lower cost is better for a feasible solution. Higher is better for a lower bound. Bounds are rounded to the nearest cost unit in this display.

| Official holdout | Native cost | HiGHS cost | Native lower bound | HiGHS lower bound |
|---|---:|---:|---:|---:|
| n3701 | 1,301,652 | 1,310,970 | 968,788 | 1,030,879 |
| n3704 | 1,316,740 | 1,327,179 | 978,252 | 1,039,292 |
| n3705 | 1,322,502 | 1,342,540 | 976,449 | 1,043,825 |
| n3707 | 1,284,448 | 1,301,218 | 942,598 | 1,014,108 |
| n3709 | 1,316,424 | 1,324,904 | 966,160 | 1,032,688 |

## Four existing project targets

| Test | Measured LP-IP-craft result | HiGHS | Gurobi | Assessment |
|---|---|---|---|---|
| RTS-GMLC unit commitment, January 12 h | 10/10 cold proofs, 3.231 s median; cost 148,851.671627 | 10/10, 4.962 s | Original input over size limit | Native faster in all ten matched comparisons. Frozen March also passed. |
| vpm2 | 13.75 proved in all ten cold and ten warm runs; 0.791 and 0.729 s medians | 1.446 s cold, 3.259 s warm | 0.137 s cold, 0.156 s warm | Native faster than HiGHS and slower than Gurobi in every pair. |
| ran14x18-disj-8 | At 3 s, ten pairs gave median numerical cost 3,736 and lower bound 3,489.63 | Medians 3,890 and 3,468.06 | Median bound 3,484.86 | Better 3 s primal and dual than HiGHS in all ten pairs. Exact feasibility needs separate checking. Longer-cutoff results below. |
| Lot sizing, pp08a / pp08aCUTS / set1ch | 10/10 each at 0.310 / 0.300 / 0.086 s | 1.108 / 0.980 / 0.302 s | 0.399 / 0.213 / 0.074 s | Native faster than HiGHS on each original; Gurobi leads on pp08aCUTS and set1ch in this matched test. |

### Unit commitment

The source-level application builds conditional ramp and cost envelopes, groups verified interchangeable generators and keeps difficult ramp classes separate. It only accepts a projected solution if it can lift dispatch into original coordinates. For January, the initial 30-second native run returned a schedule costing 153,881.81 with lower bound 145,071.92. Giving native an already optimal schedule also missed proof at 15 s. Selective grouping and stronger envelopes produced a first cold proof in 10.26 s and ultimately a median 3.231 s. The paired median HiGHS/native speed ratio was 1.516 with percentile-bootstrap interval [1.464, 1.620].

On the first frozen holdout, March proved in all three native runs, median 6.439 s versus 9.401 s for HiGHS. The native cost was 228,050.55529 versus HiGHS 228,050.55511, within the stated relative proof tolerance. February regularly found the optimum of 514,728.496206 but failed to prove it at 15 s. Bounded probing then proved it in three fresh runs of 7.283, 7.306 and 8.349 s. The original HiGHS median was 8.830 s. This is post-holdout tuning. The same new option also proved January and March in subsequent single runs.

At the 30 s scale test on January, HiGHS returned a cost/bound of 513,292.29 / 512,004.20 at 24 h and 1,243,863.82 / 1,225,990.69 at 48 h. A corrected native proof-only arm returned bounds of 511,253.26 and 1,225,228.22, respectively. The initial native 24 h measurement imposed an unintended 15 s kernel limit; it is retained in the log and excluded from the 30 s comparison. Elapsed time at cooperative solver return can slightly exceed 30 s for either reference endpoint. The restricted Gurobi proved the original 2 h case in five repeats (0.240 s median); its license refused all three original 12 h models.

### Production planning and lot sizing

The VPM experiment traced a 371-column coupled subproblem inside the 378-column original. Pricing shared capacity and solving the small local production DPs replaced a bound of 13.50 with a certificate on the quarter-unit objective lattice at 13.75. The compiled opt-in search passed random tiny enumerations, a shuffled anonymous input and a cost perturbation with a different optimum of 14.00. The control's warm incumbent did not prove the original in 15 s. Gurobi still has a sizeable speed advantage here.

Lot sizing retained fewer binding cuts with zero dual price and used cheaper checked one-sided dual evaluation. Exact rational replay covered 2,304 tree bounds and checked 2,321 added structural inequalities. All 150 original solver runs across five arms were feasible and optimal at the tested tolerance. The native gains were 182 ms, 57 ms and 52 ms versus the previous respective native medians. A follow-up `set1ch` path formulation proved the original objective in all ten runs at 62.6 ms median; it used a different exact formulation and was timed separately from the three-solver rotations. Deleting either equality-equivalent supplied row family slowed `pp08aCUTS`.

### Dedicated disaggregated transportation

This MPS contains additional original decimal side rows absent in the official MILPBench `ran14x18`. At different search seeds, the native heuristic generated costs of 3,736, 3,735 and 3,714, each passing the usual 10⁻⁷ original-coordinate feasibility audit. An independent exact rational check on the printed MPS found 13 violated rows in the 3,714 point, with largest violation 0.0000000179. The fixed shipping support is a forest, so its balances determine the flows uniquely. That same support cannot be repaired to yield the exact 3,714 point. The solver keeps a separate exact cutoff for pruning. A native 3,909 support passed both the decimal and solver-side exact checks. A numerically accepted improvement over a reference incumbent is a distinct result from an exact smaller optimum.

## What explains the remaining reference advantage?

HiGHS 1.16.0 builds a root LP, applies rounding and shifting, separates implied bounds, cliques and several classes of general cuts, reoptimizes, and can restart after a substantial reduction in active integer columns. It ages its cut pool and propagates objective, row and conflict restrictions. These are mechanisms visible in the pinned code. A timing difference alone cannot attribute a particular win to one of them. The campaign also ran controlled reference diagnostics. [Root controller](https://github.com/ERGO-Code/HiGHS/blob/f3f113d230429a8c0014b12ab0dd1a3847e58c55/highs/mip/HighsMipSolverData.cpp#L2047) · [Separation](https://github.com/ERGO-Code/HiGHS/blob/f3f113d230429a8c0014b12ab0dd1a3847e58c55/highs/mip/HighsSeparation.cpp#L39) · [Cut-pool management](https://github.com/ERGO-Code/HiGHS/blob/f3f113d230429a8c0014b12ab0dd1a3847e58c55/highs/mip/HighsCutPool.cpp#L162)

On `fc.30.50.1`, the HiGHS root experiment found cost 307 and bound 298. Gurobi proved 307 at the root and reported 13 MIR, 11 flow-cover and nine network cuts among others. With all Gurobi cuts disabled, solving the same model took 7,218 nodes. Disabling HiGHS presolve still produced a 15-node proof in a separate run. On MIK and multiple subset sum the measured native gain came from deriving a tight, checkable structural bound directly. On the remaining networks, finding a cheap design often leaves many cheaper fractional designs in the relaxation.

## Additional measured follow-ups

| Follow-up | Cold result on original models | Decision |
|---|---|---|
| Conditional purchase cuts for fc.data | 17/20 in a new frozen full-family pass, up from 13/20. It retained all earlier proofs and added `fc.60.20.3`, `.6`, `.7` and `.8`. The 17 common proofs were all slower than the corresponding HiGHS proof, median native/HiGHS ratio 3.11. | Use the uniform three-vertex policy for proof coverage. Native still missed `.1` (cost/lower bound 494/477 versus 487), `.2` (668/568 versus 584), and `.4` (459/429 versus 442). Every native returned vector had exactly zero residual under independent re-evaluation. Preserve the earlier profile for its different timeout results. |
| More network flow variables per destination | On `fc.60.20.1/.7/.8` the stronger root relaxation gained 7.1–21.8 objective units. The original 5–8 ms root LP took 1.63–4.40 s after disaggregation. At 15 s the two tested final lower bounds were 453 and 445, weaker than the earlier 471 and 491. | Reject the dense formulation for these models. Exhaustive controls covered 960 opening supports and 216 feasible lifts. Further branches need a faster reoptimization method to exploit this root improvement. |
| Large transportation endpoint bounds | A single eligibility rule enabled exact endpoint pricing above 1,000 arcs. On the 15 eligible cases, the lower bound rose by 31,192–47,275 units over the first complete policy, median gain 39,910. Fourteen incumbents were retained and one improved. | Keep the strengthened policy. The remaining deficits against HiGHS were 19,252–38,362. On the five named holdouts the improved native lower bounds were 1,002,234 / 1,019,046 / 1,013,928 / 980,161 / 1,013,435, in the table's order. Exact pricing certificates and original-coordinate vectors are in the ZIP. |
| Small transportation endpoint cuts | A frozen arm was run on all 17 smaller models. It proved nine. The existing policy proved ten; none of the five missing HiGHS proofs was recovered. | Keep the prior small-instance policy. Conditional lifting also recovered zero of the five missing proofs. An independent replay checked 22 witness vectors, 38 partition bounds, 372 conditional opening fixings and 120 cuts. |
| Dedicated disaggregated transportation, 15 s | Across ten rotations native median returned cost/bound 3,736 / 3,522.30; HiGHS 3,748 / 3,495.77; Gurobi 3,736 / 3,546.80. The three-second Gurobi median numerical cost was 3,742. All ten native 15 s **pruning starts** passed the exact decimal replay; the cheaper separate numerical incumbents have their own audit. | Native leads HiGHS in both aggregate measures; per-seed comparisons are available in the raw data. The retained queued-node basis reuse improved the bound in fixed-primal ablations. One Gurobi seed returned a final candidate outside the strict 10⁻⁷ audit; its earlier in-budget checked callback point is retained and the original rejection is logged. |
| Long-horizon UC in one 30 s application call | At 24 h, native returned 518,516.03 / 511,174.76 in 29.848 s. At 48 h it returned 1,686,752.75 / 1,225,228.22 in 29.732 s. Each original schedule passed independent dispatch and feasibility checks. | The feasible start and lower bound now come from the same timed call. HiGHS still returns better incumbents and bounds on both horizons. On January 12 h, HiGHS also solves the native-derived compact formulation in a separate diagnostic of 2.552 s. The native application win recorded above uses HiGHS on the original input. |

On the 48-hour UC input, the code accepted a projected schedule as a numerical candidate. The exact-cutoff verifier hit its model-size guard before doing any reconstruction. It therefore could not prune with that incumbent. The grouped root also consumed 16,949 pivots, approximately 5.5 seconds. These observations separate the cost of obtaining a bound from the cost of certifying an incumbent.

A separate 48-hour cold trajectory-DP experiment returned a 1,284,054.94 schedule; it found that point at 15.74 s and finished in 16.85 s. Its first checked point arrived at 7.26 s. Re-reading the unmodified MPS independently verified all 44,544 columns and 42,899 rows, with maximum residual 2.28 × 10⁻¹² and zero integrality error. This brings the measured primal deficit relative to HiGHS's 30 s incumbent down to about 3.23%. The pilot did not return a certified lower bound. Its time and incumbent must not be combined with the independent bound-only run.

**The retained fc.data score then rose to 18/20.** The uniform policy uses the previous constructive start on networks below 50 vertices and a Rust residual arc-exchange start for larger networks. Setup and search both count toward the 15 s cap. On a fresh all-20 pass, it kept every earlier proof and closed `fc.60.20.2` at cost 584 in 10.317 s. The two remaining instances were `fc.60.20.1` (cost 491, bound 478 against optimum 487) and `fc.60.20.4` (445, 435 against 442). Independent original-model replay gave zero residual on every returned point. HiGHS proved each of the 18 common cases faster, with median paired native/HiGHS time ratio 3.19. The table at the top uses this frozen 18-proof run.

A later **fixed 30 s trajectory-and-repair arm** returned both endpoints in each call. On 24 h it reported cost 517,460.70 and lower bound 509,973.82 in 29.42 s. On 48 h it reported 1,273,168.47 and 1,224,605.95 in 29.44 s. The feasible-cost deficits to HiGHS's corresponding 30 s results were 0.81% and 2.36%. The original feasibility residuals were below 10⁻⁷. This arm yields better incumbents and weaker bounds than the prior native long-horizon application. All four endpoints are kept with the solver invocation that produced them.

The opt-in `large_rational_witness` change now certifies complete 24/48-hour starts in both the original and projected spaces. Independent exact arithmetic replayed the rows, domains and outward objective bound. In one matched 48 h, 30 s run, switching it on gave the same incumbent 1,686,752.75 and the same lower bound 1,225,229.21. The exact-cutoff computation took 24.1 ms and did not prune a node in this pair. This change resolves a correctness-preserving admission limit. It earns no claimed timing gain on that experiment.

A fresh cross-family check ran two generated **44-asteroid GTOC12** seeds and four original PSPLIB cases using the established solver entry points. All 24 runs across four arms produced audited proofs. On GTOC12 seeds 12 and 37, the final integrated native times were 0.748 and 1.986 s, compared with 4.322 and 6.664 s for HiGHS and 0.619 and 1.116 s for Gurobi. The native node counts agreed with the prior native build on all six cases. The generated GTOC12 subproblem refines fixed routes from global search. The original Gurobi benchmark was contributed by Steffen Limmer of Honda Research. The six cases are preselected regression examples, separate from the historical schedules and the 10,142 official MILPBench LPs. [Original fcmaes GTOC12 example](https://github.com/dietmarwo/fast-cma-es/blob/4d97e4930010dd465b274afbab2980cacbe68a58/examples/gtoc12/gtoc12.py#L2)

**Speed of the ten 30-node fc.data proofs.** A subsequent compact implementation cached native Rust residual-flow operations and tested a cheaper cut-selection and probing policy. In three fresh rotations on the same core, all three arms proved all ten originals each time. Median elapsed times were 1.008 s for the compact candidate, 1.646 s for the previous native policy and 0.830 s for HiGHS. The candidate beat the previous policy in 24/30 pairs and HiGHS in 5/30. The median paired native/HiGHS ratio was 1.276; native was faster on 2/10 per-instance medians. This narrower speed experiment is reported separately from the complete 20-model proof panel; it does not change the number of proved originals.

**The final transportation follow-up reached 11/32 proofs.** A stronger but more expensive small-instance policy combined endpoint capacity and flow-cover cuts with bounded strong branching and a two-node dive. It proved all ten earlier successes plus `ran12x12` at cost 2,291 with native lower bound 2,290.999999999925. The frozen case took 12.164 s and three additional cold runs took 11.928–12.030 s. All seventeen smaller models were rerun under one rule, including the easy ones; the fifteen large models kept their previously confirmed exact-pricing policy. An independent replay checked 1,240 endpoint cuts and the original coordinates of all seventeen small results. This panel established the 11-proof result before testing a cheaper policy on the smallest cases.

In the first all-small pass, HiGHS solved every one of the eleven common proofs faster, with a median paired native/HiGHS time ratio of 2.81. The heuristic allocation alone took about 0.85 s on some trivial inputs. Relative to HiGHS, native returned cheaper/equal/more expensive incumbents on 17/12/3 cases. On `ran8x32` its cost worsened from 5,277 to 5,302 against the previous native policy. The four remaining missing proofs were `ran10x26` (4,281 / 4,208.18), `ran12x21` (3,684 / 3,572.65), `ran13x13` (3,252 / 3,209.17) and `ran8x32` (5,302 / 5,233.74). Each pair gives the native incumbent and lower bound.

On the full 32-model, 11-proof panel, native's returned lower bound was stronger/tied/weaker than HiGHS on 1/11/20 cases. Against the 17 Gurobi-eligible calls, native's objective was better/tied/worse on 2/12/3, and its bound was better/tied/weaker on 0/11/6. Relative to stock native, the new 32-model policy improved/tied/worsened the audited incumbent on 22/9/1 and the lower bound on 24/8/0.


**The small-instance follow-up removed a setup cost and retained all eleven proofs.** Fewer than 100 shipping arcs now trigger the stock tree immediately. On a fresh full run of the 17 smaller models, this cut three proof times from approximately 0.85 s each to 17.6 ms on `bal8x12`, 1.05 ms on `bk4x3` and 4.00 ms on `gr4x6`. Each beat HiGHS in this pass. The other eight shared transportation proofs remained slower. The median paired native/HiGHS time ratio on shared proofs fell from 2.81 to 1.95. The policy proved `ran12x12` in 11.478 s; five cold runs of that proof profile ranged from 11.478 to 12.164 s. All seventeen calls ended within 15 s. An independent replay checked 1,170 added cuts and every original-model point. The 11-proof scorecard used this fresh run and the fifteen original unchanged large-instance records. It preserves the primal and dual win/tie/loss counts above.

The latest native cost / bound at 15 s on the four remaining smaller transportation proofs was 4,281 / 4,209.90 on `ran10x26`, 3,684 / 3,574.08 on `ran12x21`, 3,252 / 3,211.35 on `ran13x13`, and 5,302 / 5,234.38 on `ran8x32`. The first three native proof times above include model recognition and setup. A separate consolidated-entry smoke test also ran the large `n3700` model in 14.959 s including dispatch, returning audited cost 1,318,124 and lower bound 1,018,289.06. The full set of fifteen large results still uses the original timed large-instance driver.

## Reproducibility and scope

- Six implementation assignments used GPT-6.2 Sol at maximum reasoning effort. Runs used the same AMD EPYC 9V45 host with one pinned CPU per timed solve. The all-archive sweeps used separate cores and one run per instance. Repeated comparisons rotated arm order on the same core where recorded. Wall-clock timing includes solver-appropriate input parsing and setup. Model-specific reports detail reference initialization, callback clocks and post-run audit costs.
- An independent HiGHS parser loaded the original mixed LPs, verified names, integrality, bounds, row activities and objective, and rechecked all 411 available stock/reference points from 426 attempts. The largest original residual was 3.574 × 10⁻⁸. The independently replayed MIK arm had zero residual on 90 points. FC and transportation candidate vectors are provided. Native structural proof code uses no external solver on the cold production path. External solvers supplied reference results and the explicitly labeled common warm start.
- The cumulative solver patch reproduced the same Git tree on a clean copy of public LP-IP-craft commit `7a4c4e3f51a3bb217105566e82fb1657d992c444`. The ZIP includes source, family configurations, input hashes, solve records, scorecards and replay programs. The UC and network applications are explicit opt-in drivers. Timings belong to the recorded family builds. The merged release passed formatting, Clippy with warnings denied, Rust workspace and decision-capture tests, Python tests (479 passed, one skipped) and cross-family smoke checks. All work was local; no GitHub branch was published.
- The previous J30/J60 results were replayed as regression evidence. The archived 480-case native/HiGHS proof counts were 429/387 on J30 and 366/358 on J60. The updated 192-case J60 holdout gave 155/145. The tiny GTOC12 schedule oracle also passed across four formulations. These results do not establish fresh all-instance parity for those separate benchmark suites.
- Published sources include the archived instance generators/authors listed in each collection's metadata. [MILPBench catalog](https://github.com/thuiar/MILPBench/tree/9379501f1edee74ee323489e2846b9e172823ff9) · [Gurobi size-limited license](https://support.gurobi.com/hc/en-us/articles/360051597492-How-do-I-resolve-a-Model-too-large-for-size-limited-Gurobi-license-error) · [MIPLIB 3 inputs](https://github.com/coin-or-tools/Data-Miplib3/tree/36c786b3274f75d9a0062471589813b92d3da91b) · [PGLib-UC](https://github.com/power-grid-lib/pglib-uc/tree/39a7f38cf4703de92f0291f0c873c2e98c789301)
