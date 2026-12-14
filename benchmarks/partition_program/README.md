# Exact-cover policy qualification

Run from a Python environment with the locally built `lp-ip-craft` wheel.
The qualification uses only Python and the wheel by default. Install
`highspy` for the priced controls and full MIP comparison, and `fcmaes` for
offline tuning. The command examples write raw observations outside the checkout.

```sh
python benchmarks/partition_program/tune.py search \
  --optimizer fcmaes --evaluations 24 --budget .025 \
  --output /tmp/tuning.jsonl --freeze /tmp/selection.json
python benchmarks/partition_program/tune.py holdout \
  --freeze /tmp/selection.json --output /tmp/holdout.jsonl \
  --selection /tmp/winner.json --best-json /tmp/best-json.json
python benchmarks/partition_program/qualify.py run \
  --highs --highs-budget .1 --budget .025 --programs 1000 --cold 30 \
  --output /tmp/partition.jsonl
python benchmarks/partition_program/qualify.py cold \
  --policy /tmp/tuned.json --samples 30 --output /tmp/tuned-cold.jsonl
```

The default corpus contains 60 seeded matrices split equally between development
and holdout. Each split includes 10 sparse, 10 clustered and 10 highly
overlapping cases. The three paired seeds are 7, 41 and 109. The tiny examples
include force chains, duplicate supports, ties, negative costs, disconnected
components and infeasible odd cycles. Six additional crew-duty matrices
exercise transfer, with and without singleton completion. A packing variant and
a near-unit coefficient must be rejected at recognition.

Every selected ID is checked against the original incidence and the integer
objective is recomputed before a point contributes to the results. The
exhaustive oracle for tiny matrices enumerates the alternatives for the lowest
remaining row and memoizes subproblems by remaining rows. Larger matrices use their planted feasible cover as a named quality
reference. HiGHS provides separate LP and MIP observations. The priced arms
check the LP's original-space row activities, nonnegativity, reduced costs,
complementarity and primal–dual objective agreement. These checks provide
feature evidence for the bound snapshot.

The timed comparison rotates arm order and includes setup, LP computation when
requested, solving and independent validation. The warm MIP arm gets a
pre-existing planted cover. The hybrid finds its own checked start in up to a
third of the total allowance and charges that construction to the same
allowance. Backend timing gives an upper bound on time to first cover when the
API exposes the candidate only at return. Times are cooperative and the raw
observations retain deadline overruns and all no-incumbent outcomes. Quality is
compared on common successes with gained and lost covers counted independently.

The runtime controls run a matching one-restart cheapest-column policy in
direct Rust, the reference interpreter and warm and uncached bytecode. Limits
are fixed work on this comparison. Each record contains the selected IDs,
counters and deterministic trace. Binding time is estimated from the Python
call duration less the native elapsed duration, and includes Python marshalling
and result creation. Compilation timing combines parse, validation and lowering
through the public API. Fresh processes expose full launch time and peak RSS.
On Linux, the reported RSS field is in KiB.

Offline tuning uses only the 30 development fixtures. CMA-ES varies a conflict
coefficient, coverage coefficient and integer destroy size on a bounded scoring
structure. The direct controls (`direct`, `construct-1`, `construct-8`,
`construct-64`) compete in the same selection as every compiled proposal, by
the rule in `selection.py`: disqualify failed compilations, changed fixture or
source hashes, incomplete or duplicated case/seed pairs, invalid covers, lost
checked starts, invalid improvement traces, unhandled errors and hard timeouts
(more than max(5 ms, 20%) past the budget); then minimize the failure-first
development score; break exact ties by fewer dependencies, so a JSON policy
must score strictly better than the best direct control. The frozen record
names `selected` (direct options or a policy source) and, separately,
`best_json` for diagnosis. The replay checks the frozen sources, hashes,
seeds, development digest and control options before evaluating the holdout.
It writes `--policy` only when a policy was selected. Its output path must be
new. The grid option allows replaying the search without the optional CMA-ES
dependency. A record written before this rule (`frozen_finalist`) replays its
finalist for diagnosis only.

The policy files illustrate cheapest-column construction, singleton savings and
LP-guided construction with residual MIP. The results apply to these workloads and budgets. The historical-pool benchmark
covers the longer allowances.

## Phase 0: auditing the 14 December run

`archive/` holds compact copies of the tuning and holdout logs of the
14 December run (SHA-256 of each raw file in its first line), with selected
IDs and trace objectives, so every cover can be checked again.

```sh
cd benchmarks/partition_program
python analyze.py reselect archive/tuning-2026-12-14.jsonl.gz --expect construct-64
python analyze.py paired archive/holdout-2026-12-14.jsonl.gz --baseline construct-64 --arm tuned
```

With the direct controls admitted, the archived development scores select
`construct-64` (score 0.450415) over the best JSON proposal, trial 19
(0.455925). On the holdout, trial 19 against `construct-64`:

| Subset | Runs | Better / equal / worse | Median | Mean | Worst increase | Truncated repairs |
|---|---:|---:|---:|---:|---:|---:|
| Every row has a singleton | 36 | 0 / 9 / 27 | +8.79% | +7.83% | +20.85% | 73 |
| Some rows lack one | 45 | 2 / 28 / 15 | +0.00% | +1.39% | +11.97% | 0 |
| All feasible pairs | 81 | 2 / 37 / 42 | +0.73% | +4.25% | +20.85% | 73 |

`tests/test_partition_selection.py` checks both results and the selection rule
on synthetic direct winners, JSON winners, exact ties, failed compilations,
hard timeouts and cheaper invalid covers.

## Phase 1: keep the checked start, spend the remaining time

`incumbent.py` runs stages under one monotonic deadline that covers snapshot
conversion, compilation, every solver call and the independent check. The
caller keeps the best checked cover; a later stage replaces it only with a
strictly cheaper cover that passes `check_cover`. Parser rejection, missing LP
features, cancellation, failed repairs and an exhausted budget keep the start
(`tests/test_partition_incumbent.py`). The guard is calibrated on development
data: the reserve is the p99 of return-and-check time after a direct call plus
0.5 ms of jitter (about 0.8 ms on the test machine), and a stage is refused
when less than that plus the p95 duration of one repair iteration (about
0.14 ms) is left.

```sh
taskset -c 3 python phase1.py run --output /tmp/phase1.jsonl
python phase1.py summarize /tmp/phase1.jsonl
```

Continuations reuse the checked `construct-64` cover of the same pair and are
charged its full wall time. Typed operations, the JSON repair control and its
reference interpreter made identical decisions on all 81 development pairs at
fixed work. Results on the 54 feasible development and original holdout
matrices, three seeds, mean relative cost against `construct-64` (negative is
better; 25 ms has two repetitions):

| Arm | 25 ms | 100 ms | 250 ms |
|---|---:|---:|---:|
| `c64+none` (start only) | 0.000% | 0.000% | 0.000% |
| `c64+json` (16-iteration control, stop after two idle calls) | −0.388% | −0.463% | −0.463% |
| `c64+typed` (same operations, typed) | −0.388% | −0.463% | −0.463% |
| `c64+json-until-guard` | −0.521% | −0.882% | −1.034% |
| `c64+direct` (native improvement phase until the guard) | −0.484% | −1.086% | −1.323% |
| `direct` (current defaults) | +1.224% | +1.257% | +1.257% |
| `trial-19` unchanged | +3.776% | +3.811% | +3.811% |

No arm lost a start or returned an invalid cover; one of 7,128 rows was more
than 1 ms late. Cold compilation inside the deadline cost about 0.1 ms over a
warm program. Spare time was better spent on the native improvement phase at
100 and 250 ms, so `c64+direct` became the main control.

## Phase 2: which decisions matter

```sh
taskset -c 3 python phase2.py run --output /tmp/phase2.jsonl
python phase2.py summarize /tmp/phase2.jsonl
```

- **Construction.** On matrices where every row has a singleton, the native
  savings order is ahead of every per-row rule at every restart count: at 64
  restarts typed savings and the JSON singleton-savings policy are +9.7% (and
  identical), the trial 19 constructor +9.2%, scarcity +7.8%. Without full
  singleton support the trial 19 constructor and scarcity are slightly better
  than the native rule at 32–64 restarts (−0.15% to −0.49%) but each finds no
  cover in 3 of 45 one-restart runs.
- **Restarts.** Native construction gains +8.0% → 0 (singleton) and +4.8% → 0
  (other) from 1 to 64 restarts; 32 → 64 still gives 0.66% and 0.25% for 0.4 ms
  and 2.6 ms. A continuation call cannot skip the deterministic first eight
  savings restarts, so 8 + 56 restarts loses to 64 in one call.
- **Singletons, matched.** Removing all singleton columns from the
  all-singleton matrices (planted cover kept) cuts trial 19's gap to
  `construct-64` from +7.3% to +2.3%; adding them to the other matrices raises
  it from +1.1% to +4.2%. Singleton availability itself causes the loss.
- **Rescaling.** Multiplying costs by 0.1 or 10 changes the cover of the trial
  19 constructor on 49 and 40 of 81 pairs, and of the native scarcity rule on
  47 and 25. `construct-64` changes on 37 and 14 (its later restarts use
  scarcity on matrices without full singleton support, and sums round
  differently at ×0.1); cheapest-first changes only through that rounding. Scale-free score inputs need a Rust change and are
  left for later.
- **Repair.** Random removal beats overlap and highest cost (which is
  deterministic and stalls). Residual caps of 100–500 make no difference at
  six columns. Repeating until the guard matters more than the neighborhood:
  from the same start, an adaptive size controller (four destroy/repair/accept
  triples per call; sizes 3, 5, 8, 12, 20; shrink after a truncation, grow
  after three completed idle calls) reached −0.85%, −1.59% and −1.85% against
  `construct-64` at 25, 100 and 250 ms, against −0.54%, −1.22% and −1.47% for
  the native improvement phase.
- **609 versus 736** (`overlapping-holdout-08`, seed 7). The covers diverge at
  the first construction: the native savings order starts at 649 and reaches
  609 with 64 restarts; the trial 19 constructor starts at 741 (24 columns
  outside the native cover) and its restarts and repairs reach only 734–736.
  Per-decision logs need Rust instrumentation.

## Phases 3 and 4: fresh splits, validation and a sealed test

`manifest.py` generates 180 new feasible matrices, 60 per family, split
90 / 36 / 54 from disjoint seed ranges. Row count, cost spread and singleton
support are chosen independently; each split balances full singleton support
within each family; structural digests (ignoring column order and IDs) are
unique and disjoint from the original fixtures. Evaluation seeds were declared
in the manifest before any run: 11, 53, 131 for validation and 17, 67, 151
for the test.

```sh
python manifest.py check manifest-2026-12-14.json
taskset -c 3 python phase3.py screen   --manifest manifest-2026-12-14.json --output /tmp/screen.jsonl
taskset -c 3 python phase3.py validate --manifest manifest-2026-12-14.json --output /tmp/validation.jsonl \
    --finalists c64+adaptive c64+mip-then-direct c64+mip-until-guard
taskset -c 3 python phase3.py qualify  --manifest manifest-2026-12-14.json --output /tmp/test.jsonl \
    --candidate c64+adaptive
python phase3.py report archive/test-2026-12-14.jsonl.gz --reference c64+direct
```

Each template runs its own `construct-64` call (or receives the planted cover
as a verified start) under one deadline. Losses are against `c64+direct`, the
strongest direct competitor chosen on development data:
`mean(delta) + 0.25 × mean(max(delta, 0) over the worst 10% of matrices)`,
seeds averaged per matrix, families weighted equally.

- **Screen** (30 training matrices, 25 and 100 ms). Losses: `c64+adaptive`
  −0.25% / −0.36%, `c64+mip-then-direct` −0.11% / −0.14%, residual-MIP repair
  until the guard +0.01% / +0.11%, the JSON repair control +0.06% / +0.25%.
  The three finalists (`archive/finalists-2026-12-14.json`) have no continuous
  parameter, so CMA-ES was not run.
- **Validation** (36 matrices, once). At 100 ms `c64+adaptive` had the only
  negative loss (−0.006%; family mean −0.149%); no family was worse than
  +0.04% at 25 or 250 ms. It was frozen as the candidate.
- **Sealed test** (54 matrices, fresh seeds, once; `archive/test-2026-12-14.jsonl.gz`).

| Budget | Start | `c64+adaptive` vs `c64+direct` | Paired 95% interval | `c64+adaptive` vs `construct-64` | Matrices better / equal / worse |
|---|---|---:|---|---:|---:|
| 25 ms | none | −0.200% | [−0.395, −0.004] | −0.871% | 27 / 19 / 8 |
| 100 ms | none | **−0.251%** | [−0.381, −0.133] | −1.416% | 27 / 22 / 5 |
| 250 ms | none | −0.309% | [−0.493, −0.151] | −1.655% | 24 / 26 / 4 |
| 25 ms | supplied | −0.202% | [−0.398, −0.007] | −0.830% | 26 / 24 / 4 |
| 100 ms | supplied | −0.222% | [−0.352, −0.108] | −1.298% | 24 / 25 / 5 |
| 250 ms | supplied | −0.298% | [−0.483, −0.139] | −1.539% | 22 / 28 / 4 |

Family-balanced means; intervals resample matrices within families with their
seeds together. Every cover checked, no start was lost, and no candidate run
was more than 1 ms late (`c64+direct` had one). Every family improved at 25 and
250 ms. On crew-style transfer pools with and without singletons all 108 runs
kept a cover, and packing and near-unit models were rejected.

**Decision.** The candidate meets the proposed 0.25% gate at 100 ms without a
supplied start (−0.251%, interval below zero) and misses it by 0.03 points
with one (−0.222%). Twelve of 972 pairs regressed by more than 2%, up to 8.1%
on `clustered-test-11` and 5.5% on `overlapping-test-15`: the controller's
exact-cover repairs hit the 4,096-node limit there, while the native
improvement phase reaches the optimum (186) or 436 with residual MIP and
exchange moves. The controller therefore stays an experimental benchmark
controller. Both Python-controlled continuations beat the single
`construct-64` call by 1.1–1.7% at 100–250 ms with intervals far below zero,
which is the robust finding. The JSON repair control lost to the native
improvement phase at 100 and 250 ms and stays an offline exploration tool.
Solver defaults are unchanged.
