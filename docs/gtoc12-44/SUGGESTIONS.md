# LP-IP-craft on 44-asteroid clusters: what to try to pass HiGHS

**Three small changes close the coverage gap on seeds 60001–60030 in my reruns: 30/30 seeds proved, against 26/30 for the frozen profile.** Two are switches or caps that already exist in the code, one is a one-line edit. The largest single lever is the certified GMI root cut family, which the 120-cycle campaign never enabled.

| Profile, 15 s, one run per seed | Proved | PAR-2 s | Nodes, all seeds | Misses |
|---|---:|---:|---:|---|
| Frozen | 26/30 | 6.94 | 123,146 | 60004, 60014, 60017, 60018 |
| + strong-branch caps lifted (S2) | 29/30 | 3.97 | 87,772 | 60004 |
| + GMI root cuts (S1) | 29/30 | 3.25 | 26,085 | 60018 |
| + GMI + MIR root cuts | 27/30 | 4.32 | 20,504 | 60018 timeout; 60016, 60020 `numerical_failure` |
| + S2 + reduced-cost fixing at all depths (S3) | 29/30 | 3.51 | 66,206 | 60004 |
| **+ S1 + S2 + S3** | **30/30** | **2.32** | 22,106 | none |
| HiGHS 1.16.0, published | 30/30 seeds, 148/150 runs | 9.79 | | |

Read these numbers with four limits in mind:

- **Different host.** I ran on a 2-core cloud box, about 18% slower than the published AMD EPYC 9V74 times (median, frozen profile). HiGHS was not rerun; its row is from the log.
- **One run per seed.** The solver is deterministic, so repeats add nothing (see section 6).
- **The cohort is no longer blind.** I chose these changes while looking at seeds 60001–60030. Any claim needs a fresh block.
- **Thin margin on one seed.** In the combined row, 60018 takes 11.8 s here. HiGHS's published median on it is 8.9 s.

## 1. What was checked

- **Native code.** I applied `patches/cumulative.patch` to `a29cec9` and built it with Rust 1.97. The frozen profile reproduces the published node count exactly on all 26 solved seeds (904, 41, 183, 6177, ...), so the build is faithful. All `file:line` references below are to this patched tree.
- **HiGHS code.** Checkout at `f3f113d`, the commit the reference binary reports.
- **Experiments.** Option-only panels ran through the Python API. Code-level trials used throwaway environment switches in a scratch copy; nothing here is a finished patch.

## 2. Where the frozen profile loses

The four HiGHS-only seeds are pure proof problems. The route-improved start is already the optimum on all four and is certified within 0.07 s. The remaining 15 s goes into a tree of 11,600–17,100 nodes that ends 0.8–2.0 kg short in the published runs.

Three observations from the run data and a profile of seed 60004:

- **The root gets 0.13 s of a 15 s budget.** After the mining rounds the root bound is still 10.7, 24.9, 38.9 and 19.0 kg above the optimum on the four seeds. HiGHS spends most of its time at the root and then needs 23–324 tree nodes.
- **Strong branching does not run.** The frozen run of 60004 makes 2 probes with 6 pivots in the whole solve. Every run journal in the archive that reports the counter shows 0, 2 or 3 probes. HiGHS spends 57–73% of its simplex work on strong branching (your log).
- **Only 29% of time is simplex iterations.** The rest of the 60004 profile:

| Share of 15 s, seed 60004, frozen, instrumented build | Seconds | % |
|---|---:|---:|
| Basis refactorization (about 6,700, 0.83 ms each) | 5.56 | 37 |
| Simplex iterations (FTRAN, BTRAN, pricing, ratio test) | 4.34 | 29 |
| Propagation at node entry | 2.23 | 15 |
| Per-node checks (safe bound, residual acceptance, copies) | 1.96 | 13 |

## 3. Suggestions with measurements

### S1. Enable the certified GMI root cuts

- **HiGHS:** every root round runs tableau and path-aggregation separators next to implied-bound and clique cuts. [HighsSeparation.cpp#L45-L180](https://github.com/ERGO-Code/HiGHS/blob/f3f113d/highs/mip/HighsSeparation.cpp#L45-L180)
- **LP-IP-craft:** certified GMI and MIR separators exist in `certified_cuts.rs`, but `gmi_cuts` and `mir_cuts` default to false and the frozen profile leaves them off. No cycle, harness script or profile in the archive sets either one, and every recorded run reports zero GMI and MIR cuts.
- **Measured:** `gmi_cuts=true` alone proves 29/30 and cuts total nodes from 123,146 to 26,085. Seed 60004 goes from timeout to 1.15 s.

| Root bound minus optimum, kg | Mining cuts only | + GMI | + GMI + MIR |
|---|---:|---:|---:|
| 60004 | 10.73 | 5.33 | 1.86 |
| 60016 | 8.65 | 4.64 | 3.73 |
| 60017 | 38.85 | 9.82 | 9.99 |
| 60018 | 18.95 | 8.51 | 8.13 |
| 60020 | 24.34 | 10.06 | 5.23 |

- **Cost:** nodes get about twice as expensive with the denser rows, and some easy seeds slow down (60003 0.37 → 1.41 s, 60008 1.73 → 3.29 s in the combined profile). A rule that skips generic rounds when the root gap is already small would protect them.
- **Try next:** GMI + MIR gives the smallest trees but is blocked by S4.

### S2. Fix the strong-branching work accounting

- **HiGHS:** keeps probing until the best-scoring candidate is reliable in both directions. Its budget is 25,000 iterations plus an eighth of the other LP work while at most two restarts have happened, and four times that afterwards. The default reliability threshold is 8. [HighsSearch.cpp#L1120-L1136](https://github.com/ERGO-Code/HiGHS/blob/f3f113d/highs/mip/HighsSearch.cpp#L1120-L1136) · [HighsOptions.h#L1217-L1221](https://github.com/ERGO-Code/HiGHS/blob/f3f113d/highs/lp_data/HighsOptions.h#L1217-L1221)
- **LP-IP-craft:** each probe charges `cap * unit` to `strong_work`, where `cap` is the pivot limit (64) and `unit` is `nnz + n + m` of the cut model, about 18,400 on 60004. That is roughly 1.2 million per probe against `branch_probe_work = 2_000_000`, whatever the probe really used. `lib.rs:2756-2769`
- **Measured:** on 60004 the budget is gone after 2 probes that used 6 pivots, and 395 later attempts exit at once. Across the frozen panel the median is 2 probes per solve, maximum 3. The campaign tried `reliability_max_probes` of 64 and 128 but no cycle set `branch_probe_work`.
- **Result of lifting both caps** (`branch_probe_work=1e10`, `reliability_max_probes=1024`): 29/30, PAR-2 6.94 → 3.97 s, median time ratio 0.87 on the 26 jointly solved seeds, worst 1.15. The solver then makes a median of 252 probes per solve (at most 514) and at most 4,400 probe pivots.
- **Try:** charge actual probe pivots. Replace the fixed 1,024-probe ceiling in `validate` (`lib.rs:605`) with a share of total pivots, as HiGHS does.

### S3. Reduced-cost fixing at every depth

- **HiGHS:** calls `propagateRedCost` after every node LP, then propagates and re-solves the node if the domain changed. [HighsSearch.cpp#L1008-L1035](https://github.com/ERGO-Code/HiGHS/blob/f3f113d/highs/mip/HighsSearch.cpp#L1008-L1035)
- **LP-IP-craft:** the safe opposite-domain test only runs at `node.depth <= 8`. `lib.rs:2279`. Trees here reach depth 45, so nearly all nodes skip it.
- **Measured**, with S2 on and the depth test removed: 60018 11.3 s / 10,142 nodes → 8.2 s / 6,250 nodes; 60014 8.0 → 6.0 s; 60010 7.6 → 5.8 s; 60016 8.6 → 6.0 s. Panel PAR-2 3.97 → 3.51 s. Seed 60004 stays open, with its 15 s gap down from 1.51 to 0.86 kg.
- **Try:** drop the depth cap. The 64-trial limit and the `0.9 * gap` prefilter already bound the cost.

### S4. Do not abort the proof at a rejected integral leaf

- **LP-IP-craft:** when a node LP has no fractional integer and `consider` rejects the rounded point, the whole solve returns `numerical_failure`. `lib.rs:2362-2373`
- **Measured:** this is the failure that hits GMI + MIR: seed 60016 at node 83 and 60020 at node 111, both confirmed with a trace at the exit site. Seed 60022 returns the same status with GMI + MIR + S2; I did not trace that one. Each family alone is clean on 60016 and 60020. I did not find which row the rounded point violates.
- **Try:** fix the integers and re-solve the continuous part (`Lp::fix_for_certification` already does this for incumbents). If that fails, branch on the least-integral column or keep the node open. A failed run counts as a miss, so this decides whether MIR is usable.

### S5. Record pseudocosts for children pruned by the safe cutoff

- **LP-IP-craft:** with `safe_node_pruning`, a child pruned by bound leaves the loop at `lib.rs:1998-2007`, before `pseudocosts.record` at `lib.rs:2066-2068`. Every solved prune on 60004 takes this path (3,714 of 3,714), so the children with the largest objective gain never update the pseudocosts.
- **Measured**, recording the capped bound in that branch, on top of S2 + S3, over the 11 slowest solved seeds: 7 get faster, 2 slower, 2 stay within 2% (60017 7.9 → 5.3 s, 60006 10.2 → 8.7 s, 60005 5.6 → 6.9 s). Seed 60004 stays open. On the frozen profile alone it proves 60017 at 13.6 s and nothing else.
- **Try:** a modest, cheap gain. HiGHS also keeps a separate cutoff-rate score per variable. [HighsPseudocost.h#L310-L349](https://github.com/ERGO-Code/HiGHS/blob/f3f113d/highs/mip/HighsPseudocost.h#L310-L349)

## 4. Suggestions with measured potential, not yet built

### S6. Incumbent-guided LP probing at the root

- **HiGHS:** root reduced-cost fixing, probing and restarts with presolve shrank strengthened 1039 from 816 × 1,151 to 31 × 41 (your plan). [HighsMipSolverData.cpp#L2554-L2567](https://github.com/ERGO-Code/HiGHS/blob/f3f113d/highs/mip/HighsMipSolverData.cpp#L2554-L2567)
- **LP-IP-craft:** `root_fix::narrow_box` tests the opposite value of each binary with a Lagrangian bound from one cached dual vector. `root_fix.rs:23-88`
- **Emulation:** I rebuilt the native root relaxation in Python (threshold rows plus the mining family; the LP value matches native on 60004 to every printed digit). For each free binary I solved the LP with the value opposite to the incumbent and fixed it when the bound could not beat the incumbent.

| Seed | Free binaries after reduced-cost test | After LP probing | Probes / pivots |
|---|---:|---:|---:|
| 60004 | 788 | 235 | 1,530 / 4,393 |
| 60014 | 953 | 494 | 1,953 / 7,536 |
| 60017 | 1,023 | 718 | 2,475 / 9,695 |
| 60018 | 897 | 373 | 1,697 / 6,480 |

- **Effect on the native tree**, with those fixings applied to the input bounds and the exact start: frozen goes from timeout to 8.1, 6.2 and 12.2 s on 60004, 60014 and 60017. Seed 60018 still times out, 0.17 kg short. With S2 + S3 it helps three seeds and hurts 60018 (7.1 → 12.4 s). The probing cost is not in these times; at native's tree rate it is on the order of a second.
- **Try:** a probing sweep after the cut loop, with a safe dual bound per fix. Expect a mixed result per seed.

### S7. Objective cutoff inside the dual simplex

- **HiGHS:** sets the incumbent as an objective limit on every node and probe LP. [HighsSearch.cpp#L932](https://github.com/ERGO-Code/HiGHS/blob/f3f113d/highs/mip/HighsSearch.cpp#L932) · [#L410](https://github.com/ERGO-Code/HiGHS/blob/f3f113d/highs/mip/HighsSearch.cpp#L410)
- **LP-IP-craft:** `phase_two` has no limit; every pruned node is solved to optimality. `lp.rs:1504-1568`
- **Potential:** with S2 on, 45% of all pivots on 60004 and 65% on 60018 are spent in node LPs that end up pruned by bound. Stopping at the crossing saves some share of those.
- **Try:** every few pivots, once the dual objective passes the cutoff, evaluate the safe bound and stop if it certifies.

### S8. Separate the mining family in the tree

- **HiGHS:** separates at tree nodes into a global cut pool with aging. [HighsMipSolver.cpp#L734-L739](https://github.com/ERGO-Code/HiGHS/blob/f3f113d/highs/mip/HighsMipSolver.cpp#L734-L739)
- **LP-IP-craft:** mining rows are added in at most 5 root rounds. Below the root they are separated only at depth < 4, in a side LP whose rows are discarded. `lib.rs:2131-2146`, `choice_mass.rs:234-300`
- **Potential:** the complete family is only 1,064–1,113 rows per instance, of which about 30–45 enter at the root. At branched nodes of depth ≥ 4, 16% (60004) and 14% (60018) violate at least one unused row, by 1.3 and 0.7 kg per violated pair on average. The gap being fought is 1–2 kg.
- **Try:** append violated rows to the main LP as global cuts. Queued basis snapshots stay valid if new rows enter as basic slacks.

### S9. Cheaper bases and nodes

- **Refactorization, 37% of time.** A run restores a queued basis snapshot 3,000–3,800 times, and most restores end in a full refactor (`lp.rs:543-575`). That is why raising `refactor_interval` from 16 to 64 only lowers tree refactors from 6,615 to 4,119. The basis is nearly triangular (13,000 factor entries for 1,307 rows), so 0.83 ms per factorization looks improvable.
- **Propagation, 15%.** `NodeBox::enter` resets to root bounds and replays the path, then all propagators run from scratch: 368 implied bound changes per node. `lib.rs:1372-1400`, `lib.rs:1777-1825`. A trail with incremental undo would make a dive child cost its own delta.
- **Node checks, 13%.** One safe bound, one residual acceptance and fresh `point`/`duals` vectors per node.

## 5. Suggestions from the code comparison only

- **S10. Use probe results as proofs.** HiGHS fixes the other side when a probed child is infeasible or over the cutoff, stores both child bounds, and reuses each probe solution to bound other candidates. [HighsSearch.cpp#L417-L719](https://github.com/ERGO-Code/HiGHS/blob/f3f113d/highs/mip/HighsSearch.cpp#L417-L719). Native discards the status ("a branching hint only", `lib.rs:2820-2825`), picks candidates by fractionality rather than score (`lib.rs:2697-2716`) and counts each probe as a node (`lib.rs:2790`). Simply probing deeper than depth 8 gave no consistent gain in a quick test, so the value is in the proofs, not the depth.
- **S11. Conflict constraints from dual proofs.** HiGHS turns each bound-exceeding or infeasible node into a proof constraint that is propagated elsewhere. [HighsSearch.cpp#L188-L250](https://github.com/ERGO-Code/HiGHS/blob/f3f113d/highs/mip/HighsSearch.cpp#L188-L250). Native computes the same Lagrangian bound and uses it for that node only.
- **S12. Restarts and a policy portfolio.** HiGHS restarts the tree when it estimates a huge tree, keeping pseudocosts and fixings. [HighsMipSolver.cpp#L520-L586](https://github.com/ERGO-Code/HiGHS/blob/f3f113d/highs/mip/HighsMipSolver.cpp#L520-L586). Native's first branchings use no history. Variability is large: the preceding profile proves 60004 in 6.0 s where the frozen one times out, and the reverse holds on 60006, 60010, 60013 and 60016.
- **S13. Root stagnation rule.** Separation stops after three rounds that each gain less than 0.1% of the objective, about 3 kg (`rootcuts.rs:166-173`, `227`). That per-round threshold is larger than the 1–2 kg the tree fails to close. With GMI on 60018 the loop stops at 8.5 kg; a lower threshold reaches 7.4 kg and `mip_cut_limit=32` reaches 6.3 kg. Solve time moved both ways in three trials, so measure before adopting.
- **S14. Cached root rechecks are inert here.** The sweep fired on 7 of 30 seeds and certified 0 fixings in every panel I ran. It only triggers when the incumbent improves in the tree, and it reuses one dual vector. HiGHS stores bounds for many cutoff levels from each root separation round. [HighsRedcostFixing.cpp#L195](https://github.com/ERGO-Code/HiGHS/blob/f3f113d/highs/mip/HighsRedcostFixing.cpp#L195)
- **S15. Node selection.** Native dives to the child nearest the LP value, then pops best-bound (`lib.rs:1350-1358`, `2331-2350`). HiGHS plunges and mixes best-estimate with periodic best-bound picks. [HighsMipSolver.cpp#L667-L685](https://github.com/ERGO-Code/HiGHS/blob/f3f113d/highs/mip/HighsMipSolver.cpp#L667-L685). Fewer far jumps would also cut the restore refactors in S9.

## 6. Benchmark notes

- **Seeds are the unit.** Node counts are identical across the five repetitions, so 130/150 is 26 seeds times five and "60004 regressed from five proofs to zero" is one event. One lost seed costs five runs, which already fails the run-coverage gate against HiGHS's 148.
- **HiGHS has a floor, not a tail.** Its per-seed median times span 3.6–14.1 s. Native's median is near 1 s. Coverage is decided entirely by native's slowest few seeds, so margin on those matters more than median speed.
- **Reserve a new block.** Seeds 60001–60030 informed everything above. Your plan's rule applies: freeze, then run 70001–70030.

## 7. Suggested order

1. S2 and S3. Both are a few lines; confirm on the 50001–50030 development seeds.
2. S4, then S1 with GMI, then GMI + MIR, with a guard for small root gaps.
3. S7 and S9 for margin on cases like 60018.
4. S6 and S10 as the next proof mechanisms.
5. Freeze and run a fresh cohort.

## 8. Reproduce

Option-only profiles, added to `profiles/frozen.json`:

```json
{"branch_probe_work": 10000000000, "reliability_max_probes": 1024}
{"gmi_cuts": true}
{"gmi_cuts": true, "mir_cuts": true}
```

Scratch edits used for S3 and S5 (`crates/native/src/lib.rs`, patched tree):

```rust
// S3, line 2279: remove the depth test
let fixes = if settings.reduced_cost_fixing && limit > 0 {

// S5, inside `if let Some(bound) = cutoff {` at line 1998
if let Some(origin) = node.origin {
    pseudocosts.record(origin, bound.min(pool.upper));
}
```

Panels ran one or two at a time on two cores with a 15 s limit, the minimum-fuel start and the same matrix builder as `benchmarks/gtoc12/run.py`. The S1 + S2 + S3 and S2 + S3 rows used a small Rust driver instead of the Python API, timing the solver call only.
