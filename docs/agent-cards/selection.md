# Agent card: selection kernel

**Status: provisional.** Not yet adopted for any FrontierOR class: adoption
needs the competition-scored evaluation of the
[WP2/4/6 plan](README.md#adoption-rule). Until then, use it as a second arm
next to the control below and keep the better checked answer.

## Recognize

- Binary decisions x_i, one per item, and a choice of a subset.
- Linear rows with finite coefficients (knapsack, cover, cardinality,
  multiple choice, linking), pairwise conflicts (x_i + x_j ≤ 1), optional
  pairwise profits q·x_i·x_j.
- Maximum (weight) clique or, through the complement graph, maximum
  independent set: use clique mode.
- Not this kernel: general integers, continuous variables, or rows over
  thousands of variables with tight equalities (use a MIP).

## Use

```python
# pip install "lp-ip-craft>=0.37"
import lp_ip_craft as lp

model = lp.SelectionModel(profit, sense="maximize",
                          rows=[lp.Row(range(n), weight, upper=capacity)],
                          conflicts=conflict_pairs, quadratic=pair_profits)
result = lp.solve_selection(model, seed=seed,
                            limits=lp.SelectionLimits(time_limit_seconds=budget - margin))
if result.status == "feasible":
    chosen = result.selected_ids           # checked; objective is recomputed
```

Clique: `lp.SelectionModel(weights, sense="maximize", clique_edges=edges)`;
`result.stop_reason == "proved"` means `result.objective` is the exact
clique number (graphs up to 16,384 vertices).

## Failure semantics

- `status == "no_incumbent"`: no feasible selection found; nothing to write.
- A feasible `start` is never lost; pass the control's answer as `start` to
  let the kernel improve it.
- The time limit is cooperative (checked every 16 work ticks); leave a
  margin for writing the output.

## Control and when it wins

- **highspy MIP** for knapsack-type rows with conflicts. On the synthetic
  knapsack with conflicts (500 items, 2% conflict density) HiGHS proved the
  optimum in about 1 s and the kernel stayed 0.5–0.6% below after 10 s:
  prefer the MIP first and run the kernel only if the MIP has no incumbent.
- **The kernel** for clique (proved in 0.1 s; CP-SAT found the same size
  without a proof in 10 s, HiGHS one less) and quadratic knapsacks (best on
  one of two instances, 0.4% below HiGHS on the other). See the
  [synthetic comparison](README.md#synthetic-comparison).
