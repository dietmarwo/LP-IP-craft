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

## Structured MILP pilot

Use the `pilot` mode with an installed native LP-IP-craft wheel and highspy.
Run each timed lane on an exclusive CPU. For example, from the repository
root, the source-profile 10-second network development comparison is:

```bash
python benchmarks/neighbourhood/run.py pilot --family network_design \
  --arms H0 H1 H2_RF H2_FO H3_32 H3_EARLY N1 N1_RANDOM N2 N3 N3_COST \
  --cpu 4 --out /tmp/network-pilot --seed 845230 --budget 10 \
  --ordinals 0 1 2 3 4 5 6 7 --share .25
python benchmarks/neighbourhood/pilot_gate.py --in /tmp/network-pilot \
  --candidate N1 --baselines H0 H1 N1_RANDOM H2_FO --budget 10
```

H0 starts a full-model solve without an incumbent. H1 checks the first full
HiGHS incumbent and makes it the start of a second full-model solve. H2_RF
and H2_FO retain the historical restricted search protocols. H3_32 and
H3_EARLY use backbone repair before returning to the full model. H4_FO uses
the H2_FO seed and search inside the structured time allowance, then gives
the full model the remaining time and retains the best checked incumbent.
N1 uses commodity paths, N2 adds cut substitutes, and N3 uses fractional
openings and reduced costs. N1_RANDOM and N3_COST control for block size and
the contribution of the relaxation, respectively.

Every accepted candidate passes the original
model and a separate family checker. Only a full-model solve contributes a
global bound. The receipts identify the native wheel, source policy, generated
input and run settings. Resume requires the same identity. Freeze a source
tree while workers are using it.

A network stratum can be selected with `--stratum source`, `dense` or
`tight_cut` (degree four on the source profile and degree seven for the
dense profile when the node count permits). The separate `sparse` profile is
useful for cases below the proposed opening-arc boundary. Use
`--split selection` and new seed namespaces for variant selection. The
proposed large-network predicate requires the supported fixed-charge
contract, at least 100 nodes, 36 commodities and 400 directed opening arcs.
It is an experimental input-feature hypothesis. Select independent
large instances in each stratum before looking at performance. Compare
H4_FO with both H0 and H1, and include N1 when comparing alternative
structured methods. H2_FO supplies a historical reference but gives
its remaining budget to restricted search.

The analysis helper reports shared-success paired savings and keeps missing
or late witnesses in the operational outcomes. Its objective gate applies
only to preregistered confirmation data with all required strata and provides
one part of qualification. Cold timing, retention of a checked incumbent,
repeatability and a full-model exit also need evidence before dispatch changes.

### Confirmation identity and accounting

A pilot budget starts before model generation and includes conversion, phases
of search, checked callbacks and backend cleanup. The independent cold limit
also covers interpreter startup, imports, serialization and process exit.
Pass `--budget 9.5 --cold-limit 10` when reserving half a second for this
outer overhead. With no explicit cold limit, the budget is also the cold limit.
Use the sum of exclusive phase times for the worker measurement. `other`
covers residual worker bookkeeping and `cold_overhead_s` is the non-worker
remainder. Older receipts have no enforceable cold boundary and cannot qualify.

H4_FO uses the historical fix-and-optimize search within the structured share.
It keeps that search's deadline, slice limit and neighborhood selection rules.
Its policy does not implement the two-stale-sweep rule used by the explicitly
swept family-specific challenger arms.

Freeze one candidate and both full-model controls for a single-family
confirmation. A plan JSON holds `family`, `budget`, `cold_limit`, the
`confirmation` split, `share`, `threads` (1), `cpu`, `arms` (H0, H1 and the
candidate), `minimum` (8 or 32 for each stratum), `public_stratum`, and
`pairs` with a `stratum`, `seed` and `ordinal` per case. From a committed
source tree, freeze the plan with

```bash
python benchmarks/neighbourhood/freeze_manifest.py plan.json frozen.json \
  --prior /tmp/development-receipts /tmp/selection-receipts
```

Supply all earlier receipt directories for the seed and input disjointness
checks. Keep the manifest outside the receipts directory and register its
digest before running. Pass `--split confirmation --manifest frozen.json`
to each pilot lane and the analysis helper, with the same budget and process
settings. Use a fresh output directory for that manifest. The analyzer checks
the exact pair roster and receipt build identity, including both arms when a
pair is entirely absent. Confirmation retains first attempts, including failed
receipts. The objective gate requires two original-model and domain-checked
on-time witnesses per planned comparison. The timing, memory and independent
reliability gates still apply separately before changing dispatch.
