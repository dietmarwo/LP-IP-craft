> Contributed execution log of the three-repeat J60 comparison, kept as
> evidence for `disjunctive_pairs` and the adaptive prepass. It describes the
> prototype measured on the 0.34.0 base; the integrated option names are
> `disjunctive_pairs` and `unary_edges` of `rcpsp.Options`. Links into a
> private library were removed. `j60-adaptive-pairs15.jsonl.gz` holds the
> replayable records of the one-repeat port check on the merged code.

# PSPLIB J60 · adaptive scheduling and pair-order branching

Execution log | 1 December 2026 | LP-IP-craft, HiGHS 1.16.0 and Gurobi 14.0.0

**In each of three repeats, LP-IP-craft proved 155 of 192 J60 instances and HiGHS proved 144.** On the 156 instances accepted by Gurobi’s license, LP-IP-craft proved 148 and Gurobi proved 146. Each run had 15 seconds on one pinned CPU. The native scheduler used a verified schedule followed by exact search over project start times.

Against HiGHS, the native/reference PAR-2 ratio was **0.753** (95% interval 0.550–0.905). Against Gurobi it was **0.738** (0.237–0.960). The interval favors native on the license-accepted subset.

LP-IP-craft matched every Gurobi proof on the paired set. The two additional proofs were both in PSPLIB group 42. The grouped 95% interval for the proof-rate difference reaches zero. Excluding the four previously inspected comparison cases leaves a 144–144 tie on 152 Gurobi-accepted cases.

**Decision.** Retain the one- or two-unit adaptive trigger and the opt-in pair-order branch for J60. The fixed native pipeline proved 147 cases. Adaptive scheduling added one and pair branching added seven more in every repeat.

## Changes and attribution

The first change keeps the existing 256-list schedule search and checks the difference between its verified makespan and the critical-path or workload lower bound. If that integer gap is one or two, a second pass uses the first schedule as its incumbent and runs the 4,096-list generator. This prototype restarts the seeded list sequence. Both calls, including the repeated prefix, are charged. A second pass closes the case immediately if its schedule meets the bound.

The second change acts during the native proof search. When two activities overlap in the earliest schedule and their combined demand exceeds a resource capacity, one must finish before the other starts. The two children enforce each possible order. The solver retains that precedence relation in all descendants and propagates earliest and latest times. It selects the pair with the smallest available ordering slack and tries the order consistent with the earlier start first. If there is no such pair, the existing overload search handles cases where three or more activities jointly exceed capacity.

### Paired comparisons at 15 seconds

| First / second pipeline | Cases per repeat | First proofs by repeat | Second proofs by repeat | Mean PAR-2 seconds, first / second | PAR-2 ratio [95%] | Proof-rate difference, pp [95%] |
| --- | --- | --- | --- | --- | --- | --- |
| Adaptive / fixed, native | 192 | 148 / 148 / 148 | 147 / 147 / 147 | 6.939 / 7.101 | 0.977 [0.915–1.000] | 0.5 [0.0–1.6] |
| Adaptive / fixed, HiGHS | 192 | 144 / 144 / 144 | 144 / 144 / 144 | 7.829 / 7.934 | 0.987 [0.958–1.000] | 0.0 [0.0–0.0] |
| Adaptive / fixed, Gurobi | 156 | 146 / 146 / 146 | 146 / 146 / 146 | 2.144 / 2.165 | 0.991 [0.951–1.002] | 0.0 [0.0–0.0] |
| Native pair / previous native, both adaptive | 192 | 155 / 155 / 155 | 148 / 148 / 148 | 5.895 / 6.939 | 0.850 [0.663–0.982] | 3.6 [0.5–7.8] |
| Native pair / HiGHS, both adaptive | 192 | 155 / 155 / 155 | 144 / 144 / 144 | 5.895 / 7.829 | 0.753 [0.550–0.905] | 5.7 [1.6–11.5] |
| Native pair / Gurobi, both adaptive | 156 | 148 / 148 / 148 | 146 / 146 / 146 | 1.582 / 2.144 | 0.738 [0.237–0.960] | 1.3 [0.0–3.9] |

PAR-2 averages time to checked proof and charges 30 seconds for a missed 15-second proof. A ratio below 1 favors the first pipeline. The interval resamples complete PSPLIB parameter groups with replacement 12,000 times, keeping all instances and repeats together. Proof-rate intervals use the same paired draws. Repeats measure reproducibility and do not triple the number of independent instances.

### Gurobi license coverage and time to proof

| J60 slice | Instances | Native pair proofs by repeat | HiGHS proofs by repeat | Gurobi proofs by repeat |
| --- | --- | --- | --- | --- |
| Gurobi accepted | 156 | 148 / 148 / 148 | 144 / 144 / 144 | 146 / 146 / 146 |
| Gurobi size refusal | 36 | 7 / 7 / 7 | 0 / 0 / 0 | Size refusal on every call |

| Reference after the shared prepass | Paired cases requiring search | Native pair proofs by repeat | Reference proofs by repeat | PAR-2, native / reference seconds |
| --- | --- | --- | --- | --- |
| HiGHS | 79 | 42 / 42 / 42 | 31 / 31 / 31 | 14.325 / 19.026 |
| Gurobi | 43 | 35 / 35 / 35 | 33 / 33 / 33 | 5.735 / 7.774 |

| Adaptive pipeline | Proved by 1 s, each repeat | Proved by 5 s | Proved by 15 s |
| --- | --- | --- | --- |
| Native, old proof search | 146 / 146 / 146 | 147 / 148 / 147 | 148 / 148 / 148 |
| Native, pair branching | 151 / 151 / 151 | 155 / 153 / 154 | 155 / 155 / 155 |
| HiGHS | 134 / 135 / 133 | 138 / 139 / 139 | 144 / 144 / 144 |
| Gurobi | 138 / 138 / 138 | 144 / 143 / 144 | 146 / 146 / 146 |

### How much the adaptive prepass contributed

| Slice | Cases | Extra search triggered | Direct proofs, fixed | Direct proofs, adaptive | Improved prepass schedules |
| --- | --- | --- | --- | --- | --- |
| Development, replicates 1–4 | 192 | 13 | 117 | 119 | 3 |
| Validation, replicates 5–6 | 96 | 5 | 61 | 61 | 0 |
| Comparison, replicates 7–10 | 192 | 14 | 111 | 113 | 3 |
| All supplied J60 | 480 | 32 | 289 | 293 | 6 |

On the comparison slice the extra call took a median **39.4 ms**, with a 90th percentile of 57.3 ms. These measurements include all 126 triggered calls across the three original pipelines and three repeats. The measured end-to-end consequence on each triggered case follows.

| Instance | Lower bound | Fixed schedule | Adaptive schedule | Native proofs / 3 | HiGHS proofs / 3 | Gurobi proofs / 3 |
| --- | --- | --- | --- | --- | --- | --- |
| j603_7 | 58 | 59 | 59 | 3 → 3 | 3 → 3 | 3 → 3 |
| j603_10 | 67 | 69 | 69 | 3 → 3 | 3 → 3 | 3 → 3 |
| j606_7 | 60 | 61 | 61 | 3 → 3 | 3 → 3 | 3 → 3 |
| j6010_7 | 69 | 70 | 69 | 0 → 3 | 3 → 3 | 3 → 3 |
| j6010_8 | 64 | 65 | 65 | 3 → 3 | 3 → 3 | 3 → 3 |
| j6010_9 | 73 | 75 | 74 | 3 → 3 | 3 → 3 | 3 → 3 |
| j6017_7 | 81 | 83 | 83 | 3 → 3 | 3 → 3 | 3 → 3 |
| j6019_9 | 67 | 69 | 69 | 3 → 3 | 3 → 3 | 3 → 3 |
| j6022_10 | 69 | 70 | 70 | 3 → 3 | 3 → 3 | 3 → 3 |
| j6034_7 | 83 | 85 | 85 | 3 → 3 | 3 → 3 | 3 → 3 |
| j6034_8 | 61 | 63 | 63 | 3 → 3 | 3 → 3 | 3 → 3 |
| j6035_10 | 70 | 71 | 71 | 3 → 3 | 3 → 3 | 3 → 3 |
| j6038_7 | 74 | 76 | 74 | 3 → 3 | 3 → 3 | 3 → 3 |
| j6042_9 | 70 | 72 | 72 | 3 → 3 | 3 → 3 | 3 → 3 |

On `j6010_7`, the new schedule of 69 supplied the missing proof for the previous native search in every repeat. On `j6038_7`, finding 74 proved optimality during preprocessing, and all three control pipelines already finished that case within the limit. On `j6010_9`, the upper bound improved from 75 to 74 and the structural lower bound stayed at 73.

### Selecting the proof-search variant

Four configurations ran on all 48 instances of replicate 6 with a two-second end-to-end limit. The selection rule maximized proof count, then minimized mean PAR-2. Within 1% of the best eligible time it favored fewer new options. The profile was frozen before its 192-case comparison jobs were released.

| Validation configuration | Proofs / 48 | PAR-2, seconds |
| --- | --- | --- |
| Previous overloaded-period search | 37 | 0.957 |
| Unary edge finding | 38 | 0.851 |
| Branch on incompatible pairs | 40 | 0.699 |
| Edge finding and pair branching | 40 | 0.708 |

The edge filter finds sets of activities that must run one at a time on a resource. It compares their earliest possible joint finish with their latest allowable completion, tightening start windows in either time direction. Pair branching alone won the validation selection. The table below separates finding a schedule from raising a lower bound.

| Diagnostic case | Solver variant | Starting makespan | Returned makespan | Proven lower bound | Nodes | Proof-search wall time |
| --- | --- | --- | --- | --- | --- | --- |
| j601_7 | base | 75 | 75 | 68 | 1,103,654 | 14.999 s |
| j601_7 | pairs | 75 | 72 | 72 | 136 | 6.5 ms |
| j601_7 | edges | 75 | 75 | 72 | 589,072 | 14.999 s |
| j601_7 | edges-pairs | 75 | 72 | 72 | 47 | 21.3 ms |
| j6021_1 | edges | 109 | 109 | 94 | 42,855 | 1.999 s |
| j6021_1 | edges-pairs | 109 | 103 | 103 | 2,952 | 258.5 ms |
| j6021_1 | base | 109 | 109 | 94 | 169,330 | 1.999 s |
| j6021_1 | pairs | 109 | 103 | 103 | 8,536 | 248.9 ms |

The focused diagnostic timer covers the compiled search and its subprocess launch after a common checked start. The primary tables charge parsing, preprocessing, construction, search and original-coordinate replay end to end through the Python extension. On `j601_7` the 15-second diagnostic began at 75. Pair branching found a 72 schedule and ruled out deadline 71. With only the edge filter, the bound reached 72 while the incumbent stayed at 75.

| Named instance, primary 15 s race | Adaptive pipeline | Proofs / 3 | Median end-to-end wall time | Makespans by repeat | Lower bounds by repeat |
| --- | --- | --- | --- | --- | --- |
| j601_7 | Previous native | 0 | 15.001 s | 75 / 75 / 75 | 68 / 68 / 68 |
| j601_7 | Pair branching | 3 | 6.93 ms | 72 / 72 / 72 | 72 / 72 / 72 |
| j601_7 | HiGHS | 0 | 15.007 s | 75 / 75 / 75 | 62 / 62 / 62 |
| j601_7 | Gurobi | 3 | 8.276 s | 72 / 72 / 72 | 72 / 72 / 72 |
| j6010_7 | Previous native | 3 | 20.04 ms | 69 / 69 / 69 | 69 / 69 / 69 |
| j6010_7 | Pair branching | 3 | 18.49 ms | 69 / 69 / 69 | 69 / 69 / 69 |
| j6010_7 | HiGHS | 3 | 29.07 ms | 69 / 69 / 69 | 69 / 69 / 69 |
| j6010_7 | Gurobi | 3 | 14.95 ms | 69 / 69 / 69 | 69 / 69 / 69 |

An independent Python enumerator also ruled out deadline 71 for `j601_7`. It used the precedence DAG and mutually incompatible activity pairs only. Of its 31 nodes, 15 branched, nine closed by a cycle or an excessive path length, and seven closed because neither order of a required pair fit. Each single-resource relaxation admitted a schedule at 71. All four resources together established the lower bound of 72. Checking all six resource pairs separately showed that R2 and R4 alone also ruled out 71, in 35 nodes. The five other two-resource relaxations admitted 71. On `j6021_1`, the pair-only relaxation admitted deadline 102. The full native solver combined pair branching with cumulative capacity checks and proved 103. Both optima agree with the supplied references.

For an independently replayable primal witness, the following array gives the zero-based start time in original PSPLIB activity order, including the source and sink, for `j601_7`.

```json
[0,0,0,0,24,2,2,11,32,18,7,32,5,2,10,8,8,10,13,11,29,50,22,24,20,22,33,14,24,34,32,21,36,18,44,24,27,52,13,47,18,39,41,35,53,45,36,32,45,41,59,47,34,53,50,36,58,61,62,58,62,72]
```

## Which instances changed

Counted across the three repeats, each name below records at least one paired outcome in which only one pipeline reached a checked proof. A triplet in the run appendix distinguishes repeatable changes from cutoff variation.

**Pair branching compared with the previous adaptive native profile.** First pipeline only (21 runs) — `j601_7`, `j6017_8`, `j6021_8`, `j6021_10`, `j6037_7`, `j6037_8`, `j6037_10`. Second pipeline only (0 runs) — None.

**Pair branching compared with adaptive HiGHS.** First pipeline only (33 runs) — `j601_7`, `j605_9`, `j6017_8`, `j6021_8`, `j6021_10`, `j6037_7`, `j6037_8`, `j6037_9`, `j6037_10`, `j6042_7`, `j6042_8`. Second pipeline only (0 runs) — None.

**Pair branching compared with adaptive Gurobi on accepted cases.** First pipeline only (6 runs) — `j6042_7`, `j6042_8`. Second pipeline only (0 runs) — None.

| Initially unordered, resource-incompatible pairs | Instances | Pair proofs across 3 runs | Previous native proofs | Pair-only runs | Previous-only runs |
| --- | --- | --- | --- | --- | --- |
| 0 | 116 | 312 | 312 | 0 | 0 |
| 1–49 | 37 | 93 | 93 | 0 | 0 |
| 50 or more | 39 | 60 | 39 | 21 | 0 |

The pair count excludes activities already ordered by the original precedence DAG. The production experiment applies a split only when the current earliest schedule overlaps a physically incompatible pair. These counts describe where the measured gain occurred.

### Sensitivity and remaining coverage

All 192 comparison instances had appeared in the preceding campaign. Four comparison names also received explicit follow-up inspection. Removing `j601_7`, `j6010_7`, `j6042_7` and `j6042_8` gives the following sensitivity check. It uses the same frozen settings.

| Adaptive reference | Remaining paired cases | Native proofs by repeat | Reference proofs by repeat | Native/reference PAR-2 [95%] |
| --- | --- | --- | --- | --- |
| highs | 188 | 151 / 151 / 151 | 143 / 143 / 143 | 0.798 [0.598–0.938] |
| gurobi | 152 | 144 / 144 / 144 | 144 / 144 / 144 | 0.909 [0.504–0.981] |

Gurobi returned its size-limit error on 36 / 36 / 36 of the 192 cases by repeat. The paired Gurobi scores exclude those calls, while the full native/HiGHS comparison retains every instance. A Gurobi run resolved by the shared prepass counts in the pipeline comparison. Its MIP engine was never invoked for that case. The comparisons concern the specialized scheduling pipeline. The original identical-MIP experiment remains a separate result.

## Execution and checks

- Ran **4,032 end-to-end comparison calls**: 192 instances × three repeats × seven configurations. The original and adaptive versions of each of the three engines were timed independently on every case. The seventh configuration was the frozen native pair-branching variant. Another 192 calls selected the variant, and 44 focused native calls covered the two diagnostic budgets.
- Used the supplied single-mode J60 archive, all 48 groups, with four renewable capacities per instance. Replayed every reported schedule on the original activities and checked each claimed proof against its bound, reference information and wall-clock limit. No reference objective or bound entered a run. All final pipeline calls returned a checked feasible schedule, including the external prepass fallback on license refusals.
- Each solver used one pinned CPU on an Intel Xeon Platinum 8573C with up to nine concurrent independent jobs. Each job started in a fresh process. Solver imports and reading the instance bytes preceded the clock. Parsing, schedule construction, model building, solving and checking the result were charged. Native used integer deadline bisection, a 30-million-node cap and the remaining wall time. HiGHS and Gurobi received the same pulse MIP builder and schedule-derived horizon without a MIP start. Both used seed zero, one thread and zero objective gap tolerance. The baseline and candidate ran in separately shuffled job waves on the same machine.
- Enumerated all precedence-feasible activity orders on 240 independently generated small projects. All four configurations matched the checked optimum on all 960 solves. The additional Rust regression enumerated start-time assignments on 160 small projects and tested four propagation settings × three branch settings × four new option combinations. All 7,680 solve outcomes matched. The existing input and limit test, both PSPLIB parser/formulation tests, and all 415 Python project tests passed. Pytest emitted one AnyIO plugin deprecation warning.
- The timed native binaries were the previous PSPLIB release-profile patch and a separate experiment build. The selected pair option is opt-in. No release or upstream change was made. Timings and license coverage apply to this machine, formulation and 15-second budget.

| Frozen input or executable | SHA-256 |
| --- | --- |
| Supplied J60 archive | `bdb4e04c7ea3991d95180dda9d8cb2d5498a5770f5b546515d65c9a932594eab` |
| Supplied merged J60 reference | `773a270b3f132ed705c866ff21a030c7488e4b9ed27a978a2f4f8696e687875f` |
| Previous native extension | `bf18d71b5b53c91bb5af44666c9cbe640cd934fcb3df7d6d32c8ba1d2700940f` |
| Experimental native extension | `8b1d160c4e20fa232679440bd07ad6dd47ea9ff4e1356fc66db9f54a86e8c884` |
| Final candidate job manifest | `fff98c0ee1535cc5d9d5f690fe8bd002123280612472682cd2d6a34cdc4bd6d4` |
| Independent fixed-control job manifest | `e2bb757a6fb38d8471a5bf8a73cc66ecd36dfc44dc107ad91498219f7f4037d6` |
| First-wave job manifest | `b6f7089bf88fa677ec0cdcbb75e397df693db3d9b4330cea454848445cbcea23` |
| Validation job manifest | `bd399fb27047baaadcd9a64d917be46cc07fc94f287f5085f4896f6cd885f56e` |

Build base `0db87886b4049dc4b62043f8a06d4ee4ac167d7e`, Rust 1.88.0, Python 3.12.14. The previous patch supplies the schedule verifier and common PSPLIB benchmark runner (merged as #66).

## Per-instance run ledger

Each cell contains the three independent repeats in order. Each entry gives status, wall seconds, original-schedule makespan and final lower bound, joined by slashes. P means checked proof within 15 seconds, T means no proof within the budget, and L means the Gurobi license refused the model. The schedule and structural bound still come from the common prepass in L rows. Display times are rounded. Proof classification used unrounded times.

<details>
<summary>Open the CSV ledger for all 192 instances and 4,032 calls</summary>

```csv
case,fixed:schedule,adaptive:schedule,candidate:schedule,fixed:highs,adaptive:highs,fixed:gurobi,adaptive:gurobi
j601_7,T/15.00102/75/68 T/15.00033/75/68 T/15.00062/75/68,T/15.00104/75/68 T/15.00027/75/68 T/15.00080/75/68,P/0.00672/72/72 P/0.00693/72/72 P/0.01026/72/72,T/15.00670/75/62 T/15.00817/75/62 T/15.00952/75/62,T/15.00948/75/62 T/15.00536/75/62 T/15.00728/75/62,P/7.46993/72/72 P/10.64209/72/72 P/8.27544/72/72,P/8.45301/72/72 P/7.78429/72/72 P/8.27609/72/72
j601_8,P/0.40266/75/75 P/0.42429/75/75 P/0.23703/75/75,P/0.43055/75/75 P/0.22218/75/75 P/0.36507/75/75,P/0.00321/75/75 P/0.00436/75/75 P/0.00395/75/75,P/1.94713/75/75 P/1.81830/75/75 P/1.84748/75/75,P/1.92299/75/75 P/1.97200/75/75 P/1.49855/75/75,P/0.40884/75/75 P/0.43388/75/75 P/0.50081/75/75,P/0.37655/75/75 P/0.43200/75/75 P/0.43675/75/75
j601_9,P/0.00323/85/85 P/0.00487/85/85 P/0.00460/85/85,P/0.00443/85/85 P/0.00438/85/85 P/0.00494/85/85,P/0.00607/85/85 P/0.00455/85/85 P/0.00459/85/85,P/0.86288/85/85 P/0.55683/85/85 P/0.78806/85/85,P/0.57614/85/85 P/0.93278/85/85 P/0.87772/85/85,P/0.27492/85/85 P/0.23865/85/85 P/0.16925/85/85,P/0.14795/85/85 P/0.20452/85/85 P/0.26068/85/85
j601_10,P/0.00290/80/80 P/0.00633/80/80 P/0.00375/80/80,P/0.00424/80/80 P/0.00413/80/80 P/0.00399/80/80,P/0.00307/80/80 P/0.00465/80/80 P/0.00441/80/80,P/0.35202/80/80 P/0.31651/80/80 P/0.31963/80/80,P/0.31855/80/80 P/0.29181/80/80 P/0.24030/80/80,P/0.14919/80/80 P/0.12055/80/80 P/0.13345/80/80,P/0.14226/80/80 P/0.12554/80/80 P/0.12555/80/80
j602_7,P/0.00438/53/53 P/0.00449/53/53 P/0.00477/53/53,P/0.00319/53/53 P/0.00484/53/53 P/0.00481/53/53,P/0.00482/53/53 P/0.00434/53/53 P/0.00524/53/53,P/0.10947/53/53 P/0.12773/53/53 P/0.09098/53/53,P/0.06945/53/53 P/0.11514/53/53 P/0.12168/53/53,P/0.07450/53/53 P/0.07068/53/53 P/0.07144/53/53,P/0.06666/53/53 P/0.06188/53/53 P/0.04336/53/53
j602_8,P/0.00076/66/66 P/0.00112/66/66 P/0.00211/66/66,P/0.00112/66/66 P/0.00123/66/66 P/0.00116/66/66,P/0.00119/66/66 P/0.00112/66/66 P/0.00111/66/66,P/0.00132/66/66 P/0.00120/66/66 P/0.00133/66/66,P/0.00132/66/66 P/0.00148/66/66 P/0.00077/66/66,P/0.00140/66/66 P/0.00193/66/66 P/0.00145/66/66,P/0.00122/66/66 P/0.00127/66/66 P/0.01173/66/66
j602_9,P/0.00123/65/65 P/0.00112/65/65 P/0.00165/65/65,P/0.00113/65/65 P/0.00111/65/65 P/0.00121/65/65,P/0.00068/65/65 P/0.00138/65/65 P/0.00126/65/65,P/0.00144/65/65 P/0.00224/65/65 P/0.00122/65/65,P/0.00079/65/65 P/0.00122/65/65 P/0.00124/65/65,P/0.00094/65/65 P/0.00129/65/65 P/0.00127/65/65,P/0.00127/65/65 P/0.00153/65/65 P/0.00126/65/65
j602_10,P/0.00462/69/69 P/0.00439/69/69 P/0.00457/69/69,P/0.00348/69/69 P/0.00480/69/69 P/0.00429/69/69,P/0.00431/69/69 P/0.00460/69/69 P/0.00452/69/69,P/0.74194/69/69 P/0.81947/69/69 P/0.90037/69/69,P/0.63903/69/69 P/0.74851/69/69 P/0.81695/69/69,P/0.10798/69/69 P/0.10856/69/69 P/0.15048/69/69,P/0.10969/69/69 P/0.11153/69/69 P/0.11147/69/69
j603_7,P/0.00466/59/59 P/0.00418/59/59 P/0.00452/59/59,P/0.05278/59/59 P/0.06471/59/59 P/0.05109/59/59,P/0.04989/59/59 P/0.06583/59/59 P/0.05389/59/59,P/0.13375/59/59 P/0.13157/59/59 P/0.09439/59/59,P/0.21034/59/59 P/0.19980/59/59 P/0.19910/59/59,P/0.02468/59/59 P/0.02642/59/59 P/0.02694/59/59,P/0.08089/59/59 P/0.09174/59/59 P/0.10649/59/59
j603_8,P/0.00575/55/55 P/0.00426/55/55 P/0.00439/55/55,P/0.00582/55/55 P/0.00280/55/55 P/0.00450/55/55,P/0.00410/55/55 P/0.00374/55/55 P/0.00368/55/55,P/0.42004/55/55 P/0.37736/55/55 P/0.36641/55/55,P/0.38009/55/55 P/0.31882/55/55 P/0.35767/55/55,P/0.07727/55/55 P/0.08514/55/55 P/0.08417/55/55,P/0.06918/55/55 P/0.07670/55/55 P/0.06654/55/55
j603_9,P/0.01677/67/67 P/0.00441/67/67 P/0.00375/67/67,P/0.00344/67/67 P/0.01085/67/67 P/0.00400/67/67,P/0.00347/67/67 P/0.00398/67/67 P/0.00375/67/67,P/0.09320/67/67 P/0.07620/67/67 P/0.14100/67/67,P/0.14161/67/67 P/0.13909/67/67 P/0.14121/67/67,P/0.04590/67/67 P/0.04444/67/67 P/0.05645/67/67,P/0.04416/67/67 P/0.03155/67/67 P/0.04306/67/67
j603_10,P/0.00289/69/69 P/0.00407/69/69 P/0.00400/69/69,P/0.05056/69/69 P/0.04584/69/69 P/0.05851/69/69,P/0.05984/69/69 P/0.06002/69/69 P/0.06049/69/69,P/0.19276/69/69 P/0.21151/69/69 P/0.13092/69/69,P/0.28031/69/69 P/0.16977/69/69 P/0.34437/69/69,P/0.03600/69/69 P/0.05287/69/69 P/0.07132/69/69,P/0.11216/69/69 P/0.08032/69/69 P/0.11250/69/69
j604_7,P/0.00120/67/67 P/0.00112/67/67 P/0.00121/67/67,P/0.00189/67/67 P/0.00107/67/67 P/0.00125/67/67,P/0.00104/67/67 P/0.00106/67/67 P/0.00118/67/67,P/0.00115/67/67 P/0.00114/67/67 P/0.00161/67/67,P/0.00134/67/67 P/0.00140/67/67 P/0.00140/67/67,P/0.00127/67/67 P/0.00121/67/67 P/0.00116/67/67,P/0.00116/67/67 P/0.00105/67/67 P/0.00140/67/67
j604_8,P/0.00115/65/65 P/0.00207/65/65 P/0.00118/65/65,P/0.00119/65/65 P/0.00075/65/65 P/0.01736/65/65,P/0.00106/65/65 P/0.00113/65/65 P/0.00125/65/65,P/0.00122/65/65 P/0.00128/65/65 P/0.00157/65/65,P/0.00127/65/65 P/0.00094/65/65 P/0.00125/65/65,P/0.00120/65/65 P/0.00126/65/65 P/0.00164/65/65,P/0.00290/65/65 P/0.00125/65/65 P/0.00129/65/65
j604_9,P/0.01527/75/75 P/0.00111/75/75 P/0.00145/75/75,P/0.00087/75/75 P/0.00120/75/75 P/0.00109/75/75,P/0.00162/75/75 P/0.00117/75/75 P/0.00115/75/75,P/0.01199/75/75 P/0.00124/75/75 P/0.00114/75/75,P/0.00130/75/75 P/0.00124/75/75 P/0.00139/75/75,P/0.00131/75/75 P/0.00077/75/75 P/0.00130/75/75,P/0.00115/75/75 P/0.00120/75/75 P/0.00119/75/75
j604_10,P/0.00161/77/77 P/0.00142/77/77 P/0.00314/77/77,P/0.00116/77/77 P/0.00160/77/77 P/0.00121/77/77,P/0.00121/77/77 P/0.00068/77/77 P/0.00105/77/77,P/0.00125/77/77 P/0.00117/77/77 P/0.00126/77/77,P/0.00120/77/77 P/0.00118/77/77 P/0.00125/77/77,P/0.00114/77/77 P/0.00117/77/77 P/0.00173/77/77,P/0.00143/77/77 P/0.00141/77/77 P/0.00122/77/77
j605_7,T/15.00094/81/60 T/15.00081/81/60 T/15.00039/81/60,T/15.00046/81/60 T/15.00071/81/60 T/15.00068/81/60,T/15.00128/81/71 T/15.00130/81/71 T/15.00029/81/71,T/15.01653/81/60 T/15.10052/81/60 T/15.01564/81/60,T/15.01342/81/60 T/15.03134/81/60 T/15.02116/81/60,L/0.02819/81/60 L/0.04888/81/60 L/0.02795/81/60,L/0.02755/81/60 L/0.03157/81/60 L/0.06398/81/60
j605_8,T/15.00094/85/75 T/15.00119/85/75 T/15.00033/85/75,T/15.00070/85/75 T/15.00057/85/75 T/15.00034/85/75,T/15.00029/79/78 T/15.00181/79/78 T/15.00066/79/78,T/15.05043/85/69 T/15.01838/85/69 T/15.04665/85/69,T/15.01152/85/69 T/15.05109/85/69 T/15.09995/85/69,L/0.03153/85/65 L/0.02774/85/65 L/0.04345/85/65,L/0.01816/85/65 L/0.02594/85/65 L/0.02923/85/65
j605_9,P/0.08275/83/83 P/0.09054/83/83 P/0.03776/83/83,P/0.03789/83/83 P/0.06518/83/83 P/0.07557/83/83,P/0.96323/83/83 P/0.97262/83/83 P/0.86975/83/83,T/15.01070/84/82 T/15.01160/84/82 T/15.01801/84/82,T/15.01070/83/82 T/15.01144/84/82 T/15.01133/84/82,P/6.27643/83/83 P/5.39064/83/83 P/4.46670/83/83,P/5.45114/83/83 P/5.25723/83/83 P/5.27338/83/83
j605_10,T/15.00093/89/76 T/15.00033/89/76 T/15.00041/89/76,T/15.00044/89/76 T/15.00033/89/76 T/15.00063/89/76,T/15.00219/89/76 T/15.00116/89/76 T/15.00040/89/76,T/15.13702/89/76 T/15.08901/89/76 T/15.03132/89/76,T/15.05156/89/76 T/15.06891/89/76 T/15.10949/89/76,L/0.03843/89/76 L/0.02785/89/76 L/0.04949/89/76,L/0.02777/89/76 L/0.03217/89/76 L/0.02942/89/76
j606_7,P/0.00271/61/61 P/0.00507/61/61 P/0.00378/61/61,P/0.04181/61/61 P/0.04264/61/61 P/0.05320/61/61,P/0.05503/61/61 P/0.05658/61/61 P/0.04169/61/61,P/0.67254/61/61 P/0.78113/61/61 P/0.72583/61/61,P/0.76283/61/61 P/0.85297/61/61 P/0.60229/61/61,P/0.10995/61/61 P/0.08586/61/61 P/0.09583/61/61,P/0.13200/61/61 P/0.14054/61/61 P/0.14910/61/61
j606_8,P/0.00123/72/72 P/0.00071/72/72 P/0.00116/72/72,P/0.00118/72/72 P/0.00117/72/72 P/0.00112/72/72,P/0.00115/72/72 P/0.00126/72/72 P/0.00137/72/72,P/0.00106/72/72 P/0.01575/72/72 P/0.00133/72/72,P/0.00123/72/72 P/0.00119/72/72 P/0.00135/72/72,P/0.00158/72/72 P/0.00145/72/72 P/0.00142/72/72,P/0.00082/72/72 P/0.00118/72/72 P/0.00128/72/72
j606_9,P/0.00175/64/64 P/0.00127/64/64 P/0.00122/64/64,P/0.00072/64/64 P/0.00129/64/64 P/0.00110/64/64,P/0.00110/64/64 P/0.00134/64/64 P/0.01789/64/64,P/0.00131/64/64 P/0.01085/64/64 P/0.00124/64/64,P/0.00094/64/64 P/0.00142/64/64 P/0.00164/64/64,P/0.00140/64/64 P/0.00143/64/64 P/0.00135/64/64,P/0.00121/64/64 P/0.00133/64/64 P/0.00143/64/64
j606_10,P/0.00116/74/74 P/0.00120/74/74 P/0.00117/74/74,P/0.00075/74/74 P/0.00112/74/74 P/0.00116/74/74,P/0.00129/74/74 P/0.00126/74/74 P/0.00126/74/74,P/0.00094/74/74 P/0.00150/74/74 P/0.00125/74/74,P/0.00149/74/74 P/0.00131/74/74 P/0.00129/74/74,P/0.00125/74/74 P/0.00144/74/74 P/0.00125/74/74,P/0.00138/74/74 P/0.00121/74/74 P/0.00123/74/74
j607_7,P/0.00195/89/89 P/0.00114/89/89 P/0.00128/89/89,P/0.01574/89/89 P/0.00119/89/89 P/0.00126/89/89,P/0.00115/89/89 P/0.00135/89/89 P/0.00122/89/89,P/0.00147/89/89 P/0.00136/89/89 P/0.00142/89/89,P/0.00133/89/89 P/0.00123/89/89 P/0.00124/89/89,P/0.00233/89/89 P/0.00137/89/89 P/0.00127/89/89,P/0.00122/89/89 P/0.00124/89/89 P/0.00130/89/89
j607_8,P/0.01256/66/66 P/0.00110/66/66 P/0.00137/66/66,P/0.00119/66/66 P/0.00128/66/66 P/0.00114/66/66,P/0.00122/66/66 P/0.00093/66/66 P/0.00113/66/66,P/0.00126/66/66 P/0.00128/66/66 P/0.00093/66/66,P/0.00121/66/66 P/0.00156/66/66 P/0.00127/66/66,P/0.00120/66/66 P/0.00136/66/66 P/0.00144/66/66,P/0.00124/66/66 P/0.00149/66/66 P/0.00078/66/66
j607_9,P/0.00113/44/44 P/0.00152/44/44 P/0.00122/44/44,P/0.00120/44/44 P/0.00115/44/44 P/0.00126/44/44,P/0.00111/44/44 P/0.00123/44/44 P/0.00082/44/44,P/0.00138/44/44 P/0.00150/44/44 P/0.01604/44/44,P/0.00364/44/44 P/0.00121/44/44 P/0.00132/44/44,P/0.01322/44/44 P/0.00099/44/44 P/0.00085/44/44,P/0.00077/44/44 P/0.00128/44/44 P/0.00143/44/44
j607_10,P/0.00110/82/82 P/0.00141/82/82 P/0.00122/82/82,P/0.00142/82/82 P/0.00207/82/82 P/0.00108/82/82,P/0.00127/82/82 P/0.00134/82/82 P/0.00117/82/82,P/0.00133/82/82 P/0.00176/82/82 P/0.00129/82/82,P/0.00123/82/82 P/0.00138/82/82 P/0.00083/82/82,P/0.00141/82/82 P/0.00160/82/82 P/0.00131/82/82,P/0.00133/82/82 P/0.00119/82/82 P/0.00122/82/82
j608_7,P/0.00133/62/62 P/0.00113/62/62 P/0.00116/62/62,P/0.00105/62/62 P/0.00073/62/62 P/0.00076/62/62,P/0.00104/62/62 P/0.00106/62/62 P/0.00138/62/62,P/0.00143/62/62 P/0.01204/62/62 P/0.00131/62/62,P/0.00078/62/62 P/0.00175/62/62 P/0.00103/62/62,P/0.00122/62/62 P/0.00165/62/62 P/0.00179/62/62,P/0.00120/62/62 P/0.00181/62/62 P/0.00113/62/62
j608_8,P/0.00111/66/66 P/0.00111/66/66 P/0.00146/66/66,P/0.00251/66/66 P/0.00136/66/66 P/0.00144/66/66,P/0.00144/66/66 P/0.00108/66/66 P/0.00104/66/66,P/0.00135/66/66 P/0.00128/66/66 P/0.00118/66/66,P/0.00118/66/66 P/0.00133/66/66 P/0.00119/66/66,P/0.00122/66/66 P/0.00118/66/66 P/0.00163/66/66,P/0.00127/66/66 P/0.00117/66/66 P/0.00124/66/66
j608_9,P/0.00110/58/58 P/0.00846/58/58 P/0.00110/58/58,P/0.00111/58/58 P/0.00114/58/58 P/0.00080/58/58,P/0.00117/58/58 P/0.00110/58/58 P/0.00176/58/58,P/0.00867/58/58 P/0.01288/58/58 P/0.00157/58/58,P/0.00135/58/58 P/0.00119/58/58 P/0.00146/58/58,P/0.00128/58/58 P/0.00130/58/58 P/0.00160/58/58,P/0.00126/58/58 P/0.00119/58/58 P/0.00141/58/58
j608_10,P/0.00087/97/97 P/0.00126/97/97 P/0.00108/97/97,P/0.00114/97/97 P/0.00110/97/97 P/0.00111/97/97,P/0.00086/97/97 P/0.00121/97/97 P/0.00125/97/97,P/0.00131/97/97 P/0.00123/97/97 P/0.00128/97/97,P/0.00115/97/97 P/0.00128/97/97 P/0.00133/97/97,P/0.00119/97/97 P/0.00142/97/97 P/0.00093/97/97,P/0.00099/97/97 P/0.00155/97/97 P/0.00101/97/97
j609_7,T/15.00103/122/90 T/15.00045/122/90 T/15.00250/122/90,T/15.00128/122/90 T/15.00043/122/90 T/15.00040/122/90,T/15.01671/122/90 T/15.00044/122/90 T/15.00047/122/90,T/15.08233/122/90 T/15.04893/122/90 T/15.03715/122/90,T/15.01483/122/90 T/15.02255/122/90 T/15.02226/122/90,L/0.08152/122/90 L/0.06051/122/90 L/0.08279/122/90,L/0.08485/122/90 L/0.07158/122/90 L/0.08631/122/90
j609_8,T/15.00094/104/81 T/15.00920/104/81 T/15.00038/104/81,T/15.00120/104/81 T/15.00114/104/81 T/15.00041/104/81,T/15.00062/104/81 T/15.00035/104/81 T/15.00035/104/81,T/15.03128/104/81 T/15.02002/104/81 T/15.01652/104/81,T/15.02479/104/81 T/15.03427/104/81 T/15.02516/104/81,L/0.08013/104/81 L/0.06890/104/81 L/0.09146/104/81,L/0.06854/104/81 L/0.04190/104/81 L/0.03982/104/81
j609_9,T/15.00047/108/86 T/15.00132/108/86 T/15.00031/108/86,T/15.00047/108/86 T/15.00112/108/86 T/15.00036/108/86,T/15.00040/108/86 T/15.00098/108/86 T/15.00077/108/86,T/15.02037/108/86 T/15.01486/108/86 T/15.02489/108/86,T/15.11079/108/86 T/15.02899/108/86 T/15.01737/108/86,L/0.05551/108/86 L/0.06485/108/86 L/0.06993/108/86,L/0.07075/108/86 L/0.05637/108/86 L/0.06268/108/86
j609_10,T/15.00047/104/81 T/15.00139/104/81 T/15.00106/104/81,T/15.00037/104/81 T/15.00058/104/81 T/15.00034/104/81,T/15.00117/104/81 T/15.00032/104/81 T/15.00038/104/81,T/15.01784/104/81 T/15.02515/104/81 T/15.02312/104/81,T/15.01604/104/81 T/15.01838/104/81 T/15.01933/104/81,L/0.07052/104/81 L/0.07394/104/81 L/0.06216/104/81,L/0.05776/104/81 L/0.05741/104/81 L/0.03839/104/81
j6010_7,T/15.00081/70/69 T/15.00029/70/69 T/15.00075/70/69,P/0.01892/69/69 P/0.02229/69/69 P/0.02004/69/69,P/0.01877/69/69 P/0.01849/69/69 P/0.01706/69/69,P/12.11894/69/69 P/8.57805/69/69 P/12.65573/69/69,P/0.02161/69/69 P/0.03035/69/69 P/0.02907/69/69,P/2.59863/69/69 P/3.21634/69/69 P/2.65596/69/69,P/0.02603/69/69 P/0.01467/69/69 P/0.01495/69/69
j6010_8,P/0.00466/65/65 P/0.00460/65/65 P/0.00437/65/65,P/0.03382/65/65 P/0.07194/65/65 P/0.07025/65/65,P/0.05868/65/65 P/0.04773/65/65 P/0.08512/65/65,P/0.39264/65/65 P/0.41195/65/65 P/0.46015/65/65,P/0.42411/65/65 P/0.46420/65/65 P/0.48887/65/65,P/0.12384/65/65 P/0.12947/65/65 P/0.11571/65/65,P/0.12221/65/65 P/0.19801/65/65 P/0.20906/65/65
j6010_9,P/0.00502/73/73 P/0.00552/73/73 P/0.00554/73/73,P/0.04464/73/73 P/0.03045/73/73 P/0.05917/73/73,P/0.04726/73/73 P/0.06758/73/73 P/0.04911/73/73,P/9.70748/73/73 P/8.62090/73/73 P/8.10027/73/73,P/5.78384/73/73 P/6.36059/73/73 P/4.68826/73/73,P/1.81967/73/73 P/2.36975/73/73 P/1.99477/73/73,P/2.56184/73/73 P/2.35276/73/73 P/2.34912/73/73
j6010_10,P/0.00127/73/73 P/0.00117/73/73 P/0.00133/73/73,P/0.00080/73/73 P/0.00115/73/73 P/0.00115/73/73,P/0.00111/73/73 P/0.00128/73/73 P/0.00083/73/73,P/0.00093/73/73 P/0.00124/73/73 P/0.00128/73/73,P/0.00120/73/73 P/0.00139/73/73 P/0.00138/73/73,P/0.00133/73/73 P/0.00170/73/73 P/0.00128/73/73,P/0.00124/73/73 P/0.00124/73/73 P/0.00135/73/73
j6011_7,P/0.00106/70/70 P/0.00112/70/70 P/0.00134/70/70,P/0.00117/70/70 P/0.00114/70/70 P/0.00133/70/70,P/0.00111/70/70 P/0.00126/70/70 P/0.00138/70/70,P/0.00135/70/70 P/0.00121/70/70 P/0.00135/70/70,P/0.00124/70/70 P/0.00099/70/70 P/0.00127/70/70,P/0.00269/70/70 P/0.00160/70/70 P/0.00137/70/70,P/0.00129/70/70 P/0.00124/70/70 P/0.00116/70/70
j6011_8,P/0.00322/69/69 P/0.00109/69/69 P/0.00110/69/69,P/0.00105/69/69 P/0.00112/69/69 P/0.00108/69/69,P/0.00145/69/69 P/0.00149/69/69 P/0.00072/69/69,P/0.00095/69/69 P/0.00125/69/69 P/0.00141/69/69,P/0.00164/69/69 P/0.00130/69/69 P/0.00127/69/69,P/0.00143/69/69 P/0.00134/69/69 P/0.00216/69/69,P/0.00120/69/69 P/0.00137/69/69 P/0.00137/69/69
j6011_9,P/0.00123/62/62 P/0.00116/62/62 P/0.00119/62/62,P/0.00127/62/62 P/0.00109/62/62 P/0.00124/62/62,P/0.00118/62/62 P/0.00117/62/62 P/0.00128/62/62,P/0.00107/62/62 P/0.00125/62/62 P/0.00152/62/62,P/0.00132/62/62 P/0.00128/62/62 P/0.00137/62/62,P/0.01271/62/62 P/0.00081/62/62 P/0.00154/62/62,P/0.00124/62/62 P/0.00127/62/62 P/0.00136/62/62
j6011_10,P/0.00129/58/58 P/0.00457/58/58 P/0.00123/58/58,P/0.00074/58/58 P/0.00125/58/58 P/0.01364/58/58,P/0.00135/58/58 P/0.00121/58/58 P/0.00116/58/58,P/0.00762/58/58 P/0.00143/58/58 P/0.00136/58/58,P/0.00143/58/58 P/0.00132/58/58 P/0.00082/58/58,P/0.00087/58/58 P/0.00137/58/58 P/0.00150/58/58,P/0.00089/58/58 P/0.00135/58/58 P/0.00158/58/58
j6012_7,P/0.00107/71/71 P/0.00118/71/71 P/0.00077/71/71,P/0.00108/71/71 P/0.00083/71/71 P/0.00107/71/71,P/0.00108/71/71 P/0.00107/71/71 P/0.00126/71/71,P/0.01232/71/71 P/0.00131/71/71 P/0.00112/71/71,P/0.00120/71/71 P/0.00129/71/71 P/0.00116/71/71,P/0.00117/71/71 P/0.00128/71/71 P/0.00121/71/71,P/0.00123/71/71 P/0.00123/71/71 P/0.00120/71/71
j6012_8,P/0.00107/60/60 P/0.00106/60/60 P/0.00111/60/60,P/0.00088/60/60 P/0.00109/60/60 P/0.00111/60/60,P/0.00110/60/60 P/0.00108/60/60 P/0.00128/60/60,P/0.00138/60/60 P/0.00078/60/60 P/0.00121/60/60,P/0.00132/60/60 P/0.00127/60/60 P/0.00126/60/60,P/0.00120/60/60 P/0.00115/60/60 P/0.00118/60/60,P/0.00136/60/60 P/0.00122/60/60 P/0.00127/60/60
j6012_9,P/0.00114/59/59 P/0.00118/59/59 P/0.00117/59/59,P/0.00121/59/59 P/0.00146/59/59 P/0.00106/59/59,P/0.00106/59/59 P/0.00147/59/59 P/0.00136/59/59,P/0.00129/59/59 P/0.00137/59/59 P/0.00194/59/59,P/0.00132/59/59 P/0.00123/59/59 P/0.00204/59/59,P/0.00119/59/59 P/0.00158/59/59 P/0.00078/59/59,P/0.00135/59/59 P/0.00149/59/59 P/0.00098/59/59
j6012_10,P/0.00114/79/79 P/0.00107/79/79 P/0.00115/79/79,P/0.00105/79/79 P/0.00120/79/79 P/0.00107/79/79,P/0.00069/79/79 P/0.00115/79/79 P/0.00132/79/79,P/0.01178/79/79 P/0.00160/79/79 P/0.00164/79/79,P/0.00136/79/79 P/0.01335/79/79 P/0.01583/79/79,P/0.00130/79/79 P/0.00141/79/79 P/0.00128/79/79,P/0.00087/79/79 P/0.00149/79/79 P/0.00123/79/79
j6013_7,T/15.00170/97/77 T/15.00069/97/77 T/15.00040/97/77,T/15.00097/97/77 T/15.00154/97/77 T/15.00095/97/77,T/15.00036/97/77 T/15.00097/97/77 T/15.00081/97/77,T/15.02714/97/77 T/15.01104/97/77 T/15.01259/97/77,T/15.01216/97/77 T/15.03158/97/77 T/15.01817/97/77,L/0.07847/97/77 L/0.07990/97/77 L/0.06089/97/77,L/0.84278/97/77 L/0.11785/97/77 L/0.06877/97/77
j6013_8,T/15.00051/135/103 T/15.00080/135/103 T/15.00144/135/103,T/15.00098/135/103 T/15.00034/135/103 T/15.00036/135/103,T/15.00036/135/103 T/15.00044/135/103 T/15.00036/135/103,T/15.03112/135/103 T/15.12376/135/103 T/15.03183/135/103,T/15.01897/135/103 T/15.03129/135/103 T/15.01645/135/103,L/0.10977/135/103 L/0.11560/135/103 L/0.12285/135/103,L/0.09695/135/103 L/0.09917/135/103 L/0.13639/135/103
j6013_9,T/15.00086/113/91 T/15.00530/113/91 T/15.00061/113/91,T/15.00092/113/91 T/15.00111/113/91 T/15.00131/113/91,T/15.00053/113/91 T/15.00242/113/91 T/15.00101/113/91,T/15.01570/113/91 T/15.03044/113/91 T/15.01296/113/91,T/15.01663/113/91 T/15.01708/113/91 T/15.01535/113/91,L/0.08964/113/91 L/0.08670/113/91 L/0.09232/113/91,L/0.06886/113/91 L/0.08438/113/91 L/0.07593/113/91
j6013_10,T/15.00034/130/109 T/15.00072/130/109 T/15.00086/130/109,T/15.00079/130/109 T/15.00047/130/109 T/15.00064/130/109,T/15.00039/130/109 T/15.00034/130/109 T/15.00086/130/109,T/15.01811/130/109 T/15.01504/130/109 T/15.02279/130/109,T/15.01635/130/109 T/15.02793/130/109 T/15.02378/130/109,L/0.21390/130/109 L/0.12339/130/109 L/0.10300/130/109,L/0.06791/130/109 L/0.10557/130/109 L/0.06452/130/109
j6014_7,P/0.00074/69/69 P/0.00113/69/69 P/0.00138/69/69,P/0.00130/69/69 P/0.00122/69/69 P/0.00114/69/69,P/0.00080/69/69 P/0.00118/69/69 P/0.00157/69/69,P/0.00130/69/69 P/0.00123/69/69 P/0.00127/69/69,P/0.00143/69/69 P/0.00125/69/69 P/0.00136/69/69,P/0.00105/69/69 P/0.00125/69/69 P/0.00163/69/69,P/0.00084/69/69 P/0.00148/69/69 P/0.00126/69/69
j6014_8,P/0.00137/88/88 P/0.00108/88/88 P/0.00208/88/88,P/0.01274/88/88 P/0.00120/88/88 P/0.00141/88/88,P/0.00123/88/88 P/0.00149/88/88 P/0.00110/88/88,P/0.00096/88/88 P/0.00125/88/88 P/0.00147/88/88,P/0.00190/88/88 P/0.00096/88/88 P/0.00130/88/88,P/0.00132/88/88 P/0.00130/88/88 P/0.00141/88/88,P/0.00127/88/88 P/0.00140/88/88 P/0.00120/88/88
j6014_9,P/0.00158/61/61 P/0.00138/61/61 P/0.00142/61/61,P/0.00134/61/61 P/0.00193/61/61 P/0.00143/61/61,P/0.00252/61/61 P/0.00136/61/61 P/0.00140/61/61,P/0.00170/61/61 P/0.00155/61/61 P/0.00157/61/61,P/0.00157/61/61 P/0.00148/61/61 P/0.00105/61/61,P/0.00149/61/61 P/0.00153/61/61 P/0.00162/61/61,P/0.00164/61/61 P/0.01433/61/61 P/0.00126/61/61
j6014_10,T/15.00117/78/67 T/15.00029/78/67 T/15.00022/78/67,T/15.00067/78/67 T/15.00033/78/67 T/15.00026/78/67,T/15.00105/78/67 T/15.00030/78/67 T/15.00061/78/67,T/15.00911/78/68 T/15.01503/78/68 T/15.02191/78/68,T/15.01695/78/68 T/15.01406/78/68 T/15.01305/78/68,T/15.00754/78/68.00000 T/15.00496/78/68.00000 T/15.00329/78/68.00000,T/15.00215/78/68.00000 T/15.00208/78/68.00000 T/15.00316/78/68.00000
j6015_7,P/0.00277/64/64 P/0.00137/64/64 P/0.00086/64/64,P/0.00128/64/64 P/0.00116/64/64 P/0.00120/64/64,P/0.00116/64/64 P/0.00133/64/64 P/0.00131/64/64,P/0.00167/64/64 P/0.00127/64/64 P/0.00122/64/64,P/0.00154/64/64 P/0.00107/64/64 P/0.00130/64/64,P/0.00151/64/64 P/0.00104/64/64 P/0.00128/64/64,P/0.00126/64/64 P/0.00096/64/64 P/0.00157/64/64
j6015_8,P/0.00114/79/79 P/0.00083/79/79 P/0.00127/79/79,P/0.00117/79/79 P/0.00117/79/79 P/0.00107/79/79,P/0.00141/79/79 P/0.00114/79/79 P/0.00099/79/79,P/0.00152/79/79 P/0.00124/79/79 P/0.00129/79/79,P/0.00124/79/79 P/0.00108/79/79 P/0.00124/79/79,P/0.00131/79/79 P/0.00145/79/79 P/0.00095/79/79,P/0.00115/79/79 P/0.00117/79/79 P/0.00121/79/79
j6015_9,P/0.00109/72/72 P/0.00127/72/72 P/0.00139/72/72,P/0.00127/72/72 P/0.00115/72/72 P/0.00145/72/72,P/0.00118/72/72 P/0.00108/72/72 P/0.01177/72/72,P/0.00131/72/72 P/0.00135/72/72 P/0.00120/72/72,P/0.00132/72/72 P/0.00118/72/72 P/0.00177/72/72,P/0.00127/72/72 P/0.00135/72/72 P/0.00134/72/72,P/0.00144/72/72 P/0.00155/72/72 P/0.00146/72/72
j6015_10,P/0.00179/61/61 P/0.00119/61/61 P/0.00091/61/61,P/0.00109/61/61 P/0.00090/61/61 P/0.00118/61/61,P/0.00152/61/61 P/0.00119/61/61 P/0.00142/61/61,P/0.00142/61/61 P/0.00167/61/61 P/0.00097/61/61,P/0.00124/61/61 P/0.00097/61/61 P/0.00132/61/61,P/0.00133/61/61 P/0.00167/61/61 P/0.00158/61/61,P/0.00133/61/61 P/0.00138/61/61 P/0.00144/61/61
j6016_7,P/0.00153/82/82 P/0.00076/82/82 P/0.00122/82/82,P/0.00113/82/82 P/0.00185/82/82 P/0.00128/82/82,P/0.00112/82/82 P/0.00115/82/82 P/0.00070/82/82,P/0.00119/82/82 P/0.00130/82/82 P/0.00145/82/82,P/0.00106/82/82 P/0.00146/82/82 P/0.00134/82/82,P/0.00121/82/82 P/0.00101/82/82 P/0.00077/82/82,P/0.00129/82/82 P/0.00086/82/82 P/0.00137/82/82
j6016_8,P/0.00110/68/68 P/0.00114/68/68 P/0.00109/68/68,P/0.00109/68/68 P/0.00145/68/68 P/0.00110/68/68,P/0.00120/68/68 P/0.00066/68/68 P/0.00110/68/68,P/0.00121/68/68 P/0.00120/68/68 P/0.00180/68/68,P/0.00119/68/68 P/0.00156/68/68 P/0.00117/68/68,P/0.00119/68/68 P/0.00139/68/68 P/0.00122/68/68,P/0.00156/68/68 P/0.00083/68/68 P/0.00114/68/68
j6016_9,P/0.00135/54/54 P/0.00126/54/54 P/0.00119/54/54,P/0.00140/54/54 P/0.00108/54/54 P/0.00128/54/54,P/0.00104/54/54 P/0.00129/54/54 P/0.00109/54/54,P/0.00140/54/54 P/0.00136/54/54 P/0.00127/54/54,P/0.00078/54/54 P/0.00128/54/54 P/0.00104/54/54,P/0.00147/54/54 P/0.00121/54/54 P/0.00081/54/54,P/0.00078/54/54 P/0.00125/54/54 P/0.00114/54/54
j6016_10,P/0.00139/68/68 P/0.00158/68/68 P/0.00107/68/68,P/0.00074/68/68 P/0.00133/68/68 P/0.00116/68/68,P/0.00095/68/68 P/0.00103/68/68 P/0.00116/68/68,P/0.00125/68/68 P/0.00156/68/68 P/0.00134/68/68,P/0.00149/68/68 P/0.00147/68/68 P/0.00184/68/68,P/0.00078/68/68 P/0.00134/68/68 P/0.00126/68/68,P/0.00163/68/68 P/0.00128/68/68 P/0.00118/68/68
j6017_7,P/0.00378/83/83 P/0.00417/83/83 P/0.00341/83/83,P/0.03574/83/83 P/0.02620/83/83 P/0.03812/83/83,P/0.04781/83/83 P/0.03580/83/83 P/0.05054/83/83,P/0.16205/83/83 P/0.24018/83/83 P/0.24126/83/83,P/0.25274/83/83 P/0.25699/83/83 P/0.31217/83/83,P/0.05378/83/83 P/0.05207/83/83 P/0.06401/83/83,P/0.08322/83/83 P/0.09258/83/83 P/0.09948/83/83
j6017_8,T/15.00066/88/77 T/15.00063/88/77 T/15.00070/88/77,T/15.00063/88/77 T/15.00045/88/77 T/15.00060/88/77,P/4.59986/85/85 P/7.44870/85/85 P/7.80134/85/85,T/15.00640/88/72 T/15.01649/88/72 T/15.00844/88/75,T/15.02058/88/72 T/15.03589/88/75 T/15.00563/88/72,L/0.03121/88/66 L/0.03370/88/66 L/0.01903/88/66,L/0.01181/88/66 L/0.02048/88/66 L/0.01911/88/66
j6017_9,P/0.00468/76/76 P/0.00363/76/76 P/0.00356/76/76,P/0.00375/76/76 P/0.00370/76/76 P/0.00396/76/76,P/0.00364/76/76 P/0.00387/76/76 P/0.00443/76/76,P/0.41186/76/76 P/0.60442/76/76 P/0.64177/76/76,P/0.57642/76/76 P/0.68785/76/76 P/0.74116/76/76,P/0.12408/76/76 P/0.11897/76/76 P/0.14246/76/76,P/0.10762/76/76 P/0.12251/76/76 P/0.10023/76/76
j6017_10,P/0.00448/72/72 P/0.00536/72/72 P/0.00469/72/72,P/0.00517/72/72 P/0.00492/72/72 P/0.00465/72/72,P/0.00517/72/72 P/0.00408/72/72 P/0.00434/72/72,P/0.79927/72/72 P/0.80334/72/72 P/0.70780/72/72,P/0.70996/72/72 P/0.65171/72/72 P/0.77794/72/72,P/0.40109/72/72 P/0.28176/72/72 P/0.31542/72/72,P/0.43230/72/72 P/0.28978/72/72 P/0.29412/72/72
j6018_7,P/0.00391/93/93 P/0.00494/93/93 P/0.00371/93/93,P/0.00376/93/93 P/0.00251/93/93 P/0.00351/93/93,P/0.00270/93/93 P/0.00356/93/93 P/0.00394/93/93,P/0.76888/93/93 P/0.28080/93/93 P/0.45990/93/93,P/0.30779/93/93 P/0.27642/93/93 P/1.32912/93/93,P/0.12730/93/93 P/0.13205/93/93 P/0.13487/93/93,P/0.07560/93/93 P/0.11711/93/93 P/0.14544/93/93
j6018_8,P/0.00078/78/78 P/0.01325/78/78 P/0.00275/78/78,P/0.00122/78/78 P/0.00124/78/78 P/0.00140/78/78,P/0.00116/78/78 P/0.00127/78/78 P/0.00068/78/78,P/0.00121/78/78 P/0.00134/78/78 P/0.00156/78/78,P/0.00128/78/78 P/0.00121/78/78 P/0.00106/78/78,P/0.00126/78/78 P/0.00182/78/78 P/0.00122/78/78,P/0.00117/78/78 P/0.00121/78/78 P/0.00255/78/78
j6018_9,P/0.00151/69/69 P/0.00120/69/69 P/0.00133/69/69,P/0.00118/69/69 P/0.00128/69/69 P/0.00130/69/69,P/0.00114/69/69 P/0.00107/69/69 P/0.00073/69/69,P/0.00119/69/69 P/0.00159/69/69 P/0.00144/69/69,P/0.00188/69/69 P/0.00079/69/69 P/0.00141/69/69,P/0.00086/69/69 P/0.00145/69/69 P/0.00127/69/69,P/0.00149/69/69 P/0.00137/69/69 P/0.00136/69/69
j6018_10,P/0.00126/97/97 P/0.00113/97/97 P/0.00213/97/97,P/0.00164/97/97 P/0.00107/97/97 P/0.00074/97/97,P/0.00086/97/97 P/0.00112/97/97 P/0.00122/97/97,P/0.00141/97/97 P/0.00143/97/97 P/0.00146/97/97,P/0.00148/97/97 P/0.00141/97/97 P/0.00095/97/97,P/0.00127/97/97 P/0.00130/97/97 P/0.00151/97/97,P/0.00149/97/97 P/0.00141/97/97 P/0.00124/97/97
j6019_7,P/0.00075/60/60 P/0.00129/60/60 P/0.00116/60/60,P/0.00110/60/60 P/0.00115/60/60 P/0.00116/60/60,P/0.00110/60/60 P/0.00116/60/60 P/0.00210/60/60,P/0.00135/60/60 P/0.00128/60/60 P/0.00127/60/60,P/0.00081/60/60 P/0.00102/60/60 P/0.00123/60/60,P/0.00150/60/60 P/0.00137/60/60 P/0.00086/60/60,P/0.00139/60/60 P/0.00120/60/60 P/0.00348/60/60
j6019_8,P/0.00404/87/87 P/0.00467/87/87 P/0.00524/87/87,P/0.00451/87/87 P/0.00486/87/87 P/0.00472/87/87,P/0.00494/87/87 P/0.00501/87/87 P/0.00460/87/87,P/0.45009/87/87 P/0.34750/87/87 P/0.36127/87/87,P/0.36061/87/87 P/0.29878/87/87 P/0.25889/87/87,P/0.05396/87/87 P/0.08943/87/87 P/0.08759/87/87,P/0.07823/87/87 P/0.09471/87/87 P/0.06786/87/87
j6019_9,P/0.00248/69/69 P/0.00288/69/69 P/0.00411/69/69,P/0.03480/69/69 P/0.03756/69/69 P/0.03705/69/69,P/0.03325/69/69 P/0.05446/69/69 P/0.03571/69/69,P/0.13719/69/69 P/0.15763/69/69 P/0.11226/69/69,P/0.16380/69/69 P/0.17977/69/69 P/0.16190/69/69,P/0.04081/69/69 P/0.02983/69/69 P/0.03122/69/69,P/0.07303/69/69 P/0.04489/69/69 P/0.04744/69/69
j6019_10,P/0.00120/78/78 P/0.00122/78/78 P/0.00076/78/78,P/0.00108/78/78 P/0.00111/78/78 P/0.00119/78/78,P/0.00073/78/78 P/0.00144/78/78 P/0.00080/78/78,P/0.00149/78/78 P/0.00121/78/78 P/0.00158/78/78,P/0.00127/78/78 P/0.00121/78/78 P/0.00131/78/78,P/0.00129/78/78 P/0.00121/78/78 P/0.00122/78/78,P/0.00168/78/78 P/0.00104/78/78 P/0.00196/78/78
j6020_7,P/0.00128/74/74 P/0.00107/74/74 P/0.00130/74/74,P/0.00117/74/74 P/0.00105/74/74 P/0.00070/74/74,P/0.00105/74/74 P/0.01373/74/74 P/0.00108/74/74,P/0.00079/74/74 P/0.00157/74/74 P/0.00122/74/74,P/0.00096/74/74 P/0.00132/74/74 P/0.00137/74/74,P/0.00120/74/74 P/0.00151/74/74 P/0.00137/74/74,P/0.00120/74/74 P/0.00119/74/74 P/0.00174/74/74
j6020_8,P/0.00135/65/65 P/0.00145/65/65 P/0.00114/65/65,P/0.00108/65/65 P/0.00110/65/65 P/0.00121/65/65,P/0.00116/65/65 P/0.00110/65/65 P/0.00156/65/65,P/0.00196/65/65 P/0.00147/65/65 P/0.00120/65/65,P/0.00119/65/65 P/0.00119/65/65 P/0.00124/65/65,P/0.00161/65/65 P/0.01849/65/65 P/0.00135/65/65,P/0.00083/65/65 P/0.00135/65/65 P/0.00077/65/65
j6020_9,P/0.00143/74/74 P/0.00111/74/74 P/0.00121/74/74,P/0.01660/74/74 P/0.00066/74/74 P/0.00080/74/74,P/0.00120/74/74 P/0.00163/74/74 P/0.00112/74/74,P/0.00129/74/74 P/0.00137/74/74 P/0.00090/74/74,P/0.00123/74/74 P/0.00126/74/74 P/0.00130/74/74,P/0.00154/74/74 P/0.00142/74/74 P/0.01154/74/74,P/0.00121/74/74 P/0.00127/74/74 P/0.00135/74/74
j6020_10,P/0.00126/70/70 P/0.00111/70/70 P/0.00125/70/70,P/0.00124/70/70 P/0.00120/70/70 P/0.00109/70/70,P/0.00120/70/70 P/0.00211/70/70 P/0.00109/70/70,P/0.00644/70/70 P/0.00090/70/70 P/0.00116/70/70,P/0.00139/70/70 P/0.00123/70/70 P/0.00152/70/70,P/0.00118/70/70 P/0.00118/70/70 P/0.00163/70/70,P/0.00126/70/70 P/0.00088/70/70 P/0.00149/70/70
j6021_7,T/15.00079/106/94 T/15.00042/106/94 T/15.00030/106/94,T/15.00072/106/94 T/15.00029/106/94 T/15.00078/106/94,T/15.00035/106/103 T/15.00028/106/103 T/15.00098/106/103,T/15.08610/106/84 T/15.12129/106/84 T/15.02017/106/84,T/15.06918/106/84 T/15.01848/106/84 T/15.05868/106/84,L/0.05043/106/81 L/0.04086/106/81 L/0.04990/106/81,L/0.03326/106/81 L/0.03000/106/81 L/0.03657/106/81
j6021_8,T/15.00080/121/85 T/15.01561/121/85 T/15.00119/121/85,T/15.00063/121/85 T/15.00073/121/85 T/15.00032/121/85,P/0.11966/110/110 P/0.13308/110/110 P/0.13073/110/110,T/15.30409/121/87 T/15.03810/121/87 T/15.03736/121/87,T/15.10276/121/87 T/15.05244/121/87 T/15.05544/121/87,L/0.07817/121/85 L/0.06955/121/85 L/0.04854/121/85,L/0.07247/121/85 L/0.04963/121/85 L/0.06948/121/85
j6021_9,T/15.00090/95/69 T/15.00066/95/69 T/15.00070/95/69,T/15.00029/95/69 T/15.00036/95/69 T/15.00563/95/69,T/15.00033/95/82 T/15.00121/95/82 T/15.00066/95/82,T/15.01881/95/70 T/15.03028/95/70 T/15.01887/95/70,T/15.04450/95/70 T/15.01687/95/70 T/15.01909/95/70,L/0.06197/95/69 L/0.06768/95/69 L/0.04844/95/69,L/0.02983/95/69 L/0.03332/95/69 L/0.04989/95/69
j6021_10,T/15.00029/83/65 T/15.00059/83/65 T/15.00290/83/65,T/15.00054/83/65 T/15.00081/83/65 T/15.00059/83/65,P/0.91352/80/80 P/0.78442/80/80 P/0.97506/80/80,T/15.01389/83/65 T/15.02392/83/65 T/15.01246/83/65,T/15.01154/83/65 T/15.01239/83/65 T/15.01965/83/65,L/0.02725/83/65 L/0.02918/83/65 L/0.03014/83/65,L/0.02582/83/65 L/0.02004/83/65 L/0.04239/83/65
j6022_7,P/0.00163/69/69 P/0.00174/69/69 P/0.00138/69/69,P/0.00160/69/69 P/0.00134/69/69 P/0.00118/69/69,P/0.00094/69/69 P/0.00130/69/69 P/0.00165/69/69,P/0.00144/69/69 P/0.00148/69/69 P/0.00150/69/69,P/0.00175/69/69 P/0.00145/69/69 P/0.00156/69/69,P/0.00196/69/69 P/0.00208/69/69 P/0.00203/69/69,P/0.00179/69/69 P/0.00153/69/69 P/0.00186/69/69
j6022_8,P/0.00127/59/59 P/0.00152/59/59 P/0.00120/59/59,P/0.00119/59/59 P/0.00150/59/59 P/0.00115/59/59,P/0.00351/59/59 P/0.00122/59/59 P/0.00111/59/59,P/0.00146/59/59 P/0.00130/59/59 P/0.00127/59/59,P/0.00144/59/59 P/0.00139/59/59 P/0.00119/59/59,P/0.00132/59/59 P/0.00153/59/59 P/0.00143/59/59,P/0.00108/59/59 P/0.00147/59/59 P/0.00085/59/59
j6022_9,P/0.00078/65/65 P/0.00147/65/65 P/0.00114/65/65,P/0.00106/65/65 P/0.00123/65/65 P/0.00121/65/65,P/0.00114/65/65 P/0.00090/65/65 P/0.00120/65/65,P/0.00126/65/65 P/0.00147/65/65 P/0.00130/65/65,P/0.00126/65/65 P/0.00095/65/65 P/0.00173/65/65,P/0.00135/65/65 P/0.00156/65/65 P/0.00125/65/65,P/0.00154/65/65 P/0.00142/65/65 P/0.00145/65/65
j6022_10,P/0.00396/70/70 P/0.00487/70/70 P/0.00368/70/70,P/0.03986/70/70 P/0.03876/70/70 P/0.02844/70/70,P/0.04573/70/70 P/0.03906/70/70 P/0.04415/70/70,P/0.24452/70/70 P/0.23308/70/70 P/0.31854/70/70,P/0.16305/70/70 P/0.30981/70/70 P/0.25577/70/70,P/0.09159/70/70 P/0.09326/70/70 P/0.10054/70/70,P/0.13058/70/70 P/0.12324/70/70 P/0.16487/70/70
j6023_7,P/0.00115/60/60 P/0.00133/60/60 P/0.00117/60/60,P/0.00159/60/60 P/0.01150/60/60 P/0.00116/60/60,P/0.00084/60/60 P/0.01411/60/60 P/0.00117/60/60,P/0.00087/60/60 P/0.00132/60/60 P/0.00153/60/60,P/0.00169/60/60 P/0.00154/60/60 P/0.00134/60/60,P/0.00149/60/60 P/0.00139/60/60 P/0.00132/60/60,P/0.00130/60/60 P/0.00083/60/60 P/0.00161/60/60
j6023_8,P/0.00115/72/72 P/0.00130/72/72 P/0.00117/72/72,P/0.00172/72/72 P/0.00132/72/72 P/0.00119/72/72,P/0.00118/72/72 P/0.00128/72/72 P/0.00129/72/72,P/0.00141/72/72 P/0.00140/72/72 P/0.00122/72/72,P/0.00129/72/72 P/0.00121/72/72 P/0.00138/72/72,P/0.00151/72/72 P/0.00143/72/72 P/0.00151/72/72,P/0.00150/72/72 P/0.00122/72/72 P/0.00127/72/72
j6023_9,P/0.00221/64/64 P/0.00136/64/64 P/0.00110/64/64,P/0.00279/64/64 P/0.00119/64/64 P/0.00139/64/64,P/0.00070/64/64 P/0.00119/64/64 P/0.00108/64/64,P/0.00127/64/64 P/0.00118/64/64 P/0.00136/64/64,P/0.00126/64/64 P/0.00137/64/64 P/0.00095/64/64,P/0.00130/64/64 P/0.00160/64/64 P/0.00139/64/64,P/0.00100/64/64 P/0.00132/64/64 P/0.00140/64/64
j6023_10,P/0.00150/68/68 P/0.00118/68/68 P/0.00111/68/68,P/0.00118/68/68 P/0.00126/68/68 P/0.00126/68/68,P/0.00128/68/68 P/0.00119/68/68 P/0.00134/68/68,P/0.00174/68/68 P/0.01125/68/68 P/0.00137/68/68,P/0.00132/68/68 P/0.00164/68/68 P/0.00130/68/68,P/0.00148/68/68 P/0.00138/68/68 P/0.00132/68/68,P/0.00093/68/68 P/0.00148/68/68 P/0.00142/68/68
j6024_7,P/0.00112/68/68 P/0.00174/68/68 P/0.00107/68/68,P/0.00112/68/68 P/0.00108/68/68 P/0.00110/68/68,P/0.00094/68/68 P/0.00105/68/68 P/0.00114/68/68,P/0.00186/68/68 P/0.00128/68/68 P/0.00143/68/68,P/0.00079/68/68 P/0.00104/68/68 P/0.00135/68/68,P/0.00130/68/68 P/0.00121/68/68 P/0.00146/68/68,P/0.00118/68/68 P/0.00129/68/68 P/0.00116/68/68
j6024_8,P/0.00111/81/81 P/0.00079/81/81 P/0.00159/81/81,P/0.00082/81/81 P/0.00115/81/81 P/0.00107/81/81,P/0.00122/81/81 P/0.01198/81/81 P/0.00118/81/81,P/0.00189/81/81 P/0.00086/81/81 P/0.00136/81/81,P/0.00129/81/81 P/0.00147/81/81 P/0.00142/81/81,P/0.00083/81/81 P/0.00119/81/81 P/0.00127/81/81,P/0.00147/81/81 P/0.00136/81/81 P/0.00128/81/81
j6024_9,P/0.00119/80/80 P/0.00116/80/80 P/0.00116/80/80,P/0.00071/80/80 P/0.00108/80/80 P/0.00117/80/80,P/0.00079/80/80 P/0.00121/80/80 P/0.00160/80/80,P/0.00173/80/80 P/0.00123/80/80 P/0.00116/80/80,P/0.00128/80/80 P/0.00131/80/80 P/0.00077/80/80,P/0.00188/80/80 P/0.00123/80/80 P/0.00125/80/80,P/0.00123/80/80 P/0.00177/80/80 P/0.00117/80/80
j6024_10,P/0.00952/66/66 P/0.00117/66/66 P/0.00157/66/66,P/0.00084/66/66 P/0.00109/66/66 P/0.00071/66/66,P/0.00113/66/66 P/0.00117/66/66 P/0.00118/66/66,P/0.00128/66/66 P/0.00117/66/66 P/0.00131/66/66,P/0.00125/66/66 P/0.00140/66/66 P/0.00166/66/66,P/0.00120/66/66 P/0.00126/66/66 P/0.00118/66/66,P/0.00105/66/66 P/0.00137/66/66 P/0.00106/66/66
j6025_7,T/15.00037/100/76 T/15.00036/100/76 T/15.00078/100/76,T/15.00084/100/76 T/15.00050/100/76 T/15.00105/100/76,T/15.00052/100/76 T/15.00048/100/76 T/15.00035/100/76,T/15.03610/100/76 T/15.02502/100/76 T/15.02334/100/76,T/15.04720/100/76 T/15.02039/100/76 T/15.04038/100/76,L/0.08083/100/76 L/0.07285/100/76 L/0.04934/100/76,L/0.06275/100/76 L/0.04989/100/76 L/0.07628/100/76
j6025_8,T/15.00080/113/83 T/15.00032/113/83 T/15.00527/113/83,T/15.00032/113/83 T/15.00039/113/83 T/15.00065/113/83,T/15.00034/113/83 T/15.00500/113/83 T/15.00076/113/83,T/15.06333/113/83 T/15.03178/113/83 T/15.03351/113/83,T/15.01993/113/83 T/15.02327/113/83 T/15.02410/113/83,L/0.09572/113/83 L/0.07348/113/83 L/0.05993/113/83,L/0.06482/113/83 L/0.05448/113/83 L/0.08495/113/83
j6025_9,T/15.00061/107/78 T/15.00115/107/78 T/15.00151/107/78,T/15.00135/107/78 T/15.00031/107/78 T/15.00081/107/78,T/15.00036/107/78 T/15.00101/107/78 T/15.00043/107/78,T/15.02075/107/78 T/15.02801/107/78 T/15.02951/107/78,T/15.02042/107/78 T/15.01971/107/78 T/15.02022/107/78,L/0.10785/107/78 L/0.05604/107/78 L/0.06568/107/78,L/0.05313/107/78 L/0.05479/107/78 L/0.07496/107/78
j6025_10,T/15.00088/117/86 T/15.00143/117/86 T/15.00046/117/86,T/15.01102/117/86 T/15.00037/117/86 T/15.00039/117/86,T/15.00132/117/86 T/15.00034/117/86 T/15.00033/117/86,T/15.06897/117/86 T/15.04726/117/86 T/15.07096/117/86,T/15.17069/117/86 T/15.12356/117/86 T/15.10708/117/86,L/0.06754/117/86 L/0.07838/117/86 L/0.07207/117/86,L/0.08764/117/86 L/0.07513/117/86 L/0.08781/117/86
j6026_7,P/0.00143/72/72 P/0.00094/72/72 P/0.00123/72/72,P/0.00113/72/72 P/0.00143/72/72 P/0.00120/72/72,P/0.00121/72/72 P/0.00136/72/72 P/0.00123/72/72,P/0.00141/72/72 P/0.00141/72/72 P/0.00111/72/72,P/0.00151/72/72 P/0.00095/72/72 P/0.00112/72/72,P/0.00173/72/72 P/0.00159/72/72 P/0.00085/72/72,P/0.00143/72/72 P/0.00084/72/72 P/0.00125/72/72
j6026_8,P/0.00125/89/89 P/0.00130/89/89 P/0.00142/89/89,P/0.00141/89/89 P/0.00086/89/89 P/0.00075/89/89,P/0.00129/89/89 P/0.00154/89/89 P/0.00156/89/89,P/0.00127/89/89 P/0.00131/89/89 P/0.00089/89/89,P/0.00715/89/89 P/0.00135/89/89 P/0.00125/89/89,P/0.00142/89/89 P/0.00164/89/89 P/0.00140/89/89,P/0.00147/89/89 P/0.00136/89/89 P/0.00130/89/89
j6026_9,T/15.00052/68/62 T/15.00034/68/62 T/15.00098/68/62,T/15.00040/68/62 T/15.00113/68/62 T/15.00039/68/62,T/15.00092/68/62 T/15.00080/68/62 T/15.00058/68/62,T/15.01191/68/63 T/15.02580/68/63 T/15.01195/68/63,T/15.00974/68/63 T/15.01065/68/63 T/15.01031/68/63,T/15.00734/65/63 T/15.01038/65/63 T/15.01857/65/63,T/15.01206/65/63 T/15.00760/65/63 T/15.00745/65/63
j6026_10,P/0.00117/85/85 P/0.00196/85/85 P/0.00102/85/85,P/0.00138/85/85 P/0.00138/85/85 P/0.00115/85/85,P/0.00148/85/85 P/0.00116/85/85 P/0.00114/85/85,P/0.00126/85/85 P/0.00140/85/85 P/0.00111/85/85,P/0.00144/85/85 P/0.00084/85/85 P/0.00090/85/85,P/0.00128/85/85 P/0.00136/85/85 P/0.00130/85/85,P/0.00094/85/85 P/0.00126/85/85 P/0.00107/85/85
j6027_7,P/0.00121/83/83 P/0.00127/83/83 P/0.00166/83/83,P/0.00129/83/83 P/0.00371/83/83 P/0.00132/83/83,P/0.00137/83/83 P/0.00116/83/83 P/0.00124/83/83,P/0.00136/83/83 P/0.00153/83/83 P/0.00128/83/83,P/0.00100/83/83 P/0.01636/83/83 P/0.00148/83/83,P/0.00160/83/83 P/0.00142/83/83 P/0.00135/83/83,P/0.00128/83/83 P/0.00128/83/83 P/0.00137/83/83
j6027_8,P/0.00166/88/88 P/0.00111/88/88 P/0.00122/88/88,P/0.00142/88/88 P/0.00100/88/88 P/0.00109/88/88,P/0.00127/88/88 P/0.00133/88/88 P/0.00113/88/88,P/0.00089/88/88 P/0.00131/88/88 P/0.00088/88/88,P/0.00081/88/88 P/0.00118/88/88 P/0.00130/88/88,P/0.00161/88/88 P/0.00127/88/88 P/0.00150/88/88,P/0.00188/88/88 P/0.00140/88/88 P/0.01188/88/88
j6027_9,P/0.00122/76/76 P/0.00113/76/76 P/0.00112/76/76,P/0.00116/76/76 P/0.00130/76/76 P/0.00114/76/76,P/0.00117/76/76 P/0.00126/76/76 P/0.00155/76/76,P/0.00173/76/76 P/0.00139/76/76 P/0.00128/76/76,P/0.00132/76/76 P/0.00154/76/76 P/0.00162/76/76,P/0.00124/76/76 P/0.00146/76/76 P/0.00157/76/76,P/0.00186/76/76 P/0.00129/76/76 P/0.00129/76/76
j6027_10,P/0.00125/57/57 P/0.00116/57/57 P/0.00126/57/57,P/0.00129/57/57 P/0.00073/57/57 P/0.00129/57/57,P/0.00131/57/57 P/0.00134/57/57 P/0.00122/57/57,P/0.00094/57/57 P/0.00141/57/57 P/0.00145/57/57,P/0.00139/57/57 P/0.00128/57/57 P/0.00133/57/57,P/0.00098/57/57 P/0.00129/57/57 P/0.00161/57/57,P/0.00091/57/57 P/0.00090/57/57 P/0.00180/57/57
j6028_7,P/0.00131/75/75 P/0.00116/75/75 P/0.00084/75/75,P/0.00111/75/75 P/0.00120/75/75 P/0.00132/75/75,P/0.00131/75/75 P/0.00113/75/75 P/0.00112/75/75,P/0.00168/75/75 P/0.00135/75/75 P/0.00137/75/75,P/0.01268/75/75 P/0.00119/75/75 P/0.00119/75/75,P/0.00150/75/75 P/0.00136/75/75 P/0.00130/75/75,P/0.00172/75/75 P/0.01380/75/75 P/0.00121/75/75
j6028_8,P/0.00115/62/62 P/0.00122/62/62 P/0.00116/62/62,P/0.00129/62/62 P/0.00111/62/62 P/0.00111/62/62,P/0.00117/62/62 P/0.00114/62/62 P/0.00143/62/62,P/0.00130/62/62 P/0.00159/62/62 P/0.01144/62/62,P/0.00123/62/62 P/0.00131/62/62 P/0.00116/62/62,P/0.00131/62/62 P/0.00126/62/62 P/0.00242/62/62,P/0.00123/62/62 P/0.00075/62/62 P/0.00099/62/62
j6028_9,P/0.00115/74/74 P/0.00067/74/74 P/0.00117/74/74,P/0.00091/74/74 P/0.00152/74/74 P/0.00112/74/74,P/0.00207/74/74 P/0.00107/74/74 P/0.00132/74/74,P/0.00140/74/74 P/0.00138/74/74 P/0.00129/74/74,P/0.00112/74/74 P/0.00121/74/74 P/0.00135/74/74,P/0.00192/74/74 P/0.00135/74/74 P/0.01657/74/74,P/0.00127/74/74 P/0.00128/74/74 P/0.00132/74/74
j6028_10,P/0.00086/74/74 P/0.00118/74/74 P/0.00139/74/74,P/0.00178/74/74 P/0.00078/74/74 P/0.00137/74/74,P/0.00120/74/74 P/0.00109/74/74 P/0.00125/74/74,P/0.00165/74/74 P/0.00151/74/74 P/0.00133/74/74,P/0.00136/74/74 P/0.00140/74/74 P/0.00123/74/74,P/0.00122/74/74 P/0.00122/74/74 P/0.00139/74/74,P/0.00133/74/74 P/0.00149/74/74 P/0.00131/74/74
j6029_7,T/15.00094/133/108 T/15.00054/133/108 T/15.00038/133/108,T/15.00036/133/108 T/15.00061/133/108 T/15.00096/133/108,T/15.00147/133/108 T/15.00032/133/108 T/15.00058/133/108,T/15.03582/133/108 T/15.03520/133/108 T/15.03031/133/108,T/15.02040/133/108 T/15.02769/133/108 T/15.10013/133/108,L/0.11162/133/108 L/0.08910/133/108 L/0.15167/133/108,L/0.06562/133/108 L/0.10411/133/108 L/0.11626/133/108
j6029_8,T/15.00097/112/85 T/15.00041/112/85 T/15.00042/112/85,T/15.00041/112/85 T/15.00778/112/85 T/15.00028/112/85,T/15.00069/112/85 T/15.00061/112/85 T/15.00035/112/85,T/15.01426/112/85 T/15.02842/112/85 T/15.01022/112/85,T/15.03384/112/85 T/15.01289/112/85 T/15.01378/112/85,L/0.07562/112/85 L/0.13554/112/85 L/0.07626/112/85,L/0.06627/112/85 L/0.07673/112/85 L/0.05358/112/85
j6029_9,T/15.00033/125/94 T/15.00059/125/94 T/15.00191/125/94,T/15.00128/125/94 T/15.00046/125/94 T/15.00043/125/94,T/15.00035/125/94 T/15.00030/125/94 T/15.00033/125/94,T/15.02577/125/94 T/15.03634/125/94 T/15.02029/125/94,T/15.02207/125/94 T/15.02011/125/94 T/15.03129/125/94,L/0.11423/125/94 L/0.09140/125/94 L/0.09152/125/94,L/0.09645/125/94 L/0.12289/125/94 L/0.06088/125/94
j6029_10,T/15.00102/134/107 T/15.00092/134/107 T/15.00040/134/107,T/15.00037/134/107 T/15.00078/134/107 T/15.00153/134/107,T/15.00074/134/107 T/15.00037/134/107 T/15.00044/134/107,T/15.07114/134/107 T/15.02591/134/107 T/15.03372/134/107,T/15.03520/134/107 T/15.01900/134/107 T/15.02147/134/107,L/0.11796/134/107 L/0.08108/134/107 L/0.15084/134/107,L/0.15093/134/107 L/0.11644/134/107 L/0.10791/134/107
j6030_7,T/15.01263/91/77 T/15.00089/91/77 T/15.00057/91/77,T/15.00137/91/77 T/15.00072/91/77 T/15.00952/91/77,T/15.00071/91/77 T/15.00030/91/77 T/15.00038/91/77,T/15.00722/91/79 T/15.00672/91/79 T/15.00672/91/79,T/15.00845/91/79 T/15.00723/91/79 T/15.04850/91/79,T/15.00753/91/81 T/15.00874/91/81 T/15.00208/91/81,T/15.00745/91/81 T/15.00234/91/81 T/15.00572/91/81
j6030_8,P/0.00317/63/63 P/0.00296/63/63 P/0.00227/63/63,P/0.00203/63/63 P/0.00334/63/63 P/0.00301/63/63,P/0.00318/63/63 P/0.00302/63/63 P/0.00299/63/63,P/0.00301/63/63 P/0.00236/63/63 P/0.00311/63/63,P/0.00310/63/63 P/0.00357/63/63 P/0.00209/63/63,P/0.00304/63/63 P/0.00207/63/63 P/0.00232/63/63,P/0.00299/63/63 P/0.00298/63/63 P/0.00315/63/63
j6030_9,P/0.00135/98/98 P/0.00150/98/98 P/0.00123/98/98,P/0.01740/98/98 P/0.00076/98/98 P/0.00117/98/98,P/0.00131/98/98 P/0.00124/98/98 P/0.00130/98/98,P/0.00130/98/98 P/0.00102/98/98 P/0.00125/98/98,P/0.00170/98/98 P/0.00123/98/98 P/0.00134/98/98,P/0.00147/98/98 P/0.00162/98/98 P/0.00101/98/98,P/0.00132/98/98 P/0.00139/98/98 P/0.00129/98/98
j6030_10,T/15.00044/90/81 T/15.00031/90/81 T/15.00043/90/81,T/15.00050/90/81 T/15.00068/90/81 T/15.00050/90/81,T/15.01316/90/81 T/15.00103/90/81 T/15.00081/90/81,T/15.00731/90/81 T/15.00749/90/81 T/15.02049/90/81,T/15.03219/90/81 T/15.00620/90/81 T/15.00984/90/81,T/15.01803/90/81 T/15.00278/90/81 T/15.00457/90/81,T/15.00571/90/81 T/15.00245/90/81 T/15.00165/90/81
j6031_7,P/0.00129/76/76 P/0.00114/76/76 P/0.00084/76/76,P/0.00188/76/76 P/0.00149/76/76 P/0.00119/76/76,P/0.00119/76/76 P/0.00116/76/76 P/0.00168/76/76,P/0.00146/76/76 P/0.00137/76/76 P/0.00123/76/76,P/0.00132/76/76 P/0.00138/76/76 P/0.00123/76/76,P/0.00133/76/76 P/0.00130/76/76 P/0.00152/76/76,P/0.00129/76/76 P/0.00144/76/76 P/0.00126/76/76
j6031_8,P/0.00113/75/75 P/0.01628/75/75 P/0.00089/75/75,P/0.00119/75/75 P/0.00133/75/75 P/0.00117/75/75,P/0.00121/75/75 P/0.00129/75/75 P/0.00100/75/75,P/0.00140/75/75 P/0.00112/75/75 P/0.00127/75/75,P/0.00127/75/75 P/0.00135/75/75 P/0.00148/75/75,P/0.00137/75/75 P/0.00150/75/75 P/0.00163/75/75,P/0.00136/75/75 P/0.00098/75/75 P/0.00143/75/75
j6031_9,P/0.00111/86/86 P/0.00113/86/86 P/0.00108/86/86,P/0.00120/86/86 P/0.00117/86/86 P/0.00112/86/86,P/0.00136/86/86 P/0.00109/86/86 P/0.00111/86/86,P/0.00131/86/86 P/0.00126/86/86 P/0.00136/86/86,P/0.00164/86/86 P/0.00129/86/86 P/0.00180/86/86,P/0.00120/86/86 P/0.00121/86/86 P/0.00122/86/86,P/0.00131/86/86 P/0.00123/86/86 P/0.00125/86/86
j6031_10,P/0.00116/56/56 P/0.00130/56/56 P/0.00121/56/56,P/0.00135/56/56 P/0.00122/56/56 P/0.00118/56/56,P/0.00119/56/56 P/0.00120/56/56 P/0.00138/56/56,P/0.00129/56/56 P/0.00160/56/56 P/0.00130/56/56,P/0.00124/56/56 P/0.00141/56/56 P/0.00136/56/56,P/0.00144/56/56 P/0.00154/56/56 P/0.00101/56/56,P/0.00191/56/56 P/0.00093/56/56 P/0.00130/56/56
j6032_7,P/0.00111/76/76 P/0.00125/76/76 P/0.00114/76/76,P/0.00123/76/76 P/0.00186/76/76 P/0.00114/76/76,P/0.00107/76/76 P/0.00115/76/76 P/0.01203/76/76,P/0.00119/76/76 P/0.00138/76/76 P/0.01642/76/76,P/0.00117/76/76 P/0.00132/76/76 P/0.00122/76/76,P/0.00148/76/76 P/0.00134/76/76 P/0.00125/76/76,P/0.00123/76/76 P/0.00122/76/76 P/0.00160/76/76
j6032_8,P/0.00107/76/76 P/0.00112/76/76 P/0.00112/76/76,P/0.00112/76/76 P/0.00113/76/76 P/0.00111/76/76,P/0.00134/76/76 P/0.00109/76/76 P/0.00118/76/76,P/0.00102/76/76 P/0.00126/76/76 P/0.00162/76/76,P/0.00097/76/76 P/0.00144/76/76 P/0.00122/76/76,P/0.00140/76/76 P/0.00082/76/76 P/0.00172/76/76,P/0.00119/76/76 P/0.00137/76/76 P/0.00173/76/76
j6032_9,P/0.00119/74/74 P/0.00104/74/74 P/0.00125/74/74,P/0.00122/74/74 P/0.00118/74/74 P/0.00121/74/74,P/0.00111/74/74 P/0.00153/74/74 P/0.00136/74/74,P/0.00159/74/74 P/0.00131/74/74 P/0.00130/74/74,P/0.00125/74/74 P/0.00075/74/74 P/0.00123/74/74,P/0.00132/74/74 P/0.00120/74/74 P/0.00133/74/74,P/0.00173/74/74 P/0.00144/74/74 P/0.00143/74/74
j6032_10,P/0.00095/77/77 P/0.00666/77/77 P/0.00120/77/77,P/0.00118/77/77 P/0.00169/77/77 P/0.00078/77/77,P/0.00109/77/77 P/0.00146/77/77 P/0.00115/77/77,P/0.00123/77/77 P/0.00134/77/77 P/0.00126/77/77,P/0.00129/77/77 P/0.00080/77/77 P/0.00132/77/77,P/0.00128/77/77 P/0.00155/77/77 P/0.00156/77/77,P/0.00140/77/77 P/0.00136/77/77 P/0.00113/77/77
j6033_7,P/0.11880/78/78 P/0.11817/78/78 P/0.12082/78/78,P/0.09402/78/78 P/0.11317/78/78 P/0.10099/78/78,P/0.00581/78/78 P/0.00617/78/78 P/0.00536/78/78,P/14.44883/78/78 P/13.53552/78/78 P/13.96950/78/78,P/10.82497/78/78 P/12.81795/78/78 P/13.08253/78/78,P/2.32330/78/78 P/1.87635/78/78 P/2.58526/78/78,P/2.13290/78/78 P/2.04021/78/78 P/2.16856/78/78
j6033_8,P/0.00295/79/79 P/0.00509/79/79 P/0.00542/79/79,P/0.00357/79/79 P/0.00988/79/79 P/0.00434/79/79,P/0.00408/79/79 P/0.00532/79/79 P/0.00404/79/79,P/6.43850/79/79 P/6.61149/79/79 P/7.22288/79/79,P/6.58880/79/79 P/6.44984/79/79 P/5.46904/79/79,P/2.16250/79/79 P/2.09381/79/79 P/2.39639/79/79,P/1.45734/79/79 P/2.27221/79/79 P/2.08543/79/79
j6033_9,P/0.00376/108/108 P/0.00294/108/108 P/0.00370/108/108,P/0.00392/108/108 P/0.00449/108/108 P/0.00350/108/108,P/0.01425/108/108 P/0.00422/108/108 P/0.00466/108/108,P/1.52924/108/108 P/1.68157/108/108 P/1.89208/108/108,P/1.59930/108/108 P/1.60788/108/108 P/1.51245/108/108,P/0.26992/108/108 P/0.27222/108/108 P/0.26865/108/108,P/0.25226/108/108 P/0.15214/108/108 P/0.23631/108/108
j6033_10,P/0.00462/84/84 P/0.01059/84/84 P/0.00818/84/84,P/0.00775/84/84 P/0.02303/84/84 P/0.00449/84/84,P/0.00526/84/84 P/0.00486/84/84 P/0.00475/84/84,P/5.27799/84/84 P/11.25986/84/84 P/5.22777/84/84,P/5.39890/84/84 P/4.22229/84/84 P/5.38750/84/84,P/0.87316/84/84 P/0.69180/84/84 P/0.74457/84/84,P/0.69007/84/84 P/0.65594/84/84 P/0.43826/84/84
j6034_7,P/0.00337/85/85 P/0.00451/85/85 P/0.00286/85/85,P/0.05283/85/85 P/0.05131/85/85 P/0.05058/85/85,P/0.05059/85/85 P/0.06574/85/85 P/0.06895/85/85,P/1.35383/85/85 P/1.37398/85/85 P/1.10170/85/85,P/1.69194/85/85 P/0.93287/85/85 P/0.90435/85/85,P/0.19474/85/85 P/0.18721/85/85 P/0.17714/85/85,P/0.23631/85/85 P/0.21923/85/85 P/0.23165/85/85
j6034_8,P/0.00429/63/63 P/0.00274/63/63 P/0.00419/63/63,P/0.06722/63/63 P/0.04993/63/63 P/0.03592/63/63,P/0.06406/63/63 P/0.06019/63/63 P/0.05005/63/63,P/0.11235/63/63 P/0.10932/63/63 P/0.13687/63/63,P/0.17680/63/63 P/0.16297/63/63 P/0.15294/63/63,P/0.04194/63/63 P/0.03119/63/63 P/0.03115/63/63,P/0.09068/63/63 P/0.08150/63/63 P/0.06525/63/63
j6034_9,P/0.00145/77/77 P/0.00126/77/77 P/0.00180/77/77,P/0.00091/77/77 P/0.00127/77/77 P/0.00116/77/77,P/0.00127/77/77 P/0.00126/77/77 P/0.00126/77/77,P/0.00197/77/77 P/0.00128/77/77 P/0.00137/77/77,P/0.00171/77/77 P/0.00151/77/77 P/0.00128/77/77,P/0.00135/77/77 P/0.00102/77/77 P/0.00094/77/77,P/0.00126/77/77 P/0.00248/77/77 P/0.00091/77/77
j6034_10,P/0.00138/92/92 P/0.00123/92/92 P/0.00141/92/92,P/0.00119/92/92 P/0.00124/92/92 P/0.00119/92/92,P/0.00115/92/92 P/0.00122/92/92 P/0.00125/92/92,P/0.00145/92/92 P/0.00176/92/92 P/0.00136/92/92,P/0.00097/92/92 P/0.00226/92/92 P/0.00225/92/92,P/0.00126/92/92 P/0.00132/92/92 P/0.00141/92/92,P/0.00129/92/92 P/0.00082/92/92 P/0.00095/92/92
j6035_7,P/0.00119/73/73 P/0.00120/73/73 P/0.00118/73/73,P/0.00109/73/73 P/0.00119/73/73 P/0.00082/73/73,P/0.00118/73/73 P/0.00108/73/73 P/0.00391/73/73,P/0.00138/73/73 P/0.00123/73/73 P/0.00164/73/73,P/0.00132/73/73 P/0.00137/73/73 P/0.00088/73/73,P/0.00147/73/73 P/0.00123/73/73 P/0.00123/73/73,P/0.00128/73/73 P/0.00096/73/73 P/0.00131/73/73
j6035_8,P/0.00579/78/78 P/0.00515/78/78 P/0.00544/78/78,P/0.00628/78/78 P/0.00360/78/78 P/0.00565/78/78,P/0.01556/78/78 P/0.00488/78/78 P/0.00576/78/78,P/0.25419/78/78 P/0.25037/78/78 P/0.25083/78/78,P/0.26011/78/78 P/0.22453/78/78 P/1.95664/78/78,P/0.07153/78/78 P/0.06035/78/78 P/0.07960/78/78,P/0.07846/78/78 P/0.06539/78/78 P/0.07734/78/78
j6035_9,P/0.00455/76/76 P/0.00336/76/76 P/0.00506/76/76,P/0.00471/76/76 P/0.00472/76/76 P/0.00316/76/76,P/0.00477/76/76 P/0.00489/76/76 P/0.00470/76/76,P/0.14789/76/76 P/0.14277/76/76 P/0.12266/76/76,P/0.10855/76/76 P/0.13277/76/76 P/0.11629/76/76,P/0.04063/76/76 P/0.06932/76/76 P/0.13869/76/76,P/0.06942/76/76 P/0.07338/76/76 P/0.05584/76/76
j6035_10,P/0.00458/71/71 P/0.00530/71/71 P/0.00448/71/71,P/0.03563/71/71 P/0.05821/71/71 P/0.06040/71/71,P/0.07670/71/71 P/0.06213/71/71 P/0.08595/71/71,P/0.08801/71/71 P/0.05888/71/71 P/0.07982/71/71,P/0.16950/71/71 P/0.18203/71/71 P/0.13675/71/71,P/0.04439/71/71 P/0.04572/71/71 P/0.02965/71/71,P/0.10611/71/71 P/0.06655/71/71 P/0.08639/71/71
j6036_7,P/0.00111/71/71 P/0.00122/71/71 P/0.00112/71/71,P/0.00110/71/71 P/0.00130/71/71 P/0.00108/71/71,P/0.00129/71/71 P/0.00125/71/71 P/0.00118/71/71,P/0.00118/71/71 P/0.00176/71/71 P/0.00128/71/71,P/0.00116/71/71 P/0.00174/71/71 P/0.00128/71/71,P/0.00119/71/71 P/0.00151/71/71 P/0.00119/71/71,P/0.01357/71/71 P/0.00134/71/71 P/0.00123/71/71
j6036_8,P/0.00114/69/69 P/0.00137/69/69 P/0.00119/69/69,P/0.01847/69/69 P/0.00131/69/69 P/0.00124/69/69,P/0.00110/69/69 P/0.00147/69/69 P/0.00125/69/69,P/0.00102/69/69 P/0.00120/69/69 P/0.00400/69/69,P/0.00117/69/69 P/0.00118/69/69 P/0.00111/69/69,P/0.00121/69/69 P/0.00169/69/69 P/0.00124/69/69,P/0.00122/69/69 P/0.00141/69/69 P/0.00119/69/69
j6036_9,P/0.00082/86/86 P/0.00078/86/86 P/0.00083/86/86,P/0.00127/86/86 P/0.00122/86/86 P/0.00111/86/86,P/0.00125/86/86 P/0.00109/86/86 P/0.00076/86/86,P/0.00167/86/86 P/0.00117/86/86 P/0.00124/86/86,P/0.00141/86/86 P/0.00167/86/86 P/0.00139/86/86,P/0.00124/86/86 P/0.00125/86/86 P/0.00135/86/86,P/0.00131/86/86 P/0.00138/86/86 P/0.00137/86/86
j6036_10,P/0.00113/77/77 P/0.00109/77/77 P/0.00118/77/77,P/0.00070/77/77 P/0.00107/77/77 P/0.00119/77/77,P/0.00125/77/77 P/0.00136/77/77 P/0.00130/77/77,P/0.00134/77/77 P/0.00124/77/77 P/0.00147/77/77,P/0.00140/77/77 P/0.00094/77/77 P/0.00121/77/77,P/0.00135/77/77 P/0.00091/77/77 P/0.00142/77/77,P/0.00142/77/77 P/0.01565/77/77 P/0.00120/77/77
j6037_7,T/15.00040/123/83 T/15.00082/123/83 T/15.00033/123/83,T/15.00109/123/83 T/15.00033/123/83 T/15.00031/123/83,P/4.45292/110/110 P/7.30980/110/110 P/2.76832/110/110,T/15.03380/123/83 T/15.04720/123/83 T/15.04172/123/83,T/15.02522/123/83 T/15.11624/123/83 T/15.03667/123/83,L/0.07122/123/83 L/0.07164/123/83 L/0.05325/123/83,L/0.08773/123/83 L/0.05731/123/83 L/0.08889/123/83
j6037_8,T/15.00122/99/89 T/15.00039/99/89 T/15.00069/99/89,T/15.00067/99/89 T/15.00069/99/89 T/15.00080/99/89,P/0.04924/93/93 P/0.03764/93/93 P/0.03910/93/93,T/15.02432/99/81 T/15.00762/99/81 T/15.01545/99/81,T/15.03349/99/81 T/15.01785/99/81 T/15.04146/99/81,L/0.02890/99/79 L/0.02914/99/79 L/0.02821/99/79,L/0.02729/99/79 L/0.02278/99/79 L/0.01688/99/79
j6037_9,P/7.92163/96/96 P/7.56169/96/96 P/7.75948/96/96,P/6.46551/96/96 P/4.20996/96/96 P/7.93476/96/96,P/1.80469/96/96 P/1.91500/96/96 P/1.23954/96/96,T/15.09093/104/82 T/15.06616/104/82 T/15.05371/104/82,T/15.08201/104/82 T/15.05974/104/82 T/15.02538/104/82,L/0.03225/104/77 L/0.04876/104/77 L/0.03103/104/77,L/0.03011/104/77 L/0.03035/104/77 L/0.03139/104/77
j6037_10,T/15.00100/105/86 T/15.00035/105/86 T/15.00108/105/86,T/15.00120/105/86 T/15.00046/105/86 T/15.00110/105/86,P/0.99400/96/96 P/0.81859/96/96 P/0.79764/96/96,T/15.09723/105/91 T/15.06053/105/91 T/15.01189/105/91,T/15.02284/105/91 T/15.02184/105/91 T/15.01384/105/91,L/0.03157/105/86 L/0.01959/105/86 L/0.02894/105/86,L/0.02958/105/86 L/0.04885/105/86 L/0.02239/105/86
j6038_7,P/0.00335/74/74 P/0.00474/74/74 P/0.00442/74/74,P/0.00970/74/74 P/0.00857/74/74 P/0.00861/74/74,P/0.00849/74/74 P/0.00801/74/74 P/0.00789/74/74,P/0.24135/74/74 P/0.27230/74/74 P/0.27208/74/74,P/0.00771/74/74 P/0.00835/74/74 P/0.00945/74/74,P/0.26033/74/74 P/0.31815/74/74 P/0.25991/74/74,P/0.00833/74/74 P/0.00839/74/74 P/0.00936/74/74
j6038_8,P/0.03607/71/71 P/0.04622/71/71 P/0.03586/71/71,P/0.04068/71/71 P/0.04906/71/71 P/0.03647/71/71,P/0.05330/71/71 P/0.03507/71/71 P/0.05128/71/71,P/8.77860/71/71 P/7.10957/71/71 P/9.11213/71/71,P/9.07384/71/71 P/7.72320/71/71 P/7.96826/71/71,P/4.57886/71/71 P/4.34232/71/71 P/4.41613/71/71,P/4.05599/71/71 P/4.80044/71/71 P/3.97353/71/71
j6038_9,P/0.00129/66/66 P/0.00128/66/66 P/0.00132/66/66,P/0.00452/66/66 P/0.00082/66/66 P/0.00128/66/66,P/0.00118/66/66 P/0.00145/66/66 P/0.00134/66/66,P/0.00148/66/66 P/0.00162/66/66 P/0.00168/66/66,P/0.00137/66/66 P/0.00131/66/66 P/0.00174/66/66,P/0.00145/66/66 P/0.00137/66/66 P/0.00136/66/66,P/0.00151/66/66 P/0.00171/66/66 P/0.00114/66/66
j6038_10,P/0.15960/66/66 P/0.08854/66/66 P/0.09522/66/66,P/0.04716/66/66 P/0.08785/66/66 P/0.08270/66/66,P/0.07957/66/66 P/0.05962/66/66 P/0.09699/66/66,P/9.89382/66/66 P/11.44690/66/66 P/9.81212/66/66,P/8.63369/66/66 P/8.85078/66/66 P/8.96177/66/66,P/4.89426/66/66 P/3.97344/66/66 P/3.92859/66/66,P/4.76925/66/66 P/5.07046/66/66 P/4.71779/66/66
j6039_7,P/0.00174/68/68 P/0.00117/68/68 P/0.00138/68/68,P/0.00114/68/68 P/0.00121/68/68 P/0.00123/68/68,P/0.00129/68/68 P/0.00119/68/68 P/0.00113/68/68,P/0.00147/68/68 P/0.00130/68/68 P/0.00144/68/68,P/0.00128/68/68 P/0.00133/68/68 P/0.00149/68/68,P/0.00128/68/68 P/0.00131/68/68 P/0.00126/68/68,P/0.00119/68/68 P/0.00135/68/68 P/0.00138/68/68
j6039_8,P/0.00128/77/77 P/0.00141/77/77 P/0.00088/77/77,P/0.00156/77/77 P/0.00129/77/77 P/0.00103/77/77,P/0.00124/77/77 P/0.00147/77/77 P/0.00122/77/77,P/0.00134/77/77 P/0.00093/77/77 P/0.00141/77/77,P/0.00147/77/77 P/0.00140/77/77 P/0.00149/77/77,P/0.00099/77/77 P/0.00178/77/77 P/0.00153/77/77,P/0.00127/77/77 P/0.00132/77/77 P/0.00088/77/77
j6039_9,P/0.00109/72/72 P/0.00111/72/72 P/0.00114/72/72,P/0.00150/72/72 P/0.01282/72/72 P/0.00125/72/72,P/0.00112/72/72 P/0.00080/72/72 P/0.00125/72/72,P/0.00130/72/72 P/0.00117/72/72 P/0.00127/72/72,P/0.00136/72/72 P/0.00135/72/72 P/0.00138/72/72,P/0.01811/72/72 P/0.00131/72/72 P/0.00124/72/72,P/0.00132/72/72 P/0.00128/72/72 P/0.00137/72/72
j6039_10,P/0.00106/74/74 P/0.00134/74/74 P/0.00117/74/74,P/0.00117/74/74 P/0.00110/74/74 P/0.00116/74/74,P/0.00117/74/74 P/0.00120/74/74 P/0.00120/74/74,P/0.00150/74/74 P/0.00201/74/74 P/0.00143/74/74,P/0.00122/74/74 P/0.00143/74/74 P/0.01179/74/74,P/0.00144/74/74 P/0.00149/74/74 P/0.00122/74/74,P/0.00138/74/74 P/0.00122/74/74 P/0.00133/74/74
j6040_7,P/0.00112/68/68 P/0.00118/68/68 P/0.00130/68/68,P/0.00116/68/68 P/0.00117/68/68 P/0.00131/68/68,P/0.00136/68/68 P/0.00187/68/68 P/0.00086/68/68,P/0.00121/68/68 P/0.00138/68/68 P/0.00143/68/68,P/0.00128/68/68 P/0.00148/68/68 P/0.00150/68/68,P/0.00088/68/68 P/0.00146/68/68 P/0.00143/68/68,P/0.00119/68/68 P/0.00143/68/68 P/0.00140/68/68
j6040_8,P/0.00123/80/80 P/0.01800/80/80 P/0.00152/80/80,P/0.00116/80/80 P/0.00113/80/80 P/0.00145/80/80,P/0.00124/80/80 P/0.00144/80/80 P/0.00164/80/80,P/0.00185/80/80 P/0.00139/80/80 P/0.00121/80/80,P/0.00135/80/80 P/0.00091/80/80 P/0.00177/80/80,P/0.00134/80/80 P/0.00126/80/80 P/0.00126/80/80,P/0.00128/80/80 P/0.00105/80/80 P/0.00122/80/80
j6040_9,P/0.00081/90/90 P/0.00110/90/90 P/0.00111/90/90,P/0.00087/90/90 P/0.00115/90/90 P/0.00071/90/90,P/0.00116/90/90 P/0.00143/90/90 P/0.00114/90/90,P/0.00150/90/90 P/0.00154/90/90 P/0.00129/90/90,P/0.00124/90/90 P/0.00142/90/90 P/0.00126/90/90,P/0.00128/90/90 P/0.00140/90/90 P/0.01186/90/90,P/0.00137/90/90 P/0.00141/90/90 P/0.00126/90/90
j6040_10,P/0.00113/73/73 P/0.00071/73/73 P/0.00111/73/73,P/0.00375/73/73 P/0.00115/73/73 P/0.00119/73/73,P/0.00100/73/73 P/0.00108/73/73 P/0.00122/73/73,P/0.00127/73/73 P/0.00135/73/73 P/0.00184/73/73,P/0.00124/73/73 P/0.00121/73/73 P/0.00114/73/73,P/0.00129/73/73 P/0.00138/73/73 P/0.00144/73/73,P/0.00131/73/73 P/0.00124/73/73 P/0.00103/73/73
j6041_7,T/15.00226/149/105 T/15.00070/149/105 T/15.00149/149/105,T/15.00043/149/105 T/15.00063/149/105 T/15.00107/149/105,T/15.00052/149/127 T/15.00037/149/127 T/15.00033/149/127,T/15.12070/149/105 T/15.02463/149/105 T/15.02601/149/105,T/15.03114/149/105 T/15.03474/149/105 T/15.03950/149/105,L/0.08482/149/105 L/0.09075/149/105 L/0.08818/149/105,L/0.07370/149/105 L/0.07713/149/105 L/0.13800/149/105
j6041_8,T/15.00051/151/100 T/15.00032/151/100 T/15.00117/151/100,T/15.00093/151/100 T/15.00139/151/100 T/15.00099/151/100,T/15.00082/151/126 T/15.00111/151/126 T/15.00101/151/126,T/15.03164/151/100 T/15.02595/151/100 T/15.04930/151/100,T/15.03903/151/100 T/15.04670/151/100 T/15.04472/151/100,L/0.07957/151/100 L/0.10194/151/100 L/0.21159/151/100,L/0.10033/151/100 L/0.10562/151/100 L/0.05567/151/100
j6041_9,T/15.00095/147/103 T/15.00094/147/103 T/15.00023/147/103,T/15.00050/147/103 T/15.00054/147/103 T/15.00026/147/103,T/15.00090/147/125 T/15.00034/147/125 T/15.00110/147/125,T/15.02975/147/103 T/15.16969/147/103 T/15.03682/147/103,T/15.04171/147/103 T/15.03145/147/103 T/15.04793/147/103,L/0.10317/147/103 L/0.05448/147/103 L/0.13410/147/103,L/0.11308/147/103 L/0.08061/147/103 L/0.07436/147/103
j6041_10,T/15.00071/123/98 T/15.00152/123/98 T/15.00098/123/98,T/15.00045/123/98 T/15.00063/123/98 T/15.00046/123/98,T/15.00147/123/98 T/15.00146/123/98 T/15.00094/123/98,T/15.03501/123/98 T/15.05220/123/98 T/15.02882/123/98,T/15.05327/123/98 T/15.02577/123/98 T/15.02279/123/98,L/0.11270/123/98 L/0.07521/123/98 L/0.08502/123/98,L/0.05019/123/98 L/0.07200/123/98 L/0.07780/123/98
j6042_7,P/4.44351/59/59 P/4.57814/59/59 P/2.53436/59/59,P/3.74608/59/59 P/3.80383/59/59 P/4.27907/59/59,P/3.99855/59/59 P/4.36201/59/59 P/4.02525/59/59,T/15.00935/63/55 T/15.00968/63/55 T/15.01088/63/55,T/15.01070/63/55 T/15.00937/63/55 T/15.01051/63/55,T/15.01227/61/56 T/15.01222/61/56 T/15.01363/61/56,T/15.01135/61/56 T/15.01374/62/56 T/15.00822/61/56
j6042_8,P/0.47370/82/82 P/0.46143/82/82 P/0.62891/82/82,P/0.48169/82/82 P/0.48291/82/82 P/0.43661/82/82,P/0.48526/82/82 P/0.42443/82/82 P/0.44783/82/82,T/15.00355/84/78 T/15.00607/84/78 T/15.00730/84/78,T/15.00370/84/78 T/15.00511/84/78 T/15.00525/84/78,T/15.01636/84/80.00000 T/15.00761/84/80.00000 T/15.00421/84/79,T/15.00702/84/80.00000 T/15.00727/84/80.00000 T/15.00503/84/80.00000
j6042_9,P/0.25013/71/71 P/0.24843/71/71 P/0.15820/71/71,P/0.19405/71/71 P/0.17454/71/71 P/0.32332/71/71,P/0.17736/71/71 P/0.31278/71/71 P/0.29982/71/71,P/2.87756/71/71 P/4.52455/71/71 P/4.41345/71/71,P/4.45783/71/71 P/3.35318/71/71 P/4.32059/71/71,P/1.32650/71/71 P/1.37639/71/71 P/0.93298/71/71,P/1.40363/71/71 P/1.41649/71/71 P/1.33408/71/71
j6042_10,P/0.00120/87/87 P/0.00075/87/87 P/0.00119/87/87,P/0.00130/87/87 P/0.00117/87/87 P/0.00121/87/87,P/0.00139/87/87 P/0.00120/87/87 P/0.00695/87/87,P/0.00152/87/87 P/0.00148/87/87 P/0.00128/87/87,P/0.00143/87/87 P/0.00155/87/87 P/0.00134/87/87,P/0.00144/87/87 P/0.00131/87/87 P/0.01414/87/87,P/0.00140/87/87 P/0.00138/87/87 P/0.00155/87/87
j6043_7,P/0.00139/89/89 P/0.00131/89/89 P/0.00122/89/89,P/0.00155/89/89 P/0.00126/89/89 P/0.00111/89/89,P/0.00188/89/89 P/0.00153/89/89 P/0.00149/89/89,P/0.00257/89/89 P/0.00149/89/89 P/0.00169/89/89,P/0.00135/89/89 P/0.00125/89/89 P/0.00166/89/89,P/0.00161/89/89 P/0.00132/89/89 P/0.00175/89/89,P/0.00155/89/89 P/0.00088/89/89 P/0.00134/89/89
j6043_8,P/0.00132/69/69 P/0.00120/69/69 P/0.00136/69/69,P/0.00173/69/69 P/0.00130/69/69 P/0.00107/69/69,P/0.01729/69/69 P/0.00128/69/69 P/0.00127/69/69,P/0.00153/69/69 P/0.00085/69/69 P/0.00150/69/69,P/0.00143/69/69 P/0.00135/69/69 P/0.00133/69/69,P/0.00136/69/69 P/0.00153/69/69 P/0.00114/69/69,P/0.00168/69/69 P/0.00134/69/69 P/0.00126/69/69
j6043_9,P/0.00142/70/70 P/0.00125/70/70 P/0.00094/70/70,P/0.00157/70/70 P/0.00136/70/70 P/0.00141/70/70,P/0.00128/70/70 P/0.00123/70/70 P/0.00123/70/70,P/0.00134/70/70 P/0.00146/70/70 P/0.00128/70/70,P/0.00150/70/70 P/0.00131/70/70 P/0.00136/70/70,P/0.00135/70/70 P/0.00085/70/70 P/0.00130/70/70,P/0.00138/70/70 P/0.00139/70/70 P/0.00133/70/70
j6043_10,P/0.00136/78/78 P/0.01311/78/78 P/0.00115/78/78,P/0.00127/78/78 P/0.00120/78/78 P/0.00121/78/78,P/0.00129/78/78 P/0.00125/78/78 P/0.00147/78/78,P/0.00155/78/78 P/0.00132/78/78 P/0.00127/78/78,P/0.00125/78/78 P/0.00136/78/78 P/0.00162/78/78,P/0.01280/78/78 P/0.00142/78/78 P/0.00177/78/78,P/0.00140/78/78 P/0.00180/78/78 P/0.00134/78/78
j6044_7,P/0.00086/76/76 P/0.00109/76/76 P/0.00122/76/76,P/0.01245/76/76 P/0.00139/76/76 P/0.00112/76/76,P/0.00117/76/76 P/0.00114/76/76 P/0.00110/76/76,P/0.00116/76/76 P/0.00083/76/76 P/0.00139/76/76,P/0.01669/76/76 P/0.00124/76/76 P/0.00140/76/76,P/0.00118/76/76 P/0.00147/76/76 P/0.00125/76/76,P/0.00129/76/76 P/0.00137/76/76 P/0.00157/76/76
j6044_8,P/0.00143/83/83 P/0.01039/83/83 P/0.00137/83/83,P/0.00109/83/83 P/0.00126/83/83 P/0.00119/83/83,P/0.00120/83/83 P/0.00130/83/83 P/0.00112/83/83,P/0.00134/83/83 P/0.00137/83/83 P/0.00148/83/83,P/0.00130/83/83 P/0.00133/83/83 P/0.00141/83/83,P/0.00125/83/83 P/0.00130/83/83 P/0.00127/83/83,P/0.00140/83/83 P/0.00140/83/83 P/0.00127/83/83
j6044_9,P/0.00132/65/65 P/0.00144/65/65 P/0.00148/65/65,P/0.00176/65/65 P/0.00110/65/65 P/0.00121/65/65,P/0.00142/65/65 P/0.00124/65/65 P/0.00132/65/65,P/0.00088/65/65 P/0.00133/65/65 P/0.00146/65/65,P/0.00121/65/65 P/0.00138/65/65 P/0.00080/65/65,P/0.00146/65/65 P/0.00151/65/65 P/0.00137/65/65,P/0.00124/65/65 P/0.00089/65/65 P/0.00136/65/65
j6044_10,P/0.00111/65/65 P/0.00122/65/65 P/0.00115/65/65,P/0.00118/65/65 P/0.00118/65/65 P/0.00173/65/65,P/0.00133/65/65 P/0.00129/65/65 P/0.00113/65/65,P/0.00138/65/65 P/0.00130/65/65 P/0.00125/65/65,P/0.00123/65/65 P/0.00129/65/65 P/0.00136/65/65,P/0.00123/65/65 P/0.00122/65/65 P/0.00121/65/65,P/0.00132/65/65 P/0.00141/65/65 P/0.00129/65/65
j6045_7,T/15.00144/136/102 T/15.00036/136/102 T/15.00040/136/102,T/15.00039/136/102 T/15.00115/136/102 T/15.00089/136/102,T/15.00044/136/102 T/15.00101/136/102 T/15.00100/136/102,T/15.02984/136/102 T/15.03343/136/102 T/15.02212/136/102,T/15.02815/136/102 T/15.03702/136/102 T/15.02922/136/102,L/0.11112/136/102 L/0.10151/136/102 L/0.11590/136/102,L/0.09190/136/102 L/0.07426/136/102 L/0.06045/136/102
j6045_8,T/15.00037/144/110 T/15.00132/144/110 T/15.00086/144/110,T/15.00077/144/110 T/15.00176/144/110 T/15.00092/144/110,T/15.00063/144/110 T/15.00052/144/110 T/15.00030/144/110,T/15.03622/144/110 T/15.03023/144/110 T/15.02494/144/110,T/15.02148/144/110 T/15.02003/144/110 T/15.02454/144/110,L/0.13012/144/110 L/0.11514/144/110 L/0.11559/144/110,L/0.16842/144/110 L/0.09826/144/110 L/0.06272/144/110
j6045_9,T/15.00172/138/101 T/15.00094/138/101 T/15.00078/138/101,T/15.00075/138/101 T/15.00038/138/101 T/15.00062/138/101,T/15.00041/138/101 T/15.00155/138/101 T/15.00036/138/101,T/15.01884/138/101 T/15.01179/138/101 T/15.03501/138/101,T/15.03422/138/101 T/15.01406/138/101 T/15.01560/138/101,L/0.09975/138/101 L/0.12165/138/101 L/0.10356/138/101,L/0.14627/138/101 L/0.14839/138/101 L/0.09879/138/101
j6045_10,T/15.00035/126/97 T/15.00084/126/97 T/15.00072/126/97,T/15.00161/126/97 T/15.00061/126/97 T/15.02958/126/97,T/15.00062/126/97 T/15.00039/126/97 T/15.00037/126/97,T/15.02275/126/97 T/15.03754/126/97 T/15.02413/126/97,T/15.01700/126/97 T/15.01922/126/97 T/15.01647/126/97,L/0.10916/126/97 L/0.10704/126/97 L/0.10405/126/97,L/0.11570/126/97 L/0.10215/126/97 L/0.12804/126/97
j6046_7,T/15.00068/82/75 T/15.00083/82/75 T/15.00058/82/75,T/15.00033/82/75 T/15.00045/82/75 T/15.00052/82/75,T/15.00038/82/75 T/15.00036/82/75 T/15.00039/82/75,T/15.00410/82/75 T/15.00699/82/75 T/15.00954/82/75,T/15.00643/82/75 T/15.01323/82/75 T/15.00747/82/75,T/15.01861/82/75 T/15.00815/82/75 T/15.01289/82/75,T/15.00271/82/75 T/15.01565/82/75 T/15.00391/82/75
j6046_8,T/15.00153/81/72 T/15.00054/81/72 T/15.00035/81/72,T/15.00083/81/72 T/15.00124/81/72 T/15.00033/81/72,T/15.00050/81/72 T/15.00076/81/72 T/15.00042/81/72,T/15.01513/81/72 T/15.02625/81/72 T/15.01452/81/72,T/15.01096/81/72 T/15.03683/81/72 T/15.01071/79/72,T/15.01234/81/73.00000 T/15.00342/81/73.00000 T/15.01090/81/73.00000,T/15.00703/81/73.00000 T/15.00488/81/73.00000 T/15.00343/81/73.00000
j6046_9,T/15.00086/71/66 T/15.00110/71/66 T/15.00076/71/66,T/15.00091/71/66 T/15.00037/71/66 T/15.00040/71/66,T/15.00032/71/66 T/15.00062/71/66 T/15.00054/71/66,T/15.00552/71/63 T/15.02505/71/63 T/15.01066/71/63,T/15.00379/71/63 T/15.01005/71/63 T/15.00952/71/63,T/15.00469/71/65 T/15.00384/71/65 T/15.00511/71/65,T/15.00253/71/65 T/15.00399/71/65 T/15.00369/71/65
j6046_10,T/15.00139/95/79 T/15.00084/95/79 T/15.00096/95/79,T/15.00083/95/79 T/15.00039/95/79 T/15.00045/95/79,T/15.00047/95/79 T/15.00030/95/79 T/15.00037/95/79,T/15.04215/95/80 T/15.00569/95/81 T/15.01423/95/80,T/15.01423/95/80 T/15.02447/95/80 T/15.04861/95/80,T/15.00486/95/81 T/15.00546/95/81 T/15.00542/95/81,T/15.00394/95/81 T/15.00272/95/81 T/15.01155/95/81
j6047_7,P/0.00131/68/68 P/0.00126/68/68 P/0.00127/68/68,P/0.00107/68/68 P/0.00125/68/68 P/0.00115/68/68,P/0.00117/68/68 P/0.00115/68/68 P/0.00127/68/68,P/0.00128/68/68 P/0.00143/68/68 P/0.00132/68/68,P/0.00135/68/68 P/0.00166/68/68 P/0.00130/68/68,P/0.00143/68/68 P/0.00140/68/68 P/0.00085/68/68,P/0.00175/68/68 P/0.00142/68/68 P/0.00146/68/68
j6047_8,P/0.00121/71/71 P/0.00085/71/71 P/0.00120/71/71,P/0.00134/71/71 P/0.00210/71/71 P/0.00127/71/71,P/0.00118/71/71 P/0.00080/71/71 P/0.00120/71/71,P/0.00268/71/71 P/0.00173/71/71 P/0.00082/71/71,P/0.00132/71/71 P/0.00125/71/71 P/0.00161/71/71,P/0.00130/71/71 P/0.00183/71/71 P/0.00130/71/71,P/0.00133/71/71 P/0.00135/71/71 P/0.00136/71/71
j6047_9,P/0.00114/76/76 P/0.00125/76/76 P/0.00128/76/76,P/0.00118/76/76 P/0.00115/76/76 P/0.00196/76/76,P/0.00083/76/76 P/0.00132/76/76 P/0.00122/76/76,P/0.00134/76/76 P/0.00132/76/76 P/0.00138/76/76,P/0.00090/76/76 P/0.00113/76/76 P/0.00142/76/76,P/0.00151/76/76 P/0.00193/76/76 P/0.00138/76/76,P/0.00128/76/76 P/0.00133/76/76 P/0.00175/76/76
j6047_10,P/0.00170/66/66 P/0.00144/66/66 P/0.00149/66/66,P/0.00138/66/66 P/0.00126/66/66 P/0.00125/66/66,P/0.00127/66/66 P/0.00150/66/66 P/0.00256/66/66,P/0.00131/66/66 P/0.00148/66/66 P/0.00181/66/66,P/0.00139/66/66 P/0.00141/66/66 P/0.00159/66/66,P/0.00146/66/66 P/0.00274/66/66 P/0.00152/66/66,P/0.00139/66/66 P/0.00151/66/66 P/0.00145/66/66
j6048_7,P/0.00113/77/77 P/0.00154/77/77 P/0.00114/77/77,P/0.00130/77/77 P/0.00120/77/77 P/0.00109/77/77,P/0.00148/77/77 P/0.00119/77/77 P/0.00117/77/77,P/0.00127/77/77 P/0.00123/77/77 P/0.00150/77/77,P/0.00141/77/77 P/0.00128/77/77 P/0.00122/77/77,P/0.00130/77/77 P/0.00126/77/77 P/0.00154/77/77,P/0.00080/77/77 P/0.00139/77/77 P/0.00096/77/77
j6048_8,P/0.01546/88/88 P/0.00119/88/88 P/0.00113/88/88,P/0.00121/88/88 P/0.00121/88/88 P/0.00122/88/88,P/0.00123/88/88 P/0.00115/88/88 P/0.00124/88/88,P/0.00135/88/88 P/0.00128/88/88 P/0.00133/88/88,P/0.00127/88/88 P/0.00086/88/88 P/0.00130/88/88,P/0.00079/88/88 P/0.00131/88/88 P/0.00147/88/88,P/0.00142/88/88 P/0.00124/88/88 P/0.00179/88/88
j6048_9,P/0.00110/82/82 P/0.00166/82/82 P/0.00165/82/82,P/0.00114/82/82 P/0.00073/82/82 P/0.00113/82/82,P/0.00120/82/82 P/0.00149/82/82 P/0.00134/82/82,P/0.00156/82/82 P/0.00124/82/82 P/0.00123/82/82,P/0.00124/82/82 P/0.00120/82/82 P/0.00132/82/82,P/0.00119/82/82 P/0.00124/82/82 P/0.00119/82/82,P/0.00165/82/82 P/0.00149/82/82 P/0.00132/82/82
j6048_10,P/0.00111/70/70 P/0.00111/70/70 P/0.00072/70/70,P/0.00076/70/70 P/0.00123/70/70 P/0.00112/70/70,P/0.00113/70/70 P/0.00136/70/70 P/0.00139/70/70,P/0.00129/70/70 P/0.00126/70/70 P/0.00078/70/70,P/0.00130/70/70 P/0.00127/70/70 P/0.00127/70/70,P/0.00121/70/70 P/0.00122/70/70 P/0.00134/70/70,P/0.00142/70/70 P/0.00138/70/70 P/0.00152/70/70
```

</details>

## Reproduction

Start with the prior PSPLIB patch on the pinned base. The following diff includes the exact tested Rust and Python-binding source changes for the two candidate options and the timestamp-enumeration regression. The race used `disjunctive_pairs=True`, `unary_edges=False`, `branching="conflict"`, `propagation="energetic"` and `descending=False`. The pseudocode below reproduces the two-stage prepass. The remaining-time function uses the original run deadline. Use schedule-derived horizons and charge both passes to the per-instance clock when repeating the race.

```python
pre = solve(*project.arguments(), heuristic="justify", trials=256, node_limit=0,
            time_limit_seconds=remaining())
if 1 <= pre["makespan"] - pre["lower_bound"] <= 2:
    pre = solve(*project.arguments(), start=pre["starts"], heuristic="justify",
                trials=4096, node_limit=0, time_limit_seconds=remaining())
```

<details>
<summary>Open the exact experimental source diff against the previous patch</summary>

```diff
--- a/crates/native/src/rcpsp.rs
+++ b/crates/native/src/rcpsp.rs
@@ -49,6 +49,8 @@
     pub node_limit: u64,
     pub time_limit_seconds: Option<f64>,
     pub seed: u64,
+    pub edges: bool,
+    pub pairs: bool,
 }
 
 impl Default for Options {
@@ -62,6 +64,8 @@
             node_limit: 100_000,
             time_limit_seconds: None,
             seed: 0,
+            edges: false,
+            pairs: false,
         }
     }
 }
@@ -312,6 +316,7 @@
             cancel,
             began,
             conflicts: Vec::new(),
+            cliques: Vec::new(),
             outcome: &mut outcome,
         };
         search.heuristics(&early);
@@ -404,6 +409,7 @@
     cancel: &'a CancellationToken,
     began: Instant,
     conflicts: Vec<(usize, usize)>,
+    cliques: Vec<Vec<usize>>,
     outcome: &'a mut Outcome,
 }
 
@@ -566,6 +572,37 @@
                 }
             }
         }
+        if self.options.edges {
+            // On each original resource, every threshold clique includes tasks with
+            // height > C/2 and at most one lower task conflicting with every chosen high task.
+            for (r, &capacity) in project.capacities.iter().enumerate() {
+                let heavy: Vec<_> = (0..project.durations.len())
+                    .filter(|&i| project.durations[i] > 0 && project.demands[i][r] > capacity / 2)
+                    .collect();
+                if heavy.len() >= 3 {
+                    self.cliques.push(heavy.clone());
+                }
+                for (i, row) in project.demands.iter().enumerate() {
+                    let h = row[r];
+                    if h == 0 || h > capacity / 2 || project.durations[i] == 0 {
+                        continue;
+                    }
+                    let mut clique: Vec<_> = heavy
+                        .iter()
+                        .copied()
+                        .filter(|&j| project.demands[j][r] > capacity - h)
+                        .collect();
+                    if clique.len() < 2 {
+                        continue;
+                    }
+                    clique.push(i);
+                    clique.sort_unstable();
+                    self.cliques.push(clique);
+                }
+            }
+            self.cliques.sort();
+            self.cliques.dedup();
+        }
         let (early, _) = project.graph.longest(&project.durations);
         let (tail, _) = project.graph.reversed().longest(&project.durations);
         while self.outcome.lower_bound < upper {
@@ -602,10 +639,10 @@
     }
 
     fn decide(&mut self, deadline: usize, early: Vec<usize>, late: Vec<usize>) -> Decision {
-        let mut stack = vec![(early, late, true)];
+        let mut stack = vec![(early, late, true, Vec::new())];
         let project = self.problem;
         let mut profile = vec![vec![0i64; deadline + 1]; project.capacities.len()];
-        while let Some((mut early, mut late, root)) = stack.pop() {
+        while let Some((mut early, mut late, root, extra)) = stack.pop() {
             if let Some(status) = self.stop() {
                 return Decision::Stopped(status);
             }
@@ -613,7 +650,7 @@
                 return Decision::Stopped(Status::NodeLimit);
             }
             self.outcome.nodes += 1;
-            match self.propagate(&mut early, &mut late, &mut profile, root) {
+            match self.propagate(&mut early, &mut late, &mut profile, root, &extra) {
                 Ok(false) => continue,
                 Ok(true) => (),
                 Err(status) => return Decision::Stopped(status),
@@ -625,8 +662,34 @@
                 debug_assert!(makespan <= deadline && project.check(&early) == Some(makespan));
                 return Decision::Feasible(early, makespan);
             };
+            if self.options.pairs {
+                // Select a genuinely overlapping pair in the earliest schedule.
+                let pair = self
+                    .conflicts
+                    .iter()
+                    .copied()
+                    .filter(|&(i, j)| {
+                        early[i] < early[j] + project.durations[j]
+                            && early[j] < early[i] + project.durations[i]
+                    })
+                    .min_by_key(|&(i, j)| {
+                        let a = late[j].saturating_sub(early[i] + project.durations[i]);
+                        let b = late[i].saturating_sub(early[j] + project.durations[j]);
+                        (a.min(b), a.max(b), i, j)
+                    });
+                if let Some((i, j)) = pair {
+                    let (i, j) = if early[i] <= early[j] { (i, j) } else { (j, i) };
+                    let mut opposite = extra.clone();
+                    opposite.push((j, i));
+                    stack.push((early.clone(), late.clone(), false, opposite));
+                    let mut preferred = extra;
+                    preferred.push((i, j));
+                    stack.push((early, late, false, preferred));
+                    continue;
+                }
+            }
             if matches!(self.options.branching, Branching::Conflict) {
-                self.branch_conflict(resource, time, &early, late, &mut stack);
+                self.branch_conflict(resource, time, &early, late, &extra, &mut stack);
                 continue;
             }
             let Some(i) = (0..early.len())
@@ -649,9 +712,9 @@
             };
             let mut later = early.clone();
             later[i] = split + 1;
-            stack.push((later, late.clone(), false));
+            stack.push((later, late.clone(), false, extra.to_vec()));
             late[i] = split;
-            stack.push((early, late, false));
+            stack.push((early, late, false, extra));
         }
         Decision::Infeasible
     }
@@ -662,7 +725,8 @@
         time: usize,
         early: &[usize],
         mut late: Vec<usize>,
-        stack: &mut Vec<(Vec<usize>, Vec<usize>, bool)>,
+        extra: &[(usize, usize)],
+        stack: &mut Vec<(Vec<usize>, Vec<usize>, bool, Vec<(usize, usize)>)>,
     ) {
         let p = self.problem;
         let mut cover = Vec::new();
@@ -689,7 +753,7 @@
             }
             let mut later = early.to_vec();
             later[i] = time + 1;
-            stack.push((later, late.clone(), false));
+            stack.push((later, late.clone(), false, extra.to_vec()));
             late[i] = time;
             mandatory += u64::from(demand);
         }
@@ -702,6 +766,7 @@
         late: &mut [usize],
         profile: &mut [Vec<i64>],
         root: bool,
+        extra: &[(usize, usize)],
     ) -> std::result::Result<bool, Status> {
         let p = self.problem;
         loop {
@@ -725,6 +790,12 @@
                 return Ok(false);
             }
             let mut changed = false;
+            for &(i, j) in extra {
+                let Some(latest) = late[j].checked_sub(p.durations[i]) else {
+                    return Ok(false);
+                };
+                changed |= tighten(i, j, early, late, p.durations[i], latest);
+            }
             for &(i, j) in &self.conflicts {
                 if early[i] + p.durations[i] > late[j] {
                     let Some(t) = late[i].checked_sub(p.durations[j]) else {
@@ -797,6 +868,23 @@
                     changed |= e != early[i] || l != late[i];
                     early[i] = e;
                     late[i] = l;
+                }
+            }
+            if !changed && self.options.edges {
+                for clique in &self.cliques {
+                    for reverse in [false, true] {
+                        match unary_filter(
+                            clique,
+                            early,
+                            late,
+                            &p.durations,
+                            profile[0].len() - 1,
+                            reverse,
+                        ) {
+                            None => return Ok(false),
+                            Some(c) => changed |= c,
+                        }
+                    }
                 }
             }
             if !changed {
@@ -928,3 +1016,71 @@
     value = (value ^ (value >> 27)).wrapping_mul(0x94d049bb133111eb);
     value ^ (value >> 31)
 }
+
+// Earliest completion of mutually disjoint jobs with release dates is at least the
+// finish time of a non-idling release-order schedule. Inserting one further job
+// in that order yields a lower bound for the union.
+fn unary_filter(
+    clique: &[usize],
+    early: &mut [usize],
+    late: &mut [usize],
+    dur: &[usize],
+    h: usize,
+    reverse: bool,
+) -> Option<bool> {
+    let mut jobs: Vec<_> = clique
+        .iter()
+        .map(|&i| {
+            let (r, e) = if reverse {
+                (h - late[i] - dur[i], h - early[i])
+            } else {
+                (early[i], late[i] + dur[i])
+            };
+            (r, e, dur[i], i)
+        })
+        .collect();
+    jobs.sort_unstable();
+    let mut ends: Vec<_> = jobs.iter().map(|j| j.1).collect();
+    ends.sort_unstable();
+    ends.dedup();
+    let mut changed = false;
+    for deadline in ends {
+        let mut finish = 0;
+        for &(release, end, length, _) in &jobs {
+            if end <= deadline {
+                finish = finish.max(release) + length;
+            }
+        }
+        if finish > deadline {
+            return None;
+        }
+        for &(release, end, length, i) in &jobs {
+            if end <= deadline || release >= finish {
+                continue;
+            }
+            let mut all = 0;
+            for &(r, e, d, j) in &jobs {
+                if e <= deadline || i == j {
+                    all = all.max(r) + d;
+                }
+            }
+            if all <= deadline {
+                continue;
+            }
+            if reverse {
+                let l = h.checked_sub(finish + length)?;
+                if late[i] > l {
+                    late[i] = l;
+                    changed = true;
+                }
+            } else if early[i] < finish {
+                early[i] = finish;
+                changed = true;
+            }
+            if early[i] > late[i] {
+                return None;
+            }
+        }
+    }
+    Some(changed)
+}
--- a/crates/python/src/rcpsp.rs
+++ b/crates/python/src/rcpsp.rs
@@ -7,7 +7,7 @@
 #[pyfunction]
 #[pyo3(signature = (durations, demands, capacities, arcs, *, start=None, time_limit_seconds=None,
                     node_limit=100_000, trials=32, heuristic="justify", propagation="energetic",
-                    branching="bisect", descending=true, seed=0))]
+                    branching="bisect", descending=true, seed=0, disjunctive_pairs=false, unary_edges=false))]
 #[allow(clippy::too_many_arguments)]
 pub(crate) fn solve_rcpsp<'py>(
     py: Python<'py>,
@@ -24,6 +24,8 @@
     branching: &str,
     descending: bool,
     seed: u64,
+    disjunctive_pairs: bool,
+    unary_edges: bool,
 ) -> PyResult<Bound<'py, PyDict>> {
     let heuristic = match heuristic {
         "index" => ScheduleHeuristic::Index,
@@ -54,6 +56,8 @@
         node_limit,
         trials,
         seed,
+        pairs: disjunctive_pairs,
+        edges: unary_edges,
     };
     let answer = py
         .detach(move || {
--- a/crates/native/tests/rcpsp.rs
+++ b/crates/native/tests/rcpsp.rs
@@ -75,18 +75,22 @@
             Propagation::EnergyFilter,
         ] {
             for branching in [Branching::Earliest, Branching::Bisect, Branching::Conflict] {
-                let options = Options {
-                    propagation,
-                    branching,
-                    descending: trial % 2 == 0,
-                    heuristic: ScheduleHeuristic::Index,
-                    ..Options::default()
-                };
-                let result = project.solve(&options, None, &cancel).unwrap();
-                assert_eq!(result.status, Status::Optimal, "{trial}: {options:?}");
-                assert_eq!(result.lower_bound, expected, "{trial}: {options:?}");
-                assert_eq!(result.makespan, Some(expected));
-                assert_eq!(project.check(&result.starts.unwrap()), Some(expected));
+                for (pairs, edges) in [(false, false), (true, false), (false, true), (true, true)] {
+                    let options = Options {
+                        pairs,
+                        edges,
+                        propagation,
+                        branching,
+                        descending: trial % 2 == 0,
+                        heuristic: ScheduleHeuristic::Index,
+                        ..Options::default()
+                    };
+                    let result = project.solve(&options, None, &cancel).unwrap();
+                    assert_eq!(result.status, Status::Optimal, "{trial}: {options:?}");
+                    assert_eq!(result.lower_bound, expected, "{trial}: {options:?}");
+                    assert_eq!(result.makespan, Some(expected));
+                    assert_eq!(project.check(&result.starts.unwrap()), Some(expected));
+                }
             }
         }
     }
```

</details>
