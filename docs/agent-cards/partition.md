# Agent card: exact-cover (set-partitioning) heuristic

**Status: provisional for FrontierOR.** The interface is released since
0.36.0 and its own benchmark is in
[benchmarks/partition_program](../../benchmarks/partition_program/README.md);
FrontierOR adoption needs the competition-scored evaluation of the
[plan](README.md#adoption-rule).

## Recognize

- Choose columns so that every row is covered exactly once, minimize cost.
- Columns are nonempty sets of rows with unit coefficients (crew pairing,
  s-plex partitioning over a generated pool, zhang2025-type tasks).

## Use

```python
import lp_ip_craft as lp

snapshot = lp.PartitionSnapshot.from_model(model, model_id="task")  # or CSC columns directly
limits = lp.PartitionLimits(time_limit_seconds=budget - margin, construction_restarts=64,
                            residual_fallback=True)
result = lp.solve_partition(snapshot, seed=seed, limits=limits)
```

`residual_fallback=True` (since 0.37.0) runs the native residual MIP when the
exact residual enumeration is truncated and keeps the cheaper repair. It
paid off with large destroy neighbourhoods (20 columns: 0.9–1.8% cheaper
covers at 25–100 ms) and is neutral with small ones, so it is off by
default. `restart_offset` shifts the construction restarts, so repeated
calls explore different starts.

## Failure semantics

- `selected_ids is None`: no cover found (possibly none exists).
- A checked `start` is never lost.
- Diagnostics count truncated repairs by cause
  (`truncated_call_cap`, `truncated_row_cap`, `truncated_column_cap`,
  `truncated_node_limit`) and `residual_fallbacks`.

## Control

- **highspy MIP** on the set-partitioning model; it proves small instances
  quickly. Use the heuristic for a fast first cover and as a start.
