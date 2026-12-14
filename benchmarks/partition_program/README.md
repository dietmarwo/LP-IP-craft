# Exact-cover policy qualification

Run from a Python environment with the locally built `lp-ip-craft` wheel.
The qualification uses only Python and the wheel by default. Install
`highspy` for the priced controls and full MIP comparison, and `fcmaes` for
offline tuning. The command examples write raw observations outside the checkout.

```sh
python benchmarks/partition_program/tune.py search \
  --optimizer fcmaes --evaluations 24 --budget .025 \
  --output /tmp/tuning.jsonl --freeze /tmp/finalist.json
python benchmarks/partition_program/tune.py holdout \
  --freeze /tmp/finalist.json --output /tmp/holdout.jsonl --policy /tmp/tuned.json
python benchmarks/partition_program/qualify.py run \
  --highs --highs-budget .1 --budget .025 --programs 1000 --cold 30 \
  --output /tmp/partition.jsonl
python benchmarks/partition_program/qualify.py cold \
  --policy /tmp/tuned.json --samples 30 --output /tmp/tuned-cold.jsonl
```

The default corpus contains 60 seeded matrices split equally between development
and holdout. Each split includes 10 sparse, 10 clustered and 10 highly
overlapping cases. The three paired seeds are 7, 41 and 109. The tiny examples
include force chains, duplicate supports, ties, negative costs, disconnected
components and infeasible odd cycles. Six additional crew-duty matrices
exercise transfer, with and without singleton completion. A packing variant and
a near-unit coefficient must be rejected at recognition.

Every selected ID is checked against the original incidence and the integer
objective is recomputed before a point contributes to the results. The
exhaustive oracle for tiny matrices enumerates the alternatives for the lowest
remaining row and memoizes subproblems by remaining rows. Larger matrices use their planted feasible cover as a named quality
reference. HiGHS provides separate LP and MIP observations. The priced arms
check the LP's original-space row activities, nonnegativity, reduced costs,
complementarity and primal–dual objective agreement. These checks provide
feature evidence for the bound snapshot.

The timed comparison rotates arm order and includes setup, LP computation when
requested, solving and independent validation. The warm MIP arm gets a
pre-existing planted cover. The hybrid finds its own checked start in up to a
third of the total allowance and charges that construction to the same
allowance. Backend timing gives an upper bound on time to first cover when the
API exposes the candidate only at return. Times are cooperative and the raw
observations retain deadline overruns and all no-incumbent outcomes. Quality is
compared on common successes with gained and lost covers counted independently.

The runtime controls run a matching one-restart cheapest-column policy in
direct Rust, the reference interpreter and warm and uncached bytecode. Limits
are fixed work on this comparison. Each record contains the selected IDs,
counters and deterministic trace. Binding time is estimated from the Python
call duration less the native elapsed duration, and includes Python marshalling
and result creation. Compilation timing combines parse, validation and lowering
through the public API. Fresh processes expose full launch time and peak RSS.
On Linux, the reported RSS field is in KiB.

Offline tuning uses only the 30 development fixtures. It first chooses a direct
baseline among the full direct heuristic and three construction-only settings.
CMA-ES varies a conflict coefficient, coverage coefficient and integer destroy
size on a bounded scoring structure. The development score ranks failures
ahead of normalized objective quality. The replay checks the frozen sources,
hashes, seeds, budgets and baseline before evaluating the holdout. Its output
path must be new. The grid option allows replaying the search without the
optional CMA-ES dependency.

The policy files illustrate cheapest-column construction, singleton savings and
LP-guided construction with residual MIP. The results apply to these workloads and budgets. The historical-pool benchmark
covers the longer allowances.
