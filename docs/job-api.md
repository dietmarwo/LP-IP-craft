# Shared job API

The job envelope `optimization.job/0.1`, the result contract
`optimization.result/0.2`, the worker SDK and the `optimization-run` runner
live in [optimization-jobs](https://github.com/dietmarwo/optimization-jobs),
shared with the other worker repositories
([fcmaes-rust](https://github.com/dietmarwo/fcmaes-rust),
[LP-IP-craft](https://github.com/dietmarwo/LP-IP-craft),
[SQP-craft](https://github.com/dietmarwo/SQP-craft)). This repository depends
on its crates `optimization-job-api` and `optimization-runner` at the revision
pinned in the root `Cargo.toml`, and contributes `lp-ip-job-worker`.

## The shared guide

| Topic | Section of the guide |
| --- | --- |
| Envelope fields, inputs and validation | [Envelope](https://github.com/dietmarwo/optimization-jobs/blob/main/docs/job-api.md#envelope) |
| `cpu_slots`, `outer_workers` and `inner_threads` | [Eight CPU slots](https://github.com/dietmarwo/optimization-jobs/blob/main/docs/job-api.md#eight-cpu-slots) |
| Commands, lifecycle states and cancellation | [Run, inspect and stop](https://github.com/dietmarwo/optimization-jobs/blob/main/docs/job-api.md#run-inspect-and-stop) |
| Error codes | [Errors](https://github.com/dietmarwo/optimization-jobs/blob/main/docs/job-api.md#errors) |
| Claims, evidence and refutations | [Termination, claim and evidence](https://github.com/dietmarwo/optimization-jobs/blob/main/docs/job-api.md#termination-claim-and-evidence) |
| Journals, accounting and recovery | [Accounting and recovery](https://github.com/dietmarwo/optimization-jobs/blob/main/docs/job-api.md#accounting-and-recovery) |
| Agents and MCP | [Agents and MCP](https://github.com/dietmarwo/optimization-jobs/blob/main/docs/job-api.md#agents-and-mcp) |
| JSON Schemas of jobs and results | [`docs/job-api/schemas`](https://github.com/dietmarwo/optimization-jobs/tree/main/docs/job-api/schemas) |
| Implementation history and gates | [Plan](https://github.com/dietmarwo/optimization-jobs/blob/main/docs/job-api/PLAN.md) |

## `lp-ip-job-worker`

Profiles `lp-ip.solve/1` (sparse LP/MIP artifacts, candidate starts, node and pivot budgets, numerical checks) and `lp-ip.evaluate/1` (given points); see the [tutorial](../tutorials/job-api/README.md) and
the [validation report](job-api/VALIDATION.md); the [review](job-api/REVIEW.md) records the corrections made before the 0.1 merge.
`cargo build --release --locked -p optimization-runner -p lp-ip-job-worker` builds the
runner, the MCP server and the worker; Cargo fetches the shared crates.
The worker's `describe` lists JSON Schemas of both payloads and of the model
artifact, and runnable examples (`payload_schemas`, `input_schemas`,
`examples`, from [`crates/lp-ip-job-worker/discovery`](../crates/lp-ip-job-worker/discovery));
[`scripts/mps_to_model.py`](../scripts/mps_to_model.py) converts MPS files to the model artifact.

## Agents: the MCP server

The same build makes `optimization-mcp`, an MCP server over one node
([Agents and MCP](https://github.com/dietmarwo/optimization-jobs/blob/main/docs/job-api.md#agents-and-mcp)). On a node with this
worker registered (as `lp-ip`), connect an MCP client, for example Claude Code:

```sh
claude mcp add lp-ip-jobs -- "$PWD/target/release/optimization-mcp" --root /abs/node
```

Its tools describe the node and the worker, validate and submit jobs, wait for
them, read their claims and evidence, and cancel or repair them; with the MCP
Tasks extension, a submitted job is a task that completes with its result.
The [tutorial](../tutorials/job-api/README.md#through-an-agent-mcp) connects
it to the tutorial's node.

## Running the shared tests here

The shared harness runs from Cargo's checkout of optimization-jobs at the
pinned revision, against this repository's binaries:

```sh
cargo build --release --locked -p optimization-runner -p lp-ip-job-worker
SHARED=$(python3 scripts/job-api/shared_root.py)
export JOB_API_TARGET="$PWD/target/release" JOB_API_TUTORIALS="$PWD/tutorials/job-api"
python3 "$SHARED/scripts/job-api/test_integration.py"
python3 "$SHARED/scripts/job-api/test_review.py"
python3 "$SHARED/scripts/job-api/test_mcp.py"
```

A change to the shared crates lands in optimization-jobs first. Then change
`rev` in the root `Cargo.toml` and run
`cargo update -p optimization-job-api -p optimization-runner`. To develop both
at once, add a `[patch."https://github.com/dietmarwo/optimization-jobs"]`
section with path dependencies to a local checkout, as the
[optimization-jobs README](https://github.com/dietmarwo/optimization-jobs#depending-on-this-repository)
shows.

## Optional MIP gap controls

`lp-ip.solve/1` accepts optional nonnegative `mip_relative_gap` and `mip_absolute_gap`. Absent/null leaves each off; zero preserves complete search. The resolved payload retains supplied values. `gap_limit` maps to claim `feasible`, never `numerical_optimum`, and reports the incumbent's `details.gap`. LPs ignore MIP-only stops. See [native gap semantics](api.md#mip-gap-stopping-since-0300).

The optional `incumbent_policy` field accepts `"certified"` (the default) or
`"numerical"`. The experimental numerical policy requires original-model
verification after snapping or a verified rational incumbent before using
a numerical improvement threshold. Outcome `details.effective_options`
reports the effective policy, any fallback and the cutoff and closure
diagnostics. A numerical closure reports claim `numerical_optimum` and
`exact_certificate: false`. The checked point and original-model bound
remain separately available. See
[the native incumbent policy](api.md#mip-incumbent-cutoff-policy).

The optional `stage3_presolve` string selects the additional bounded MIP
presolve. It accepts `"off"` (the default), `"full"`, `"enumeration"`,
`"fold"`, `"probe"` and `"fold_probe"`. Set `presolve: true` to enable the
selected profile. The worker returns checked candidates and objective bounds
in original model coordinates and units.
[Native presolve profiles](api.md#additional-mip-presolve-profiles).

The optional Boolean fields `adaptive_root`, `integer_equality_presolve`
and `integral_slack_reduction` default to false. Set `presolve: true` to use
them. The common-slack reduction runs on cold single-thread tasks and falls
back to the general solver when a structural condition fails.
The separate `objective_cutoff_bounds` field also defaults to false and uses
the same master switch. It can admit additional MIPs under a checked
incumbent cutoff. [Objective-implied MIP bounds](api.md#objective-implied-mip-bounds-since-0320). See the [native option details](api.md#optional-root-cut-selection-and-integer-equalities-since-0310).

The worker retries checked one-sided admission after a finite-box rejection.
Set `one_sided_mip_fallback` to false for strict finite-box admission or set
`one_sided_mip` to true to use the one-sided path directly. Both controls
work with either setting of `presolve`. Missing model bounds use JSON `null`.
[One-sided continuous bounds](api.md#one-sided-continuous-mip-bounds).

`large_rational_witness` (default false) allows bounded sparse rational
incumbent reconstruction on larger MIPs. It applies with either setting of
`presolve`. The solver checks the exact original data and applies the normal
arithmetic, time and cancellation limits before using a witness for pruning.
[Rational certification settings](api.md#mip-search-additions-in-024).

`lot_sizing_cut_rounds` is an optional integer from 0 to 32. A positive value
enables interval-demand separation when presolve recognizes production,
stock or backlog balances with setup links. [Lot-sizing interval cuts](api.md#lot-sizing-interval-cuts).


### Interchangeable MIP blocks

`block_symmetry_bits` (integer 0–8, default 0) enables ordering of binary
prefixes in a cold MIP solve with presolve. The native solver checks the
objective, bounds, integer domains, local rows and coefficients in each
linking row before ordering two blocks. A supplied primal start bypasses
the ordering pass. The proof bound refers to the original optimum.
