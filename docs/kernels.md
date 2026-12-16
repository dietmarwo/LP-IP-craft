# Structured binary kernels and decomposition helpers

Since 0.37.0 the Python package and the native crate contain two local-search
kernels for structured binary problems, a structure report for binary
models, row edits and checked rays in LP sessions, and a module of
decomposition helpers. All are opt-in. `solve`, `solve_batch`, the native LP
and MIP defaults and the job worker are unchanged.

| Workload | Entry point | Returns |
|---|---|---|
| Pick a subset: knapsack, cover, cardinality and linking rows, conflicts, quadratic profits | `SelectionModel`, `solve_selection` | Checked selection, trace, stop reason |
| Maximum (weight) clique | `SelectionModel(..., clique_edges=...)` | Checked clique; `stop_reason="proved"` with an exact bound |
| Put items into bins: capacities, conflicts, opening costs, p-median, colouring, groups, pair and product objectives | `AssignmentModel`, `solve_assignment` | Checked assignment, mode, lower bound where known |
| Decide which entry point fits a binary `Model` | `analyze_binary` | `StructureReport` with row kinds and verdicts |
| Add cuts to a retained LP | `AppendRows`, `DisableRow` in `LpSession` | Basis carried over; `dual_ray`, `primal_ray` |
| Two-stage LPs, robust rows, bilevel followers | `lp_ip_craft.decomposition` | Values checked by cold re-solves |

The [task notes](frontieror/wp2-wp4-task-notes.md) map FrontierOR tasks to
these entry points.

## Rules shared by both kernels

- **Every returned point is checked.** A candidate becomes the incumbent only
  after an independent check of the original data: rows in exact 128-bit
  integer arithmetic when all data are integers up to 2^53, Neumaier-summed
  floating point otherwise. `objective` is the checked value.
- **A feasible start is never lost.** A feasible `start` is the first
  incumbent, even with zero work. An infeasible start seeds the search and is
  reported in `diagnostics["start_violation"]`.
- **Limits are cooperative.** `time_limit_seconds` (default 1 s), `max_work`
  and a `Cancellation` stop the search between moves; time is polled every
  16 work ticks. Under a work limit and a fixed seed the run is deterministic.
- **Status.** `status` is `"feasible"` or `"no_incumbent"`. `stop_reason` is
  `"proved"`, `"completed"`, `"time_limit"`, `"work_limit"` or `"cancelled"`.
  A finite search that ends before exhausting its budget can return
  `"completed"`. Only `"proved"` claims optimality. A checked colouring that
  meets a certified lower bound retains its proof if the next step hits a
  work or time limit.

## Selection kernel

```python
import lp_ip_craft as lp

model = lp.SelectionModel(
    profits, sense="maximize",
    rows=[lp.Row(range(n), weights, upper=capacity)],   # any finite coefficients
    conflicts=[(0, 7), (3, 9)],                         # not both selected
    quadratic=[(0, 3, 12.0)],                           # adds 12 * x0 * x3
)
result = lp.solve_selection(model, seed=1, limits=lp.SelectionLimits(time_limit_seconds=5))
print(result.status, result.objective, result.selected_ids)
```

The search keeps row activities, conflict counts and the gain of every
variable (cost plus quadratic terms with the current selection) up to date,
so a flip or swap is evaluated in time proportional to its column. It starts
from the better of two greedy constructions (profit order and profit per
unit of normalized row use), repairs infeasibility with a weighted-violation
walk, then runs a tabu walk with flips, swaps against blocking variables,
conflict ejections, exact enumeration of up to 14 free variables around a
pivot (`exact_repair_size`, at most 20), and restarts from the best
selection with kicks that grow and then cycle back. Every 4,096 moves the
state is recomputed from scratch.

`SelectionModel.from_model(model)` converts a binary `Model`; rows of the
form x_i + x_j ≤ 1 become conflicts.

**Clique mode.** Pass `clique_edges` and `sense="maximize"` with
nonnegative vertex costs and no rows. The default `clique_mode="bitset"`
accepts up to 32,768 vertices. It runs tabu search with add, swap and drop
moves. With `clique_exact=True` and at most 16,384 vertices, it follows with
branch and bound using weighted colouring bounds. A proved result has
`bound == objective`.

Pass `clique_mode="sparse"` to store adjacency lists for graphs up to two
million vertices, subject to the selection model's entry limit. The sparse
search orders vertices by degeneracy, uses a greedy clique and local
improvement for the incumbent, and prunes neighbourhoods with core numbers
or sums of vertex weights. If `clique_exact=True`, each remaining
neighbourhood is searched using bitset branch and bound. Small degeneracy
keeps those local bitsets small. Both exact paths use an explicit search stack.
Deep paths retain the candidate bitsets and reconstruct the colouring when
a surviving branch needs it.

```python
model = lp.SelectionModel(
    vertex_weights, sense="maximize", clique_edges=edges, clique_mode="sparse",
)
result = lp.solve_selection(model, limits=lp.SelectionLimits(time_limit_seconds=10))
```

In sparse mode, optional `quadratic=[(i, j, weight), ...]` terms add signed
edge weights to the vertex objective. Only adjacent vertices can both be
selected. The feasible tabu search restarts after 64 rounds without a
checked improvement. Each restart retains forced vertices, clears tabu
tenures and seeds the clique with a compatible active vertex. The result has
`bound=None` and no optimality claim. For relaxed cliques, use a checked
clique as a starting point for model-specific repair.

## Assignment kernel

```python
# Bin packing with conflicts: bins cost 1 each when used.
model = lp.AssignmentModel(
    n, n, weights=[[w] for w in sizes], capacities=[[150]] * n,
    open_costs=[1] * n, conflicts=conflicting_pairs,
)
result = lp.solve_assignment(model, limits=lp.AssignmentLimits(time_limit_seconds=10))
print(result.objective, result.stop_reason, result.diagnostics["lower_bound"], result.bins())

# p-median: exactly p bins (facilities) open, every item at its cheapest open bin.
pmed = lp.AssignmentModel(n, n, costs=distance, open_bins=(p, p))
```

`assignment[i]` is the bin ID of item `i`, or `None` for an unassigned
optional item. With `mode="auto"`, the kernel picks a search and reports it in
`diagnostics["mode"]`:

| Mode | Used when | Search |
|---|---|---|
| `open_set` | Only costs and an open-bin count or opening costs: no capacities, conflicts, classes, pair or product terms, no optional items | Greedy opening, then Whitaker's fast interchange on nearest and second-nearest open bins, with drop moves and random swap kicks |
| `bin_count` | Unit opening costs and nothing else in the objective (bin packing, colouring) | First-fit start; after each feasible state the emptiest bin is closed and its items repaired; stops as proved at the lower bound (capacity sum and a greedy clique of conflicts) |
| `general` | Everything else | Relocate and swap moves with analytic deltas for pair and product terms, close-bin moves, a weighted-violation repair and kicks from the best assignment |

### Graph colouring

For a pure conflict graph, give every vertex access to every colour,
require every vertex to take a colour, and use unit opening costs.
Pass `mode="colouring"` to run DSATUR and TabuCol with two-parent partition
crossover, or `mode="colouring_tabu"` to run the same search without
crossover. Up to 20 vertices, the mode can prove the chromatic number by
enumerating colourings. Above 8,192 vertices, a sparse greedy pass peels
vertices that can be coloured after the remaining core. Up to 32 vertices
that introduced new colours seed another search for a larger clique.
Only verified clique sizes raise the bound. When a search
finds a colouring with fewer colours, it tries the next smaller palette.
The search returns its best checked colouring if the next tabu pass would
need more than 16 million vertex-colour entries.

```python
model = lp.AssignmentModel(
    n, n, open_costs=[1] * n, conflicts=conflict_edges,
)
result = lp.solve_assignment(
    model, mode="colouring", limits=lp.AssignmentLimits(time_limit_seconds=10),
)
```

The lower bound is in `diagnostics["lower_bound"]`. If the feasible colour
count equals the bound, the stop reason is `"proved"`. Above the assignment
kernel's all-eligible table limit, a pure conflict graph uses implicit
eligibility and `mode="auto"` selects the sparse-capable colouring search.
Selective colouring, where each cluster contributes one chosen vertex,
is outside the graph colouring mode.

## Structure report

`analyze_binary(model)` classifies every row of a binary `Model` (conflict,
set partitioning, set packing, set cover, cardinality, knapsack, general),
says whether `solve_partition` and `SelectionModel.from_model` accept the
model, counts disjoint exactly-one groups that look like assignments, and
adds notes. It does not convert assignments automatically: pass items, bins,
capacities and conflicts to `AssignmentModel` yourself.

## Row edits and rays in LP sessions

```python
with lp.LpSession(model) as session:
    first = session.solve()
    cut = lp.SessionRow(id=100, columns=[0, 2], values=[1.0, 1.0], lower=-math.inf, upper=3.0)
    session.apply([lp.AppendRows([cut])], first.revision)
    second = session.solve()            # second.reuse == "basis"
    session.apply([lp.DisableRow(100)], second.revision)
    session.compact(session.revision)   # Compaction.row_old_to_new maps the rows
```

Appended rows get stable IDs; their columns are stable column IDs. The
retained basis is extended with the new rows' slacks, so the next solve
starts warm (`reuse == "basis"`) unless columns were appended in the same
batch. `DisableRow` retires a row (its bounds become free) and `compact`
removes retired rows and columns.

An infeasible session result carries `dual_ray` and `farkas_margin`: prices
y with min over the variable bounds and row bounds of yᵀ(s − Ax) equal to
`farkas_margin` > 0, verified independently before they are returned. An
unbounded result carries `primal_ray`, a recession direction of the feasible
set along which the objective improves.

## Decomposition helpers

`lp_ip_craft.decomposition` publishes only values that an independent
re-solve confirmed.

| Helper | Does | Check |
|---|---|---|
| `ScenarioRecourse(recourse, scenarios, n1, backend=...)` | One retained recourse LP per scenario; `evaluate(x)` returns values, subgradients and Farkas feasibility cuts | `evaluate_cold(x)` re-solves every scenario from scratch |
| `extensive_form(first_stage, recourse)` | The deterministic equivalent as one `Model` | — |
| `benders(first_stage, recourse, theta_lower=...)` | L-shaped method, single- or multi-cut, LP master on a session or a caller's `master_solver` for integer first stages | Every new incumbent is cold-evaluated; the lower bound counts only for proved master solves |
| `adversarial_loop(master, worst_case)` | Robust cutting planes around the caller's master and worst-case oracle | Returns `"robust"` only when the oracle confirms |
| `budget_counterpart(model, {row: (deviations, gamma)})` | Bertsimas–Sim counterpart of ≤ rows with integer budgets | `worst_case_activity` recomputes the worst case |
| `follower_check(follower, response)` | Compares a bilevel follower's response with the follower's optimum | Reports the gap; feasibility alone is not enough |

`backend` is `"native"` (an `LpSession`), `"highspy"` (a persistent
`highspy.Highs` with presolve off) or a callable that returns an object with
`set_row_bounds`, `add_rows`, `solve` and `close`. Farkas prices from either
backend are tried with both signs and used only if the resulting cut
provably separates the current point, so the backends' sign conventions do
not matter.

## Measured results

All measurements ran on the 2-vCPU development machine on 14 December 2026
with the 0.37.0 candidate. They are synthetic. Adoption into FrontierOR agent
cards is decided on benchmark tasks with competition scoring
([agent cards](agent-cards/README.md)).

**Kernels against CP-SAT and highspy** at 10 s per run
([script](../benchmarks/frontieror_kernels/compare.py),
[raw results](../benchmarks/frontieror_kernels/archive/kernels-10s-2026-12-14.jsonl.gz)):
the kernels proved maximum clique and bin packing with conflicts within
0.2 s, matched HiGHS's proved p-median optimum and led on the quadratic
knapsack; HiGHS proved knapsack with conflicts in about 1 s, 0.6% above the
kernel. The table is in the [agent cards](agent-cards/README.md#synthetic-comparison).

**Row-edit sessions against persistent highspy 1.15.1**
([script](../benchmarks/decomposition/bench.py),
[raw results](../benchmarks/decomposition/archive/decomposition-2026-12-14.jsonl.gz)),
median of 3 child processes including interpreter start; all per-solve
objectives agree to 1e-6:

| Workload | Small: native / highspy | Large: native / highspy | Faster backend |
|---|---|---|---|
| Scenario sweep: 5 first-stage points | 50 × 100 rows: 0.17 s / 0.24 s (1.46×) | 300 × 1,000 rows: 8.9 s / 6.0 s (0.67×) | highspy at scale |
| Benders, multi-cut, same iterations | 20 × 40 rows: 0.14 s / 0.19 s (1.38×) | 100 × 200 rows: 3.5 s / 2.7 s (0.78×) | highspy at scale |
| Follower: 1,000 bound moves and re-solves | 100 × 200: 0.25 s / 0.40 s (1.61×) | 500 × 1,000: 0.72 s / 1.12 s (1.56×) | native |

**Residual repair fallback** for exact covers
([script](../benchmarks/partition_program/fallback.py)):
`PartitionLimits(residual_fallback=True)` runs the native residual MIP when
the exact residual enumeration is truncated and keeps the cheaper repair.
With 20-column destroy neighbourhoods it lowered the cover cost by 0.87% at
25 ms and 1.77% at 100 ms against today's 6-column control, on 30 holdout
fixtures and 90 fresh matrices; with 6-column neighbourhoods it changes
nothing measurable, so the default stays off.
