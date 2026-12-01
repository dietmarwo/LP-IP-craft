> Contributed execution log for `block_symmetry_bits`, the sparse exact
> incumbent witness and the terminal frontier diagnostics. The archive's
> patches, ablation builds, scripts, plan and full evidence are not in the
> repository. The inputs are in [data/test4](../../data/test4/README.md).
> The confirmation, held-out, ablation (A0–A3 at 15 s), frontier, budget,
> transfer, license and Test 2 regression records are in this directory
> under the archive's `evidence/` file names.

# LP-IP-craft Test 4 eight-hour execution log

1 December 2026 · RTS-GMLC unit commitment · January 27, 2020, hours 1–8

**LP-IP-craft went from a 15-second timeout to a median of 0.399 s on the original eight-hour MPS.** The clean-patch build returned an independently audited optimum of **125,254.03936217** in all five qualifying runs and ten later confirmation runs. Stock HiGHS took **1.239 s** and its faster reduced-heuristic configuration took **0.489 s** in the same rotation. The native solver also returned audited optimal results in all three runs on each of the two held-out eight-hour models.

## GitHub update and measurement

Fetched GitHub `main` at `7a4c4e3f51a3bb217105566e82fb1657d992c444`. The previous Test 4 changes were present in the earlier patch. Applying them to the fetched commit reproduced the control tree `379849cb0971c080607d24fcd4ff6f59600abb9b`. This ZIP supplies one cumulative patch against the fetched GitHub revision. Its resulting tree is `bfbfeb3afcaca9e78b478abd49077d7776fea5c4`. The headline native executable was built after applying the patch in a new worktree and an independent Cargo target directory. [LP-IP-craft source at the patch base](https://github.com/dietmarwo/LP-IP-craft/tree/7a4c4e3f51a3bb217105566e82fb1657d992c444)

The primary model minimizes generation and commitment cost using the original PGLib-UC constraints, fixed equipment and initial conditions for 73 thermal and 81 renewable units. The MPS contains 6,610 rows, 7,424 columns (2,688 binary) and 24,518 nonzeros. Its SHA-256 is `8f58a56d4db3e27331d7ba8e0e8fcd3d1c9d9119c46182979cf8c45d24e9f387`. The 8 h model and the 1/2/4/12/24/48 h controls are separate horizons. [Pinned RTS-GMLC data and equations](https://github.com/power-grid-lib/pglib-uc/tree/39a7f38cf4703de92f0291f0c873c2e98c789301)

Single pinned AMD EPYC 9V45 CPU, one solver thread, fresh process per arm, cold start, HiGHS seed 0 and zero requested MIP gaps. Builds used Rust 1.88.0 and Python 3.12.14. End-to-end time starts at the original MPS read and includes solve and required postsolve. Imports, licensing and the independent audit are outside that clock. The native clock includes Python model conversion and kernel setup. The target checker recomputes cost, original rows, bounds and integrality. The time cap is 15 s, the feasibility audit tolerance is 1e−7 and cost/bound agreement uses 1e−6 absolute or 1e−7 relative. Optimal status denotes a numerical proof under the solver’s closure and acceptance checks. The incumbent reconstruction is exact on the parsed binary64 model.

### January eight-hour comparison

Every arm used the same original MPS. The ten four-way rotations began after the five-run qualification. Seconds are end-to-end unless labelled otherwise. PAR-2 charges 30 seconds for a failed 15-second proof. All four arms reached 10/10. Gurobi 14.0.0 rejected the January and both held-out original MPS models on license size. See `evidence/delivery-comparison.jsonl`, `delivery-gate.jsonl` and `license.jsonl`.

| Solver and profile | Audited proofs | Median | Min–max | Solve only median | PAR-2 | Nodes | LP pivots |
|---|---:|---:|---:|---:|---:|---:|---:|
| LP-IP-craft, frozen eight-hour profile | 10/10 | 0.3989 | 0.381–0.467 | 0.3285 | 0.4129 | 95 | 4,301 |
| LP-IP-craft, sparse witness with prior search profile | 10/10 | 0.7351 | 0.687–0.854 | 0.6367 | 0.7444 | 129 | 8,828 |
| HiGHS 1.16.0, stock | 10/10 | 1.2390 | 1.175–1.332 | 1.2234 | 1.2412 | 7 | 4,846 |
| HiGHS 1.16.0, reduced heuristic settings | 10/10 | 0.4894 | 0.480–0.510 | 0.4740 | 0.4928 | 11 | 2,639 |

| Timing | Reference | Median paired native/HiGHS ratio | Paired bootstrap 95% interval |
|---|---|---:|---:|
| End-to-end | HiGHS stock | 0.323 | 0.317–0.347 |
| End-to-end | HiGHS reduced heuristics | 0.795 | 0.788–0.896 |
| Solve only | HiGHS stock | 0.267 | 0.255–0.281 |
| Solve only | HiGHS reduced heuristics | 0.684 | 0.669–0.712 |

The end-to-end median was about **3.1× as fast as stock HiGHS** and **18% lower than reduced-heuristic HiGHS**. The latter arm disables six supported heuristic switches and sets the heuristic effort to zero. The bootstrap used 20,000 draws from the ten paired repetitions. It measures run-to-run variation on this input and machine. Median CPU time was 0.441 s native, 1.344 s stock HiGHS and 0.626 s reduced-heuristic HiGHS. Median process peak RSS including Python and imports was 44.2, 96.5 and 72.7 MiB respectively.

## A · Recover a certified incumbent

The previous Test 4 profile found the right schedule by its sixteenth relaxation, around 0.18 s after the internal search clock started. The witness entry gate compared its 6,610 original rows with a 4,096-row cap and returned `model_size` after zero limbs of work. The displayed schedule passed the tolerance audit. The certified pruning upper bound remained unset.

| 15-second experiment | Termination | End-to-end seconds | Nodes | Exact-witness outcome | Work charged |
|---|---|---:|---:|---|---:|
| A0 · Prior Test 4 patch | time_limit | 15.005 | 6,082 | model_size | 0 |
| A1 · Frozen rational witness checked inside the solver | optimal | 0.700 | 129 | sparse | 189,069 |
| A2 · Row cap raised to 8,192 | time_limit | 15.006 | 5,826 | free_columns | 35,973 |
| A3 · Automatic sparse active-basis witness | optimal | 0.730 | 129 | sparse_active | 297,894 |

At the same 100-node cap, A0 and A2 reported a lower bound of 123,749.28729. A1 and A3 reached 124,977.64326. Both certified versions also finished under the separate three-second cap. A1 is an oracle-assisted control. It checks the archived exact rational dispatch against all original rows and matches the current integer assignment before accepting it. A3 constructs the witness from its own candidate without fixture input. The matching node/pivot totals of A1 and A3 put the search-time gain on certification.

The independent fixture fixes the integer choices and near-active box sides, solves 671 independent active equations for 671 free dispatch columns, and checks every original row and domain. The largest rational coordinate numerator and denominator used 103 and 94 bits. The exact objective is

```text
233221679180436946363124415449579544398884764992119616121819521
/ 1861989284881097239439860095776488900253581384094784159744
```

The first outward binary64 endpoint is **125254.03936217066**. The shipping Rust path builds a sparse triangular basis over equality rows and candidate active inequalities. Floating-point slack only selects candidates for the exact arithmetic. The final check covers rows and bounds for the complete original model with discrete variables fixed to the sampled schedule. The old dense component route still serves smaller cases. Admission bounds the scan to 32,768 total rows plus columns and 100,000 nonzeros. Sparse basis storage is capped at 32,768 entries and the existing per-attempt and per-solve exact work budgets remain in effect. The first automatic eight-hour witness charged about 298,000 units and took roughly 7 ms. The reported rounded primal point is checked again before using its exact objective endpoint for pruning. A failed witness leaves the search without its proposed upper bound.

## B · Explain the proof tail

With rational certification switched off, the 2,000-node snapshot had **1,929 queued subproblems** with finite bounds, minimum **125,255.45768**. The displayed lower bound **125,254.03936215922** came from a closed node. It was 1.14e−8 below the audited incumbent. At the 15-second diagnostic the queue still held 5,609 nodes with minimum bound 125,585.29126. There were no unresolved leaves at those snapshots. The small displayed gap alone could neither authorize pruning the pending nodes nor prove closure.

With the sparse witness the original search pruned 60 nodes during dual reoptimization, finished in 129 nodes and reported no unresolved leaves. The frozen profile finishes in **95 nodes and 4,301 pivots**, with a finite certified upper bound and empty pending frontier. Existing bound comparisons suffice. The patch adds optional terminal diagnostics for closed, pending and unresolved bounds, including the number of live nodes with unknown bounds. The forced limit and cancellation tests keep these entries as applicable. See `evidence/near-frontier-2000.jsonl`, `near-frontier-15.jsonl` and `delivery-budgets.jsonl`.

An interruption during bound inference could reach model admission with still-open domains and surface as `unsupported`. The patch preserves the actual limit or cancellation status on that path and independently checks any supplied start. On the eight-hour model a tiny time limit returned `time_limit` before exploring a node. A 50-node limit kept the reference-cost incumbent and a finite lower bound, with 21 pending subproblems. A 125-pivot stop retained an unknown pending bound. A cancellation check stopped with a live queue and a checked incumbent. The negative-demand test used valid finite bounds derived from the unchanged rows, then returned infeasible. Three shuffled matrix controls, including reversible row scaling for seed 46, all closed in under 0.7 s.

## C · Reduce work on the original model

The search screen compared 68 initial arms (two option-name errors corrected and rerun), 26 follow-up combinations and five repeats of nine finalists. Full benchmark logs include cutoff intervals, presolve variants, cut rounds and families, symmetry widths, branching and diving, LP pricing and basis updates, heuristic controls and conflict options. These were pilots on January. Timing claims above come from fresh confirmation runs.

| Experiment family | Observed result and decision |
|---|---|
| Objective cutoff and reduced-cost fixing | Early verified dual cutoff helped. In the one-option screen disabling it raised work from 129 to 157 nodes and elapsed time from roughly 0.7 to 1.25 s. One improving-domain root refit tested 1,972 binary alternatives, certified 548 fixings and obtained 648 further propagated bound changes on the frozen profile. Refitting with the new certified incumbent retained the incumbent and worked in the existing tree, so it avoided model-rebuild work. |
| Presolve and cut budgets | Native without MIR used 134 nodes and a 0.467 s shortlist median. Adding one root refit reduced that to 95 nodes and 0.405 s. Two sweeps allowed gave the same search work, with only one used. MIR, GMI, flow covers, root separation, adaptive cuts, stronger presolve and singleton settings were exercised. Nine MIR cuts added only 14.57 to the original 123,584.04079 root objective. Removing MIR saved more total work than the stronger root pilots. |
| Symmetry and branching | Keeping two bits, warm node reoptimization, and a 32-node dive limit gave the best repeatable January combination. Other symmetry widths sometimes used fewer nodes. Disabling ordering with the old search profile reached the three-second cap, and cold node LPs reached that cap after 27 nodes. Strong/reliability branching, proof probes, conflict learning and different dive limits did not displace the winner in the screen. |
| LP kernel | Tested Devex, largest-infeasibility pricing, adaptive pricing/refactorization, refactor intervals, eta and Forrest–Tomlin and minimum-degree advice. The original working profile outperformed those alternatives after the tree and cutoff work were reduced. |
| Primal policy and shared start | A January primal redesign had low upside because the target arrives almost immediately. Root heuristic and feasibility-jump pilots did not beat the frozen profile. A common original-coordinate start gave 0.87 s native frozen, 1.20 s stock HiGHS and 0.32 s reduced-heuristic HiGHS in individual runs. The native supplied-start path bypasses symmetry and changes the search. |
| Parallelism | The 2/4/8-thread diagnostics all used 95 native nodes. The native mixed model is ineligible for the pure-binary subtree splitter. The tested numeric widths did not yield a clear native speedup. |
| Window cuts | The exact pure-binary trajectory screen checked the preconditions for joint startup and shutdown output envelopes. The root point violated none. Two valid hourly capacity covers were separated in 0.43 s including root LP. They left the root cost unchanged and caused a 406-node native search. The same added rows were tried in HiGHS. |

The frozen option override uses `block_symmetry_bits=2`, `dual_cutoff_interval=2`, `dive_node_limit=32`, `root_refit_sweeps=1`, `mir_cuts=false`, `one_sided_mip=true` and `decompose=false`. The new rational reconstruction is reached through ordinary native solving with rational certification enabled. The search profile is explicit in the experiment driver and benchmark README.

### HiGHS mechanisms and ablations

Stock HiGHS presolved the 6,610 × 7,424 MPS to **2,685 × 3,153** with 1,059 binaries. After cuts its root incumbent reached the reference cost through a sub-MIP. The inactive-integer restart reduced its model to **442 × 478 with 10 binaries** and it closed in seven nodes. The HiGHS source ties this restart to inactive integers after root evaluation, and applies reduced-cost fixing with domain propagation. The one-node run already found the target-cost schedule and reached a lower bound of 124,867.94203. [Pinned HiGHS MIP code](https://github.com/ERGO-Code/HiGHS/tree/f3f113d230429a8c0014b12ab0dd1a3847e58c55/highs/mip)

The presolve-off, restart-off and symmetry-off pilots took **0.861**, **1.149** and **1.137 s** respectively. Each reached the same objective. Their node counts were 9, 15 and 15. The faster reduced-heuristic mode used 11 nodes and 2,639 pivots versus 7 nodes and 4,846 pivots in stock. Restart count and node count alone miss substantial work in root heuristics and LPs. Setting heuristic effort to zero by itself kept the stock node and pivot counts. The same-machine ten-run result above includes the fastest settings found in this ablation. Solver-native traces are in `reference/`.

## D · Check reformulations and decomposition

- **Complete grouped trajectories.** Bounded propagation enumerated all locally admissible pure-binary assignments, including alternative startup categories. It reproduced exhaustive two-hour pattern counts and found **1,960** eight-hour patterns over 39 classes. The shared perspective builder produced 63,563 rows, 23,980 columns and 806 tied aliases for exact binary64 coefficients. Construction consumed about **10–11 s**. Native found an audited optimum-cost schedule and timed out after 15 s of solver time with bound 125,225.94. HiGHS closed this same formulation in four nodes and 1.10 s solve-only, 11.45 s including build and dispatch reconstruction. The native search on the original MPS wins the application clock.
- **Complete trajectory relaxation.** An independently rechecked rational dual bound for the full enumerated LP was **124,803.34829482129**, near the root value HiGHS reported after separation. The stronger bound quantifies the value of commitment-specific structure. The full master build already exceeds the original native proof time.
- **Fixed-schedule dispatch and Benders.** A native dispatch LP and exact replay produced a global affine commitment-cost cut with 1,632 discrete coefficients. At the known commitment its exact bound was within 1.5e−12 of the feasible rational dispatch cost. Across a commitment master with the original pure-binary rows and that one cut, the LP lower bound was only **71,085.98**. This pilot supports using dispatch for candidate checking, while a competitive master would require stronger bounds and additional cuts.

Production branch-and-price, separation across larger rolling windows, full Benders iterations, mixed-tree parallelism and presolve restarts remain research options for longer horizons. The prototypes measured complete path enumeration, a window cut screen, an exact enumerated relaxation and one dispatch cut. The January result uses the existing root refit. Parent/sibling replay with tighter factorization became unnecessary for January after the certified upper closed the full tree. The included trace and fixture support that diagnosis if another input leaves a genuine unresolved node.

## Held-out cases and regression

| Held-out eight-hour prefix | Audited cost | Frozen native (s) | Stock HiGHS (s) | Previous profile with sparse witness (s) |
|---|---:|---:|---:|---:|
| 9 February 2020 | 439,303.29211 | 2.8933 (1,550 nodes) | 3.6059 (53 nodes) | 4.4233 (1,524 nodes) |
| 5 March 2020 | 200,928.61716 | 0.3354 (51 nodes) | 0.3673 (1 nodes) | 0.5106 (47 nodes) |

All columns above are medians of three cold single-thread repetitions on the final applied build. Each solver/profile reached 3/3 on each date. The February native returned bound is about 0.000524 below its objective (1.2e−9 relative) and satisfies the recorded numerical closure checks. HiGHS found the same cost.

- **Horizon transfer.** The previous profile continued to prove January 1/2/4 h. With the new eight-hour profile the 12 h model reached 30 s with native cost 153,881.81 and lower bound 145,071.92. HiGHS closed at 148,851.67 in 4.92 s. For 24 h and 48 h native did not produce an audited incumbent within 30 s. HiGHS also timed out on both and returned feasible points. The long horizons still need a stronger primal policy and bound progress. These scale probes ran once per arm.
- **Regression pairs.** Ten rotating pairs per Test 2 model, all optima audited. A noisier pilot showed a 14% median increase on pp08a despite identical work. In the longer rerun, node counts, pivots and exact witness work were identical between builds and the median difference fell to about 1%.
 
| Test 2 model | Objective | Prior build median (s) | Patched median (s) | Nodes |
|---|---:|---:|---:|---:|
| pp08a | 7,350.00 | 0.4898 | 0.4846 | 1,647 |
| pp08aCUTS | 7,350.00 | 0.3532 | 0.3602 | 867 |
| set1ch | 54,537.75 | 0.1303 | 0.1304 | 194 |

- **Other checks.** vpm1 proved 20 at root. The one-second vpm2 and bell5 controls reached their limits. J30/J60 produced audited makespans 43 and 77. The GTOC12 tiny selftest checked 29 schedules over four forms. The LP suite compared 600 cases with SciPy and passed all 600. The one-sided oracle exercised 300 cases with no wrong results.
- **Build and interfaces.** Rust workspace passed 283 tests. The decision-capture configuration passed 214 including overlapping tests. Python passed 480 with one skip, including the short-horizon formulation. Clippy with warnings denied and Rust formatting passed. The worker discovery tests passed 36 checks and the local job tutorial ran with schema validation.

## Reproduction

The ZIP contains the verified cumulative source patch, the previous Test 4 control patch, the two diagnostic ablation deltas, the plan, original MPS exports and column maps with identities, per-run JSONL and scripts. The README gives the clean apply and rerun commands. `manifest.json` pins the Git trees and toolchain. `SHA256SUMS` covers the extracted entries. The archived comparison uses `experiments/campaign.py`, and the independent rational fixture can be revalidated with `experiments/replay_incumbent.py`.
