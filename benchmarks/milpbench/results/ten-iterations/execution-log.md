# Ten executed LP-IP-craft improvement iterations

1 December 2026 · One thread per solve · 15-second original MILP comparison and 30-second long scheduling controls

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

## 1. Price the full shipment quantity on both ends of each arc

**Question.** Can a transportation relaxation say which exact flows are still possible below a cold native incumbent? The preceding endpoint formulation matched fewer aspects of the two ends' choices. For an original arc with integral natural capacity, the new solver splits the cost separately for every possible integer shipment. Each endpoint uses a dynamic program to meet its entire supply or demand. Copies that agree on the shipment pay the original cost. A conditional price above the audited incumbent excludes that quantity from any improving integral solution. For fixed openings, these pure transportation problems admit an integral optimal flow. Recognition excludes unsupported side rows, nonintegral data and inappropriate capacities.

**Measured decision.** The first frozen threshold rule proved 14 of 17 small originals. It kept the eleven previous proofs and added `ran8x32` at 5,247, `ran10x26` at 4,270 and `ran13x13` at 3,252. Their frozen times were 7.724, 13.603 and 5.540 s. All three reproduced on fresh seeds 1 and 2, including the slowest `ran10x26` proof at 14.535 s. An independent integer replay checked 20,603 removed states and 901 added cuts across the frozen panel. The 15 large n370 cases use a different policy. The next round targets the last small case proved by HiGHS. Evidence is in `campaign/transport/small-master/raw/frozen-17.jsonl`, `replay-17.jsonl` and `fresh-seeds.jsonl`.

## 2. Turn a good ran12x21 root bound into a proof

Four predeclared timing profiles tested shorter sweeps, longer pricing, a longer primal start, and more pricing with less tree work. The price-only bound plateaued at 3,623.20996. Giving the initializer three seconds recovered the original optimum cost 3,664 in three fresh runs. Final bounds were 3,647.38, 3,650.69 and 3,638.57. The same allocation lost the `ran10x26` proof, returning 4,281 / 4,266.25, so it was rejected as a universal choice. The eight runs, including transfer cases, have original points and exact replay files in `campaign/transport/quantity-timing/`.

The next implementation reran native primal search on surviving arcs and repriced after the improved incumbent. Exact configurations on 2×2 cycles coupled four quantities. A structural gate applied the extra work when at least 100 arcs remained active and the priced gap was at least 1.25%. The development proof reached 3,664 in 11.643 s. A separately frozen full 17-instance pass proved 15/17, matching HiGHS proof coverage. The two unproved originals, `ran14x18` and `ran16x16`, also time out in the baseline HiGHS pass. The dedicated MPS with decimal side rows is measured in iteration 10. Evidence is in `campaign/transport/small-master/raw/frozen-followup-17.jsonl`, including complete original vectors. The overall 32-instance table retains every large input.

The first gated rule missed the 15 s proof on seed 2 (3,675 / 3,654.72). A conditional alternate search on the surviving graph recovered 3,664 and proved it in 11.717 s. This retry is triggered only if the first search does not improve the in-run incumbent. The final seed-0 whole-family run with this rule again proved 15/17; the times on the four recovered cases were 13.468, 11.695, 1.415 and 7.307 s on `ran10x26`, `ran12x21`, `ran13x13` and `ran8x32`, respectively. The evidence includes the earlier miss and every cost of retrying, plus the full frozen tables for each arm. The price/cycle replay on the first gated family pass checked 23,231 price deletions, 400 further cycle deletions, 217 rectangle witnesses and 901 endpoint cuts.

## 3. Close fc.60.20.1 and check transfer

The cold decision search used exact demand-purchase propagation and a generic high-arc-cost gate. On the qualified 60-node model that gate compared the incumbent with the high-cost band, checked the price against total demand and required at least a quarter of reachable arcs to be removable. A strict integer cutoff, near-incumbent restart, and lower-bound checks were charged to the same 15 s. The frozen all-20 pass proved 19 original models, up from 18. The new proof was 487 / 487 at 11.424 s. The tree's raw lower bound was exactly 487; its termination status was `gap_limit`. Three other cold runs closed it at 10.943, 10.982 and 11.074 s. The separate fc.60.20.5 test retained objective 414. Every one of the 20 full original vectors independently replayed with zero residual and zero objective disagreement. Evidence is in `campaign/fc-decision/evidence/` and `campaign/ten-rounds/evidence/fc.data-audit.json`.

## 4. Separate pairs of purchase decisions on fc.60.20.4

The first pair-pricing test improved the matched incumbent/bound from 443 / 437 to 443 / 439. On the untouched transfer case `fc.60.20.8` it kept the proof of 500 and reduced elapsed time from 6.796 to 4.933 s. Broader pair pricing increased the development root bound from 387.425 to 392.273 and reached 442 / 441 in 14.925 s. The cheaper original-design incumbent at 442 is independently feasible. The pair separator's local costs are checked by enumerating supports.

On the latest combined binding, one broad-pair run returned a raw lower bound of 442.0 and a matching original incumbent at 14.925 s. Three independent repetitions on another core returned 443 / 440 instead. Timing affects how much local search completes before the tree. A direct-tree profile also reached 442 / 442 in 14.777 s in development. The frozen-family decision and its repeat evidence determine whether to credit a family-level improvement; none of the stand-alone successes is substituted into the family pass. Evidence is in `campaign/fc-decision/post-checkpoint/` and `campaign/ten-rounds/evidence/fc-*-combined.jsonl` and `fc-4-wide-repeat-*.jsonl`.

The final combined-build full-family pass used the direct pair search under a predeclared structural gate. It proved **all twenty** originals in budget. On .4, the exact original cost and the raw native lower bound were both 442 in 14.927 s. The native status was `time_limit`; the two independent combined-build direct-tree confirmations terminated `optimal` in 14.887 and 14.761 s. On .1 the final family time was 9.176 s. The profile kept the previously passing .8 and other 18 models. The full-family cases used to score this round are in `campaign/fc-decision/post-checkpoint/evidence/combined-family-20.jsonl`. The three unsuccessful broad-pair repetitions remain in the evidence. They tested a different tree policy.

## 5. Reduce proof time on the 30-node directed networks

The profiler found substantial work in node LP factorization, basis updates and pricing. The Rust change allows a lattice-aware bound check inside simplex when the mixed-integer objective is known to be integral and pruning is enabled. An approximate screen can trigger a check; pruning requires an outward-safe verified bound. A second exact reduction excludes expensive arcs when the network cannot supply demand with an affordable support containing that arc. Exhaustive controls examined 14,072 supports, 250 feasible within budget, 90 implication rows, 104 forced choices, 42 exclusions and six unsupported inputs.

In the first frozen three-way rotation, all 90 runs proved and audited their original objectives. Pooled medians were 0.846 s for the candidate, 1.111 s for the previous compact arm and 0.869 s for HiGHS. Native won four of ten per-input medians in that pass. A new root-bound screen reduced `fc.30.50.7` from 24,861 to 8,340 pivots and 0.567 to 0.316 s in the next experiment. HiGHS still took about 0.152 s. The new structural selector and its three-way confirmation are recorded in `campaign/fc-speed-next/evidence/confirmation-adaptive.jsonl`. This timing study keeps the full original-family proof result separate from the three-way 30-node experiment.

The adaptive follow-up completed all 120 runs with valid original proofs. The pooled medians were 0.647 s adaptive, 0.801 s fixed lattice-cutoff, 1.091 s compact, and 0.814 s HiGHS. On paired per-case medians the adaptive solver was faster on six of ten. The smallest unresolved timing was .6 at 1.414 vs 1.401 s; .7 still took 0.330 vs 0.161 s. The final 2,048-attempt residual exchange policy subsequently won eight of ten per-input medians and stayed within 5% on nine. Its 120/120 confirmation and all 330 original-coordinate confirmation witnesses passed. A separate verification recomputed 96 real simplex cutoff duals, including 56 that closed only after lattice rounding. The two remaining medians are shown in the per-input table below.

## 6. Improve the lower bounds on n370 transportation

A stabilized pricing scheme joined a source and destination to account for interactions missing from separate endpoint bounds. The first full pass improved 12/15 lower bounds with median gain 663.34 and kept all earlier incumbent costs. It weakened three bounds; the largest observed loss was about 2,382 on `n3702`. Pairing a second destination gave about 181 extra units on the development case. The next policy first recomputed the previous endpoint certificate in the same invocation, then spent the remaining time on paired pricing. It keeps the strongest valid certificate actually produced before return. On `n3702` it reached 1,036,021.62 against HiGHS 1,031,749.34. On `n370b` it reached 1,060,666.50 against 1,056,674.50. All comparisons retain a feasible original transportation plan. The fresh complete pass and integer replays are in `campaign/transport/large-bound-next/raw/`.

In the frozen full 15-case protected run every checked incumbent stayed unchanged, every exact bound improved, and every call finished in 14.905–14.909 s. Gains over the prior native bounds ranged from 2,946 to 43,306, median 4,498.49. Native now returned both a cheaper plan and a stronger lower bound on five inputs: n3701, n3702, n3706, n370a and n370b. The other ten still have weaker bounds. All 15 archived HiGHS calls returned in 15.006–15.159 s under the nominal 15 s limit; retaining those endpoints favors HiGHS in this comparison. A second same-core comparison that actually returned within 15 seconds confirmed both native advantages on n370b. The combined scorecard uses the latest 15 large results and the latest 17 small results. The individual implementation reports also keep their earlier control rows.

## 7. Improve both endpoints in one 48-hour scheduling run

The native application derived energy and reserve prices from its own grouped root and evaluated each generator's commitment, ramp, dispatch and startup trajectory. The first separate price computation yielded 1,226,351.62 in 7.406 s. Stabilized price search raised the bound to 1,226,661.64 in 23.166 s. Post-run validation independently re-read the original MPS, reconstructed all priced rows, and solved 39 local original-form generator MIPs. Their minima exceeded or equalled the corresponding native local lower bounds in every class. The 39 classes represent 73 units. Separate exact decimal and binary64 replays document the coefficient convention. The post-run reference computation supplies no price or warm start to native.

A same-clock selector-and-redispatch policy found a checked cost of 1,243,706.67 and a lower bound of 1,226,351.62 in 24.486 s. A separate cold run reproduced both in 24.581 s. The original 30 s HiGHS comparison returned 1,243,863.82 and 1,225,990.69; two new HiGHS repetitions reproduced both. Thus the repeated native arm was better on both endpoints at this horizon. A later two-round restricted trajectory choice found 1,237,018.75 with the same lower bound in 28.087 s. A separate 48-hour repair variant reduced the cost further to 1,236,392.61, with a lower bound of 1,226,351.62 in 28.086 s. The shared policy selected for both horizons in iteration 8 uses a different feasible schedule. Each row stores the clock, original witness and certificate together. Evidence is in `campaign/uc-price/evidence/`, `campaign/uc-primal-next/evidence/` and `campaign/review/uc-*-price-block-audit.json`.

## 8. Reduce the 24-hour schedule and proof gaps

Applying the same native pricing and selector equations at 24 h improved the original schedule to 514,018.85 in 23.772 s. Two rounds of route selection gave 513,966.43 and a lower bound of 511,120.57 in 28.043 s. Six exact commitment-count disjunctions, tested in a separate bound experiment, raised the best price bound from 511,165.43 to 511,176.52; both sides of the winning disjunction replayed. A projected repair found a lower-cost projected commitment whose lift paid 4,027.99 more in startup costs. This exposed a specific opportunity to preserve original startup choices on blocks that already have a legal discrete schedule.

The archived 30 s HiGHS arm returned cost 513,292.29 and lower bound 512,004.20. Two fresh reference runs reproduced that cost with the slightly stronger bound 512,031.65. The HiGHS host calls returned 11–47 ms beyond the requested 30 s, and the log marks these as final returned endpoints. The claimed native results here completed within budget. Bound-only experiments and feasible-only schedules keep their separate rows. Original points, alternate repair variants and comparison clocks are in the same experiment directories as iteration 7.

A subsequent rule detected the mixed generator class responsible for the startup-cost lift and split it into original units inside the same deadline. The frozen rule returned **513,292.293950583** at 24 h, matching HiGHS, with lower bound **511,120.565121428** in **28.676 s**. At 48 h the identical rule returned **1,243,706.6662191642** and **1,226,351.6225370758** in **29.213 s**, better than both original and repeated HiGHS endpoints. The original 24/48 h costs independently replayed with integral commitments and maximum original numeric residual below 2 × 10⁻¹². Comparing same-call endpoints at 24 h, the remaining lower-bound deficit is **883.63** against the original run and **911.09** against the stronger fresh reference. Using a separate pricing run's bound here would give an inaccurate comparison. Raw outputs with `v11` in their names record the retained rule.

Testing additional sparse per-unit price rows gave a useful negative result. Dense conditional cuts consumed the available root time. Three six-hour rows raised the projected root from 509,973.82 to 509,991.68; six rescaled broader rows raised it to 511,165.70, but only four tree nodes completed. Neither variant beat the independently replayed 511,176.52 disjunction within 30 s. The independent standalone decimal replay of the best 48 h price vector established 1,226,661.63635, compared with 1,226,661.63590 on the parsed binary64 coefficients.

## 9. Route short horizons through a checked formulation

The original two-hour native profile took 3.259 s at the median against HiGHS at 1.111 s. Testing the existing exact two-hour trajectory hull with twelve solver profiles identified bounded strong probing and four-node dives. The frozen policy was faster than HiGHS in every one of 13 fresh paired cold runs across January (seven), February and March (three each). Median native / HiGHS / Gurobi times in seconds were 0.917 / 1.111 / 0.199, 0.289 / 0.609 / 0.056, and 0.293 / 0.584 / 0.062. All 39 original schedules re-evaluated independently; maximum row residual was 3.64 × 10⁻¹².

The standard opt-in UC application now routes eligible two-hour inputs through this exact hull, and four-hour inputs through the checked projection with an original fallback. Fresh CLI results were 0.937, 0.285 and 0.298 s at two hours and 0.198 s at four hours, versus 1.101, 0.672, 0.585 and 0.531 s for HiGHS. Simulated unrecognized two-hour structure and four-hour lift failure exercised the fallback. Preserved 1/8/12-hour paths, large-horizon dispatch and clean application-patch replay were checked. See `campaign/short-uc/rollout.md`, the two independent confirmation panels and the separate application patch.

## 10. Validate dedicated transportation results with new seeds

On the disaggregated 504-column MPS, the earlier 2.9 s primal allocation lost two of ten checked incumbent comparisons at the 15 s cutoff. A 4.8 s allocation matched or improved nine of ten incumbent comparisons while retaining all ten lower-bound wins. The 6.6 s allocation matched or improved both HiGHS endpoints on all ten development seeds. The frozen 6.6 s policy then repeated this on ten previously unused seeds with native, HiGHS and restricted Gurobi rotated on the same core. The native holdout medians were a checked cost of 3,724.5 and lower bound of 3,517.88. The cost median averages integral costs observed in separate runs. All ten numerical points pass the original-row tolerance. All ten distinct pruning starts pass an exact check against the printed coefficients. A numerical candidate can still violate a printed decimal strictly; numerical incumbents are not used as exact pruning certificates.

Gurobi retained stronger lower bounds on all nine in-budget holdout pairs. Its seed-11 call returned at 15.017 s and remains explicitly late. A further selection of the original hard seeds and seed 11 repeated the comparison. The original three-second policy already matched or improved both endpoints on all ten matched HiGHS runs and is retained at that cutoff. See `campaign/dedicated-followup/paired-seeds.csv`, `verified.json` and `evidence/reconfirmation/`. The qualification also recompiles the merged solver and rechecks the knapsack, scheduling and VPM controls.


In the additional recheck, the 6.6 s allocation again matched or improved both HiGHS endpoints on seeds 3, 5 and 11. Both solvers returned within 15 s in all three fresh comparisons. The Gurobi repeat on seed 11 was also timely and supplied a valid bound and point; its earlier deadline overrun remains visible.

### Transfer and robustness checks

- The fixed-work 30-node network speed trial beat HiGHS on eight of ten per-input medians and the earlier compact solver on all ten. The two remaining cases were `fc.30.50.7` at 0.190 vs 0.145 s and `fc.30.50.8` at 0.572 vs 0.570 s. The separate frozen all-20 family pass is the source for headline proof counts and times.
- The final small transportation rule proved `ran12x21` on seeds 0, 1, 2 and 3 in 11.695, 11.103, 11.717 and 11.206 s. Every call generated its own feasible start. The earlier seed-2 miss remains in the record. The final rules recovered all four original proof deficits and kept all eleven earlier proofs.
- The horizon-specific 48-hour experiment returned a still cheaper audited schedule at 1,236,392.61 and the same certified lower bound of 1,226,351.62 in 28.086 s. The common policy in the main table is the one also tested on the 24-hour and held-out cases.
- On the held-out **February 24-hour** schedule, the frozen common rule returned 1,270,392.70 / 1,254,086.42 in 7.207 s. HiGHS returned 1,262,859.24 / 1,254,917.99 in 30.015 s. Both native endpoints trail on this date. The native call had about 22.8 s of unused wall budget, which makes continued repair after the initial class split a concrete next experiment. This held-out date is additional to the two January scale controls.
- The latest complete directed-network policy reached all 20 objectives. On .4, its independent audit checked the original vector, raw lower bound and elapsed time. Independent support enumeration checked 733 real pair-price rows and 2,160 conditional prices; synthetic checks covered 5,213 inequalities and 3,616 prices on 72 networks. Original-model proof coverage is reproducible even though the earlier broad-pair screen was sensitive to the clock.

## The ten 30-node networks in the last independent timing rotation

All 120 solver calls proved their original objectives. Times below are the medians of three cold runs on the same core in seconds, with randomized case and solver order. The full 20-network proof scorecard uses its independently frozen selector. This smaller study times the latest speed changes.

| Case | Previous compact | Adaptive root policy | 2,048-exchange policy | HiGHS |
|---|---:|---:|---:|---:|
| `fc.30.50.1` | 1.176 | 0.630 | 0.692 | 0.931 |
| `fc.30.50.2` | 1.813 | 0.772 | 0.985 | 1.481 |
| `fc.30.50.3` | 2.324 | 1.331 | 1.080 | 1.094 |
| `fc.30.50.4` | 1.984 | 0.569 | 0.766 | 1.256 |
| `fc.30.50.5` | 0.509 | 0.366 | 0.235 | 0.652 |
| `fc.30.50.6` | 2.510 | 1.412 | 1.125 | 1.359 |
| `fc.30.50.7` | 0.546 | 0.319 | 0.190 | 0.145 |
| `fc.30.50.8` | 0.876 | 0.647 | 0.572 | 0.570 |
| `fc.30.50.9` | 1.333 | 0.586 | 0.483 | 0.778 |
| `fc.30.50.10` | 0.239 | 0.265 | 0.183 | 0.202 |

The 2,048-exchange policy won 8/10 per-instance median comparisons against HiGHS. Slower cases were `fc.30.50.7` (0.190 vs 0.145 s), `fc.30.50.8` (0.572 vs 0.570 s). The search stops after a fixed number of exchange attempts, making its work budget reproducible.

## Reproduction and validation

The cumulative and incremental solver patches both applied cleanly from their published starting points and produced Git tree `6ff3f991ea18989c07bd20442aa2eacea1b2ea1e`. The release binding SHA-256 is `38e09754a53ec3fd803ec88318b24d096182cea5f9e6efaf3727f2b39a136e3f`. Rust formatting and Clippy with warnings denied passed. The workspace passed 298 tests, the decision-capture configuration passed, and Python passed 479 tests with one skip. The merged binary was also rerun on all 10,000 HEM_knapsack inputs (9,996 exact optima and four exact infeasibilities), all 90 HEM_mik inputs with zero residual and objective disagreement, vpm2, the three lot-sizing controls and all six GTOC12 / PSPLIB controls. Family-specific experiments identify their actual timed binding. No GitHub branch was published.

The authoritative current per-model results are `campaign/review/knapsack-final-scorecard.csv` and `campaign/review/mixed-final-scorecard.csv` in the evidence ZIP. `campaign/ten-rounds/refresh.py` constructs each current panel from a whole frozen policy for its structural cohort. The large-policy developer report and small-policy developer report each preserve the predecessor rows for their other cohort; use the combined scorecard for current comparisons. The earlier 18/20 and 11/32 controlled results are kept under `campaign/ten-rounds/control/`.
