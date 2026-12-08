# MIPLIB qualification of the cold primal paths

Measured December 7, 2026 on tree `f481900fd8515bffbd39a58f2c04eb59ead3f3f5`.
Reviewed December 8, 2026.

**Status.** The general-MIP options of this tree stay opt-in and are frozen at
the measured profile. The native solver proves 16 of 59 MIPLIB 2017 models
repeatably within 60 seconds; pinned HiGHS 1.16.0 proves 53. Most of the
remaining gap is root strength (section [Where the remaining proofs are
lost](#where-the-remaining-proofs-are-lost)). Further general-MIP presolve,
root and search work is planned from an exact Rust port of HiGHS rather than
from more heuristics here. The panels below stay as regression tests.

The raw evidence (702 run records, frozen settings, input digests, scripts)
is not committed. [`evidence-miplib2017-cold-primal.sha256`](../evidence-miplib2017-cold-primal.sha256)
lists the SHA-256 of the archive `qualification-evidence.zip` and of every
file in it. From the extracted archive,
`sha256sum -c SHA256SUMS && python3 scripts/summary.py . --strict > replay.json && cmp summary.json replay.json`
recomputes the score below byte for byte.

## Frozen panels and Binary Set controls

The paired campaign completed 702 runs on 74 models. The audit checked 596
returned points against their original models and rejected none. Every
planned run was accounted for without a runner error or watchdog stop.

| Panel | Solver | Models with 3/3 verified optima | Verified optima by run | Checked points by run | Capped shifted time |
|---|---|---:|---:|---:|---:|
| MIPLIB 2017, 59 models | Previous Rust | 14/59 | 42/177 | 145/177 | 39.58 s |
| | This tree with overrides | **16/59** | **48/177** | **154/177** | 38.65 s |
| | HiGHS | 53/59 | 161/177 | 177/177 | 14.43 s |
| MIPLIB 3, 7 models | Previous Rust | 5/7 | 15/21 | 18/21 | 5.11 s |
| | This tree with overrides | **5/7** | **15/21** | **18/21** | 5.24 s |
| | HiGHS | 7/7 | 21/21 | 21/21 | 3.01 s |
| Binary Set controls, 5 models | Previous Rust | 0/5 | 0/15 | 9/15 | 61.00 s |
| | This tree with overrides | **0/5** | **0/15** | **9/15** | 61.00 s |
| | HiGHS | 0/5 | 0/15 | 12/15 | 61.00 s |

The release gate requires at least HiGHS's repeat-stable proof count and at
most 1.10 times its capped shifted time on each frozen panel. This tree scored
2.679 times HiGHS on MIPLIB 2017 and 1.739 times on MIPLIB 3, so it misses
both requirements on both panels. Against the previous Rust tree the MIPLIB
2017 ratio was 0.976, or 1.002 without `acc-tight5` and `ns1116954`.

On the 48 MIPLIB 2017 run pairs that both solvers proved, the shifted ratio
was 1.072. One structural recognizer carries much of that figure:
`chromaticindex32-8` is closed in under 0.1 s with no LP by the bounded
edge-coloring proof under `stage6_primal_portfolio`, where HiGHS needs 23.6 s.
Without that model the ratio is 1.328; without `supportcase4` as well, 1.506.

The two gains:

| Model | Previous Rust | This tree, frozen settings | This tree with overrides | HiGHS |
|---|---:|---:|---:|---:|
| `acc-tight5` | 0/3 | 0/3 | **3/3, 16.43 s** | 3/3, 26.10 s |
| `ns1116954` | 0/3 | 0/3 | **3/3, 42.10 s** | 3/3, 7.46 s |

The table gives verified optima and the median time of the successful runs.
`acc-tight5` accepted the cardinality-repair point in all three runs after
eight compact LP projections. `ns1116954` got its first accepted point from
the Feasibility Jump sweep after the first root node in every run. Every
previous Rust proof and checked point was kept on its paired repeat.

On the main panel, 24 trials were eligible for the compact pump. It entered
18 times, recorded LP calls in three, and accepted three points, all on
`acc-tight5`. None of the five Binary Set controls completed a compact
heuristic LP call. The mixed Feasibility Jump route matched one model of 74.

## Collection Set transfer

| Model | Previous Rust | This tree, frozen settings | This tree with overrides | HiGHS |
|---|---:|---:|---:|---:|
| `acc-tight2` | 3/3, 2.50 s | 3/3, 2.21 s | 3/3, 5.09 s | 3/3, 0.15 s |
| `acc-tight4` | 0/3 | 0/3 | **3/3, 15.44 s** | 3/3, 51.18 s |
| `supportcase43` | 0/3 | 0/3 | 0/3 | 0/3 |

The compact binary pump transferred to `acc-tight4`. On `acc-tight2` it also
produced a checked start in each trial, but the full solve took 2.30 times as
long as with the frozen settings: structural eligibility alone selects cases
where the extra heuristic work slows an already successful solve. On
`supportcase43` (209,232 columns, 215,032 rows) all four arms timed out
without a checked point; the pre-root sweep reached 21 violated rows and the
root LP never completed.

## Where the remaining proofs are lost

37 MIPLIB 2017 models have a repeat-stable HiGHS proof and none for this tree.
Grouped by HiGHS's median node count:

| HiGHS needs | Models | This tree on the same models |
|---|---:|---|
| At most 1 node | 17 | 3 to 32,420 nodes, no proof |
| 2 to 100 nodes | 5 | 76 to 15,171 nodes |
| More than 100 nodes | 15 | 416 to 228,771 nodes |

Root cases: `drayage-100-23`, `drayage-25-23`, `exp-1-500-5-5`,
`hypothyroid-k1`, `irp`, `lectsched-2`, `neos-3075395-nile`, `neos-824661`,
`neos-850681`, `neos-860300`, `neos-914441`, `neos-932721`, `neos-960392`,
`neos22`, `nursesched-sprint02`, `p200x1188c`, `physiciansched6-2`.
2 to 100 nodes: `berlin`, `gus-sch`, `h80x6320d`, `neos-950242`, `nu25-pr12`.

Grouped by where this tree ends:

| State in all three repeats | Models |
|---|---:|
| Optimal point, bound open | 4 (`aflow30a`, `neos18`, `neos22`, `nu25-pr12`) |
| Bound at the optimum, point not optimal | 6 (`drayage-100-23`, `exp-1-500-5-5`, `neos-824661`, `neos-932721`, `neos-950242`, `neos-960392`) |
| No checked point in at least one repeat | 7 (`enlight_hard`, `hypothyroid-k1`, `lectsched-2`, `lectsched-4-obj`, `nursesched-sprint02`, `physiciansched6-2`, `swath1`) |
| Point and bound both open | 20 |

LP speed is not the main cause. Over the 52 panel models with more than 1,000
pivots in both solvers, this tree does a median of 1.21 times HiGHS's pivots
per wall second (quartiles 0.57 and 2.19). On `neos18` both solvers do about
85,000 pivots; HiGHS proves 16 in 1,106 nodes, while this tree checks 16 and
its bound stays at 13 after 1,613 nodes.

`exp-1-500-5-5` and `gus-sch`, robust proofs of the stage C profile of
December 4, are not proved by the frozen profile of this campaign.

## Method

Each arm ran three times per model with a 60-second allowance and one solver
thread. Every arm and repeat of a model used the same pinned CPU, and arm
order rotated across repeats. The 59 MIPLIB 2017 and seven MIPLIB 3 models
use the digests of the earlier Boolean qualification. Five MIPLIB Binary Set
models extended the main panel. The transfer screen considered the remaining
`acc-tight` models and mixed, zero-objective Collection Set models with a
finite reference.

Both Rust builds ran the frozen profile with the Boolean heuristic on and
early MIP feasibility off. The candidate arm added the overrides below,
selected from the original MPS before timing. A fourth arm ran this tree with
the frozen settings on the models eligible for overrides. HiGHS ran at 1.16.0,
commit `f3f113d230429a8c0014b12ab0dd1a3847e58c55`, with both MIP gaps zero,
one thread and seed zero.

| Route | Selection from the original MPS | Overrides |
|---|---|---|
| Compact binary pump | At most 4,096 columns, binary or fixed binary domains, signed unit row coefficients | `root_binary_pump=true`, `heuristic_lp_calls=8`, `root_heuristic_pivot_limit=32000` |
| Mixed Feasibility Jump | Integral and continuous columns, unit domains, constant objective | `stage3_presolve="off"`, `feasibility_jump_steps=1000000` |

The frozen profile enables `stage6_primal_portfolio` on the MIPLIB 2017 and
unseen cases but not on the MIPLIB 3 hold-out.

A verified optimum requires `optimal` status, a point checked on the original
model, primal objective and dual bound within the frozen target tolerance,
and completion within 60 seconds. A repeat-stable result passes all three
trials. The capped shifted time is the geometric mean of `1 + seconds`, with
61 charged for a run without a verified optimum. Rust timing starts after the
MPS bytes are read and checked and includes model conversion; HiGHS timing
surrounds the CLI process, which reads the input and writes its solution
file. HiGHS returned `optimal` on `piperout-08` in 60.19 s in one trial, so
its repeat-stable count is 53. Its optima on `australia-abs-cta`,
`binkar10_1`, `mkc1`, `neos-3083819-nubu` and `neos-585192` missed the frozen
reference tolerance consistently; the returned points passed the original
check.

Sources: [MIPLIB 2017 Collection Set](https://miplib.zib.de/set_collection.html),
[MIPLIB 2017 Binary Set](https://miplib.zib.de/set_binary.html).
