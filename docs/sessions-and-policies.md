# Persistent LP sessions and programmable exact covers

These opt-in interfaces are part of the Python package and the native crate
since 0.36.0 (`python -m pip install "lp-ip-craft>=0.36"`). Existing `solve`
and `solve_batch` callers keep their usual defaults.

| Workload | Entry point | Data |
|---|---|---|
| Edit a continuous LP and reoptimize | `LpSession` | A validated CSR `Model` and revision-checked edits |
| Run ordered streams of edits | `solve_session_streams` | One private session per stream |
| Solve related full scenarios | `solve_session_batch` | Consecutive blocks of scenarios |
| Get a feasible partition quickly | `solve_partition` | Nonempty unit columns in CSC order, binary decisions and exact coverage |
| Change search policy without a rebuild | `compile_heuristic` | Bounded JSON policy for the exact-cover target |
| Append or retire cuts, read Farkas and primal rays (since 0.37.0) | `AppendRows`, `DisableRow` | Stable row IDs; see [the kernels guide](kernels.md#row-edits-and-rays-in-lp-sessions) |

## Start with a continuous model

Two singletons cost 4 and 5. One joint column costs 8. The first solve
chooses the joint column. Append a better joint column, retire it and then
compact. The expected costs are 8, 7 and 8.

~~~python
import lp_ip_craft as lp

model = lp.Model(
    sense="minimize", objective=[4., 5., 8.],
    lower=[0.] * 3, upper=[float("inf")] * 3, kinds=["continuous"] * 3,
    row_lower=[1., 1.], row_upper=[1., 1.],
    indptr=[0, 2, 4], indices=[0, 2, 1, 2], values=[1.] * 4,
)
with lp.LpSession(model) as session:
    initial = session.solve()
    assert initial.result.status == "optimal"
    assert abs(initial.result.evaluation.objective - 8.) < 1e-7
    column = lp.SessionColumn(42, [0, 1], [1., 1.], 7.)
    session.apply([lp.AppendColumns([column])], initial.revision)
    improved = session.solve()
    assert abs(improved.result.evaluation.objective - 7.) < 1e-7
    session.apply([lp.DisableColumn(42)], improved.revision)
    restored = session.solve()
    assert abs(restored.result.evaluation.objective - 8.) < 1e-7
    mapping = session.compact(restored.revision)
    assert mapping.old_to_new[-1] is None
    print(improved.reuse, session.stats())
~~~

The original column IDs are zero-based positions. Appended columns need
new IDs, sorted unique row positions and a zero lower bound. Read
`session.column_ids` to translate dense solution positions. Compaction
removes disabled columns and returns a translation table. Retired IDs
remain reserved. A failed edit batch leaves the model and revision intact.

Use `RowBounds`, `VariableBounds`, `Objective` or `ObjectiveOffset` for
nonstructural changes. Set equal row bounds to edit a right-hand side.
Build a new session to change existing matrix entries or insert rows.
`reset()` discards the working simplex state while retaining the model.
Do not share one mutable session across concurrent callers. A model must
retain at least one variable after compaction. If every column is retired,
supply new columns first or start a new model.

The normal Python wheel provides persistent session handles. The
development-only `simplex-ab` build links a thread-affine comparison
engine, so creating a Python session handle there raises
`NotImplementedError`. Ordered native streams can still use worker-local
sessions. This restriction does not apply to the normal wheel.

Structural presolve is disabled for sessions. The simplex can keep the
same basis matrix when a new column enters nonbasic at zero. Prices may
change, and a new optimum can require pivots, refactorization or a cold
recovery. Inspect each result's `reuse`, original-space `residuals` and
cumulative `stats`. A fresh solve may be faster on small or heavily
presolvable models. Only consume a primal and prices after checking the
status and that both vectors are present. An optimum applies to the
current revision only.

### Related scenarios

~~~python
scenarios = [
    [lp.RowBounds(0, rhs, rhs), lp.RowBounds(1, rhs, rhs)]
    for rhs in (1., 2., 3., 4.)
]
results = lp.solve_session_batch(model, scenarios, workers=2)
for row in results:
    if isinstance(row, Exception):
        raise row
    assert row.result.status == "optimal"
    print(row.result.evaluation.objective)
~~~

Specify every varying field in every scenario. Workers own separate
blocks, so relying on state inherited from a previous scenario can produce
worker-dependent answers. For cumulative changes, pass explicit ordered
streams instead. A failed edit produces an exception in that output slot.
The next edit sees the last committed model. Limits are per solve. For an
overall deadline, pass the remaining time to each call and use a shared
`Cancellation` object. Budget numerical threads and stream workers together.

## Turn a checked LP result into a heuristic cover

The next example uses the initial LP in the first snippet. For a unit
incidence matrix with no empty columns and row sums of one, nonnegativity
already implies an upper bound of one. A partition snapshot selects
binary columns. All row and column IDs below are stable external IDs.
The entries in `indices` are row positions. The CSC column order matches
the original LP's variable order.

~~~python
snapshot = lp.PartitionSnapshot(
    "demo", 0, [10, 20], [100, 101, 102],
    [0, 1, 2, 4], [0, 1, 0, 1], [4., 5., 8.], [100, 101],
)
policy = {
    "schema": "lp-ip-craft/heuristic/1",
    "target": "exact_cover",
    "requires": ["row_duals", "lp_primal"],
    "steps": [{
        "op": "construct",
        "row": "fewest_candidates",
        "minimize": ["sub", ["feature", "reduced_cost"], ["feature", "lp_value"]],
        "restarts": 1,
        "choice": {"top_k": 1}
    }]
}
program = lp.compile_heuristic(policy)
answer = lp.solve_partition(
    snapshot, seed=41, heuristic=program,
    prices=initial.result.duals.row_duals,
    lp_primal=initial.result.candidate,
    feature_revision=("demo", initial.revision),
    limits=lp.PartitionLimits(time_limit_seconds=1.),
)
assert answer.status == "feasible" and answer.objective == 8.
assert list(answer.selected_ids) == [102]
print(program.hash, answer.stop_reason)
~~~

Omit `heuristic` for direct execution. For a general binary model, use
`PartitionSnapshot.from_model` to check its structure first. Inequalities,
additional nonunit constraints, nonbinary domains and nonzero objective
offsets are outside this entry point. A supplied start must be a complete
valid set of IDs. A result of `no_incumbent` means that the run returned
no cover. It never proves infeasibility. A locally optimal residual does
not imply a globally optimal partition.

Use `PartitionFeatures` to bind explicit row and column orders when
passing information between components. The short form above assumes
the caller has already aligned both vectors. A revision tag cannot detect
an incorrectly labelled permutation. Compute reduced costs in original
units as cost minus the sum of the covered row prices. Prices guide the
search. They do not authorize pruning. In routing applications, validate
load, sequence and recomputed cost separately before publishing a cover.

## Direct Python control

Pass an explicit list of operations to use the same Rust kernels without
compiling JSON. Each call has its own scratch state. The following example
uses the snapshot above. It frees related columns, solves the small
residual and independently checks the reconstructed cover.

~~~python
operations = [
    lp.PartitionConstruct(scoring="automatic", restarts=8, top_k=3),
    lp.PartitionDestroy(order="overlap", columns=3),
    lp.PartitionRepair(method="exact_cover", max_columns=100),
    lp.PartitionAccept(),
]
direct = lp.solve_partition(snapshot, operations=operations, seed=41)
assert direct.objective == 8.
~~~

Use either `operations` or `heuristic` in one call. Construction also
supports `cheapest`, `savings`, `scarcity` and `dual_guided` rankings.
Destruction supports `highest_cost`, `random`, `overlap` and
`lp_disagreement`. The last requires a matching LP primal vector.
Select `exact_cover` for enumeration of at most 64 free rows, or
`residual_mip` for a bounded native integer solve. A mandatory acceptance
operation closes each repair or exchange. Oversized neighborhoods can be
skipped. Consult the result diagnostics for truncation and rollbacks.

## Spending the remaining time

On the synthetic exact-cover benchmark, the most robust use of a fixed
wall-time allowance was direct. Construct with `construction_restarts=64` and
`improvement_iterations=0`, keep the checked cover, then pass it as `start` to
a second call with `construction_restarts=0`, `improvement_iterations` and
`max_residual_calls` up to 4096, and a time limit that leaves room for your
own check. On 54 fresh matrices this beat the single construction call by
1.1–1.4% at 100–250 ms. A typed Python controller that adapts the destroy
size gained a further 0.2–0.3% but has larger single-case regressions. A JSON
repair program made the same decisions as the equivalent typed operations and
lost to the native improvement phase at 100 and 250 ms. Neither changes a
default. See [the benchmark](../benchmarks/partition_program/README.md) for
the protocol and the per-budget results.

## Policy execution

The compiler accepts source JSON or a Python mapping. Use original JSON
text to detect duplicate keys. Compilation validates the schema, feature
requirements, expression types, operation order and bounded control flow.
The program contains private in-memory instructions. No native JIT, shell,
file I/O or arbitrary Python callback is part of the language. Each run
binds fresh model data and private scratch state. A bounded process-local
cache can reuse immutable programs. Pass `cache=False` to measure cold
compilation. A fresh process must still parse and compile the policy.

- Start with the cheapest compatible column or a singleton-savings order.
  Add row duals or fractional LP values only when they are available and
  mapped to the correct snapshot.
- Score eligible columns with finite expressions. Use guarded division
  with an explicit fallback. A lower score is preferred. Separate a
  heuristic score from the objective used to accept a full cover.
- Destroy a bounded set of incumbent columns, repair the uncovered rows
  and accept a checked strict improvement. A trial never replaces the
  incumbent until the full original cover has been validated.
- Cap wall time and work. Also bound the size, call count and effort of
  residual solves. Limits are cooperative. An external hard deadline
  requires a separate margin for startup, checking, cleanup and output.

Use `heuristic_schema()` and `heuristic_registry()` to inspect the language
from Python. `HeuristicProgramError` reports `path`, `expected` and
`reason`. Use `execution="reference"` on the same program to compare
against the expression interpreter. For deterministic trace comparisons,
use identical seeds and work limits and avoid time-limited subsolves.

The source cap is 64 KiB. The compiler bounds nesting, expression size,
control operations and expanded visits. Programs cannot extend host
limits. See the [schema](../crates/native/src/heuristic_program/schema.json)
and [sample policies](../benchmarks/partition_program/policies/).
The compiler also checks semantic rules beyond JSON Schema.

For Rust callers the corresponding modules in `lp_ip_craft_native` are
`session`, `partition` and `heuristic_program`. See
[the route-pool comparison](../benchmarks/route_master/README.md) for a
two-stage LP, optional policy and restricted integer solve using the
same columns in four configurations.
