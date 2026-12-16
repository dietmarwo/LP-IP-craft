# Conflict knapsack starts at ten seconds

Generated positive-profit, one-row instances use conflict probability 0.02 and capacity equal to 10% of total weight. Each size has three independent seeds. The kernel gets 9.8 s including setup. The combined arm gives HiGHS up to 3 s, retains a proven optimum, or passes a checked incumbent to the kernel for the remainder. Both arms use the same independent objective and conflict checks.

| Items | Kernel mean | Combined mean | Win / tie / loss | Mean gain | Proofs | Latest combined finish |
|---:|---:|---:|---:|---:|---:|---:|
| 50 | 341.3 | 341.3 | 0 / 3 / 0 | +0.000% | 3/3 | 0.106 s |
| 150 | 1021.0 | 1031.7 | 3 / 0 / 0 | +1.044% | 3/3 | 0.193 s |
| 300 | 1927.7 | 1991.7 | 3 / 0 / 0 | +3.326% | 3/3 | 0.440 s |
| 500 | 3119.7 | 3276.0 | 3 / 0 / 0 | +5.015% | 3/3 | 1.974 s |

Use the rule only for at most 500 items, the largest tested size. The study provides no evidence for an exact crossover beyond 500 or for other conflict densities. The 500-item arm has the largest mean gain in this sample. Keep the original checked solution if no better candidate is available.

Run `python benchmarks/frontieror_kernels/conflict_start.py` with lp-ip-craft 0.37.0 and highspy 1.15.1. One logical CPU was available to the run. The first arm alternates across seeds. See [raw runs](conflict_start.jsonl).
