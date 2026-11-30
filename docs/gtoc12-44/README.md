# GTOC12 44-asteroid scheduling

Generated, connected clusters of 44 asteroids, eight ships and ten legs per
ship, with dated transfer options and a fuel cap per ship. The MILP chooses one
transfer per leg and maximizes mined mass. Physical transfer generation and
cluster discovery are not part of the benchmark; the generator, the model and
the comparison harness are in [`benchmarks/gtoc12`](../../benchmarks/gtoc12/README.md).

The comparison gives LP-IP-craft and HiGHS 1.16.0 the same pruned matrix and
the same minimum-fuel start, one thread, 15 s and zero requested gap. A run
counts when the solver reports optimal within the limit and the independently
replayed schedule agrees with the bound to 0.00001 kg. A miss costs 30 s in
PAR-2.

| Fresh seeds 70001–70030, five runs each | Verified optima | Seeds solved in at least 3 of 5 | PAR-2 |
|---|---:|---:|---:|
| LP-IP-craft, `profiles/suggestions.json` | 150/150 | 30/30 | 1.024 s |
| LP-IP-craft, `profiles/proof-120.json` | 145/150 | 29/30 | 2.509 s |
| HiGHS 1.16.0 | 145/150 | 29/30 | 9.127 s |
| Gurobi 14.0.0 (separate matched campaign) | 150/150 | 30/30 | 1.176 s (LP-IP-craft 1.007 s) |

On the 29 seeds both solved, the median ratio of LP-IP-craft's to HiGHS's
median time is 0.068 (inclusive p90 0.263). Against the 120-cycle profile it
is 0.611, but the p90 is 1.738: four seeds take 1.7 to 2.1 times as long.

## Documents

| Document | Contents |
|---|---|
| [BENCHMARK.md](BENCHMARK.md) | The application result: LP-IP-craft, HiGHS and Gurobi on the fresh cohort, how the work fits after global search, what changed, and an independent rerun |
| [PLAN-120.md](PLAN-120.md) | Plan of the 120-cycle proof campaign, as delivered |
| [CAMPAIGN-120.md](CAMPAIGN-120.md) | Its log: blind seeds 60001–60030, coverage still below HiGHS, as delivered |
| [SUGGESTIONS.md](SUGGESTIONS.md) | Code comparison with HiGHS and suggestions S1–S15 that followed, as delivered |
| [RESULTS.md](RESULTS.md) | Implementation of S1–S15 and the fresh cohort 70001–70030, as delivered |
| [REVIEW.md](REVIEW.md) | Review of the code and of the results before merging |
| [exact-decisions](../../benchmarks/exact-decisions/README.md) | Exact SCIP checks of single fixings and prunes taken under the 44-asteroid profile, on small frozen models |

The raw journals are not committed; see [EVIDENCE.md](../EVIDENCE.md#gtoc12-44-asteroid-evidence).
The options are documented in
[docs/api.md](../api.md#exactly-one-models-and-proof-search-since-0340).
