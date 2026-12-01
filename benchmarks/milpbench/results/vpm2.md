# vpm2 weighted stock-chain search

The opt-in Rust search proved **13.75 in 10/10 cold runs and 10/10 warm runs** on the original `vpm2` MPS. The median end-to-end times were **0.791 s cold and 0.729 s warm**. It beat stock HiGHS in all 20 matched comparisons. Gurobi remained faster in all 20. `weighted_stock_search=True` is available through the native Rust and Python options. The default is `false`.

## Matched performance

| Start | Solver | Audited proofs | Median s | Range s | Mean PAR-2 s | Nodes per run |
|---|---|---:|---:|---:|---:|---:|
| Cold | Native weighted stock | 10/10 | 0.791 | 0.717–1.033 | 0.838 | 925 |
| Cold | HiGHS | 10/10 | 1.446 | 1.348–1.751 | 1.502 | 106 |
| Cold | Gurobi | 10/10 | 0.137 | 0.134–0.193 | 0.149 | 399 |
| Common warm point | Native weighted stock | 10/10 | 0.729 | 0.627–1.565 | 0.826 | 969 |
| Common warm point | HiGHS | 10/10 | 3.259 | 3.123–3.526 | 3.303 | 857 |
| Common warm point | Gurobi | 10/10 | 0.156 | 0.146–0.210 | 0.165 | 267 |

The median paired native-to-HiGHS time ratios were 0.557 cold and 0.222 warm. The paired percentile-bootstrap 95% intervals were 0.522–0.602 and 0.195–0.273. The corresponding native-to-Gurobi ratios were 5.64 and 4.44, with intervals of 5.33–5.88 and 4.19–5.26. The repetitions measure timing variation on this input. The disproportionately slow warm run completed correctly and is included in the full range and PAR-2.

Every arm used a fresh process pinned to CPU 3 and one solver thread. The 15 s clock started at original MPS read and included model preparation, solving and result retrieval. The independent numeric audit was timed separately at 1e-7 row, bound and integrality tolerances. HiGHS 1.16.0 and Gurobi 14.0.0 used seed 0 and zero requested absolute and relative gaps. The reproducible warm point came from a separate HiGHS solve on this MPS. It passed an original-coordinate audit before admission, and native reconstructed a rational witness. The cold path received no start and built its first certified schedule from priced group patterns. The traced cold pilot reached 14.00 at node 97, then 13.75 at node 569. Native residuals were at most 1.14e-13 with integral openings. The final tables derive from `raw/confirmation.jsonl` and `raw/confirmation-summary.json`.

## Baseline and formulation screens

The pinned input has 234 rows, 378 columns and 917 coefficients, with 168 paid binary openings. The uncompressed SHA-256 is `55ca0b6caff042c42c5269045177351db828f066a94876e5885f626d02d5ffbc`. The common start SHA-256 is `ab4bdfa89cd0ed28efd6c32c2901fac387cb4076ca2501df780ee6753593d0f4`.

The original incidence graph is connected. Presolve disabled 60 rows. The component graph then had a 371-column, 174-active-row child holding all 168 paid binaries, plus seven rowless fixed stocks. The current archived solver retained both the known start and the dominant child's lower bound with decomposition enabled. At its default 100,000-node limit, decompose on/off each returned cold 14.50 / 12.39957 and warm 13.75 / 12.41068. The comparable work counts were 463,701 pivots cold and 364,506 warm in either decomposition arm. The warm serial run certified the input at its first LP. This identifies the dominant coupled search as the source of the gap. The original and presolved row maps are in `raw/component-map.json`. The CSR dump used an inert extra open continuous column to trigger the diagnostic capture and reproduced the 174-row, seven-singleton structure of the original patched run.

| Experiment | Measured outcome |
|---|---|
| Objective multiplied by four | The stock root bound rounded from 10.26904 to 10.50. |
| Conditional on/off flow limits | Root bound 11.25 after quarter-unit rounding. The limits use individual residual time and stock-window upper bounds. |
| Final-stock contraction and weighted interval rows | Root LP 11.89171, rounded to 12.00. One cold pilot reached 13.75 / 13.50 after 5 s. |
| Generic root GMI, MIR and flow-cover screen | Favorable variants reached 13.50 in 3 s. All 10 screened configurations missed the proof. |
| Independent group pricing | A resource-price screen found a safe 12.84577 bound with 64 generated patterns in 0.017 s. |
| Append seven priced support rows to generic MIP | Three 3 s arms ended at 13.00. The extra rows substantially increased LP work per node. |
| Branch-and-price prototype, primal master and shared pattern pool | Audited 13.75 cold in 1.748 s and warm in 1.484 s. The same warm prototype with lattice closure disabled hit its 5 s limit at a bound of 13.56667. Its corresponding lattice-enabled ablation proved 13.75 in 1.670 s. |
| Rust branch-and-price | Preserved the original MPS and improved both end-to-end time and proof coverage in the frozen comparisons. |

Pilot outputs include `raw/pilot-native.jsonl`, `raw/root-strengthening.jsonl`, `raw/pilot-strengthening.jsonl`, `raw/screen-cold.jsonl`, `raw/pricing-root.json`, `raw/screen-price-cold.jsonl`, `raw/branch-price-screen.jsonl`, `raw/screen-primal.jsonl` and `raw/lattice-ablation.jsonl`. The strengthening and Python branch-and-price programs are experimental runners. The promotion candidate is the Rust patch.

## Algorithm and bounds

The detector checks the original coefficients and complete row coverage. It identifies zero-cost nonnegative production columns, one binary opening per flow, a positive integral production rate in one stock balance, finite stock intervals, and capacity rows charging time plus opening overhead. It verifies that all opening prices are positive quarter-units and that every column has a bounded domain. It admits several groups linked by shared capacities. Original variable and row names are irrelevant to recognition.

For a fixed opening pattern, production can be reduced in each mode independently. Starting with the fixed initial stock, the lowest reachable stock after a period of demand $d$ is $\max(\ell,s_{\min}-d)$. Reachable stocks remain intervals, including when demand is negative. Under the box defined by any original feasible production point, the lowest final stock can thus be attained by reducing production. This preserves balances and never increases shared time. The search fixes that endpoint and uses stock-window upper bounds on individual production. A setup with implied zero production may be closed because every setup cost is positive and every resource coefficient is nonnegative.

The independent group relaxation rounds time overhead down and flow and shared capacity limits up using the exact stored binary64 coefficients. At fixed setup choices, converting to stock-output units leaves a network with integral supplies, capacities and stock bounds on the outward grid. An optimum of the corresponding resource-priced LP therefore has integral output on that grid. A sliding minimum computes the least cost at each stock using integer arithmetic. The restricted master selects prices and branch priorities. For any quantized nonnegative price vector $\lambda$, the true objective is bounded below by the independently minimized sum of setup costs and priced usage, minus $\lambda^T$ times the outward shared capacities. Pruning uses this integer calculation. The incumbent at 55 quarter-units can improve only at 54 or lower. A lower bound strictly above 54 in quarter-units closes the branch.

A feasible-looking pattern gets a fixed-opening LP on the original constraints and a checked original-model rational witness. Infeasible fixed-opening leaves require a safe Farkas margin. Any unverified terminal node is kept in the reported bound scope, and time and pivot limits preserve the best checked candidate. The Rust trace and final timing counters agreed on 1,437 master LPs, 2,362 price evaluations and 317 dispatch LPs cold. Warm work was 1,427 master LPs, 2,396 price evaluations and 214 dispatch LPs. The exact priced root bound was 12.84580 in both arms. The solver statuses are checked numerical results under the specified tolerances.

## Regression and transfer

| Control | Outcome |
|---|---|
| Permuted and anonymized original rows and columns | Native and Gurobi both proved 13.75. Native 1.012 s, Gurobi 0.243 s in one check. |
| Same permutation, 14 setup prices modified by deterministic quarter-unit steps | Native and Gurobi both proved the new optimum 14.00. Native 1.895 s, Gurobi 0.322 s in one check. |
| `vpm1` | The original balance-chain profile still proved 20 at root. With weighted stock search enabled it also proved 20 in one priced node. |
| `bell5` | The detector routed both arms to the same generic solver. Both 15 s arms found the checked Gurobi optimum 8,966,406.49152 and left the lower bound open at 8,965,434.52 and 8,965,451.51. One Gurobi run proved the value in 0.073 s. |
| Two independent binary components and a warm point | Both option states returned checked 5 and bound 1 at one node, and proved 5 when allowed to finish both components. |
| 64 generated two-group instances with different rates, stock demand, overhead and prices | All outcomes agreed with independent exact-fraction opening and dispatch enumeration. There were 26 infeasible and 38 optimal outcomes. |
| Native test suite | 152 Rust library tests passed, including exhaustive comparison of priced DP and all fixed-opening combinations on a two-period group, coupled model, node-zero warm retention, altered costs and malformed recognition controls. Rustfmt and Clippy with warnings denied passed. |

Records are in `raw/validation.jsonl`, `raw/bell5-control.jsonl`, `raw/separable-control.jsonl`, `raw/exact-controls.jsonl`, `raw/rust-native-lib.log` and `raw/clippy.log`. The `bell5` limits overran by 0.26–0.28 s under the cooperative baseline deadline. The single-run transfer times describe individual controls.

## Patch and replay

`vpm2-weighted-stock.patch` applies to tree `bfbfeb3afcaca9e78b478abd49077d7776fea5c4`, the eight-hour archive on upstream `7a4c4e3f51a3bb217105566e82fb1657d992c444`. The release confirmation extension SHA-256 is `0bd54eba7e12e5a8b88c2294e0355661db89efcfc3927ab9095d4e852c373aeb`. The AMD EPYC 9V45 environment used Rust 1.88.0 and Python 3.12.14. The benchmark scripts use the archive's MPS parser and the pinned release binding. `LPIP_BASE` may point to the unpacked archive source if the original workspace layout differs.

```bash
BIND=delivery source test4-8h/tools/env.sh
export PYTHONPATH="$PWD/campaign/vpm/bind:$PYTHONPATH"
python campaign/vpm/confirm.py --core 3 --output campaign/vpm/raw/replay.jsonl
python campaign/vpm/analyze.py campaign/vpm/raw/replay.jsonl
```

The remaining time difference to Gurobi is concentrated enough to profile the restricted masters and fixed-opening dispatch LPs next. A basis-preserving master update and faster proof work per visited node can be measured against the existing 925/969-node traces. Further transfer claims need larger and less regular stock chains, because the detector bounds the recognized shape and exact grid sizes.
