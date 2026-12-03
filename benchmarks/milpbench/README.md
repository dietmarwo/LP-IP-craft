# MILPBench and project benchmarks

A contributed round, December 2026, compared LP-IP-craft 0.34.0 plus this
round's changes with HiGHS 1.16.0 and Gurobi 14.0.0 (the size-limited
license that ships with `gurobipy`). Every timed solve used one thread on an
AMD EPYC 9V45 and a 15 s cap, unless a row says otherwise. Solve statuses
are numerical findings under the stated tolerances.

The round changed two kinds of code:

- **The solver** (this repository): a multiple subset sum presolve that runs
  by default, and the opt-in options `integral_slack_reduction`,
  `weighted_stock_search`, `large_rational_witness`, `lot_sizing_cut_limit`,
  `lot_sizing_zero_dual_limit` and `one_sided_shrink_first`. The
  `HEM_knapsack`, `HEM_mik`, `vpm2` and lot-sizing results below come from
  these and can be reproduced here.
- **Application drivers outside the repository**: Python and Rust programs
  for fixed-charge networks (`fc.data`), transportation and unit commitment
  that build their own formulations, starts and cuts and call the solver.
  Their results are in the contributed report, linked below; their code and
  raw records are only in the evidence archive.

## MILPBench scorecard

The four collections are the priority families of the
[MILPBench catalog](https://github.com/thuiar/MILPBench/tree/9379501f1edee74ee323489e2846b9e172823ff9)
at revision `9379501f`: 10,142 original LP files. A proof counts when the
returned point passes the original-model check and the bound closes the gap
within the 15 s end-to-end budget. Gurobi's license refused the 15 large
`n370*` transportation models.

| Collection | Inputs | Native proofs | HiGHS | Gurobi / eligible | Source of the native result |
|---|---:|---:|---:|---:|---|
| `HEM_knapsack` | 10,000 | 10,000 | 10,000 | 10,000 / 10,000 | Solver default: multiple subset sum presolve. 9,996 optima and 4 infeasible. Medians 0.56 ms native, 360 ms HiGHS, 12.1 ms Gurobi |
| `HEM_mik` | 90 | 90 | 90 | 90 / 90 | Solver option `integral_slack_reduction`. Medians 0.023 s native, 2.36 s HiGHS, 0.15 s Gurobi |
| `fc.data` | 20 | 20 | 20 | 20 / 20 | External network driver (see below) |
| Transportation | 32 | 15 | 15 | 15 / 17 | External transportation driver |

Stock native 0.34.0 proved none of the 90 `HEM_mik` models (all timed out)
and none of the 20 `fc.data` models. Its knapsack baseline was sampled, not
rerun on all 10,000 inputs. On the first ten knapsack models of the subset
below, main without this round's presolve proved none in 15 s: its bound
already equalled the optimum, but its incumbents stayed 2.5–6.6 % below it.

**Read the network and transportation rows with care.**

- *Proof time.* HiGHS proved 18 of the 20 common `fc.data` cases faster and
  9 of the 15 common transportation cases.
- *How the last two networks count.* The report counts `fc.60.20.1` and
  `fc.60.20.4` as proofs although the driver returned a gap-limit and a
  time-limit status; in both, the raw native lower bound equalled the
  checked integer cost within 15 s. The report's own follow-up section still
  describes the 18-proof run as the one behind the top table.
- *Bounds.* On the 15 large transportation models native returned cheaper
  plans than HiGHS, but HiGHS had the stronger lower bound on ten of them.

### Project benchmarks

| Benchmark | Native | HiGHS | Gurobi | Where |
|---|---|---|---|---|
| MIPLIB 3 `vpm2`, cold / warm | 13.75 proved 10/10 and 10/10, medians 0.79 / 0.73 s | 1.45 / 3.26 s | 0.14 / 0.16 s | Solver, `weighted_stock_search` |
| `pp08a` / `pp08aCUTS` / `set1ch` | 10/10 each, medians 0.310 / 0.300 / 0.086 s | 1.108 / 0.980 / 0.302 s | 0.399 / 0.213 / 0.074 s | Solver, `test2.py` profiles `*-retain` |
| RTS-GMLC unit commitment, 12 h | 10/10 proofs, median 3.23 s | 10/10, 4.96 s | refused (size) | External UC driver |
| RTS-GMLC 48 h, one 30 s call | cost / bound 1,243,706.67 / 1,226,351.62 | 1,243,863.82 / 1,225,990.69 | refused | External UC driver |
| RTS-GMLC 24 h, held-out February | 1,270,392.70 / 1,254,086.42 | 1,262,859.24 / 1,254,917.99 | refused | External UC driver; both native endpoints trail |
| GTOC12 seeds 12 and 37 | 0.748 / 1.986 s | 4.322 / 6.664 s | 0.619 / 1.116 s | Regression control |

The UC rows report a feasible cost and a safe lower bound, not optimality.
The lot-sizing profiles are tuned on these three models.

## What the solver changes do

- **Multiple subset sum presolve (default).** A cold maximization MIP whose
  binary columns form a complete item × bin assignment, each item row
  `≤ 1` and each bin row charging exactly the column's objective weight, gets
  an upper bound from the best reachable fill of each bin on its own. A
  packing that attains the sum and passes the original-model check closes
  the solve at the root. Otherwise the bound goes to the general search.
  Unrecognized models pass through unchanged. A maximization MIP with a row
  whose upper bound is below zero while its activity cannot be negative is
  reported infeasible directly; this closes the four infeasible knapsacks.
- **`integral_slack_reduction`.** A cold serial minimization model with a
  bounded common continuous sum, one local binary and one local integer
  slack per row and shared integers with nonnegative effects. Each row's
  local cost is tabulated by required slack level; a shared integer is fixed
  at zero only if its price plus the least cost increase it causes in every
  row is nonnegative. The common sum is then enumerated at integer values.
  The point is checked on the original model and must reach the proved value.
- **`weighted_stock_search`.** Branch-and-price over binary openings of
  bounded production-stock chains with shared time capacities. Every node
  bound is an exact integer pricing of all chains at nonnegative capacity
  prices; incumbents are checked original-model points with a rational
  witness.
- **Lot-sizing retention.** `lot_sizing_cut_limit` sets interval cuts per
  round; `lot_sizing_zero_dual_limit` drops tight zero-price root cuts beyond
  the given number of shortest ones; `one_sided_shrink_first` tries slightly
  shrunken prices first.
- **`large_rational_witness`** raises the input ceiling of the sparse exact
  incumbent check to 131,072 rows plus columns and 262,144 nonzeros.
- **Smaller changes.** With `mixed_lattice_pruning`, the in-simplex cutoff
  (`dual_cutoff_interval`) and the `safe_node_pruning` screen also round to
  the objective lattice. With `dive_node_limit`, a child returned to the queue
  keeps its parent's basis.

[docs/api.md](../../docs/api.md) has the contracts.

## Reproduce

The MILPBench archives are on Google Drive. `run.py fetch` downloads them
and checks the pinned size and SHA-256; nothing is extracted into the
repository. `run.py solve` reads the LP members from the archive, checks each
against the committed manifest and compares with the committed scorecard.

```sh
python -m pip install ".[test]" "highspy==1.16.0"
python benchmarks/milpbench/run.py fetch /tmp/milpbench HEM_knapsack HEM_mik
python benchmarks/milpbench/run.py solve /tmp/milpbench/HEM_knapsack.zip > knapsack.jsonl
python benchmarks/milpbench/run.py solve /tmp/milpbench/HEM_mik.zip --arms native highs > mik.jsonl
python benchmarks/milpbench/run.py summary knapsack.jsonl mik.jsonl
```

`wall` includes HiGHS's LP reader, so it is much larger than the campaign's
end-to-end times, which used a dedicated reader; `solve_seconds` is the
solve call alone. The MILPBench Git repository itself holds 200 of the
knapsack inputs byte for byte (`Baseline Library/GNN_MILP/Code/instances/knapsack`);
`run.py solve` also accepts a folder of `.lp` files.
For both solvers, an optimal result counts as a proof only if its candidate
passes the original LP rows, bounds and integrality check.

Use the fixed-charge permutation mode to compare generic profiles on the
same set of three column orders. Both solvers receive the permuted sparse
model. Each result records its order seed and hash. With all three orders
present for the same members, `summary` reports the median proof count and
shifted geometric mean over the three panels.

```sh
python benchmarks/milpbench/run.py solve /tmp/milpbench/fc.data.zip \
    --arms native highs --seconds 60 --generic --fc-permutations \
    --native-profile benchmarks/generic/profiles/retained_root.json > fc-orders.jsonl
python benchmarks/milpbench/run.py summary fc-orders.jsonl
```

Use `--generic` on `HEM_mik` to measure a profile with the integral-slack
reduction disabled. The usual driver enables that reduction on this family.

```sh
MIPLIB3=/path/to/Data-Miplib3   # coin-or-tools/Data-Miplib3 at 36c786b3
python benchmarks/gurobi-gap/test2.py --data "$MIPLIB3" --cases pp08a --arms interval-mir-20-retain highs --seconds 15 --repeats 10 --end-to-end
python benchmarks/gurobi-gap/test2.py --data "$MIPLIB3" --cases pp08aCUTS --arms interval-mir-12-retain highs --seconds 15 --repeats 10 --end-to-end
python benchmarks/gurobi-gap/test2.py --data "$MIPLIB3" --cases set1ch --arms interval-gmi2-retain highs --seconds 15 --repeats 10 --end-to-end
```

For `vpm2`, solve the MIPLIB 3 MPS with `weighted_stock_search=True`.

`validate_structural.py` checks the subset sum presolve and
`integral_slack_reduction` against HiGHS on random models and near misses
that must not be claimed. CI runs both families.

```sh
python benchmarks/milpbench/validate_structural.py subset --cases 400 --seed 1
python benchmarks/milpbench/validate_structural.py slack --cases 300 --seed 1
```

## Integration checks

Rerun for this merge on a 2-core cloud machine, about 1.4–1.7× slower than the
contributor's EPYC (one process at a time, no CPU pinning):

| Check | Result |
|---|---|
| 200 `HEM_knapsack` inputs from the MILPBench Git repository, hashes matched against the manifest | 200/200 closed by the presolve at the scorecard optimum; solve call median 0.25 ms. On 40 of them HiGHS needed a median 0.51 s |
| `vpm2`, `weighted_stock_search` | 13.75 proved in 1.04–1.28 s, 925 nodes (3 runs; HiGHS 2.39 s; stock native: 15 s limit at 14.5 / 12.49) |
| `vpm2`, rows and columns permuted, 8 cost perturbations | 7 proved at the HiGHS optimum; one ends `numerical_failure` with incumbent and bound both equal to the HiGHS optimum |
| Lot-sizing `*-retain` profiles | Nodes 1,334 / 898 / 200 and pivots 15,311 / 13,143 / 2,561, as recorded; 0.43–0.47 / 0.48–0.51 / 0.14–0.15 s |
| `validate_structural.py` | 0 wrong on subset seeds 1–3 (1,400 models) and slack seeds 1–3 (1,500 models). Two deliberately broken builds were caught: a recognizer that ignores the objective weight (5 wrong in 400) and a dominance test that is skipped (52 wrong in 300) |
| Default path | GTOC12 80001–80006 with the suggestions profile, cold and warm: identical nodes, pivots, scores and bounds to main. The Test 2 profiles keep 1,647 / 867 / 194 nodes; the Test 4 proof keeps 95 nodes |
| Same knapsack models on main | 0/10 proved in 15 s |

## Files

- `run.py`, `validate_structural.py`: fetch, solve and oracle.
- `results/knapsack-scorecard.csv.gz`, `results/mixed-scorecard.csv`: the
  contributed per-model scorecards (native, HiGHS, Gurobi).
- `results/*-members.jsonl.gz`: SHA-256 and shape of every archive member.
- `results/report.md`: the contributed final report. Paths such as
  `campaign/review/...` refer to the evidence archive, which is not
  committed. `results/execution-log.md`, `results/follow-up.md` and
  `results/ten-iterations/` are its logs and plans; `results/lotsizing.md`
  and `results/vpm2.md` the two solver-side campaign summaries.
- `results/evidence-SHA256SUMS`: the checksums of all 2,869 files of the
  evidence archive `LP-IP-craft-MILPBench-patch-and-evidence.zip`.

The benchmark inputs are MILPBench data (Apache-2.0, see the catalog) and
MIPLIB 3; no input file is committed.
