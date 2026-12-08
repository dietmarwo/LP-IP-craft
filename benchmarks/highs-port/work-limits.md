# Serial native work limits

Build `lp-ip-craft-native` with the `work-budget` feature and call
`NativeSolver::solve_with_work_limits`. The method returns the usual
`SolveResult` and a separate `WorkReport`. Decision capture can be enabled
independently. The profile runs serial general search with decomposition
disabled. It rejects numeric threading, tree splitting, packing and weighted
stock search. The ordinary solver entry point retains its regular clocks.

The first operation that cannot fit its allowance stops search cooperatively
as an iteration limit. The report records that allowance and the consumed
units, including work from nested solves. Node and iteration controls that
the solver already used still apply and can stop search before a work allowance
is exhausted.

| Work allowance | Charged unit |
| --- | --- |
| Pivots | One completed dual simplex pivot, including phase I, root resolve, probe and heuristic pivots. |
| Propagation | One integer-bound rounding check, exact row queue visit or exact term examined. A root bound-inference or mixed propagation row scan charges one plus the row's stored entries. Mixed propagation also charges individual tightening tests. |
| Probes | One launched alternate root side, strong branch side or binary assumption in the propagation probe loop. |
| Cut scores | One certified-cut efficacy or cosine computation, including cut-pool reuse scores and adaptive scheduling scores. |
| Heuristic | Each entry charged by the existing feasibility-jump and local-search meter, plus one LP attempt in root diving, feasibility pump, or a serial sub-MIP neighborhood. The report also lists heuristic LP attempts and their pivots. |

The profile retains one absolute deadline from `time_limit_seconds`. It
substitutes the shared deadline and deterministic caps for root policy's
quarter-time LP budget, the reduced-cost and grouped neighborhood time
allowances, and the root local-search watchdog. Cancellation takes priority
at normal budget polls. Wall time is cooperative and a single numerical
operation, model conversion or final check can cross the deadline. This mode
does not alter the solver's wall-limited timing path.

These counters measure the listed operations, not CPU instructions.
Presolve scans, factorization, propagation queue maintenance and activity
updates, specialized implication/clique/route callbacks, other cut generators
and cut selection's sorting and deduplication retain their existing limits
and checks. The heuristic counter excludes unmetered candidate rounding and
independent original-coordinate checks.

From the checkout, run:

```sh
benchmarks/highs-port/check-work-limits.sh /tmp/lp-ip-work-limits
```

The fixture is a maximization model with offset and a checked start. The script
checks zero and partial allowances, the overall deadline, a rejected parallel route,
and capture-on/off equality at 30 pivots. The equivalence check compares the
status, counters, node and pivot counts, and candidate, bound and objective
bits. It requires both capture streams to contain records. A separate release
build runs the fixture three times with the ordinary wall limit and both
instrumentation features disabled.
