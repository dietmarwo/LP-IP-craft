<p align="center">
  <img src="https://raw.githubusercontent.com/dietmarwo/LP-IP-craft/main/docs/images/lp-ip-craft.png" alt="LP-IP-craft: linear and mixed-integer optimization in Rust">
</p>

# lp-ip-craft

Linear programming (LP) and mixed-integer linear programming (MILP) in Python,
solved by a native Rust engine: a bounded-variable dual revised simplex on a
sparse LU factorization, presolve, cuts and branch-and-bound. Every returned
point is evaluated independently of the solver (objective, row activities,
bound and integrality violations), and `lp_residuals` checks LP duals.

## Install

```sh
python -m pip install lp-ip-craft
```

Wheels (abi3, CPython 3.10 or newer) cover Linux x86_64, Windows x64 and macOS
x86_64/arm64 and need no compiler. On other platforms pip builds the source
distribution, which needs Rust 1.85 or newer. The package depends on nothing
else at run time.

## Example

```python
from lp_ip_craft import Model, solve

# maximize 5x + 4y  subject to  6x + 4y <= 24,  x + 2y <= 6,  0 <= x, y <= 10, integer
model = Model(
    objective=[5.0, 4.0], sense="maximize",
    lower=[0.0, 0.0], upper=[10.0, 10.0],
    row_lower=[float("-inf"), float("-inf")], row_upper=[24.0, 6.0],
    indptr=[0, 2, 4], indices=[0, 1, 0, 1], values=[6.0, 4.0, 1.0, 2.0],  # A in CSR form
    kinds=["integer", "integer"],
)
result = solve(model, backend="native")
print(result.status, result.candidate, result.evaluation.objective, result.best_bound)
# optimal [4.0, 0.0] 20.0 20.0
```

Pass `backend="native"`: the default `backend="dummy"` only evaluates a start
point. `Options` sets the tolerances and the numerical width (`threads`,
1 to 8); `NativeOptions` holds the engine's controls, including time, node
and iteration limits, and rejects unknown names. `solve_batch` solves
independent models with up to 16 workers. `evaluate` and `lp_residuals`
check points and duals from any solver.

Since 0.44.0, `lp_ip_craft.perishable_dp.improve` re-optimizes one item at a
time over the whole demand tree with a native dynamic program, starting from
a checked plan, and never returns a costlier one.

Since 0.43.0, `perishable.evaluate_batch` replays many policies on one tree
with a native kernel and returns their costs in input order, and the
experimental `lp_ip_craft.perishable_quantity.improve` searches joint
quantity changes across items from a checked plan.

Since 0.42.0, `perishable.solve` accepts a checked `starting_plan`, and the
opt-in `lp_ip_craft.perishable_lp` module builds LP relaxations of the
scenario tree with certified lower bounds on the optional HiGHS backend
(`pip install highspy`). The bound from the stage projection is valid but can
be weak. `perishable.lp_start` turns a relaxation into a checked starting
policy and returns the checked fallback when the LP is unavailable.

Since 0.41.0, the opt-in `lp_ip_craft.perishable` module builds and checks
contingent replenishment policies on a demand scenario tree, with shelf lives,
delivery delays and supplier rebates. Import it explicitly with
`from lp_ip_craft import perishable`. See the
[perishable inventory guide](https://github.com/dietmarwo/LP-IP-craft/blob/main/docs/perishable.md).

Since 0.36.0, `LpSession` keeps the simplex state across revision-checked
edits of a continuous LP, and `solve_partition` returns checked
set-partitioning covers from Rust construction and repair operations, driven
directly or by a bounded JSON policy (`compile_heuristic`). See
[the guide](https://github.com/dietmarwo/LP-IP-craft/blob/main/docs/sessions-and-policies.md).

Since 0.40.0, `lp_ip_craft.neighbourhood.repair_backbone` closes costly
sites, arcs or setups of a feasible plan and reassigns the flows, with
`max_stale_slices` as an optional early stop. See the
[neighbourhood card](https://github.com/dietmarwo/LP-IP-craft/blob/main/docs/agent-cards/neighbourhood.md#repair-a-feasible-site-arc-or-setup-backbone).

Since 0.39.0, `solve_assignment(..., mode="colouring")` colours pure
conflict graphs with a checked clique lower bound, `SelectionModel` accepts
`clique_mode="sparse"` for graphs up to two million vertices, and a search
that ends on its own reports `stop_reason == "completed"` (no proof). See
[the kernels guide](https://github.com/dietmarwo/LP-IP-craft/blob/main/docs/kernels.md#graph-colouring).

Since 0.38.0, `lp_ip_craft.neighbourhood` offers opt-in relax-and-fix,
fix-and-optimize, RINS and kernel search. See the
[neighbourhood card](https://github.com/dietmarwo/LP-IP-craft/blob/main/docs/agent-cards/neighbourhood.md).

Since 0.37.0, `solve_selection` and `solve_assignment` return checked
solutions of structured binary problems (knapsack and conflict rows with
quadratic profits, maximum clique with a proof, bin packing, colouring,
p-median, facility location), `analyze_binary` reports which entry point a
binary model fits, sessions accept `AppendRows` and `DisableRow` and return
verified rays, and `lp_ip_craft.decomposition` runs checked Benders,
scenario, robust and bilevel loops. See
[the kernels guide](https://github.com/dietmarwo/LP-IP-craft/blob/main/docs/kernels.md).

## Limits

- A MIP needs finite bounds on all variables, continuous ones included, as
  given or derived by root inference (which runs with `presolve` on).
- Linear objectives only: no QP or MIQP.
- `optimal` and the gap are numerical findings under the stated tolerances.
  For hard industrial MIPs, compare against a mature solver such as HiGHS.

## More

- [Repository](https://github.com/dietmarwo/LP-IP-craft) and the source build;
  the Rust crates are [`lp-ip-craft`](https://crates.io/crates/lp-ip-craft)
  and [`lp-ip-craft-native`](https://crates.io/crates/lp-ip-craft-native)
- [AI agent guide](https://github.com/dietmarwo/LP-IP-craft/blob/main/ai-context.md):
  modelling, options, results, MPS import and the job API
- [Changelog](https://github.com/dietmarwo/LP-IP-craft/blob/main/CHANGELOG.md)
- [Shared solver-selection guide](https://github.com/dietmarwo/optimization-jobs/blob/main/ai-context.md)
  and [ecosystem overview](https://dietmarwo.github.io/optimization-jobs/):
  when black-box optimization (fcmaes) or SQP (SQP-craft) fits better, and
  durable shell/MCP jobs through the `lp-ip-job-worker` (built from source)

MIT license.
