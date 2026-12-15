# Agent card: assignment kernel

**Status: provisional.** Not yet adopted for any FrontierOR class: adoption
needs the competition-scored evaluation of the
[WP2/4/6 plan](README.md#adoption-rule). Until then, run it next to the
control below and keep the better checked answer.

## Recognize

- Every item goes to one bin (or, if optional, to none).
- Any of: capacities in up to 8 dimensions, minimum loads, eligibility with
  per-pair costs, conflicts (items not sharing a bin), opening costs and a
  bounded number of open bins, class limits per bin, pair weights for items
  sharing a bin, a product objective (Σ A)(Σ B).
- Typical classes: bin packing with conflicts, graph colouring, p-median,
  facility location, multiple knapsack, grouping with size limits,
  permutation problems with unit capacities.

## Use

```python
# pip install "lp-ip-craft>=0.37"
import lp_ip_craft as lp

model = lp.AssignmentModel(n_items, n_bins, weights=[[w] for w in size],
                           capacities=[[cap]] * n_bins, open_costs=[1] * n_bins,
                           conflicts=pairs)
result = lp.solve_assignment(model, seed=seed,
                             limits=lp.AssignmentLimits(time_limit_seconds=budget - margin))
if result.status == "feasible":
    bins = result.bins()                   # {bin_id: [item, ...]}, checked
```

p-median: `lp.AssignmentModel(n, n, costs=distance, open_bins=(p, p))`.

## Failure semantics

- `status == "no_incumbent"`: nothing feasible found (for example capacities
  too small); write nothing.
- `diagnostics["mode"]` says which search ran (`open_set`, `bin_count`,
  `general`); `diagnostics["lower_bound"]` is a valid lower bound in
  `bin_count` mode, and `stop_reason == "proved"` means the bin count reached
  it.
- A feasible `start` is never lost.

## Control and when it wins

- **CP-SAT with 2 workers** or **highspy MIP** on a model the agent writes.
  On the synthetic bin packing with conflicts the kernel proved its bin
  count in 0.2 s on both instances, while CP-SAT and HiGHS used one bin more
  on one instance and found no packing on the other within 10 s. On
  p-median (200 points, p = 10) the kernel matched the optimum that HiGHS
  proved in under 2 s; CP-SAT was 8% worse. See the
  [synthetic comparison](README.md#synthetic-comparison) and confirm on the
  benchmark tasks before relying on it.
