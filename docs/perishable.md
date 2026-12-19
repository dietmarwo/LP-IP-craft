# Perishable inventory on a scenario tree

The opt-in Python module `lp_ip_craft.perishable` builds contingent regular and
express replenishment orders for perishable items. It uses integer simulation
and search with the Python standard library.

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
| `items[].initial` | On-hand units by remaining shelf life, from earliest to latest expiry. The length is the number of age buckets. |
| `items[].pack`, `items[].volume` | Units per pack and volume per unit. |
| `items[].supplier`, `items[].lead`, `items[].minimum` | Zero-based supplier index, regular delivery delay in days, and minimum nonzero regular order in packs. A regular order must arrive within the horizon. A delay of zero means same-day delivery. |
| `items[].regular`, `items[].express` | Purchase costs per pack. Express deliveries arrive the same day. |
| `items[].hold`, `items[].expire`, `items[].lost` | Per-unit costs for carryable stock remaining after demand, units expiring, and unmet demand. On the terminal day all remaining stock also expires. |

Use nonnegative integers for quantities, capacities and costs, and a positive
pack size. Zero-volume items are supported when the regular price covers any
per-pack rebate.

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

## Search limits

The solver first checks the zero-order policy. Its cost is the fallback even
when `time_limit=0`. An instance with initial stock above cold capacity has
no feasible policy, and the solver raises `ValueError`.

For trees with at most 15 decision nodes and five items, the solver attempts
exact enumeration with memoized conditional states and a capped portion of
the search time. Larger or interrupted searches use coordinate moves and
joint changes to a supplier's regular order, which can cross fee and rebate
thresholds. With time remaining, the search explores different visiting
orders and rebuilds selected orders, including express decisions and supplier
bundles. The solver checks the returned candidate and provides no bound or
optimality status. The time limit is in seconds and cooperative. Input
preparation and full policy checks can extend elapsed time.
