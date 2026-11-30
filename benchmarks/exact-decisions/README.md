# Exact checks of single search decisions

The [SciPy oracle](../gtoc12/validate_proofs.py) checks the final status,
objective and bound of each solve. A wrong fixing or prune can still leave
the final optimum unchanged when another branch attains it. This directory
checks individual decisions instead, against exact rational solves with
SCIP 10.1 and checked VIPR certificates.

For each decision the native solver records three things:
- the region of the search space it discarded;
- the box its proof covered;
- the incumbent value `U` it compared with.

Exact SCIP then solves the discarded region with the original rows and
objective. The decision is accepted if the region has no feasible point, or
if its exact optimum `z*` is not below `U`.

## Result

All 51 decisions captured in nine runs on four frozen models are sound.

| Decision | Checked | Sound | Sound, tie (`z* = U`) | No feasible point | Smallest claimed margin `b − U` |
| --- | ---: | ---: | ---: | ---: | --- |
| Reduced-cost fixing | 29 | 26 | 0 | 3 | 0.636 (A, root, 8th fixing of the call) |
| Probe fixing | 4 | 3 | 0 | 1 | 0.517 (B, depth 1) |
| Child pruned by its probe bound | 11 | 6 | 0 | 5 | 0.126 (C) |
| Cutoff in the simplex (`dual_cutoff_interval`) | 1 | 1 | 0 | 0 | 1.000 (C, depth 1) |
| Cutoff after the LP optimum (`safe_node_pruning`) | 2 | 2 | 0 | 0 | 0.143 (C) |
| Default bound prune, objective lattice | 4 | 0 | 4 | 0 | 0 (D) |

Other checks:
- **Proofs and bounds.** Every proof box matches the region the search removed, or contains it. No claimed bound exceeds the exact optimum of its proof box. Every recorded `U` is at least the model's exact optimum.
- **Certificates.** Every region has a VIPR certificate that `viprchk` accepts: 63 regions in all, covering 51 decisions, 2 controls and 4 full models. Before each check, the problem stated in the certificate was compared with the region in rational arithmetic.
- **Controls.** Two regions known to contain the optimum are reported `refuted`, each with a witness rechecked in rationals:
  - the kept side of a probe fixing, submitted as if it had been discarded;
  - the whole node box at that fixing.
- **Tampered records.** Three tampered copies of real records all fail the structural check:
  - a fixing applied at the other end of its column;
  - a widened proof box;
  - a probe fixing that keeps the wrong side.

### The models

| Model | Columns (binary, integer, continuous) | Rows | Exact optimum | Runs |
| --- | --- | ---: | --- | --- |
| A, seed 27 | 14 (10, 2, 2) | 8 | −54/11 | `gtoc12` profile, feasible and optimal start |
| B, seed 44 | 17 (14, 1, 2) | 11 | −29/12 | `gtoc12`, both starts |
| C, seed 59 | 21 (16, 1, 4) | 12 | −309/8 | `gtoc12`, both starts |
| D, seed 25 | 14 (13, 1, 0) | 7 | 2 | default options, both starts; `gtoc12`, feasible start |

Each model's exact optimum was compared with two other solvers:
- **SciPy.** SciPy's MILP solver agreed within its tolerance.
- **The native solver.** It returned the same optimum, within 2e-14.

### Notes

- **Mixed models.** On A, B and C, the incumbent recorded by the native solver is not exactly feasible: the point exceeds one knapsack row by about 1e-16.
  - This is by design. On mixed models the certified incumbent is an exact rational witness (`witness.rs`), and `U` is an upper bound on that witness's objective. The stored `f64` values are only a rounding of the witness.
  - The checks therefore compare with `U`, not with the stored point's objective. Every rule discards a region only after proving a bound `b ≥ U`, so a region with `z* < U` would contradict its proof.
- **Model D.** Model D has integer costs and no continuous columns, so the default search rounds bounds up to the integer lattice. All four lattice prunes discard a node whose exact optimum equals the incumbent. The rules compare with `≥`, which allows this.
- **Working rows.** Most node LPs had up to 5 more rows than the frozen model, from root cuts. The exact checks use the original rows only, so they cover those cuts as well.
- **Not checked.**
  - Prunes taken when a node is popped from the queue, which use the parent's bound.
  - Domain propagation inside a node.
  - Root reductions made before the search, which are already part of every recorded node box.

## Reproducing

```sh
# 1. A local wheel with decision capture (never published).
maturin build --release --locked --features decision-capture -o /tmp/wheels
pip install --force-reinstall --no-deps /tmp/wheels/lp_ip_craft-*.whl scipy

# 2. Capture: one JSON line per decision.
python capture.py run models/A.json --profile gtoc12 --start feasible \
    --out decisions/A-gtoc12-feasible.jsonl      # likewise for the other runs

# 3. Exact SCIP: build once, then solve every region (two passes, because
#    the controls need the full models' optima).
bash generator/build.sh /opt/exact-scip
S=/opt/exact-scip/build/scip/bin/scip V=/opt/exact-scip/build/vipr/viprchk
python verify.py regions > /tmp/regions.json
python generator/exact_scip.py /tmp/regions.json --scip $S --viprchk $V --out fixtures/regions.json
python verify.py regions > /tmp/regions.json
python generator/exact_scip.py /tmp/regions.json --scip $S --viprchk $V --out fixtures/regions.json

# 4. Verdicts (pure Python; this step also runs in CI).
python verify.py report --check --json results.json
```

Reruns of steps 1 and 2 reproduce the committed decision files byte for byte.

## Files

| Path | Contents |
| --- | --- |
| `models/*.json` | The four frozen models. Every number is an integer or a multiple of 1/4 (1/2 for big-M coefficients). `*-optimal-start.json` holds the SciPy optimum used as the optimal start. |
| `models.py` | The generator: the structure of `validate_proofs.py`, made smaller and with dyadic data. |
| `capture.py` | Runs the solver with `LPIP_DECISION_FILE` set. It fails unless the records describe one search over the model's own columns. |
| `decisions/*.jsonl` | The records: `search`, `fixings`, `probe_prune` and `cutoff`. Doubles are written as IEEE-754 bit patterns in hexadecimal. |
| `verify.py` | Structural checks, the regions to solve, the verdicts, the controls and the tampered-record tests. |
| `exact.py` | Rational helpers and the MPS writer (exact decimals). |
| `generator/` | `build.sh` and `lock.json` for the pinned SCIP 10.1.0, SoPlex 8.1.0, PaPILO 3.0.2 and VIPR build, and `exact_scip.py`. |
| `fixtures/regions.json` | SCIP's exact status, bounds and rational solution for each region, with its certificate check. |
| `results.json` | Per-decision verdicts, margins and flags. |

**Capture feature.** The capture code is behind the `decision-capture` feature of `lp-ip-craft-native`, which the Python crate forwards. Normal builds, the published wheels and crates, and the job worker contain none of it.

**Dependencies.** SCIP, GMP, MPFR and Boost are needed only by the generator. LP-IP-craft never links them.
