# Neighbourhood search benchmark

Install the current LP-IP-craft checkout and optional `highspy` and NumPy.
The runner compares plain HiGHS, relax-and-fix followed by fix-and-optimize,
and fix-and-optimize from the first HiGHS incumbent. Each arm runs in its
own process with one HiGHS thread on one CPU. It starts the budget after
model generation, then times model loading, all solves, and final
independent checking. The generated construction is checked as a model
sanity test.

```sh
python benchmarks/neighbourhood/run.py run --out /tmp/neighbourhood --cpus 0,1
python benchmarks/neighbourhood/run.py report --out /tmp/neighbourhood
```

The default campaign covers 24 cases per family at each of 10 s and 60 s
and eight at 300 s. Sizes cycle through four levels, from 10 items and 10
periods to 50 and 30 for lot sizing, 20 to 100 nodes for network design,
and 50 to 200 sites for facility location. The generators use explicit
fresh seeds. `--seed` starts a new campaign. `--cases`, `--budgets`
and `--families` select a pilot or a subset of the same matrix. Run the
same command again to resume completed receipts. Failed jobs retain their
stderr and are retried on resumption. The complete solve-budget ceiling is
5.1 wall hours on two CPUs, plus process setup and any solver overruns.
When additional CPU pairs are idle, launch separate runners with disjoint
`--cpus` and a shared `--out` and `--seed`. Each run has its own
receipt lock so pairs can use a common work list. Use `--ordinals` to
restrict a pair to a given set of zero-based case ordinals.

The relax-and-fix arm spends up to 40% of the budget on windows. If no
checked start is available, it tries to obtain a HiGHS incumbent by 72%
of the budget. The first-incumbent arm uses the first improving solution
from HiGHS. Both drivers preserve the checked start. The plain arm's
numerical dual bound, when available, is an absolute yardstick across
all three arms on that case. A zero gap to an optimal control is marked
separately; agreement between heuristics alone gives no optimality claim.

Receipts include elapsed time, last improvement, objective, final status,
size, and a per-slice trace for the driver. The summary reports paired
wins, ties, losses, percent improvement relative to plain HiGHS and percent
gap to the plain arm's bound. It bootstraps the pooled paired improvement
with 10,000 resamples. The adoption gate requires at least a 0.3%
improvement for the better driver arm at 60 s, a 95% bootstrap interval
above zero, a checked solution wherever plain HiGHS has one, and no late
results. Pilot subsets leave the adoption gate closed.

## Measured results

The complete seed `128578583` campaign used HiGHS 1.15.1. Two CPU
pairs ran isolated, one-thread solver processes, with each arm pinned
to one CPU. All 504 runs produced an independently checked incumbent
within their budget.

| Budget | Family | Relax-and-fix improvement | First-incumbent improvement |
| --- | --- | ---: | ---: |
| 10 s | Lot sizing | −5.131% | −3.316% |
| 10 s | Network design | −1.061% | −2.052% |
| 10 s | Facility location | −0.105% | −0.078% |
| 60 s | Lot sizing | −0.052% | −0.069% |
| 60 s | Network design | +0.399% | −1.011% |
| 60 s | Facility location | −0.005% | −0.026% |
| 300 s | Lot sizing | −0.072% | −0.077% |
| 300 s | Network design | −2.499% | −3.613% |
| 300 s | Facility location | 0.000% | −0.013% |

| Budget | Plain mean bound gap | Relax-and-fix mean bound gap | First-incumbent mean bound gap |
| --- | ---: | ---: | ---: |
| 10 s | 1.535% | 3.603% | 3.290% |
| 60 s | 1.192% | 0.983% | 1.468% |
| 300 s | 0.117% | 0.975% | 1.354% |

At 60 s the better driver was relax-and-fix. Its mean pooled improvement
was +0.114%, with a paired 95% bootstrap interval of [−0.497%, +0.799%]
and 8 wins, 38 ties and 26 losses. The +0.300% threshold and positive
lower interval endpoint were both missed, so the driver is opt-in.
The largest network-design sizes account for the network mean gain at
60 s. Plain HiGHS matched or beat both driver arms on every 300 s case.
