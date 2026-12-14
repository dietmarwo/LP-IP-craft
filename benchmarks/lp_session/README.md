# LP session qualification

The scenario trace starts from a sparse LP with 24 rows and 120 bounded
continuous columns. Each solve uses the current revision. Edits change row
intervals, variable bounds, costs or the objective offset, with some empty
transactions. The growing trace starts with 24 equalities, 24 singleton
columns and 60 multi-row columns. It mixes improving and non-improving
appends, retirement of competing columns and compaction at 20% and 40% inactive
columns. All data is synthetic and generated from the recorded seed.

Install the built LP-IP-craft wheel and `numpy` and `highspy` into the same
Python environment. All HiGHS usage is confined to the benchmark and optional
differential tests. Run from the repository root and direct the raw output to
an experiment directory.

```sh
python -m pytest -q tests/test_lp_differential.py
python -m benchmarks.lp_session.run --workload scenario --output /tmp/lp-scenarios.jsonl
python -m benchmarks.lp_session.run --workload growing --output /tmp/lp-growing.jsonl
```

The scenario defaults are 1, 100 and 1,500 solves, with one and two workers.
The two-worker arm splits into two consecutive chunks and starts each chunk
from its own correctly materialized snapshot. One solve uses one worker.
Growing traces contain the initial solve and 10, 50 or 100 ordered updates.
Each group runs seven paired repetitions with alternating arm order. Use
`--counts`, `--settings`, `--arms` and `--repetitions` for shorter runs.

| Setting | Native cold and batch | Native session and streams | HiGHS cold and session |
|---|---|---|---|
| `aligned` | Presolve off | Presolve off | Presolve off |
| `normal` | Presolve on | Presolve off | Presolve `choose` |

On Linux the child uses the first available CPUs up to its worker count. Use
`taskset` on the driver to select which CPUs those are. All solver invocations
use one numerical thread per stream. HiGHS uses dual simplex with `threads=1`.
Native cold uses `solve(..., backend="native")`, batch uses `solve_batch`, and
streams submits the scenario chunks in one `solve_session_streams` call.
Persistent HiGHS uses in-place bound,
cost and offset edits, `addCols` and `deleteCols` on one `Highs` object per
stream. The native session uses the public LP session edits with stable
column IDs.

The primary wall time includes fresh process startup and exit, imports, trace
generation and replay, model conversion and setup, solves, independent checks
and cleanup. The per-update p95 includes conversion, setup, solve and check,
with the first solve omitted. Batch and streams return together, so the runner
leaves their per-update latency blank. JSONL records include CPU affinity, source
trace digest, timings, peak RSS, statuses, objectives, residuals, bound
availability and available solver counters. Native conversion, solve and
check times are exported from the backend. Presolve, factorization and pivots
that share a backend timing field are represented by the available counters.
RSS is measured by Linux `VmHWM` where available and includes Python, the
numerical libraries and retained models. HiGHS simplex iteration counts are available
through `highspy`; factorization and recovery details are recorded for native
where the backend exposes them.

The independent oracle uses a cold HiGHS solve per revision and reconstructs
primal and dual residuals directly from the canonical sparse model. It checks
objective agreement, row and variable feasibility, stationarity, dual signs,
complementarity and relative duality gap. It allows degenerate bases to
produce different dual vectors. Finite native bounds are checked against the
oracle objective at the comparison tolerance. The differential suite also
recomputes finite session bounds using exact rational arithmetic for the
published row prices. Golden tests check bound direction against known exact
optima. Append-only revisions on the
growing minimization trace also check objective monotonicity.
The deterministic differential suite covers 1,025 fixed-matrix edits across
bounded, degenerate, badly scaled, interrupted-feasibility and maximization
families, plus 50 growing masters with 20 updates each. Golden cases run
without HiGHS.
