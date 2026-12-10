# LP-IP-craft numerical reoptimization across siblings

10 December 2026

The median warm-node LP time was **1.76× native** across six models.
The frozen previous port measured **2.75× native** in the same
panel. The median paired reduction in port time was **28%**.
Performance parity remains open.

## Live warm-node panel

Five serial repeats per model use one pinned CPU, a 12-second limit,
a 24,000-pivot limit and a 70-node cap. Each row reports median warm LP
microseconds per solve and the median paired ratio. The comparison uses
LP-IP-craft’s native Rust LP solver and the same branch-and-bound driver
for both HiGHS Rust builds.

| Model | Native µs | Prior port µs | Updated port µs | Updated vs native | Warm pivots native / prior / updated |
| --- | ---: | ---: | ---: | ---: | ---: |
| `egout` | 20.0 | 85.5 | 60.8 | 3.03× | 19/26/26 |
| `flugpl` | 10.3 | 54.4 | 36.4 | 3.50× | 12/12/12 |
| `lseu` | 39.1 | 101.8 | 78.4 | 2.02× | 22/19/18 |
| `neos18` | 7168.5 | 19144.5 | 4320.3 | 0.61× | 673/1632/355 |
| `p0548` | 214.2 | 609.5 | 319.8 | 1.49× | 123/88/102 |
| `supportcase4` | 4441.6 | 4070.3 | 3533.2 | 0.79× | 631/460/409 |

## Fixed node replay

The engines agreed on **830 of 830** statuses over 166 distinct
requests. Both returned an independently checked dual bound or Farkas margin
on **820** pairs. The largest primal residual was **1.2e-09**
and the largest paired objective difference was **7.1e-08**.
Two distinct native `egout` requests lacked a verified Farkas margin.
Timings below include basis and bound preparation and the LP call for
matched statuses and pivot counts. The native arm imports its saved
pricing weights. The Rust port keeps or reconstructs its own weights.

| Model | Equal-work pairs | Native median µs | Port median µs | Port vs native |
| --- | ---: | ---: | ---: | ---: |
| `egout` | 75 | 7.64 | 39.17 | 5.13× |
| `flugpl` | 25 | 8.42 | 25.37 | 3.01× |
| `lseu` | 25 | 31.06 | 63.11 | 2.03× |
| `neos18` | 90 | 1521.52 | 3514.62 | 2.31× |
| `p0548` | 120 | 99.65 | 226.59 | 2.27× |
| `supportcase4` | 115 | 995.97 | 2706.30 | 2.72× |

## Implementation

- A saved node basis carries the numerical factor, scaled primal values,
  reduced costs, and compatible steepest-edge weights. A queued sibling can
  ask the solver to preserve the incoming factor before the first child
  pivots. A coefficient or scaling change invalidates the corresponding state.
- If a bound change moves no nonbasic value, the solver refreshes the basic
  bounds and keeps the existing basic values. Small moves in active nonbasic
  values use one FTRAN of the combined right-hand-side change. Large batches,
  excessive roundoff estimates, and accumulated updates use the standard
  reconstruction. Unchanged costs preserve prices. A cost edit rebuilds
  prices on the retained factor.
- Dual simplex starts from the checked numerical state when phase 2 can use
  it. After a successful clean rebuild it can keep the prices for the final
  feasibility check. A factor check with ample numerical margin is reusable
  until the factor changes. The solver retains its iteration limits,
  cancellation checks, feasibility tests, and certificate extraction.
- Complete basis requests now reach the cache in `set_basis`. The adapter
  previously inherited `HighsBasis::default().alien = true`, which reconstructed
  every supplied basis before consulting the cache. Incomplete requests still
  use basis repair. Nearby checkpoints use a small number of checked
  Forrest–Tomlin exchanges. The adapter verifies actual original-coordinate
  row and variable bounds on the unscaled node LP before returning an optimum. It rebuilds and
  retries once within the remaining time and pivot budget if that check fails.
  Exact pricing uses batched transpose solves on eligible small factors and
  a direct norm for independent rows. The final candidate also reuses solver
  work arrays and solution buffers.

## Experiment log

| Iteration | Change | Observation |
| --- | --- | --- |
| 1 | Carry primal values and prices and apply a combined bound delta | Unit checks passed. The first dual rebuild still reconstructed both vectors. |
| 2 | Reuse the checked values when entering phase 2 | `neos18` fell from 1,632 to 433 warm pivots in the early live panel. Four models still had visible overhead. |
| 3 | Use the same entry for every dual-feasible starting basis | Some cases improved. `supportcase4` rose to 3,463 warm pivots. |
| 4 | Start with Devex when exact weights would need a rebuild | Eliminated full pricing solves in that experiment but increased `neos18` to 3,314 warm pivots and produced no comparable warm sample for `supportcase4`. |
| 5 | Copy small prepared factors before eligible pivots | The live panel used none of the added checkpoints. |
| 6 | Evaluate independent inverse rows directly and reuse clean final prices | Removed exact weight solves without changing the live pivot counts in the measured panel. |
| 7 | Recycle factor allocation and avoid sorting already ordered bound sets | Fixed replay kept the same statuses. Timing gains varied by model. |
| 8 | Request a checkpoint only when the tree saves a queued sibling | Kept the copy bounded and established an explicit parent lifetime. At this point the live adapter still bypassed the cache on imported bases. |
| 9 | Avoid constructing development profiling records in quiet solves | Preserved the solve and time-limit clocks. Timing differences were small. |
| 10 | Reuse a well-separated numerical factor check while the factor stays valid | Fixed replays skipped repeated check solves and retained their statuses. |
| 11 | Compute exact small-factor weights in groups of eight | Preserved benchmark statuses and pivot counts in the measured live panel. |
| 12 | Try two Devex pivots before computing exact weights | `neos18` rose to 1,718 warm pivots and `lseu` to 48. The candidate kept exact pricing. |
| 13 | Save expensive pricing work for a nearby basis | No exchanges were observed. Tracing showed `set_node_basis` was never called for the captured `neos18` replay. |
| 14 | Admit complete bases through the cache-aware path | The six-model ratio fell to 1.49× in this repeat set. The first and third native `flugpl` measurements were unusually slow. `p0548` took more than the 70-node cap to prove. |
| 15 | Admit complete bases without the expanded nearby checkpoint search | The `p0548` outcome persisted, so the expanded search alone did not cause it. |
| 16 | Allow only exact cache matches and preserve the original import on a miss | The 70-node `p0548` outcome persisted. Fixed `neos18` regained much of its pricing cost. |
| 17 | Keep the prior perturbation rule after complete basis admission | `p0548` still missed the cap. `neos18` rose to about 1,790 warm pivots in the sampled trials. |
| 18 | Reuse pricing and infeasibility work arrays | A new full panel reproduced the two faster large-model warm paths and put the panel at 1.81×. |
| 19 | Skip formatting for disabled logging and preserve partial-basis repair | Checked the three smaller live models and their fixed replay requests. |
| 20 | Reuse factor-check and materialized solution buffers | The broader exchange variant reached 1.78× in the live panel. One fixed `supportcase4` request returned an original-row violation of 0.001384. |
| 21 | Restore the narrower exchange rule and check the returned point on the original LP | Replayed the offending request and the surrounding `supportcase4` sequence. The largest port primal residual in that sequence was 3.2e-12. |
| 22 | Exercise the feasibility retry on the rejected wider exchange rule | The check triggered on all five repeats of the failing request. Refactoring returned an optimal point with a residual below 2.5e-13 in every repeat. The final patch uses the narrower exchange rule. |

## What still costs time

The adapter bug was the major avoidable cost. With cache admission working,
`neos18` and `supportcase4` can spend less time per live node than LP-IP-craft's
native backend. Fixed requests still expose cold pricing and factor work when
the captured incoming basis differs from the port's current one. On smaller
LPs, per-call and pivot costs remain material even with matching pivot counts.
For example, after cache admission, the last fixed `flugpl` request used one
pivot in both arms. Median LP time was 20.25 µs in the port and 5.24 µs in native
before the last workspace refinements. Preparation took about 1 µs in each arm.
In the mixed-engine fixed replay profile for `neos18` after cache admission,
27.3% of
3,473 executable CPU samples landed in the port's hypersparse factor solve.
For `egout`, samples were spread across solves, KKT checks, objective
calculation, and simplex setup.

The faster basis path also changes the MIP search trajectory. At 70 nodes,
`p0548` retained a checked bound of 8691 and had a feasible incumbent above it.
With the same 280-node cap and the same 12-second and 24,000-pivot limits in all
arms, the previous port proved objective 8691 in 69 nodes, the final patch
in 84, and native in 157. The candidate's 70-node miss remains a regression
against the previous port's search path.

## Verification

- Both Git patches passed `git apply --check` against the current GitHub main commits for their repositories.
- HiGHS Rust unit tests passed with 32-bit and 64-bit indices. The scaled sibling tests cover zero setup solves for bound edits with unchanged nonbasic values, a single FTRAN for active nonbasic movement, factor reuse after an objective change, and invalidation on a coefficient edit.
- The pinned C++ oracle passed the Phase 6, 8 and 9a suites in both index widths. One optional corpus audit was ignored in each width.
- LP-IP-craft’s adapter tests passed with the published dependency pin and with the local patched HiGHS Rust source. The local adapter passed Clippy with warnings denied.
- The archive includes input hashes, run records, the fixed request captures, verification logs and the two cumulative patches.
