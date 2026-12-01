# PSPLIB single-mode J30 and J60: the project scheduler

This benchmark runs all 960 single-mode J30 and J60 instances through the
dedicated scheduler `lp_ip_craft.rcpsp` and, for comparison, through HiGHS
and Gurobi on time-indexed MIPs. It minimizes makespan with nonpreemptive
activities, finish-to-start arcs and constant renewable capacities. The
published references adjudicate results outside the worker; solver workers
receive only the instance and explicit settings. The MIP solver of
LP-IP-craft on 20 of these instances is benchmarked in
[`benchmarks/scheduling`](../scheduling/README.md).

## Solve a project in Python

```python
from lp_ip_craft.rcpsp import solve

out = solve(
    [0, 2, 3, 0],                 # durations
    [[0], [1], [1], [0]],         # renewable demands
    [1],                         # capacity
    [(0, 1), (0, 2), (1, 3), (2, 3)],
    time_limit_seconds=1.0,
)
assert out["status"] == "optimal"
assert out["makespan"] == out["lower_bound"] == 5
```

The underlying Rust entry point is `lp_ip_craft_native::rcpsp::Project::solve`.
Activity IDs in the API start at zero. The objective is the maximum
completion time, including any zero-duration milestones. All starts are
nonnegative. The optional `start` is a complete integer schedule and is
checked on input. A time or node limit returns the best checked schedule
available and the valid lower bound. `node_limit=0` runs the constructive
heuristic and structural bounds without searching deadlines. It can still
prove optimality when the bounds meet.

The critical path and resource workload bounds are computed with integer
arithmetic. The solver exhausts the remaining possibilities through
precedence windows, compulsory occupancy, conflict propagation and exact
start-domain splits. The field `infeasible_deadlines` lists closed decision
subproblems. It provides a record for rerunning those decisions. It does not
encode the search tree. The separate original-coordinate schedule check is
in `model.py`.

| Parameter | Values |
| --- | --- |
| `heuristic` | `index` reproduces a serial index-priority schedule. `portfolio` tries additional seeded priorities. `justify` adds reverse scheduling and two-sided justification. `local` also samples priorities near the current schedule. |
| `trials` | Number of additional priority lists after the index schedule. Early closure can use fewer. The result counts actual serial decodes. |
| `propagation` | `precedence`, `timetable`, `energetic` (also checks root interval energy and propagates conflicting job pairs) and `energy_filter` (also tightens root windows). |
| `branching` | `bisect`, `earliest` or `conflict` (branch over a cover at an overloaded time/resource pair). |
| `descending` | If true, test the deadline one unit below the current makespan. If false, bisect the incumbent/bound interval. |

## Results (15 s, one thread, 1 December 2026)

Every engine gets the same 256-trial `justify` prepass, which closes a case
when its schedule meets the structural bound. The scheduler then searches
deadlines with overload-cover branching (`branching="conflict"`,
`descending=False`, the index heuristic from the prepass schedule). HiGHS
1.16.0 and Gurobi 14.0.0 instead solve the time-indexed pulse MIP with the
prepass makespan as horizon. This compares a dedicated scheduler with generic
MIP solvers; the native MIP solver itself does not take part.

| Split | Family | Pairs | Proofs scheduler / HiGHS | PAR-2 s | Pairs | Proofs scheduler / Gurobi | PAR-2 s |
| --- | --- | ---: | ---: | ---: | ---: | ---: | ---: |
| held out (instances 7–10) | J30 | 192 | 172 / 154 | 3.46 / 6.47 | 191 | 172 / 160 | 3.32 / 5.29 |
| held out (instances 7–10) | J60 | 192 | 147 / 143 | 7.09 / 7.98 | 156 | 146 / 146 | 1.97 / 2.18 |
| all 960 | J30 | 480 | 429 / 387 | 3.42 / 6.43 | 476 | 429 / 404 | 3.19 / 5.05 |
| all 960 | J60 | 480 | 366 / 358 | 7.16 / 7.90 | 388 | 363 / 361 | 1.97 / 2.27 |

PAR-2 charges twice the cap for every case without a proof. The Gurobi pairs
leave out the models that its size-limited license refused (4 J30, 92 J60).
The held-out split was not used to tune the profile; the full set includes the
tuning instances 1–6. Bootstrap intervals over the 48 parameter groups are in
the two summary files. On J60 against Gurobi the PAR-2 ratio is 0.90 with an
interval that crosses 1, so that pair is inconclusive.

`results/` holds the race records (`hold15.jsonl.gz` for the held-out split,
`additional15.jsonl.gz` for the other 576 instances, one record per instance
and engine with the checked schedule) and the summaries. `check_results.py`
replays every schedule and proof against the original instances and the
published references and recomputes the counts above.

### J60 with pair branching and an adaptive prepass

`disjunctive_pairs` (now on by default) branches on both orders of two
overlapping activities that cannot run together on a resource. The adaptive
prepass gives every engine a second, 4,096-list schedule search when the first
schedule is one or two units above the structural bound; both passes are
charged to the same 15 s. A contributed three-repeat comparison on the J60
held-out instances ([log](results/j60-adaptive-pairs-log.md)):

| Pipeline, adaptive prepass | Pairs | Proofs per repeat | Reference proofs per repeat | PAR-2 ratio [95%] |
| --- | ---: | ---: | ---: | --- |
| pair branching / previous scheduler | 192 | 155 | 148 | 0.850 [0.663–0.982] |
| pair branching / HiGHS | 192 | 155 | 144 | 0.753 [0.550–0.905] |
| pair branching / Gurobi (license-accepted) | 156 | 148 | 146 | 0.738 [0.237–0.960] |

All three repeats gave the same proof counts. The adaptive prepass alone added
one native proof (`j6010_7`); pair branching added seven. Against Gurobi the
proof-rate interval reaches zero, and without the four instances inspected
before the run both prove 144 of 152. `results/j60-adaptive-pairs15.jsonl.gz`
is a one-repeat check of the same profile on the merged code (scheduler 155,
HiGHS 145, Gurobi 146 of 156) and replays with `check_results.py`.

On all 960 instances (15 s, scheduler only, a 2-vCPU host, parsed and
audited with `benchmarks/scheduling/psplib.py`), pair branching with the adaptive prepass
proved 468 J30 and 384 J60 instances against 434 and 366 without them, with
no lost proof. Pair branching alone accounts for 51 of the 52 new proofs.

To rerun the J60 comparison, generate one profile per tag:

```sh
for profile in fixed adaptive adaptive-pairs; do
    python3 benchmarks/psplib/run.py --data benchmarks/scheduling/data \
        --output /tmp/psplib-j60 --split holdout --j60-profile "$profile" --tag "$profile"
    python3 benchmarks/psplib/check_results.py --data benchmarks/scheduling/data \
        "/tmp/psplib-j60/$profile.jsonl"
done
```

`fixed` is the race profile above; `adaptive` adds the second prepass for all
engines and `adaptive-pairs` also turns on pair branching in the scheduler.
The records add the first and final prepass makespans (`pre256`, `prebest`),
the structural bound (`prelb`), whether the second pass ran (`trigger`) and
its time (`extra_sec`).

## Reproduce the benchmark

The PSPLIB data are not part of the repository. Download them with the pinned
script of the MIP benchmark, then freeze them and run a split. Install an
LP-IP-craft wheel built from this source. For the references, install NumPy,
SciPy, HiGHS 1.16.0 and Gurobi 14.0.0 as applicable, with a Gurobi license for
the model sizes you intend to run.

```sh
python3 benchmarks/scheduling/fetch.py
python3 benchmarks/psplib/run.py --data benchmarks/scheduling/data \
    --output /tmp/psplib-run --split holdout --tag hold15 --cpus 0 1 2 3
python3 benchmarks/psplib/check_results.py --data benchmarks/scheduling/data \
    /tmp/psplib-run/hold15.jsonl
python3 -m unittest discover -s benchmarks/psplib -p test_model.py
```

`--split` generates the race jobs (`holdout`: instances 7–10 of every
parameter group, `tuning`: 1–6, `all`); `--arms` restricts the engines and
`--cap` sets the limit. `--source DIR` instead freezes from the two ZIPs and
two merged JSON files of the original experiment, and `--jobs FILE` runs a
job list. Records of an interrupted run are reused per tag.

For individual jobs set `name` (for example `j3026_1`), `arm` (`native`,
`highs`, `gurobi`, or `schedule`), `track` (`mip` measures the solver call,
`end` charges the entire scheduling pipeline), `formulation` (`pulse`,
`strong` cumulative pulse, or `step` cumulative step variables), `mode`
(`cold`, `warm`, or `lp`), and `cap` in seconds. An optional `settings` object
sets backend options. An optional `shared_prepass` object runs the same
scheduling heuristic in front of each engine, using the checked schedule to
set the horizon and issuing a fast proof when the structural bound closes. An
explicit `feed_prepass` additionally passes the schedule as a MIP start. The
`warm` arm supplies a checked externally constructed candidate.

To compare an identical MIP, use the same formulation and horizon recipe
with the same warm start and confirm the input hashes stored in the results.
For comparisons from `.sm` bytes, use the same `shared_prepass` settings and
charge parsing, the prepass, model generation where needed, solving and the
final schedule check. Numerical solver optima are checked at tolerance
against the original model and reference results. Integer scheduling
witnesses are checked without tolerances. [PSPLIB single-mode data](https://www.om-db.wi.tum.de/psplib/getdata.php?mode=sm)
