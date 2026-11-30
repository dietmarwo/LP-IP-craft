# GTOC12 fixed-route refinement: LP-IP-craft, HiGHS and Gurobi

30 November 2026

On 30 generated clusters of 44 asteroids, LP-IP-craft with its tuned profile
proved the best transfer schedule for **30 of 30 clusters** within 15
seconds. The preceding LP-IP-craft profile and HiGHS 1.16.0 each proved
**29 of 30**, and Gurobi 14.0.0 proved **30 of 30**. In a separate matched
comparison with Gurobi, LP-IP-craft was faster on **18 of 30 clusters**, and
its median paired solve time was **24% lower**. The 95% interval of that
median includes an even match.

The profile is tuned for this generated problem family. The timed cases are
generated substitutes for the routes and transfer tables an upstream search
would supply, not a real mission.

## Where the benchmark fits into global search

The fcmaes GTOC12 example takes a cluster of 44 asteroids from JPL's winning
solution and a precomputed graph of dated, fuel-costed transfers. Parallel
BiteOpt searches over asteroid visit sequences. Its evaluator follows the
first usable transfer and starts another ship when a route cannot continue
within the timing or fuel limits. The example proposes a second optimization
that keeps the sequence and revisits the choice of transfers.
[Pinned fcmaes example](https://github.com/dietmarwo/fast-cma-es/blob/4d97e4930010dd465b274afbab2980cacbe68a58/examples/gtoc12/gtoc12.py#L2) ·
[Second-stage proposal](https://github.com/dietmarwo/fast-cma-es/blob/4d97e4930010dd465b274afbab2980cacbe68a58/examples/gtoc12/gtoc12.py#L99-L106)

**Steffen Limmer of Honda Research wrote and contributed the original Gurobi
code for this fixed-route refinement.** Given each ship's ordered asteroid
visits and a table of transfer opportunities, the mixed-integer model selects
exactly one transfer per leg. The arrival epoch of one leg must allow the
chosen departure on the next, and each ship has a propellant budget. For an
asteroid visited twice, the fleet collects `(10 / 365.25) × |arrival₂ −
arrival₁|` kilograms, with epochs in days. The objective is the total over
the fleet; with a fixed fleet size, maximizing total and average mined mass
ranks schedules the same way.

This makes the solver useful after global search. A candidate route fixes
*which* asteroids each ship visits and in what order. The refinement decides
*when* the visits happen, including the coordination between the ships that
deploy a miner and collect from the same asteroid. Its optimality claim
applies to that route and to the opportunities in the supplied table. Finding
connected clusters and physically feasible transfers remains a separate
search problem. The competition also involves Earth departure and return,
low-thrust trajectory feasibility and its own scoring.
[Official GTOC12 problem](https://gtoc12.tsinghua.edu.cn/competition/theProblem)

## What was measured

The timed cases are **generated connected clusters**
([`benchmarks/gtoc12/cluster.py`](../../benchmarks/gtoc12/cluster.py)). Each
has eight ships, ten legs per ship, 88 visits to 44 asteroids, and 20
opportunities per used directed pair before pruning. Dates span 5,479 days,
the fuel budget is 1,500 kg per ship, and the generator plants a feasible
schedule. The fcmaes example's real transfer graph was not used for these
timings.

Across the 30 final seeds, the median improvement from the common
minimum-fuel schedule to the verified optimum was **894.36 kg per fleet**,
and the median per-cluster gain was **40.69%**. Seed 70018, for example,
improved from **1,668.12 to 2,608.27 kg** on the same eight routes. These
gains start from the minimum-fuel schedule; the gain over a BiteOpt-optimized
incumbent on a real mission was not measured.

### Final comparisons on seeds 70001–70030

| Matched campaign | Solver | Verified optimal runs | Clusters proved in ≥3 of 5 runs | Mean PAR-2 |
|---|---|---:|---:|---:|
| HiGHS comparison | LP-IP-craft, final profile | 150/150 | 30/30 | 1.024 s |
| HiGHS comparison | LP-IP-craft, preceding 120-cycle profile | 145/150 | 29/30 | 2.509 s |
| HiGHS comparison | HiGHS 1.16.0 | 145/150 | 29/30 | 9.127 s |
| Gurobi comparison | LP-IP-craft, same final profile | 150/150 | 30/30 | 1.007 s |
| Gurobi comparison | Gurobi 14.0.0 | 150/150 | 30/30 | 1.176 s |

Every solver returned a feasible schedule on every final run. The five extra
proofs over the preceding profile and over HiGHS are **one additional
cluster against each**, repeated five times, and they missed different
clusters. On 70001 the preceding profile already had the best score but
could not prove it within the limit. On 70018 HiGHS reached a median
incumbent of 2,594.22 kg at the limit, below the 2,608.27 kg optimum. The
benchmark counts cases and proofs; it does not enumerate distinct feasible
schedules.

| LP-IP-craft final time divided by competitor time | Jointly solved clusters | Median ratio | 90th percentile | Seed-bootstrap 95% interval for the median |
|---|---:|---:|---:|---:|
| Versus preceding LP-IP-craft | 29 | 0.611 | 1.738 | 0.428–0.746 |
| Versus HiGHS | 29 | 0.068 | 0.263 | 0.053–0.108 |
| Versus Gurobi | 30 | 0.762 | 1.936 | 0.574–1.084 |

The paired median corresponds to about **14.7 times the speed of HiGHS** on
the 29 jointly solved clusters. Against Gurobi the result is much closer: on
seed 70009 LP-IP-craft took **0.564 s** and Gurobi **2.965 s**, on 70020
Gurobi took **0.938 s** and LP-IP-craft **3.641 s**. Against the preceding
profile the median is faster but the tail is not: on 70014, 70022, 70012 and
70020 the final profile takes 1.7 to 2.1 times as long, with similar node
counts, because denser cut rows and more probing make each node more
expensive.

### How proof coverage evolved

Different rows use different seeds, so compare solvers **within** a row. The
final comparison above also reran the preceding profile on the same seeds to
measure the improvement directly.

| Stage and instance set | LP-IP-craft optimal runs | HiGHS optimal runs | What the stage showed |
|---|---:|---:|---|
| Original 44-asteroid pilot, seeds 12, 37, 83 | 0/3 | 3/3 | Stock LP-IP-craft 0.33.0 returned the warm starts at the limit. Gurobi also proved 3/3, with a median solve time of 0.893 s. The pilot predates the outward rounding of the derived bounds (the `--historical` model). |
| First patched holdout, 16 asteroids, cold start | 50/50 | 50/50 | LP-IP-craft took 0.109 times HiGHS's time at the paired median. |
| First patched holdout, 44 asteroids | 20/50 | 31/50 | The first changes scaled to 5 of 10 majority-solved clusters; HiGHS reached 7 of 10. |
| Initial 44-asteroid qualification, seeds 2001–2010 | 35/50 | 23/50 | Informed development. Five HiGHS runs on 2003 hit the process watchdog. |
| 30-cycle release, seeds 50001–50030 | 116/150 | 137/150 | LP-IP-craft was fast on jointly solved cases but reached 23 of 30 clusters against 28 of 30. |
| 120-cycle release, seeds 60001–60030 | 130/150 | 148/150 | LP-IP-craft improved from 107 to 130 proofs against its predecessor on the same seeds; HiGHS still led on coverage ([log](CAMPAIGN-120.md)). |
| Final profile after the 15-suggestion review, seeds 70001–70030 | 150/150 | 145/150 | LP-IP-craft reached 30 of 30; HiGHS and the preceding profile each reached 29 of 30 ([results](RESULTS.md)). |

## What was changed

**First, all solvers get the same, tighter model.** The epoch and
mined-mass variables are bounded by the mission horizon. The fixed mining
big-M of 100,000 is replaced by separate bounds derived from each pair of
possible arrival windows, rounded outward so that a feasible schedule stays
feasible. A forward and backward minimum-fuel pass removes a transfer only
when it cannot be part of a chronological, fuel-feasible path for its ship.
Every primary solver receives the resulting sparse matrix and starting
point, so these shared improvements cannot explain a difference between
solvers.

The changes below are inside LP-IP-craft and are documented as options in
[the API reference](../api.md#exactly-one-models-and-proof-search-since-0340). The
measurements come from development runs that varied single settings or small
groups of them. Each comparison has its own baseline, so the gains do not
add up.

| Solver change | Why it helps this refinement | Measured evidence |
|---|---|---|
| Certify feasible schedules and exclude incompatible transfers | Epochs and mining values are reconstructed from the integer choices. A certified incumbent permits bound pruning. For each time threshold, a late incoming leg conflicts with every outgoing leg that has already departed, and one inequality expresses the whole conflict. | On 16-asteroid seed 12, exact incumbent reconstruction brought the run to 16,939 node LPs. Adding 176 timing inequalities brought it to 876 and cut solve time from 3.71 to 0.31 s. |
| Strengthen the mining bound and improve the incumbent early | Upper bounds on mined mass follow from the discrete arrival choices. A fuel-feasible route search then improves complete schedules while keeping the asteroid order. This narrows the interval between achievable mass and the best remaining bound. | On a 16-case development panel, five mining-cut rounds proved 12 cases against 7 with one round. On 44-asteroid seed 1019, route improvement raised the starting 1,959.86 kg to 2,718.47 kg. |
| Add Gomory mixed-integer cuts selectively | They remove fractional solutions that survive the timing and mining constraints. Generic separation is delayed, and the certified gap limits extra work when the proof is nearly finished. | Enabling GMI on a 12-case panel raised proofs from 7 to 12 and lowered total native nodes from 106,593 to 16,596. The final profile uses a two-round delay and a 6 kg gap guard. |
| Spend branching work where it can produce a proof | Tentative branch LPs are metered by actual simplex pivots, certified child bounds are reused, and cutoff observations rank later candidates. Reduced-cost tests may fix choices throughout the tree. | With cuts and probing held fixed, extending fixing to all depths reduced nodes from 18,548 to 13,303 and kept 12 of 12 proofs. On a separate eight-case comparison, proof-aware probe ranking reduced PAR-2 from 2.877 to 2.127 s. |
| Stop an unpromising LP early and reuse its basis longer | During the dual simplex, an outward-safe bound is checked against the incumbent. The basis factorization is rebuilt less often while updates remain effective. | Checking the cutoff every four pivots reduced pivots from 177,604 to 133,542 on 12 cases with unchanged proof coverage. On a ten-case panel, raising the refactor interval from 16 to 64 pivots reduced refactorizations from 10,895 to 6,195. |

The final profile combines these changes. The development comparisons show
which parts improved LP-IP-craft against itself; the matched Gurobi run
measures their combined result and does not attribute the 24% median time
advantage to any one change.

### What the competitor traces showed

Gurobi's presolve left no continuous variables on the 30 final seeds; HiGHS
kept 24 on 70009 and 27 on 70018. Across the 30 final seeds, the median
reported LP iterations were about **4,088 for LP-IP-craft**, **7,043 for
Gurobi** and **28,853 for HiGHS**. Each solver counts internal work in its
own way, so elapsed time and proof coverage remain the primary comparison.

Two follow-up tests help to interpret the result.

- **Give the other solvers the timing information explicitly.** On 70018,
  the transfer incompatibilities added as model rows (`--thresholds`) let
  HiGHS prove the optimum in **11.412 s**, after five misses on the primary
  formulation. Gurobi took **1.306 s** with those rows, down from a
  **4.026 s** baseline median, and so beat LP-IP-craft's **2.404 s** primary
  median on that seed. Each strengthened run was a single diagnostic; the
  30-seed head-to-head used the shared primary formulation.
- **Reduce the price HiGHS pays to choose a branch.** In one further run per
  seed, HiGHS spent a median **60.5%** of its LP iterations on strong
  branching. Lowering its pseudocost reliability threshold from 8 to 0
  removed those probe iterations. The median node count rose from **132 to
  806**, the median elapsed time from **8.79 to 11.08 s**, and proof coverage
  fell from **29 of 30 to 27 of 30**. Probing costs time but saves more
  search on these cases.
  [HiGHS option definitions](https://ergo-code.github.io/HiGHS/dev/options/definitions/#mip_pscost_minreliable)

## Independent rerun

The repository review reran the final comparison on a slower two-core host,
one run per seed (see [REVIEW.md](REVIEW.md) for the native side).

| Check | Report | Rerun |
|---|---|---|
| LP-IP-craft final profile | 30/30 clusters | 30/30; node counts identical to the delivered journals on every seed |
| Gurobi 14.0.0 (size-limited license) | 30/30 | 30/30, scores and bounds equal to the optimum within 0.00001 kg |
| LP-IP-craft / Gurobi, median ratio | 0.762, faster on 18 of 30 | 0.78 and 0.89 in two reruns, faster on 19 and 20 of 30 |
| Gurobi median LP iterations | 7,043 | 7,222 with the harness's Gurobi arm |
| Gurobi presolve, continuous columns left | none on 70009, 70018 | none on all 30 seeds |
| HiGHS presolve, continuous columns left | 24 on 70009, 27 on 70018 | the same |
| HiGHS share of LP iterations in strong branching | 60.5% (median) | 60.5% |
| HiGHS with reliability threshold 0 instead of 8 | median nodes 132 → 806, proofs 29 → 27 of 30 | median nodes 132 → 772, proofs 27 → 20 of 30 |
| 70018 with timing rows | HiGHS 11.412 s, Gurobi 1.306 s | HiGHS 14.5 s, Gurobi 1.15 s |

Times on this host are about 1.25 times the report's for every solver, so
HiGHS, whose times lie closest to the limit, also missed 70008 and 70029 at
15 s here, besides 70018.

## Measurement and reproducibility

- **Inputs and budget.** Five fresh processes per solver per seed, one
  solver thread, paired runs pinned to the same CPU in interleaved order, a
  15 s solve limit, zero requested relative and absolute MIP gaps.
  LP-IP-craft's cuts, heuristics and proof work count toward its solve time.
  Input generation, shared preprocessing, solver model assembly and external
  checking are timed separately. The host was an AMD EPYC 9V74 under Linux.
- **Verification.** A proof requires optimal termination within the budget,
  a feasible schedule reconstructed independently from the original
  transfers, and agreement between its score and the solver's bound within
  0.00001 kg. All **450 of 450** schedules from the HiGHS comparison and
  **300 of 300** from the Gurobi comparison passed exact row replay. Exact
  replay verifies feasibility; optimality rests on the solver's bound.
- **Timing summaries.** PAR-2 averages successful solve times and charges
  30 s for each missed proof. Paired ratios divide the median successful times
  of the two solvers on each cluster that both solved in at least three of
  five runs, then take the median across clusters. The bootstrap resamples
  clusters.
- **Scope of tuning.** The 70000-series inputs and the final native settings
  were frozen before evaluation. Gurobi and HiGHS used their standard search
  policies with the stated thread, seed, gap and tolerance controls. The
  Gurobi campaign reran the frozen native solver on the same inputs.
- **Code and evidence.** The solver changes are in LP-IP-craft 0.34.0 (pull
  request #60); the profile is
  [`benchmarks/gtoc12/profiles/suggestions.json`](../../benchmarks/gtoc12/profiles/suggestions.json).
  The harness in [`benchmarks/gtoc12`](../../benchmarks/gtoc12/README.md) has
  native, HiGHS and Gurobi arms. The HiGHS comparison journals ship in the
  delivery archive listed in [EVIDENCE.md](../EVIDENCE.md#gtoc12-44-asteroid-evidence);
  the Gurobi comparison and the diagnostic runs were made after that archive
  and are recorded only in the table below.

## Appendix: results for every final cluster

Mass is total fleet yield in kg. Times are median seconds to verified
optimality over five runs. A and B are the independently timed HiGHS and
Gurobi comparisons; both LP-IP-craft columns use the same frozen settings.
On 70018 HiGHS reached the time limit in all five runs.

| Seed | Start kg | Optimum kg | LP-IP-craft A (s) | HiGHS A (s) | LP-IP-craft B (s) | Gurobi B (s) |
|---:|---:|---:|---:|---:|---:|---:|
| 70001 | 2,090.65 | 3,019.41 | 1.134 | 8.636 | 1.146 | 0.641 |
| 70002 | 2,344.48 | 3,237.26 | 0.329 | 8.975 | 0.321 | 1.038 |
| 70003 | 2,399.64 | 3,340.10 | 0.490 | 7.014 | 0.443 | 0.609 |
| 70004 | 2,441.78 | 3,322.98 | 0.312 | 10.990 | 0.275 | 0.729 |
| 70005 | 2,427.38 | 3,383.66 | 0.294 | 8.484 | 0.276 | 0.236 |
| 70006 | 2,190.99 | 3,110.53 | 0.837 | 9.059 | 0.776 | 0.451 |
| 70007 | 2,326.76 | 3,406.21 | 0.187 | 3.449 | 0.176 | 0.166 |
| 70008 | 1,910.99 | 2,777.00 | 0.379 | 13.770 | 0.331 | 0.900 |
| 70009 | 1,988.50 | 2,615.93 | 0.602 | 8.851 | 0.564 | 2.965 |
| 70010 | 1,950.01 | 2,799.04 | 0.349 | 10.877 | 0.375 | 0.708 |
| 70011 | 2,338.02 | 3,101.85 | 2.313 | 11.054 | 2.318 | 2.414 |
| 70012 | 1,769.91 | 2,613.47 | 2.854 | 10.425 | 2.892 | 5.252 |
| 70013 | 2,353.21 | 3,274.22 | 0.230 | 2.764 | 0.211 | 0.266 |
| 70014 | 2,005.09 | 2,977.30 | 1.599 | 6.146 | 1.624 | 0.480 |
| 70015 | 2,284.44 | 3,112.64 | 0.775 | 7.183 | 0.736 | 0.667 |
| 70016 | 2,065.38 | 2,808.30 | 0.438 | 8.014 | 0.443 | 0.659 |
| 70017 | 2,160.27 | 3,056.21 | 0.425 | 7.983 | 0.400 | 1.183 |
| 70018 | 1,668.12 | 2,608.27 | 2.514 | 15 s limit | 2.404 | 4.026 |
| 70019 | 2,520.27 | 3,323.78 | 0.188 | 6.218 | 0.196 | 0.479 |
| 70020 | 2,129.12 | 2,945.68 | 3.648 | 6.339 | 3.641 | 0.938 |
| 70021 | 2,076.99 | 2,772.59 | 0.587 | 9.405 | 0.595 | 1.226 |
| 70022 | 2,030.09 | 2,840.05 | 2.659 | 11.010 | 2.719 | 0.958 |
| 70023 | 2,159.29 | 3,169.94 | 0.403 | 7.733 | 0.399 | 0.389 |
| 70024 | 2,101.82 | 2,892.81 | 0.235 | 8.947 | 0.238 | 1.670 |
| 70025 | 2,082.33 | 2,841.75 | 3.180 | 10.946 | 3.186 | 2.106 |
| 70026 | 2,146.09 | 3,051.55 | 0.711 | 8.563 | 0.691 | 0.853 |
| 70027 | 2,063.13 | 2,987.00 | 0.342 | 7.154 | 0.339 | 0.538 |
| 70028 | 2,004.65 | 2,952.69 | 1.154 | 9.179 | 1.229 | 1.870 |
| 70029 | 2,110.69 | 3,190.69 | 0.655 | 12.229 | 0.677 | 0.527 |
| 70030 | 1,794.52 | 2,802.27 | 0.407 | 2.086 | 0.400 | 0.218 |
