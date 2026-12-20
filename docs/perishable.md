# Perishable inventory on a scenario tree

The opt-in Python module `lp_ip_craft.perishable`, new in 0.41.0, builds
contingent regular and express replenishment orders for perishable items. It uses integer simulation
and search. The optional batch evaluator uses the native Rust extension.

```python
from lp_ip_craft import perishable

instance = {
    "days": 1,
    "cold_capacity": 3,
    "regular_capacity": [2],
    "express_capacity": [1],
    "express_days": 1,
    "express_fee": 2,
    "suppliers": [{"fee": 1, "threshold": 2, "rebate": 1}],
    "items": [{
        "initial": [0, 0], "pack": 1, "volume": 1, "supplier": 0,
        "lead": 0, "minimum": 1, "regular": 3, "express": 5,
        "hold": 1, "expire": 2, "lost": 10,
    }],
    "demand": [[1], [2]],
}
plan = perishable.solve(instance, time_limit=1.0, seed=0)
assert perishable.evaluate(instance, plan) == plan["objective_value"]
```

## Input and output

A complete binary scenario tree of depth `days` has `(1 << days) - 1` decision
nodes. Number them breadth-first from zero. Demand rows `2*b` and `2*b+1` are
the two outcomes after placing orders at node `b`. If another day remains,
their decision nodes are `2*b+1` and `2*b+2`. Each complete path has equal
weight.

| Field | Meaning |
|---|---|
| `regular_capacity`, `express_capacity` | Volume limit by day for newly placed orders of each kind. |
| `cold_capacity` | Volume limit on morning inventory at each node, including arrivals. |
| `express_days`, `express_fee` | Maximum number of express ordering days per path, and fee for each node with an express order. |
| `suppliers` | Each entry defines an activation `fee` for a positive regular order and a per-pack `rebate` on all regular packs once their total reaches `threshold`. |
| `items[].initial` | On-hand units by remaining shelf life, from earliest to latest expiry: `initial[k]` can be sold on days `0..k` and expires after the sales of day `k`. The length `L` is the shelf life: units received on day `d` can be sold on days `d..d+L-1`. |
| `items[].pack`, `items[].volume` | Units per pack and volume per unit. |
| `items[].supplier`, `items[].lead`, `items[].minimum` | Zero-based supplier index, regular delivery delay in days, and minimum nonzero regular order in packs. A regular order must arrive within the horizon. A delay of zero means same-day delivery. |
| `items[].regular`, `items[].express` | Purchase costs per pack. Express deliveries arrive the same day. |
| `items[].hold`, `items[].expire`, `items[].lost` | Per-unit costs for carryable stock remaining after demand, units expiring, and unmet demand. On the terminal day the remaining stock pays the holding cost and then also expires. |

Use nonnegative Python integers for quantities, capacities and costs (not
`bool`, floats or NumPy scalars), and a positive pack size. Malformed input
raises `ValueError` naming the field. Zero-volume items are supported by
`solve` only when the regular price covers any per-pack rebate; `evaluate`
accepts them either way.

The result is a dictionary containing `regular`, `express`, and
`objective_value`. Both order matrices have one row per decision node and
one column per item, with quantities in whole packs. Orders at a node are
shared across its outcomes. The supplied lots are consumed in earliest-expiry
order after arrivals, and each outcome carries its resulting inventory to
its own child. The objective adds costs across all complete paths. Divide by
`1 << days` for the expected cost.

`evaluate(instance, plan)` simulates the policy and returns the integer
objective. It checks pack counts, shipment and cold capacities, regular lead
times and minimums, the pathwise express quota, and the reported objective
if supplied. It raises `ValueError` for infeasible plans and objective
mismatches. Extra keys in the policy mapping are allowed.

## Single-item dynamic programming (since 0.44.0)

Use `perishable_dp.improve` to revise a feasible starting policy. This
example has two days and four paths. All demand is on day two. A single
advance purchase replaces four paths of unmet demand.

```python
from lp_ip_craft import perishable, perishable_dp

data = {
    "days": 2, "cold_capacity": 3, "regular_capacity": [1, 0],
    "express_capacity": [0, 0], "express_days": 1, "express_fee": 2,
    "suppliers": [{"fee": 1, "threshold": 2, "rebate": 1}],
    "items": [{"initial": [0, 0], "pack": 1, "volume": 1, "supplier": 0,
               "lead": 1, "minimum": 1, "regular": 3, "express": 5,
               "hold": 1, "expire": 2, "lost": 10}],
    "demand": [[0], [0], [1], [1], [1], [1]],
}
empty = {"regular": [[0], [0], [0]], "express": [[0], [0], [0]]}
plan, stats = perishable_dp.improve(data, empty, time_limit=2.0)
assert perishable.evaluate(data, empty) == 40
assert perishable.evaluate(data, plan) == 16
print(stats["status"], stats["accepted"])
```

The dynamic program chooses orders for one item before demand branches.
The state carries stock by remaining life, delayed arrivals and the express
days used along the path. Other items consume capacity and affect supplier
charges, rebates and express activation. An accepted change updates the
policy used by the next item. The wrapper independently replays proposed
improvements. Use a validated starting policy and keep an outer deadline
for applications with hard limits, since setup, callbacks and replay take
time. The time limit is cooperative.

The packed native state supports positive regular leads and shelf lives
of 1 to 8 days. Zero lead, oversized quantities or unsupported dimensions
can skip a coordinate. Quantities in the state are limited to 255 units,
including the cold space left to the item by the other items. Trees with
more than 18,000 node-item pairs (for example ten days with 18 items) or
more than 120,000 pairs of a node and an item age bucket return the
checked start with status `unsupported` and no search. The keywords
`max_states` (default and maximum 850,000) and `item_seconds` (default and
maximum 2.75) cap each native search. Inspect `stats["rounds"]` for individual outcomes: `complete`,
`state_limit`, `item_wall_limit`, `unsupported`, `verification_failed`,
`baseline_mismatch` or `case_wall_limit`. `stats["status"]` is
`coordinate_optimum`, `no_gain_with_limits`, `sweep_limit` (eight sweeps),
`case_wall_limit`, `unsupported` or `native_unavailable`. An exception
raised by `on_incumbent` propagates to the caller.
A completed sweep with no improvement only establishes local stability
under the supported individual item moves. Limited sweeps give no such
guarantee. Several items changing jointly may still reduce cost.
If the native operation is unavailable the wrapper retains the checked
policy. This operation is separate from `perishable.solve`.

## Batch evaluation and joint quantities (since 0.43.0)

Use `evaluate_batch` to evaluate many policies on the same tree. It returns
integer costs in input order. Malformed or infeasible policies raise the
same error as scalar replay. A supplied objective must match. Input and
objective values beyond the native integer range use Python integer replay.

```python
from lp_ip_craft import perishable, perishable_quantity

costs = perishable.evaluate_batch(instance, [plan, plan], workers=2)
assert costs == [plan["objective_value"]] * 2
candidate = perishable_quantity.improve(
    instance, plan, time_limit=None, max_iterations=8, window_days=2,
    batch_size=24, workers=1, preserve_activations=True,
)
assert perishable.evaluate(instance, candidate) <= costs[0]
```

The Rust API lives in `lp_ip_craft_native::perishable`. Prepare an
`Instance` from `InstanceData` once. Each `Orders` contains two flat,
row-major slices of unsigned pack quantities. `evaluate_batch` returns
an ordered result per policy and reports worker setup failures separately.
The native objective uses checked signed 128-bit arithmetic. Rust callers
must handle overflow explicitly.

Python validates and packs data before releasing the interpreter for
native evaluation. The default is one worker, and `workers` is an upper
bound: a call starts at most one thread per policy and per CPU available
to the process. Use two only within an
available two-CPU allocation. If running two separate search processes
on that allocation, leave each at one worker. Limit the number of dense
policies passed to one call to control memory. Compare total call time
including conversion. Small batches can be faster with one worker.
Run `python scripts/perishable_batches.py` from the repository with
version 0.43.0 or later installed for a reproducible generated comparison.

The optional, experimental quantity search proposes coordinated changes
across items and order modes in small subtrees. It can move packs under
a shared capacity or across a supplier's rebate threshold. By default,
each node retains its original set of active regular suppliers and
whether it uses express service. Set `preserve_activations=False` to
explore a wider neighborhood. Every accepted change strictly lowers the full replay
cost. The input policy is never edited.

Use `time_limit=None` for a fixed iteration budget or a nonnegative
number of seconds for a cooperative search limit. Initial checks and an
in-flight batch can overrun that limit. Keep an outer deadline and save
the checked incumbent via `on_incumbent` for time-sensitive applications.
`max_batch_bytes` estimates candidate buffers, excluding the base plan,
instance and evaluator. `window_days` accepts 1 through 4. This is a
heuristic and produces no bound. Existing `solve` calls do not invoke it.

## Search limits

The solver first checks the zero-order policy or the policy passed via the
keyword-only `starting_plan` (since 0.42.0; 0.41.0 raises `TypeError` for
it). The start uses the same format as `evaluate`.
Include both order matrices, and optionally include their `objective_value`.
The solver raises `ValueError` for an invalid start even when `time_limit=0`,
and it never mutates the caller's plan. An instance with initial stock above
cold capacity has no feasible policy and also raises `ValueError`.

```python
improved = perishable.solve(instance, time_limit=1.0, seed=1, starting_plan=plan)
assert improved["objective_value"] <= plan["objective_value"]
```

The optional `on_incumbent(plan)` callback (since 0.42.0) receives the initial checked plan
and each strictly better plan as soon as it passes replay. The callback gets
its own copy of the plan. Use an outer clock to record first-answer and
last-improvement times.

For trees with at most 15 decision nodes and five items, the solver attempts
exact enumeration with memoized conditional states and a capped portion of
the search time. Larger or interrupted searches use coordinate moves and
joint changes to a supplier's regular order, which can cross fee and rebate
thresholds. With time remaining, the search explores different visiting
orders and rebuilds selected orders, including express decisions and supplier
bundles. The solver retains the best checked policy if the time expires
or an optional improvement step fails. At `time_limit=0` it returns the
checked initial policy. It provides no bound or optimality status.

The time limit is in seconds and cooperative. Input preparation and full
policy checks cannot be interrupted. Their cost grows with `2**days` times the
number of items (about 0.1 s at 12 days and 1.5 s at 16 days with ten items in
CPython), so use an outer supervisor for a hard deadline. The solver keeps 1.2
times its first check as a reserve for the final check of an improved policy,
but that check can take longer, and a call with a limit shorter than
preparation plus the first check ends only after both. Expect overruns of up
to about one `evaluate` call on the instance, more on a loaded machine, and
reserve that much outer time (in one review run on a shared two-core machine,
11 days and ten items: about 50 ms per check, worst overrun 52 ms at
`time_limit=0.2` and 81 ms at `time_limit=0.05`). Searches can return early.
The result does not report a stop reason.

## LP-guided starting plan

Since 0.42.0, `perishable.lp_start` uses the optional `highspy` backend when a model and
solve budget are available. It first thresholds the fractional supplier and
express activations. Cost-guided rounding tries integer order bundles and
can reopen below-threshold activations when they are profitable in replay.
A second LP fixes the resulting activations and reoptimizes order quantities.
The rounding pass for this LP preserves the fixed decisions. The returned
plan has been replayed and can be passed to `solve`.

```python
from time import monotonic

deadline = monotonic() + 20.0
start = perishable.lp_start(instance, time_limit=5.0)
plan = perishable.solve(instance, time_limit=max(0.0, deadline - monotonic()),
                        starting_plan=start.plan)
```

`lp_start` accepts an optional `starting_plan` fallback and `on_incumbent`
callback with the same formats as `solve`. When `model` is omitted, it builds
the full formulation for this instance. Supply a compatible model from
`perishable_lp.build` to reuse a build or choose the aggregated formulation.
The LP construction needs positive item volumes. A budget exhausted before
rounding, an unavailable backend, data outside the LP's exact binary64
integer range, or a failed solve can leave the checked fallback in
`LPStartResult.plan`, with the reason in `build_error` or the solve entry.

`LPStartResult` reports time spent building the model and a timing entry per
LP call. Each entry records the requested solver time, effective HiGHS time
limit, measured backend solve time, wall time including call overhead, and
the amount by which wall time exceeded the request. A build or full replay
can extend the cooperative time limit. Use an outer supervisor when a hard
process deadline applies.

`perishable.lp_fix_and_optimize(instance, plan, time_limit=5.0)` uses a
checked `plan` to fix the stock, scheduled deliveries and remaining express
quota entering short terminal subtrees. It warm-starts a MIP for each
selected subtree with the orders outside that subtree fixed. Each solve
requests at most a fifth of the remaining time. The result reports one
timing entry per solve and retains the best plan after replaying any changed
orders. Set `subtree_days`, `max_subtrees` or `seed` to control the window
size and selection. `on_incumbent` uses the same callback as `solve`.

The module is not imported by `import lp_ip_craft`; use
`from lp_ip_craft import perishable`.

## LP relaxation

```python
from lp_ip_craft import perishable_lp

model = perishable_lp.build(instance)
result = model.solve(5.0, method="ipm")
print(model.stats, result.status, result.bound)
```

`perishable_lp` (since 0.42.0) uses the same binary tree and instance fields. It requires
a positive horizon, positive item volumes, and coefficients and bounds in the exact binary64
integer range. Building uses the standard library and `lp_ip_craft.Model`.
Solving requires the optional `highspy` and NumPy packages. The solver uses
one HiGHS thread. `method="ipm"` uses the interior point solver without
crossover, and `method="dual"` uses dual simplex. Build time, solve call
time, time inside HiGHS, its requested limit, and model dimensions are
reported separately. Build and certification time and HiGHS deadline checks
can cause overruns. Allow time for them when working under an outer deadline.

Every checked policy embeds at its exact cost in the full LP. At each decision
node the policy fixes regular and express pack counts once, before either
demand outcome. Both outcomes balance morning stock against issued units,
shortage and age-specific leftovers. The next node inherits its outcome's
carry and its own due receipts from the appropriate ancestors. The daily
volume rows apply at ordering, while the cold-volume row applies before
sales. Every permitted regular order reaches a descendant whose morning
stock includes it, so both types of order have finite individual bounds
from volume and cold capacities. A policy's exact on/off and rebate choices
satisfy the supplier activation and threshold rows and the pathwise express
quota. The fee and order costs use the number of paths through the node.
Shortage, holding, and expiry use the number of paths through each outcome,
with terminal carrying stock paying both holding and expiry. Using the
policy's earliest-expiry sales makes every cost agree. The LP may choose
another issuing order, leave demand unserved, and take fractional orders
and activations. These freedoms can only reduce its minimum cost.

`result.bound` is the conservative lower bound from `safe_dual_bound` on the
stored model. It uses available row prices, or zero prices as a fallback.
`result.objective` is the solver's objective at a returned model point. The
point includes `regular`, `express`, `supplier_indicators`, and
`express_indicators`, indexed by node and then item or supplier as applicable.
An indicator of 1 requires at least one pack. `model.indicators(plan)` returns
checked indicator values for `solve(..., fixed_indicators=...)`. Leave an
entry `None` to let the solver choose it. A fixed-indicator bound covers the
corresponding restriction. `certify=False` skips the bound calculation.

With `integer=True`, pack counts and the activation, minimum-order, and
discount indicators become integer. A checked policy can be submitted using
`starting_plan=plan`. Issuing remains relaxed, so evaluate the returned pack
counts with `perishable.evaluate` before using them. For general MIP tools,
`model.as_model(integer=True)` exposes the model, `model.stage_integer_columns()`
groups the integer columns by stage, `model.encode(plan)` embeds a checked
policy and `model.decode(point)` checks the point's whole-pack orders.

For larger trees, `build(instance, formulation="aggregate")` merges the
carryable age buckets and allows inherited inventory to expire on any day.
Fresh units of longer-lived items cannot expire that day. The aggregate
model preserves the equal-cost embedding and can give a weaker bound.
`build_subtree(instance, root, linking_plan)` fixes the history at a chosen
root, including inherited stock, express quota and pending deliveries. It
returns the model and the localized starting policy. `model.lift(plan)`
merges and checks a candidate against the full instance. A conditional
subtree bound applies to its fixed history and outside orders.

### Stage projection for a large tree

Use `model = perishable_lp.build_stages(instance)` and
`result = model.solve(time_limit=5, method="dual")` for a smaller relaxation.
The model retains mean orders, express use and inventory by remaining life
at each depth. For each item it sorts the two sibling demands before
averaging low and high outcomes separately across histories. Each group
starts with the same average opening stock. Half the sum of their carry
becomes next day's opening stock. Delivery lags and the expected express
quota remain linear. All averages have power-of-two denominators.
The objective is the sum across leaves, with no rescaling needed.

This pooling loses correlations. The unrestricted bound is valid but can
be weak. Pass the model to `perishable.lp_start` to round and repair its
broadcast mean orders. The second solve fixes the frequency of activations
on each day. A bound with those frequencies fixed is conditional.
