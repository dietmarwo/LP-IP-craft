# GTOC12 44-asteroid proof campaign

## Result

Completed all **120** plan-and-execute cycles, with **1,094** development measurements, then audited **450** matched blind runs. The frozen profile passed the timing gates and missed both coverage gates.

| Blind seeds 60001–60030 | LP-IP-craft follow-up | LP-IP-craft preceding profile | HiGHS 1.16.0 |
|---|---:|---:|---:|
| Verified optimal within 15 s | 130/150 | 107/150 | 148/150 |
| Majority solved (at least 3/5) | 26/30 | 21/30 | 30/30 |
| Mean PAR-2, seconds | 6.653 | 10.837 | 9.786 |
| Schedules replayed | 150 | 150 | 150 |

The follow-up changed coverage by +23 optimal runs and +5 majority-solved seeds against the preceding profile on the same inputs. Seed 60004 regressed from five proofs to zero. All 450 returned schedules passed exact reconstruction and row replay. For each seed, every reported bound covered the best checked schedule across the three arms within the benchmark tolerance.

| Paired successful solve time | Joint majority seeds | Median ratio | Inclusive p90 | Seed bootstrap median 95% interval |
|---|---:|---:|---:|---|
| Follow-up / HiGHS | 26 | 0.132 | 0.920 | 0.076 to 0.308 |
| Follow-up / preceding | 20 | 0.563 | 0.821 | 0.377 to 0.631 |
| Preceding / HiGHS | 21 | 0.243 | 0.713 | 0.135 to 0.374 |

| Gate | Threshold | Result |
|---|---|---|
| Optimal-run coverage | At least HiGHS | Miss |
| Seed coverage | At least HiGHS | Miss |
| Penalized mean | At most HiGHS | Pass |
| Original timing sample | At least 10 joint majority-solved seeds | Pass |
| Follow-up timing sample | At least 20 joint majority-solved seeds | Pass |
| Paired median | At most 1.000 | Pass |
| Paired p90 | At most 1.500 | Pass |


The preceding campaign used seeds 50001–50030 and recorded 116/150 native and 137/150 HiGHS verified optimal runs. Its 23 paired seeds had native/HiGHS ratios of 0.273 median and 0.918 p90. The table above reruns the preceding profile on the new cohort to measure the incremental effect on matched cases.

## Benchmark contract

- Generated, connected fixed-route clusters with 44 asteroids, eight ships and ten legs per ship. The inputs contain candidate transfer epochs and fuel values. Physical transfer generation and cluster discovery are outside this experiment.
- Five fresh, CPU-pinned runs of each arm on each seed, one solver thread, 15 seconds, identical pruned CSR and the same checked minimum-fuel start. The lane rotates arm order across seeds and repetitions.
- Both native arms minimize negative kilograms. The common comparison uses zero requested MIP gaps and checks a reported optimum against the score and bound within 0.00001 kg. HiGHS uses MIP feasibility tolerance 1e-7. Native keeps its conservative dual arithmetic and original-coordinate incumbent validation. Optimal coverage refers to that numerical contract and exact replay of the returned schedule.
- PAR-2 gives every missed run a 30 s penalty. The paired ratios divide median successful times per seed and use only jointly majority-solved seeds. The ZIP includes the build, import and pipeline timings in addition to solver wall time.
- The manifest for seeds 60001–60030 was frozen before tuning. The native executable and profile were frozen before measuring them. The prior native arm uses its own previous binary and saved settings. The sources and profiles stayed fixed for all 450 primary measurements. The reported hardware was AMD EPYC 9V74.

## Why HiGHS closed the previous hard cases

Cycle 001 replayed seeds 50004, 50007, 50008, 50010 and 50017 using the minimum-fuel start. HiGHS proved 5/5 and the preceding native profile proved 1/5. Native reported a median 17,245 nodes and HiGHS 321. HiGHS counts nodes in its main tree while root separation, propagation, strong probes and heuristic sub-MIPs do additional work. Native's median 147,818 simplex pivots provide another view of the work, compared with 34,306 HiGHS simplex iterations. On seed 50008 native already had the 2,861.355 kg optimum and stopped with 7.105 kg left in the upper bound. HiGHS finished in 10.435 s on that replay.

| HiGHS feature at v1.16.0 | Source behavior | Observation |
|---|---|---|
| Repeated separation and propagation | Root separation alternates implied-bound and clique checks, tableau and path separators, cut-pool selection, LP re-solves and aging. It saves new root reduced-cost data. [HighsSeparation.cpp](https://github.com/ERGO-Code/HiGHS/blob/f3f113d/highs/mip/HighsSeparation.cpp#L45-L180) | On the five replays, the engine charged 2,059–4,450 simplex iterations to separation and logged restarts on 50007, 50008 and 50017. |
| Global domain after a better incumbent | HiGHS propagates the new objective limit, replays saved root reduced-cost bounds, extracts objective cliques and filters the open queue. [HighsMipSolverData.cpp](https://github.com/ERGO-Code/HiGHS/blob/f3f113d/highs/mip/HighsMipSolverData.cpp#L1630-L1660) · [HighsRedcostFixing.cpp](https://github.com/ERGO-Code/HiGHS/blob/f3f113d/highs/mip/HighsRedcostFixing.cpp#L37-L70) | LP-IP-craft reproduced late certified root exclusions in the cached-root experiment. The effect was sparse on already well-seeded proofs. |
| Probing and conflict reasoning | HiGHS probes both directions when a branching score needs observations, accumulates cutoff information, and feeds infeasible and bound-exceeding deductions to the conflict pool and domain. [HighsSearch.cpp](https://github.com/ERGO-Code/HiGHS/blob/f3f113d/highs/mip/HighsSearch.cpp#L538-L717) · [Node evaluation](https://github.com/ERGO-Code/HiGHS/blob/f3f113d/highs/mip/HighsSearch.cpp#L1016-L1087) | Strong branching consumed 12,299–26,514 iterations per seed, about 57–73% of HiGHS' reported simplex work. Smaller trees and lower total simplex work accompany the extra probing. |

The 4–5 s HiGHS ablations in cycles 003–006 produced no additional proofs, so they isolate early progress only. Disabling node separation changed little while most arms were near the root. Turning off presolve lowered the median 4 s residual from 41.379 to 28.773 kg in that short test. Disabling restarts raised the median 5 s residual from 39.149 to 41.094 kg, and disabling several heuristics increased median main-tree nodes from 2 to 122. The ablations leave each mechanism's 15 s wall-clock contribution unresolved. All primary runs set one thread, including the HiGHS release that introduced default MIP parallelism. [HiGHS v1.16.0](https://github.com/ERGO-Code/HiGHS/releases/tag/v1.16.0)

## Patch

| Change | Proof and scope |
|---|---|
| Cached root rechecks | Re-test opposite binary choices when a better certified incumbent moves the cutoff. Use a conservative dual bound on the opposite domain, with exactly-one peer consequences. Intersect queued paths with proved global bounds and retain the bound of excluded regions. |
| Route support | Forward and backward minimum-fuel passes on recognized chronology chains remove a choice only if every compatible route through it exceeds the cap. Fuel sums used for exclusion round downward. |
| Mining intervals and precedence | Propagate date ranges and an outward mass cap. For visits joined by a validated clock order, add the corresponding linear mass bound. Exact strict ordering can force the sign binary when negative mass is infeasible. |
| Shallow mining separation | Add certified mass inequalities to a separate LP at selected nodes, preserve the reduced row mapping when extending the basis and charge its pivots against the solve budget. Only its conservative subtree bound enters the main proof. |
| Warm cutoff checks | Certify a likely cutoff before the primal-residual check. Reuse already checked warm LP values on continuing nodes. |

New controls are opt-in. The selected profile also uses bounded strong probes, product pseudocost scoring, Devex and a 16-pivot refactor budget. The archive contains the exact profile, incremental and cumulative patches, and commands for replay. Both patch paths produced the same final Git tree at `21bcbff3cfcfe8ee2416f9bb02e26f2b4fe59c5d`.

## How the cycles changed the plan

| Cycles | Measured outcome |
|---:|---|
| 001–010 | Four native proofs still timed out with verified optimal starts. HiGHS returned four proofs in that exact-start run and its 50004 worker hit the outer watchdog. At fixed node budgets, disabling native chronology cuts widened the median residual from 10.685 to 86.926 kg. Disabling native mass cuts widened it from 10.609 to 95.385 kg. |
| 011–026 | Two cached rechecks with a zero gain-fraction trigger were carried forward. Their first accepted replay closed one extra case at 2,400 nodes. Across all challenger runs in this stage, 16 applied sweeps certified 678 direct fixings, with repeated seeds included. |
| 027–052 | Route-only and pair-only probes moved proof quality in opposite directions on several panels. Combined propagation at depths 64 and 8 was retained for the next stage. On cycle 046, full-depth propagation reduced the 2,400-node p90 residual from 14.316 to 8.012 kg while the median rose from 6.677 to 6.890 kg. |
| 053–070 | Early cutoff checks in cycle 053 lowered the fixed-work residual. Additional root rounds had no measurable effect on the later panels. Most initial shallow side LP attempts added no rows, which led to a check of reduced row mappings. |
| 071–090 | Arrival precedence on cycle 071 lowered the 5 s exact-start median residual from 2.779 to 2.550 kg and p90 from 4.372 to 3.868 kg. With the corrected mapping, challenger runs recorded 111 auxiliary LP rounds, 135 added rows and six direct cutoff events. |
| 091–110 | Select by timed coverage, PAR-2 and residual on wider old-seed panels. Cycle 109 proved 10/14 versus 6/14 for the preceding release, with PAR-2 6.43 versus 10.41 s. Cycle 110 proved 3/7 versus 1/7 at 12 s and reduced the p90 residual from 5.619 to 0.980 kg. |
| 111–120 | Validate the frozen profile on older hard, fast and qualification cases while the new blind campaign runs. These checks leave the blind profile and its inputs fixed. On 1051 both native profiles reached the limit in cycle 120. The follow-up had 10.982 kg left in its bound gap and the preceding profile had 0.376 kg. |

A cycle log records the observed result that informs the next plan, the cases, the limits, the tested settings and the measured decision. A fixed-node result tests proof progress. Comparisons by wall time use the stated solver deadline. For cases with a verified earlier optimum, residual is the upper bound minus that optimum. Other development residuals use the checked incumbent. A missing worker result receives the harness's ranking penalty of 10,000 kg in the residual columns and carries an explicit watchdog status in the raw evidence.

## Validation

| Check | Outcome |
|---|---|
| Freeze and patches | Regenerated the identical manifest. Applied both diffs to isolated Git indexes and obtained the same tree. |
| Rust format, lint and workspace tests | Passed. 244 Rust test passes across workspace targets. |
| Python tests | 423 passed, 1 skipped, 1 warning in 5.85s |
| Randomized regression | 550 cases, 0 failures. |
| Exhaustive schedule oracle | 120 tiny generated cases matched a separate enumerator with the frozen controls. A second set of 120 passed with all experimental proof rules enabled. |
| 16-asteroid regression control | 50/50 candidate and 50/50 HiGHS optimal runs from a cold start. PAR-2 0.060 s and 1.294 s respectively. |
| Development journals | 1,093 checked schedules and 1 outer watchdog stop(s) among 1,094 completed measurement records. |

The initial lint found Rust float methods newer than the repository's supported compiler. The final build uses the existing outward-rounding helpers. One earlier test matched every option containing the word `local`; its assertion now targets local-MIP reporting. The rerun verified the same production binary used for the blind campaign.

The public-model audit checked 18 returned candidates across 10 cases with zero failures. Both SpOC4 tables reached the 3 s limit. The prior and final builds returned identical objectives for each table (32349.711 and 69326.273).

## Blind seeds

| Seed | Follow-up optimal | Prior optimal | HiGHS optimal | Follow-up median successful s | Prior s | HiGHS s |
|---:|---:|---:|---:|---:|---:|---:|
| 60001 | 5/5 | 5/5 | 5/5 | 1.423 | 3.623 | 11.610 |
| 60002 | 5/5 | 5/5 | 5/5 | 0.131 | 0.161 | 7.347 |
| 60003 | 5/5 | 5/5 | 5/5 | 0.298 | 1.088 | 11.732 |
| 60004 | 0/5 | 5/5 | 5/5 | — | 5.958 | 10.108 |
| 60005 | 5/5 | 5/5 | 5/5 | 5.581 | 9.523 | 10.944 |
| 60006 | 5/5 | 0/5 | 5/5 | 12.423 | — | 10.885 |
| 60007 | 5/5 | 5/5 | 5/5 | 7.585 | 6.329 | 8.872 |
| 60008 | 5/5 | 5/5 | 5/5 | 1.336 | 4.294 | 9.338 |
| 60009 | 5/5 | 5/5 | 5/5 | 0.515 | 0.899 | 8.223 |
| 60010 | 5/5 | 0/5 | 5/5 | 12.118 | — | 12.312 |
| 60011 | 5/5 | 5/5 | 4/5 | 1.673 | 5.285 | 14.135 |
| 60012 | 5/5 | 5/5 | 5/5 | 1.348 | 2.252 | 7.546 |
| 60013 | 5/5 | 0/5 | 5/5 | 8.729 | — | 11.313 |
| 60014 | 0/5 | 0/5 | 5/5 | — | — | 10.856 |
| 60015 | 5/5 | 1/5 | 5/5 | 3.052 | 14.877 | 12.879 |
| 60016 | 5/5 | 0/5 | 5/5 | 7.369 | — | 5.846 |
| 60017 | 0/5 | 0/5 | 5/5 | — | — | 12.312 |
| 60018 | 0/5 | 0/5 | 5/5 | — | — | 8.883 |
| 60019 | 5/5 | 5/5 | 5/5 | 0.860 | 1.177 | 8.740 |
| 60020 | 5/5 | 1/5 | 4/5 | 4.852 | 14.703 | 12.830 |
| 60021 | 5/5 | 5/5 | 5/5 | 0.161 | 0.220 | 7.258 |
| 60022 | 5/5 | 5/5 | 5/5 | 2.184 | 3.956 | 9.390 |
| 60023 | 5/5 | 5/5 | 5/5 | 0.687 | 2.676 | 7.460 |
| 60024 | 5/5 | 5/5 | 5/5 | 1.051 | 1.178 | 7.413 |
| 60025 | 5/5 | 5/5 | 5/5 | 0.387 | 1.073 | 6.629 |
| 60026 | 5/5 | 5/5 | 5/5 | 0.612 | 1.004 | 8.063 |
| 60027 | 5/5 | 5/5 | 5/5 | 0.852 | 1.656 | 11.328 |
| 60028 | 5/5 | 5/5 | 5/5 | 2.372 | 4.458 | 3.593 |
| 60029 | 5/5 | 5/5 | 5/5 | 0.445 | 0.682 | 7.518 |
| 60030 | 5/5 | 5/5 | 5/5 | 0.282 | 2.228 | 9.155 |

## Remaining proof work

The HiGHS-only majority seeds were `60004`, `60014`, `60017`, `60018`. Use these cases to distinguish late incumbents from open bounds.

| Seed | Best checked kg | Follow-up median score shortfall kg | Follow-up median upper-bound excess kg |
|---:|---:|---:|---:|
| 60004 | 3134.894 | 0.000 | 2.038 |
| 60014 | 2917.180 | 0.000 | 0.789 |
| 60017 | 3093.525 | 0.000 | 1.017 |
| 60018 | 3008.131 | 0.000 | 0.839 |

Replay residual cases with a checked optimal start before changing the primal heuristic. Compare strong-probe observations and persistent conflict propagation under the same LP work budget. Use original-coordinate exact replay on every new inference before timing a stronger policy on another fresh cohort.

## Iteration index

The ZIP contains `cycles/001.md` through `cycles/120.md` and matching `runs/NNN` journals. The leading arm is local to each panel.

| Cycle | Leading arm | Checked optima | PAR-2 s |
|---:|---|---:|---:|
| 001 | highs | 5/5 | 9.728 |
| 002 | highs | 4/5 | 14.088 |
| 003 | highs-root-cuts | 0/5 | 10.000 |
| 004 | highs-no-presolve | 0/5 | 8.000 |
| 005 | highs | 0/5 | 10.000 |
| 006 | highs | 0/5 | 10.000 |
| 007 | prior | 0/5 | 6.000 |
| 008 | prior | 0/5 | 6.000 |
| 009 | no-mixed-root | 0/5 | 6.000 |
| 010 | native-ordered | 0/5 | 8.000 |
| 011 | prior | 0/5 | 10.000 |
| 012 | refit-control | 0/5 | 10.000 |
| 013 | refit-control | 1/5 | 8.142 |
| 014 | refit-control | 1/5 | 8.122 |
| 015 | refit-control | 0/5 | 10.000 |
| 016 | refit-control | 0/5 | 10.000 |
| 017 | refit | 1/5 | 8.378 |
| 018 | refit | 1/5 | 8.154 |
| 019 | refit | 1/5 | 8.130 |
| 020 | refit-control | 1/5 | 8.285 |
| 021 | refit-control | 0/5 | 10.000 |
| 022 | refit-control | 0/5 | 10.000 |
| 023 | refit-control | 1/5 | 8.139 |
| 024 | refit-control | 1/5 | 8.124 |
| 025 | refit | 1/5 | 8.293 |
| 026 | refit-control | 0/5 | 10.000 |
| 027 | domain-control | 0/3 | 8.000 |
| 028 | domain | 0/3 | 8.000 |
| 029 | domain-control | 0/4 | 8.000 |
| 030 | domain-control | 0/5 | 8.000 |
| 031 | domain-control | 0/3 | 8.000 |
| 032 | domain-control | 0/4 | 8.000 |
| 033 | domain-control | 0/3 | 8.000 |
| 034 | domain | 0/5 | 8.000 |
| 035 | domain | 0/4 | 8.000 |
| 036 | domain | 0/3 | 8.000 |
| 037 | domain-control | 0/3 | 8.000 |
| 038 | domain-control | 0/6 | 8.000 |
| 039 | domain | 0/3 | 8.000 |
| 040 | domain-control | 0/3 | 8.000 |
| 041 | domain-control | 1/4 | 6.139 |
| 042 | domain-control | 0/5 | 8.000 |
| 043 | domain-control | 0/3 | 8.000 |
| 044 | domain | 0/4 | 8.000 |
| 045 | domain-control | 0/3 | 8.000 |
| 046 | domain-control | 0/5 | 8.000 |
| 047 | domain | 0/4 | 8.000 |
| 048 | domain-control | 0/3 | 8.000 |
| 049 | domain-control | 0/3 | 8.000 |
| 050 | domain-control | 1/6 | 6.801 |
| 051 | domain-control | 0/3 | 8.000 |
| 052 | domain-control | 0/3 | 8.000 |
| 053 | refine | 0/5 | 8.000 |
| 054 | refine-control | 0/3 | 8.000 |
| 055 | refine-control | 1/4 | 6.254 |
| 056 | refine-control | 0/5 | 8.000 |
| 057 | refine-control | 0/3 | 8.000 |
| 058 | refine | 1/4 | 6.344 |
| 059 | refine-control | 0/5 | 8.000 |
| 060 | refine-control | 0/3 | 8.000 |
| 061 | refine-control | 1/4 | 6.162 |
| 062 | refine-control | 0/5 | 8.000 |
| 063 | refine-control | 0/3 | 8.000 |
| 064 | refine-control | 0/4 | 8.000 |
| 065 | refine-control | 0/5 | 8.000 |
| 066 | refine-control | 0/3 | 8.000 |
| 067 | refine | 1/4 | 6.098 |
| 068 | refine-control | 0/5 | 8.000 |
| 069 | refine-control | 0/3 | 8.000 |
| 070 | refine-control | 1/4 | 6.251 |
| 071 | tree | 0/4 | 10.000 |
| 072 | tree-control | 0/4 | 8.000 |
| 073 | tree | 1/5 | 8.129 |
| 074 | tree | 1/5 | 6.540 |
| 075 | tree-control | 0/4 | 8.000 |
| 076 | tree-control | 0/4 | 8.000 |
| 077 | tree-control | 0/5 | 8.000 |
| 078 | tree | 1/5 | 6.527 |
| 079 | tree | 1/4 | 8.564 |
| 080 | tree-control | 0/4 | 8.000 |
| 081 | tree | 1/5 | 6.592 |
| 082 | tree | 1/5 | 6.470 |
| 083 | tree-control | 0/4 | 8.000 |
| 084 | tree | 0/4 | 8.000 |
| 085 | tree | 1/5 | 8.080 |
| 086 | tree | 1/5 | 6.585 |
| 087 | tree-control | 0/4 | 8.000 |
| 088 | tree | 0/4 | 8.000 |
| 089 | tree-control | 1/5 | 6.496 |
| 090 | tree-control | 2/5 | 9.711 |
| 091 | confirm | 3/6 | 3.448 |
| 092 | confirm-control | 3/7 | 3.778 |
| 093 | confirm-control | 3/6 | 3.629 |
| 094 | confirm | 3/7 | 4.019 |
| 095 | confirm | 2/7 | 4.418 |
| 096 | confirm-control | 2/7 | 4.767 |
| 097 | confirm-control | 2/6 | 4.370 |
| 098 | confirm-control | 4/7 | 3.135 |
| 099 | confirm-control | 3/7 | 3.789 |
| 100 | confirm-control | 4/7 | 4.619 |
| 101 | confirm-control | 3/7 | 6.032 |
| 102 | confirm-control | 3/7 | 5.955 |
| 103 | confirm-control | 3/6 | 5.922 |
| 104 | confirm-control | 3/7 | 5.963 |
| 105 | confirm-control | 2/6 | 6.923 |
| 106 | confirm-control | 3/7 | 6.218 |
| 107 | confirm | 4/7 | 5.054 |
| 108 | confirm | 4/7 | 8.308 |
| 109 | confirm | 10/14 | 6.427 |
| 110 | confirm | 3/7 | 15.884 |
| 111 | frozen | 0/1 | 10.000 |
| 112 | frozen | 0/1 | 12.000 |
| 113 | frozen | 0/1 | 10.000 |
| 114 | frozen | 0/1 | 10.000 |
| 115 | frozen | 0/1 | 10.000 |
| 116 | frozen | 1/1 | 1.120 |
| 117 | frozen | 1/1 | 0.509 |
| 118 | prior | 0/1 | 6.000 |
| 119 | frozen | 1/1 | 3.272 |
| 120 | prior | 0/1 | 30.000 |
