# Agent card: repeated LP solves and decomposition

**Status:** the WP6D benchmark decided the backend per workload by the
1.3× rule (native at least 1.3× faster at equal accuracy on both sizes).

| Workload | Recommended backend | Why |
|---|---|---|
| Follower re-solves after bound moves | `LpSession` (native) | 1.56–1.61× faster than persistent highspy on both sizes |
| Scenario sweeps over many large recourse LPs | `highspy` | Native is 1.46× faster at 100 rows but 0.67× at 1,000 rows |
| Benders with appended cuts | `highspy` | Native is 1.38× faster on the small case but 0.78× on the large one |

The helpers in `lp_ip_craft.decomposition` take either backend, so the
checked loop is the same.

## Recognize

- Two-stage stochastic LPs with fixed recourse (gangammanavar2020-type).
- Robust rows with budgeted uncertainty (Bertsimas–Sim).
- Bilevel problems where the follower is an LP.

## Use

```python
from lp_ip_craft import decomposition as dec

recourse = dec.ScenarioRecourse(recourse_model, scenarios, n_first, backend="highspy")
result = dec.benders(first_stage, recourse, theta_lower=0.0, backend="highspy",
                     deadline_seconds=budget - margin)
x = result.x                      # upper_bound is cold-evaluated
```

For an integer first stage pass `master_solver=` (for example a highspy MIP
solve that returns `(x, objective, proved)`).

## Failure semantics

- `benders` returns the best cold-checked point; `stop_reason` is
  `"optimal"`, `"deadline"`, `"max_iterations"`, `"no_violated_cut"` or
  `"master_<status>"`.
- Farkas feasibility cuts are used only if they provably cut off the current
  point; an infeasible scenario without a usable ray stops the loop with
  `"infeasible_scenario_without_ray"`.
- `follower_check` reports a feasible but suboptimal follower response as
  `optimal=False` with its gap.

## Control

- `extensive_form(first_stage, recourse)` solved by highspy: for a few
  scenarios it is often fastest and it is the reference for checks.
