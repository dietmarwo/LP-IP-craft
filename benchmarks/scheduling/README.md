# PSPLIB scheduling benchmark

The 20 size-eligible single-mode J30/J60 cases of the Gurobi comparison of
30 November 2026 ("Five LP-IP-craft benchmarks against Gurobi", test 3), as
time-indexed MILPs. `psplib.py` rebuilds every case with the comparison's
rows × columns, and an independent checker audits every claimed proof.
The dedicated project scheduler `lp_ip_craft.rcpsp` runs on all 960
instances in [`benchmarks/psplib`](../psplib/README.md), which uses the data
downloaded here.

## Data

The PSPLIB files are not in this repository. `fetch.py` downloads them from
[PSPLIB](https://www.om-db.wi.tum.de/psplib/getdata.php?mode=sm) and checks
pinned SHA-256s:

```sh
python fetch.py                    # download into data/ (git-ignored), with the solution tables
python fetch.py --from ~/Downloads # or use files downloaded by hand
python psplib.py check             # sizes and horizons of all 21 cases
```

- The two instance archives must match their pins. A repackaged archive is
  accepted, with a warning, only if the 21 benchmark instances inside match
  their own pins.
- PSPLIB updates its J60 tables when new results come in. A changed table is
  accepted, with a warning, while it gives the same reference values for the
  21 cases (`psplib.CASES`); otherwise `fetch.py` stops.
- `j6041_3` (673 × 4,516) is built but not run: it exceeds Gurobi's
  size-limited license, and its optimum is open (89 to 98).

## Model and protocol

- One binary per job and start time in the job's window, from its
  precedence earliest start to `H` minus its longest remaining path; one
  exactly-one row per job; one row per precedence arc,
  `Σ t·x[j,t] − Σ t·x[i,t] ≥ d_i`; one capacity row per resource and period
  with a possible user; minimize the sink's start.
- `H` is the best makespan of serial schedules from two priority rules and 32
  seeded random priorities.
- 15 s, one thread, zero requested gaps, tolerances of 1e-7, cold starts,
  three runs per case. A run is a proof only if the solver reports optimal,
  the decoded schedule passes the precedence and resource check, its makespan
  equals the published optimum and the bound agrees.

```sh
python run.py --arm native --runs 3 > native.jsonl
python run.py --arm native --options '{"group_conflict_cuts": true}'
python run.py --arm gurobi            # gurobipy; the size-limited license covers these
python run.py --arm highs
```

## Results

1 December 2026, one cloud CPU (Linux x86_64). Cells give proofs out of three
and the median time of the proofs, or, without a proof, `[bound, makespan]`
of the first run (`–`: no incumbent). Native node counts are deterministic,
so the three runs differ only in time. Raw results are in `results/`.

| Case | Rows × columns | Optimum | Gurobi 14.0.0 | HiGHS 1.16.0 | LP-IP-craft 0.34.0 | this branch | branch + cuts |
| --- | ---: | ---: | --- | --- | --- | --- | --- |
| `j301_3` | 258 × 481 | 47 | 3/3, 0.01 s | 3/3, 0.04 s | 3/3, 0.02 s | 3/3, 0.01 s | 3/3, 0.02 s |
| `j306_3` | 284 × 390 | 48 | 3/3, 0.25 s | 3/3, 0.47 s | 0/3 [45, –] | 0/3 [45, –] | 0/3 [45, –] |
| `j3011_3` | 404 × 727 | 81 | 3/3, 0.04 s | 3/3, 0.12 s | 3/3, 0.06 s | 3/3, 0.06 s | 0/3 [81, –] |
| `j3016_3` | 224 × 135 | 36 | 3/3, 0.00 s | 3/3, 0.02 s | 3/3, 0.01 s | 3/3, 0.01 s | 3/3, 0.01 s |
| `j3017_3` | 276 × 319 | 60 | 3/3, 0.00 s | 3/3, 0.02 s | 3/3, 0.01 s | 3/3, 0.01 s | 3/3, 0.01 s |
| `j3022_3` | 334 × 427 | 63 | 3/3, 0.02 s | 3/3, 0.06 s | 3/3, 0.02 s | 3/3, 0.01 s | 3/3, 0.04 s |
| `j3027_3` | 330 × 390 | 60 | 3/3, 0.02 s | 3/3, 0.05 s | 3/3, 0.02 s | 3/3, 0.03 s | 3/3, 0.04 s |
| `j3032_3` | 318 × 277 | 57 | 3/3, 0.02 s | 3/3, 0.05 s | 3/3, 0.02 s | 3/3, 0.01 s | 3/3, 0.03 s |
| `j3033_3` | 306 × 570 | 55 | 3/3, 0.03 s | 3/3, 0.85 s | 0/3 [45, –] | 0/3 [50, –] | 0/3 [48, –] |
| `j3038_3` | 329 × 467 | 59 | 3/3, 0.12 s | 3/3, 0.37 s | 0/3 [55, –] | 0/3 [55, –] | 0/3 [58, 60] |
| `j3043_3` | 348 × 475 | 57 | 3/3, 0.71 s | 3/3, 3.71 s | 3× failure | 0/3 [55, –] | 0/3 [55, –] |
| `j3048_3` | 300 × 220 | 50 | 3/3, 0.01 s | 3/3, 0.04 s | 3/3, 0.01 s | 3/3, 0.01 s | 3/3, 0.01 s |
| `j601_3` | 425 × 1,288 | 68 | 3/3, 0.14 s | 3/3, 0.98 s | 0/3 [68, –] | 0/3 [68, –] | 0/3 [68, –] |
| `j606_3` | 451 × 1,298 | 72 | 3/3, 0.18 s | 3/3, 0.18 s | 0/3 [72, –] | 0/3 [72, –] | 0/3 [72, –] |
| `j6011_3` | 459 × 1,176 | 76 | 3/3, 0.08 s | 3/3, 0.14 s | 3/3, 0.09 s | 0/3 [76, –] | 0/3 [76, –] |
| `j6016_3` | 367 × 714 | 53 | 3/3, 0.06 s | 3/3, 0.10 s | 3/3, 0.06 s | 3/3, 0.05 s | 3/3, 0.06 s |
| `j6017_3` | 543 × 1,981 | 89 | 3/3, 1.29 s | 0/3 [85, 89] | 3× failure | 0/3 [80, –] | 0/3 [81, –] |
| `j6022_3` | 466 × 1,110 | 70 | 3/3, 0.23 s | 3/3, 2.67 s | 3× failure | 0/3 [70, –] | 0/3 [70, –] |
| `j6027_3` | 478 × 1,233 | 76 | 3/3, 0.08 s | 3/3, 0.18 s | 0/3 [none, –] | 0/3 [76, –] | 0/3 [76, –] |
| `j6032_3` | 514 × 1,046 | 85 | 3/3, 0.10 s | 3/3, 0.21 s | 3/3, 0.14 s | 3/3, 0.07 s | 3/3, 0.09 s |
| **Proofs** | | | **60/60** | **57/60** | **33/60**, 9 failures | **30/60** | **27/60** |

**What the numbers say**

- **No numerical failures.** 0.34.0 ended 9 of 60 runs with
  `numerical_failure`: its dual simplex drifted on these fully degenerate LPs
  and hit the pivot guard. The fixes in this round remove all of them, and
  the LP relaxations of the 20 cases solve in at most 0.03 s. That of
  `j6041_3` still needs more than 30 s (HiGHS's dual simplex: 2–4 s).
- **Fewer proofs than 0.34.0.** `j6011_3` (and with the cuts `j3011_3`) is no
  longer proved: in both the bound equals the optimum at the root and only an
  incumbent is missing, and which dive finds one changes with the LP vertex.
- **Incumbents are the bottleneck.** In all 10 misses of this branch the
  search has no feasible schedule after 15 s, and in 5 of them the bound
  already equals the optimum (`j601_3`, `j606_3`, `j6011_3`, `j6022_3`,
  `j6027_3`). The existing heuristics (`feasibility_jump`, `root_heuristics`,
  `grouped_heuristics`) find none of these schedules.
- **Group conflict cuts raise bounds but prove nothing more.** With
  `group_conflict_cuts` the bounds of `j3038_3` (55 → 58), `j6017_3` (80 →
  81) improve, but `j3033_3` ends lower (50 → 48) and `j3011_3` loses its
  incumbent. So the option stays off by default.

## Checks of the cuts

- `validate_conflicts.py`: random models with exactly-one groups, linking
  rows (direct and through dates, with ties) and three-group rows; native
  optima with the cuts, from cold and optimal starts, against exact
  enumeration. 2,000 models pass; CI runs 300.
- `check_cuts.py` (needs a `decision-capture` build and exact SCIP from
  `../exact-decisions/generator/build.sh`): every root cut of `j301_3`,
  `j306_3` and `j3038_3` — 414 cuts — is certified pairwise on the original
  rows and by an exact SCIP maximization of its left-hand side, which is 1 in
  every case (`results/cut-check.json`).

## Files

| File | Contents |
| --- | --- |
| `fetch.py` | Download and SHA-256 checks of the PSPLIB files |
| `psplib.py` | Parser, serial schedules, model builder, schedule checker |
| `run.py` | Native, Gurobi and HiGHS arms with the proof audit |
| `validate_conflicts.py` | Exact random oracle for `group_conflict_cuts` |
| `check_cuts.py` | Exact SCIP check of captured cuts |
| `results/` | The runs behind the table and the cut check |
