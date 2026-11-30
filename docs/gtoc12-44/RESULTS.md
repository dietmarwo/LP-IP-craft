# LP-IP-craft review of the 44-asteroid suggestions

Checked S1–S15 with 563 exact schedule replays in the development comparisons. The frozen profile met the coverage and timing gates.

| Fresh cluster seeds 70001–70030 | Verified optima within 15 s | Majority-solved seeds | Mean PAR-2 |
|---|---:|---:|---:|
| LP-IP-craft updated | 150/150 | 30/30 | 1.024 s |
| LP-IP-craft 120-cycle release | 145/150 | 29/30 | 2.509 s |
| HiGHS 1.16.0 | 145/150 | 29/30 | 9.127 s |

| Matched solve times | Joint majority seeds | Median ratio | Inclusive p90 | Seed-bootstrap median 95% interval |
|---|---:|---:|---:|---|
| Updated / HiGHS | 29 | 0.068 | 0.263 | 0.053 to 0.108 |
| Updated / prior | 29 | 0.611 | 1.738 | 0.428 to 0.746 |

| Gate | Result |
|---|---|
| Optimal-run count at least HiGHS | Pass |
| Majority coverage at least HiGHS | Pass |
| PAR-2 at most HiGHS | Pass |
| At least 20 joint majority-solved cases | Pass |
| Paired median at most 1 | Pass |
| Paired p90 at most 1.5 | Pass |

450 of 450 runs returned schedules that passed exact original-coordinate replay. Every available bound covered the best checked score for its seed within 0.00001 kg.

On 70018, the updated profile proved 5/5 in a median 2.514 s. HiGHS proved 0/5.

On 70001, the updated profile proved 5/5 in a median 1.134 s. The prior release proved 0/5.


## Experiment design

The attachment's 60001–60030 reruns informed development. I used the identical pruned binary-transfer model and checked minimum-fuel warm start for all 44-asteroid arms. The 37-case final development panel included all of seeds 50001–50030 and seven of the previously examined 60000-series cases. The fresh manifest was fixed before tuning, with SHA-256 `6b62aae25efc504af10063f12b97a92d15e325b28704fb679584446e522520e1`. The single selected executable and profile were fixed before evaluating the 70000-series block.

Each primary case used one CPU lane and five fresh runs per solver. All solvers used one thread, 15 seconds and zero requested MIP gaps. The comparison counts a verified optimum when an optimal status arrives within budget and the independent score agrees with its bound to 0.00001 kg. A miss contributes 30 s to PAR-2. The paired timing calculation uses the median successful time for each jointly majority-solved seed. The model describes generated connected clusters of eight ships and 44 asteroids for fixed-route scheduling.

The attachment attributed the gap mainly to proof effort. The opening panel reproduced the prior caps yielding only a handful of strong probes and the effect of GMI. HiGHS allocates a growing budget to reliability probes, propagates reduced-cost changes after LP work and resets its LP objective limit from the incumbent. These were implementation references for the measured changes. [HiGHS v1.16.0](https://github.com/ERGO-Code/HiGHS/releases/tag/v1.16.0) · [HighsSearch.cpp](https://github.com/ERGO-Code/HiGHS/blob/f3f113d/highs/mip/HighsSearch.cpp#L932-L1136) · [HighsSeparation.cpp](https://github.com/ERGO-Code/HiGHS/blob/f3f113d/highs/mip/HighsSeparation.cpp#L45-L180)

## Development selection

| Profile | Verified proofs on 37 seeds | Proofs on 50001–50030 | PAR-2 |
|---|---:|---:|---:|
| released | 32/37 | 28/30 | 6.812 s |
| guarded | 36/37 | 29/30 | 1.832 s |
| lean64 | 36/37 | 29/30 | 2.186 s |
| replay | 36/37 | 29/30 | 2.181 s |
| score | 36/37 | 29/30 | 2.261 s |

The `guarded` profile won on development coverage and PAR-2. All four shortlisted profiles reached the limit on 50015. The winning run ended with a 2930.103 kg schedule and a 2936.634 kg bound there. See `profiles/frozen.json` for the exact controls and `evidence/freeze.txt` for the binary and settings hashes.

## Checks against S1–S15

| Suggestion | Experiment and result | Disposition |
|---|---|---|
| S1. Certified GMI | On the original 12-case panel, GMI raised coverage from 7/12 to 12/12 and reduced PAR-2 from 14.647 to 3.042 s. Native node count fell from 106,593 to 16,596. The original GMI+MIR arm had two numerical failures and a timeout. | Enabled GMI in the frozen profile. |
| S2. Probe budget | The prior 12-case arm executed 26 strong probes. Lifting both limits executed 3,180 and achieved 11/12. The updated meter charges actual pivots with a one-unit floor. The share arm delivered 12/12 with 1,911 probes and 14,800 probe pivots. | The frozen profile uses a base work cap and one probe-pivot unit per eight other pivots. |
| S3. Reduced-cost fixing at every depth | With GMI and lifted probing held fixed, extending the depth retained 12/12. PAR-2 changed from 3.276 to 2.710 s, and node work fell from 18,548 to 13,303. | Enabled all depths under the existing trial limit and independent bound check. |
| S4. Rejected integral leaves | The original GMI+MIR arm failed numerically on 60016 and 60020. The corrected arm recovered both, with 2 repaired leaves. It proved 11/12 and reached the limit on 60018. The final-binary regression covered 60016, 60020 and 60022 with both repair modes and a lifted-probe arm. All nine runs proved optimal, so direct repair-path coverage comes from the recovery build. | Retry with exact reconstruction or a bounded fixed-assignment LP. Subdivide unresolved integer domains and carry their lower bounds. |
| S5. Cutoff pseudocosts | With actual-work probing and the same time limit, giving safe cutoffs a directional observation retained 12/12 and improved PAR-2 from 2.807 to 2.485 s. | Enabled. The observation is capped at the certified incumbent and uses the same objective-offset convention as other pseudocost observations. |
| S6. Root LP probes | On eight hard cases, the 512-trial setting attempted 1,171 opposite domains and removed 562 sides including implications. It matched 8/8 and moved PAR-2 from 2.877 to 2.822 s. The 128-trial variant was slower at 3.206 s. | Available as a bounded opt-in. Its time and pivots count against the solve. |
| S7. Cutoff inside dual simplex | The four-pivot interval kept all 12 proofs, certified 4,772 in-LP cutoffs, and reduced total pivots from 177,604 to 133,542. PAR-2 fell from 2.441 to 2.192 s. The eight-pivot interval took 2.191 s. | Enabled at four pivots. An approximate crossing prompts an outward-safe recalculation before pruning. |
| S8. Persistent tree mining cuts | The tree variant appended 15 valid global inequalities, extended existing basis snapshots with basic slacks, and matched 9/10 at the 10 s cap. PAR-2 was 3.453 versus 3.483 s. The cut-plus-clause arm finished a borderline case within 10 s with zero learned clauses. | Available as an opt-in with row and interval limits. |
| S9. Cheaper bases and node setup | At the 64-pivot refactor interval the 10 s arm proved 10/10 and refactored 6,195 times, compared with 9/10 and 10,895 at 16. A 32-pivot interval with factor replay also proved 10/10 at 2.059 s PAR-2. The code reuses node-box buffers and caches strong-branch matrix weights. | The chosen profile uses the 64-pivot interval. Full propagation trails and sparse LU redesign remain separate from this patch. |
| S10. Proof-bearing branching | The verified probe-bounds experiment stayed at 8/8. Ranking probe candidates by pseudocost as well used 62 verified child cutoffs and recorded 47 other branch fixings. PAR-2 went from 2.877 to 2.127 s. | Enabled both proved child bounds and score ordering. Probe LPs still count under the existing native node limit. |
| S11. Dual conflict constraints | The bounded binary clause pool independently rechecks a short subset of fixed binaries on the root box. Neither conflict arm found a clause on the 10-case panel. A focused Rust regression exercised both implication and complete exclusion and rejected an insufficient objective bound. | Available as an opt-in. This prototype uses objective cutoffs. General Farkas conflict minimization remains future work. |
| S12. Restarts and portfolio | The matched eight-case single-profile, 3 s restart, and 1 s cheap-first portfolio arms each proved 8/8. PAR-2 was 3.011, 3.248 and 3.861 s. The portfolios transferred the checked incumbent and merged valid bounds under one total wall budget. | The single-profile path won this comparison. In-tree restarts sharing pseudocost history were outside this portfolio trial. |
| S13. Stagnation and small-gap guard | Dropping the relative progress threshold to 0.0001 with a higher cut limit changed the missed seed and returned 9/10 on the short panel. A joint variant delaying generic rounds by two, using a 6 kg certified-gap guard and allowing up to 32 cuts skipped the generic family on 7 runs in the earlier 12-case screen. The guarded combination then won the wider panel. | Used the joint settings for the frozen profile. |
| S14. Cached root rechecks | The released arm ran 13 sweeps and 11,769 tests across 37 development cases. It certified zero late fixes. The guard winner also certified zero in 9,155 tests. Disabling the sweeps held 9/10 and had similar PAR-2 in a paired short panel. | The frozen profile retains its measured two-sweep setting. The observations favor using the optional root LP probes when testing more root dual coverage. |
| S15. Dive and node selection | Estimated direction alone proved 10/10 at 10 s and took 2.318 s PAR-2. The separate estimate-plus-12-node-return experiment kept 12/12 at 15 s and took 2.760 s versus 2.441 s. | Available as opt-in policies. Best-bound queue keys continue to use certified bounds. |

## Repetition and validation

Repeated runs measure wall-clock variation even when search counts are identical. Across the 30 fresh cases solved by the candidate on every repeat, 0 varied in node count and the median per-seed maximum-to-minimum time ratio was 1.132. HiGHS had 0 seed(s) with mixed 15 s outcomes across repeats. Both measurements matter for the coverage gate.

| Verification | Outcome |
|---|---|
| Formatting, lint and Rust workspace tests | Passed. 245 Rust tests passed. |
| Python tests | 423 passed, 1 skipped, 1 warning in 4.59s |
| Randomized solver regressions | 550 cases, 0 failures. |
| Exhaustive tiny schedule oracles | 120/120 for the expanded option set and 120/120 for the frozen profile. |
| Public LP/MIP comparisons | 18 returned candidates audited across 10 cases with zero failures. |
| Cold 16-asteroid control | 50/50 candidate proofs, 50/50 preceding proofs and 50/50 HiGHS proofs. PAR-2 was 0.165, 0.059 and 1.281 s respectively. |
| Incremental and cumulative patch | Each reconstructs the same checked Git tree. The commit and both base revisions are in `evidence/patch-check.txt` and `evidence/commit.txt`. |

## Seed-level outcome

| Seed | Updated optimal | Prior optimal | HiGHS optimal | Updated median successful time | HiGHS median successful time |
|---:|---:|---:|---:|---:|---:|
| 70001 | 5/5 | 0/5 | 5/5 | 1.134 s | 8.636 s |
| 70002 | 5/5 | 5/5 | 5/5 | 0.329 s | 8.975 s |
| 70003 | 5/5 | 5/5 | 5/5 | 0.490 s | 7.014 s |
| 70004 | 5/5 | 5/5 | 5/5 | 0.312 s | 10.990 s |
| 70005 | 5/5 | 5/5 | 5/5 | 0.294 s | 8.484 s |
| 70006 | 5/5 | 5/5 | 5/5 | 0.837 s | 9.059 s |
| 70007 | 5/5 | 5/5 | 5/5 | 0.187 s | 3.449 s |
| 70008 | 5/5 | 5/5 | 5/5 | 0.379 s | 13.770 s |
| 70009 | 5/5 | 5/5 | 5/5 | 0.602 s | 8.851 s |
| 70010 | 5/5 | 5/5 | 5/5 | 0.349 s | 10.877 s |
| 70011 | 5/5 | 5/5 | 5/5 | 2.313 s | 11.054 s |
| 70012 | 5/5 | 5/5 | 5/5 | 2.854 s | 10.425 s |
| 70013 | 5/5 | 5/5 | 5/5 | 0.230 s | 2.764 s |
| 70014 | 5/5 | 5/5 | 5/5 | 1.599 s | 6.146 s |
| 70015 | 5/5 | 5/5 | 5/5 | 0.775 s | 7.183 s |
| 70016 | 5/5 | 5/5 | 5/5 | 0.438 s | 8.014 s |
| 70017 | 5/5 | 5/5 | 5/5 | 0.425 s | 7.983 s |
| 70018 | 5/5 | 5/5 | 0/5 | 2.514 s | — |
| 70019 | 5/5 | 5/5 | 5/5 | 0.188 s | 6.218 s |
| 70020 | 5/5 | 5/5 | 5/5 | 3.648 s | 6.339 s |
| 70021 | 5/5 | 5/5 | 5/5 | 0.587 s | 9.405 s |
| 70022 | 5/5 | 5/5 | 5/5 | 2.659 s | 11.010 s |
| 70023 | 5/5 | 5/5 | 5/5 | 0.403 s | 7.733 s |
| 70024 | 5/5 | 5/5 | 5/5 | 0.235 s | 8.947 s |
| 70025 | 5/5 | 5/5 | 5/5 | 3.180 s | 10.946 s |
| 70026 | 5/5 | 5/5 | 5/5 | 0.711 s | 8.563 s |
| 70027 | 5/5 | 5/5 | 5/5 | 0.342 s | 7.154 s |
| 70028 | 5/5 | 5/5 | 5/5 | 1.154 s | 9.179 s |
| 70029 | 5/5 | 5/5 | 5/5 | 0.655 s | 12.229 s |
| 70030 | 5/5 | 5/5 | 5/5 | 0.407 s | 2.086 s |
