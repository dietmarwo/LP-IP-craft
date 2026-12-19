# Neighbourhood search for a mixed-integer linear model

Available in LP-IP-craft 0.38.0 as the opt-in Python module
`lp_ip_craft.neighbourhood`. Use it to improve a checked incumbent when
the model has meaningful groups of integer variables. Examples include setup
decisions grouped by period, opening decisions grouped by site or region,
and arc activations grouped by origin in a network. Continuous variables
remain free so that each subproblem can reoptimize its flows, assignments
or production quantities.

Start with full-model HiGHS when it can solve within your budget or a
global bound is required. A neighbourhood optimum gives no bound for the
full problem. Using unrelated blocks or fixing decisions whose feasibility
depends on simultaneous changes far outside a block can trap the search.
When there is no natural group structure, compare the LP-based kernel or
RINS against a full-model solve before spending part of the budget on the
heuristic. The methods require linear rows and a linear objective.

## Call the driver

The default backend uses optional `highspy` and NumPy. Pass
`backend="native"` to use LP-IP-craft without those dependencies. The
argument `deadline` is an absolute `time.monotonic()` value.

```python
import time
import lp_ip_craft as lp
from lp_ip_craft import neighbourhood as nb

blocks = nb.Blocks(model, groups)
stop_at = time.monotonic() + 10.0

# Use a verified construction or an earlier MIP incumbent where available.
floor = nb.relax_and_fix(
    model, blocks, window=3, overlap=1,
    deadline=min(stop_at, time.monotonic() + 3.0),
)
if floor.x is not None:
    result = nb.fix_and_optimize(
        model, blocks, start=floor.x, deadline=stop_at, seed=0,
        neighbourhoods=("single", "adjacent", "random", "rins"),
    )
    assert lp.evaluate(model, result.x).feasible_candidate
```

| Entry point | How it searches |
| --- | --- |
| `Blocks(model, groups)` | Uses disjoint ordered groups of zero-based integer column indices. A group may contain binary and general-integer columns. |
| `suggest_blocks(model)` | Groups uncovered integer columns in equality rows, then emits singleton groups for the rest. Group order follows CSR row order. Supply domain groups when you have them. |
| `relax_and_fix` | Fixes earlier groups, keeps the active window integral, and relaxes later groups. Unlisted integer columns stay integral. An infeasible window ends the pass with `stop_reason="infeasible_window"`. Pass `start` to protect a verified floor. |
| `fix_and_optimize` | Frees one block, adjacent pairs, random combinations, or the integer columns where a full-model LP and the incumbent disagree (RINS). It fixes the other integer columns and sets the incumbent objective as a cutoff. Recently improving kinds gain priority. |
| `kernel_search(model, ...)` | Starts from columns active in the LP solution and adds buckets ordered by absolute LP reduced cost. It can use a checked start. |

Every returned `x` passed `lp.evaluate` on the original model. Its
objective includes the original offset and sense. A checked start stays
available if every slice fails to improve it. Pair `status` (`feasible`
or `no_incumbent`) with `stop_reason` to decide whether you have a point
to publish. A failed window alone gives no information about full-model
infeasibility. If you need to publish during search, pass a quick
`on_incumbent(x, objective)` callback and keep the caller's last checked
point.

The default reserve is five percent of the available budget at entry or
0.2 seconds, whichever is greater. Subsequent slices receive at most
`slice_seconds` and the time left outside that reserve. Relax-and-fix also
shares time with later windows. `slice_nodes` switches the MIP limit to a
node count, with the remaining wall time as a deadline guard.
`max_slices` caps the number of solves. Each trace row records the kind,
number of active integer columns, elapsed seconds and whether the checked
incumbent improved. Reserve time for your own output and give the driver
an earlier deadline if checks or callbacks can be costly.

HiGHS keeps one loaded model and changes bounds and integrality in place.
The native adapter keeps the edits in memory and invokes a cold native MIP
solve for each slice. No search state is shared between calls. Measure the
end-to-end result against full-model HiGHS or an independent bound at the
same wall budget. The [generated benchmark](../../benchmarks/neighbourhood/README.md)
records both kinds of comparison.

## Repair a feasible site, arc or setup backbone

Since 0.40.0 the package has an opt-in Python helper, `repair_backbone`. Supply the full original
linear MIP including flow conservation, capacity links and the original
objective offset. Start with a feasible assignment from an open-site plan
or a connected network. Group binary decisions by region, origin or period
and put likely substitutes next to each other.

```python
result = nb.repair_backbone(
    model, nb.Blocks(model, groups), start=incumbent,
    deadline=time.monotonic() + 2, radius=2, max_slices=12,
    slice_seconds=0.15, backend="highspy",
)
```

The first slice reassigns continuous flows at fixed integer decisions.
The driver then closes costly active binaries in decreasing order of
avoidable fixed cost. Each unsuccessful closure releases more adjacent
blocks up to the radius. The exchange slice also releases the anchor
and passes the current checked incumbent to the backend. Continuous
columns stay free throughout. Integer columns omitted from the groups
remain fixed. Respect the absolute deadline and leave an output reserve.
Read `result.trace` for the released column counts. The result is a
checked heuristic incumbent. Obtain a global bound from a separate
full-model solve. This helper does not change solver defaults.

The driver stops after `max_slices` slices (default 32), which can come well
before the deadline: on generated cases with a 3-second deadline it used
0.1 to 0.8 seconds. Raise `max_slices` or call it again from the returned
incumbent to use the remaining time. `max_stale_slices=k` (default `None`)
stops earlier, with `stop_reason="diminishing_returns"`, once the last `k`
slices did not improve the incumbent. The reassignment slice and every
closure radius count, and the check runs before each slice, so a small `k`
can end an anchor before its exchange slice. In review, on 12 generated facility,
network-design and lot-sizing cases at 3 seconds, it matched
`fix_and_optimize` on 5, was better on 3 and worse on 4. Compare both on
your model before choosing one.
