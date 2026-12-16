# Agent cards for FrontierOR

One card per LP-IP-craft entry point that a generated FrontierOR solver may
call: how to recognize the structure, a minimal call, what failure looks
like and which control to keep running beside it. The cards follow the
WP2/WP4/WP6 plan of 14 December 2026 and the
[task notes](../frontieror/wp2-wp4-task-notes.md).

| Card | Entry point | Status |
|---|---|---|
| [Selection](selection.md) | `solve_selection` | Provisional |
| [Assignment](assignment.md) | `solve_assignment` | Provisional |
| [Exact cover](partition.md) | `solve_partition` | Provisional for FrontierOR |
| [Decomposition](decomposition.md) | `LpSession`, `lp_ip_craft.decomposition` | Backend decided per workload (WP6D) |
| [Neighbourhood search](neighbourhood.md) | `lp_ip_craft.neighbourhood` | Opt-in |

The package must be installable in the sandbox: list `lp-ip-craft` with the
version that contains the entry point (0.37.0 for the kernels) among the
extra packages, and confirm the install in a practice upload first.

## Adoption rule

A card names LP-IP-craft as the first choice for a class only after the
evaluation protocol of the plan: on the development tasks of the class, at
10 s and 60 s, no lost feasibility against the best control **and** a mean
competition score at least 0.01 higher, or an equal score in at most half
the time; then confirmed on the holdout tasks. The controls are CP-SAT with
2 workers on a model the agent writes, highspy MIP or LP, and a generated
NumPy local search. Synthetic results never decide adoption.

That evaluation needs the frontieror-craft harness and the benchmark
instances, which stay on the competition server. It has not run yet, so the
kernel cards are provisional: run the kernel as a second arm next to the
control and keep the better checked answer.

For repeated LP solves (WP6D) the rule is a measured speed ratio: native
sessions are recommended where they are at least 1.3× faster than
persistent highspy at equal accuracy on both sizes.

## Synthetic comparison

10 s per run, two instances per class, each run in a fresh child process on
2 vCPUs with a 4 GB cap; every answer checked by the same independent
checker. Score: objective ÷ best (maximization) or best ÷ objective
(minimization), 0 without a valid answer; mean over the two instances.
Script: [compare.py](../../benchmarks/frontieror_kernels/compare.py);
raw results:
[kernels-10s-2026-12-14.jsonl.gz](../../benchmarks/frontieror_kernels/archive/kernels-10s-2026-12-14.jsonl.gz)
(LP-IP-craft 0.37.0 candidate, highspy 1.15.1, OR-Tools 9.15.6755).

| Class (size) | Kernel | CP-SAT | highspy MIP | Notes |
|---|---|---|---|---|
| Knapsack with conflicts (500 items) | 0.994 | 0.992 | **1.000** | HiGHS proves the optimum in about 1 s |
| Maximum clique (200 vertices, density 0.6) | **1.000** | **1.000** | 0.929 | Kernel proves ω = 14 in 0.1 s; the controls prove nothing in 10 s |
| Bin packing with conflicts (120 items) | **1.000** | 0.490 | 0.490 | Kernel proves both counts in 0.2 s; both controls miss one instance |
| p-median (200 points, p = 10) | **1.000** | 0.920 | **1.000** | HiGHS proves the optimum in under 2 s; the kernel finds it |
| Quadratic knapsack (200 items, 25% pairs) | **0.998** | 0.970 | 0.971 | Kernel best on one instance, 0.4% below HiGHS on the other |

The knapsack-with-conflicts row was measured after a fix found by this
comparison: before it, the selection search stalled 6% below the optimum.
