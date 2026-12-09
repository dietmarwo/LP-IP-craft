# LP-IP-craft warm node LP and presolve campaign log

9 December 2026

**Executed all 120 numbered trials, 60 in each track.** Warm screening
matched 240 of 240 candidate-control
search pairs. Presolve isolated the parallel-row kernel by comparing the
two kernels with the same recipe and pass cap. Of 120
comparisons, 117 matched on work and checked
outputs, 3 hit a wall cap, and
0 finished with different work or outputs.

The published 1.88× median compared different native and Rust runs over
the 59-pair integration panel. This campaign used the latest combined
patch and smaller, fixed-work node-LP cases. Ratios in this report apply
to these workloads and budgets.

## Warm screening

Each candidate and its same-binary control ran on neos18, p0548, lseu, repeated-rows
with one search thread, a 70-node cap and a 24,000-pivot cap. The
median compares per-model wall time per warm node LP. Matching requires
status, total and warm work, bound, objective, original candidate
feasibility and basis-reuse counters to agree. The plan spells out the
three configuration dimensions.

| Trial | Packet | Option cache | Extraction | Candidate/control median | Matched cases |
|---:|---:|---|---:|---:|---:|
| W01 | 0 | off | 0 | 1.127× | 4/4 |
| W02 | 0 | off | 1 | 1.032× | 4/4 |
| W03 | 0 | off | 2 | 0.988× | 4/4 |
| W04 | 0 | off | 3 | 0.987× | 4/4 |
| W05 | 0 | off | 4 | 0.975× | 4/4 |
| W06 | 0 | on | 0 | 1.009× | 4/4 |
| W07 | 0 | on | 1 | 0.960× | 4/4 |
| W08 | 0 | on | 2 | 0.961× | 4/4 |
| W09 | 0 | on | 3 | 0.967× | 4/4 |
| W10 | 0 | on | 4 | 1.001× | 4/4 |
| W11 | 1 | off | 0 | 1.033× | 4/4 |
| W12 | 1 | off | 1 | 1.006× | 4/4 |
| W13 | 1 | off | 2 | 1.040× | 4/4 |
| W14 | 1 | off | 3 | 1.024× | 4/4 |
| W15 | 1 | off | 4 | 1.028× | 4/4 |
| W16 | 1 | on | 0 | 0.934× | 4/4 |
| W17 | 1 | on | 1 | 0.985× | 4/4 |
| W18 | 1 | on | 2 | 0.993× | 4/4 |
| W19 | 1 | on | 3 | 0.997× | 4/4 |
| W20 | 1 | on | 4 | 0.991× | 4/4 |
| W21 | 2 | off | 0 | 1.030× | 4/4 |
| W22 | 2 | off | 1 | 1.032× | 4/4 |
| W23 | 2 | off | 2 | 0.987× | 4/4 |
| W24 | 2 | off | 3 | 0.917× | 4/4 |
| W25 | 2 | off | 4 | 0.943× | 4/4 |
| W26 | 2 | on | 0 | 0.984× | 4/4 |
| W27 | 2 | on | 1 | 1.011× | 4/4 |
| W28 | 2 | on | 2 | 0.953× | 4/4 |
| W29 | 2 | on | 3 | 0.957× | 4/4 |
| W30 | 2 | on | 4 | 0.994× | 4/4 |
| W31 | 3 | off | 0 | 1.005× | 4/4 |
| W32 | 3 | off | 1 | 0.964× | 4/4 |
| W33 | 3 | off | 2 | 0.994× | 4/4 |
| W34 | 3 | off | 3 | 0.984× | 4/4 |
| W35 | 3 | off | 4 | 1.019× | 4/4 |
| W36 | 3 | on | 0 | 1.074× | 4/4 |
| W37 | 3 | on | 1 | 0.967× | 4/4 |
| W38 | 3 | on | 2 | 1.025× | 4/4 |
| W39 | 3 | on | 3 | 0.977× | 4/4 |
| W40 | 3 | on | 4 | 0.973× | 4/4 |
| W41 | 4 | off | 0 | 0.994× | 4/4 |
| W42 | 4 | off | 1 | 1.016× | 4/4 |
| W43 | 4 | off | 2 | 0.996× | 4/4 |
| W44 | 4 | off | 3 | 0.961× | 4/4 |
| W45 | 4 | off | 4 | 1.014× | 4/4 |
| W46 | 4 | on | 0 | 1.003× | 4/4 |
| W47 | 4 | on | 1 | 0.989× | 4/4 |
| W48 | 4 | on | 2 | 1.046× | 4/4 |
| W49 | 4 | on | 3 | 0.924× | 4/4 |
| W50 | 4 | on | 4 | 1.065× | 4/4 |
| W51 | 5 | off | 0 | 0.916× | 4/4 |
| W52 | 5 | off | 1 | 1.028× | 4/4 |
| W53 | 5 | off | 2 | 1.159× | 4/4 |
| W54 | 5 | off | 3 | 0.996× | 4/4 |
| W55 | 5 | off | 4 | 0.987× | 4/4 |
| W56 | 5 | on | 0 | 1.010× | 4/4 |
| W57 | 5 | on | 1 | 0.998× | 4/4 |
| W58 | 5 | on | 2 | 1.012× | 4/4 |
| W59 | 5 | on | 3 | 0.983× | 4/4 |
| W60 | 5 | on | 4 | 1.066× | 4/4 |

## Warm confirmation through the branch-and-bound driver

The larger selector comparison used three rotated repetitions for W24,
W49, and W51. W49 was advanced after the comparison on the expanded
panel. The ordinary candidate build removes the selector and specializes
W49's packet reuse, sparse snapshot updates, cached options, reused basic
indices and direct tableau buffer.

| Model | W24/control | W49/control | W51/control |
|---|---:|---:|---:|
| egout | 1.076× | 1.033× | 1.046× |
| lseu | 1.019× | 0.930× | 1.022× |
| neos18 | 0.959× | 0.951× | 0.914× |
| p0548 | 0.972× | 1.197× | 1.222× |
| rentacar | 1.004× | 0.999× | 1.016× |
| repeated-rows | 0.935× | 0.921× | 0.797× |
| supportcase4 | 0.978× | 0.927× | 0.946× |

The clean build used the published combined source for the control and
the locally patched highs-rust checkout for both arms. The per-model
median candidate/control paired warm ratio was **0.971×**.
The median Rust/native ratio across these 7 matched candidate/control
models moved from **5.115×** to **4.874×**. Native
and HiGHS may do different work per node. The exact work gate compares
the two Rust adapter versions.

| Model | Native µs per warm LP | Control Rust µs | Candidate Rust µs | Candidate/control paired median | Matched repeats |
|---|---:|---:|---:|---:|---:|
| egout | 36.323 | 213.426 | 207.677 | 0.971× | 3/3 |
| lseu | 30.136 | 192.669 | 193.907 | 0.948× | 3/3 |
| neos18 | 1682.177 | 6218.221 | 6169.404 | 1.009× | 3/3 |
| p0548 | 61.702 | 467.036 | 421.033 | 0.902× | 3/3 |
| rentacar | 42976.936 | 53340.675 | 56255.874 | 1.024× | 3/3 |
| repeated-rows | 242.326 | 1239.502 | 1180.993 | 0.953× | 3/3 |
| supportcase4 | 114160.399 | 88367.516 | 97216.580 | 1.007× | 3/3 |

| Warm alternate-CPU check | Candidate/control paired median | Matched repeats |
|---|---:|---:|
| rentacar | 1.012× | 5/5 |
| supportcase4 | 1.012× | 5/5 |

### Warm disposition

The cumulative patch retains the warm adapter change.
The time limit and interrupt callback still update per request. A
regression test exercises bound and cost edits, an immediate stop,
restoration of the prior bounds, another warm solve and a tableau query.

## Presolve screening

Each P trial used root-only native runs at the same pivot cap on
supportcase4, flugpl, p0548, repeated-rows. Timed-out cases appear as T. Root node
limits are expected with this workload. The input hashes and per-case original
candidate checks are included in the archive's evidence.

| Trial | Recipe | Rounds | Kernel | supportcase4 pivots | flugpl pivots | p0548 pivots | Repeated-row pivots | Repeated-row merges |
|---:|---:|---:|---|---:|---:|---:|---:|---:|
| P01 | 1 | 2 | original | 3,876 | 12 | 147 | 19 | 0 |
| P02 | 1 | 2 | equal-pivot | 3,876 | 12 | 147 | 19 | 0 |
| P03 | 1 | 8 | original | 3,876 | 12 | 147 | 19 | 0 |
| P04 | 1 | 8 | equal-pivot | 3,876 | 12 | 147 | 19 | 0 |
| P05 | 1 | 16 | original | 3,876 | 12 | 147 | 19 | 0 |
| P06 | 1 | 16 | equal-pivot | 3,876 | 12 | 147 | 19 | 0 |
| P07 | 2 | 2 | original | 3,876 | 12 | 147 | 19 | 0 |
| P08 | 2 | 2 | equal-pivot | 3,876 | 12 | 147 | 19 | 0 |
| P09 | 2 | 8 | original | 3,876 | 12 | 147 | 19 | 0 |
| P10 | 2 | 8 | equal-pivot | 3,876 | 12 | 147 | 19 | 0 |
| P11 | 2 | 16 | original | 3,876 | 12 | 147 | 19 | 0 |
| P12 | 2 | 16 | equal-pivot | 3,876 | 12 | 147 | 19 | 0 |
| P13 | 3 | 2 | original | 3,876 | 12 | 91 | 12 | 504 |
| P14 | 3 | 2 | equal-pivot | 3,876 | 12 | 91 | 12 | 504 |
| P15 | 3 | 8 | original | 3,876 | 12 | 91 | 12 | 504 |
| P16 | 3 | 8 | equal-pivot | 3,876 | 12 | 91 | 12 | 504 |
| P17 | 3 | 16 | original | 3,876 | 12 | 91 | 12 | 504 |
| P18 | 3 | 16 | equal-pivot | 3,876 | 12 | 91 | 12 | 504 |
| P19 | 4 | 2 | original | 3,808 | 12 | 91 | 12 | 504 |
| P20 | 4 | 2 | equal-pivot | 3,808 | 12 | 91 | 12 | 504 |
| P21 | 4 | 8 | original | 3,808 | 12 | 91 | 12 | 504 |
| P22 | 4 | 8 | equal-pivot | 3,808 | 12 | 91 | 12 | 504 |
| P23 | 4 | 16 | original | 3,808 | 12 | 91 | 12 | 504 |
| P24 | 4 | 16 | equal-pivot | 3,808 | 12 | 91 | 12 | 504 |
| P25 | 5 | 2 | original | 3,876 | 12 | 91 | 12 | 504 |
| P26 | 5 | 2 | equal-pivot | 3,876 | 12 | 91 | 12 | 504 |
| P27 | 5 | 8 | original | 3,876 | 12 | 91 | 12 | 504 |
| P28 | 5 | 8 | equal-pivot | 3,876 | 12 | 91 | 12 | 504 |
| P29 | 5 | 16 | original | 3,876 | 12 | 91 | 12 | 504 |
| P30 | 5 | 16 | equal-pivot | 3,876 | 12 | 91 | 12 | 504 |
| P31 | 6 | 2 | original | 3,808 | 12 | 91 | 12 | 504 |
| P32 | 6 | 2 | equal-pivot | 3,808 | 12 | 91 | 12 | 504 |
| P33 | 6 | 8 | original | 3,808 | 12 | 91 | 12 | 504 |
| P34 | 6 | 8 | equal-pivot | 3,808 | 12 | 91 | 12 | 504 |
| P35 | 6 | 16 | original | 3,808 | 12 | 91 | 12 | 504 |
| P36 | 6 | 16 | equal-pivot | 3,808 | 12 | 91 | 12 | 504 |
| P37 | 7 | 2 | original | 3,876 | 12 | 91 | 12 | 504 |
| P38 | 7 | 2 | equal-pivot | 3,876 | 12 | 91 | 12 | 504 |
| P39 | 7 | 8 | original | 3,876 | 12 | 91 | 12 | 504 |
| P40 | 7 | 8 | equal-pivot | 3,876 | 12 | 91 | 12 | 504 |
| P41 | 7 | 16 | original | 3,876 | 12 | 91 | 12 | 504 |
| P42 | 7 | 16 | equal-pivot | 3,876 | 12 | 91 | 12 | 504 |
| P43 | 8 | 2 | original | 3,876 | 12 | 91 | 12 | 504 |
| P44 | 8 | 2 | equal-pivot | 3,876 | 12 | 91 | 12 | 504 |
| P45 | 8 | 8 | original | 3,876 | 12 | 91 | 12 | 504 |
| P46 | 8 | 8 | equal-pivot | 3,876 | 12 | 91 | 12 | 504 |
| P47 | 8 | 16 | original | 3,876 | 12 | 91 | 12 | 504 |
| P48 | 8 | 16 | equal-pivot | 3,876 | 12 | 91 | 12 | 504 |
| P49 | 9 | 2 | original | 3,876 | 12 | 91 | 12 | 504 |
| P50 | 9 | 2 | equal-pivot | 3,876 | 12 | 91 | 12 | 504 |
| P51 | 9 | 8 | original | 3,876 | 12 | 91 | 12 | 504 |
| P52 | 9 | 8 | equal-pivot | 3,876 | 12 | 91 | 12 | 504 |
| P53 | 9 | 16 | original | 3,876 | 12 | 91 | 12 | 504 |
| P54 | 9 | 16 | equal-pivot | 3,876 | 12 | 91 | 12 | 504 |
| P55 | 10 | 2 | original | 4,289 T | 12 | 133 | 12 | 504 |
| P56 | 10 | 2 | equal-pivot | 4,401 T | 12 | 133 | 12 | 504 |
| P57 | 10 | 8 | original | 3,393 T | 12 | 133 | 12 | 504 |
| P58 | 10 | 8 | equal-pivot | 4,006 T | 12 | 133 | 12 | 504 |
| P59 | 10 | 16 | original | 4,063 T | 12 | 133 | 12 | 504 |
| P60 | 10 | 16 | equal-pivot | 4,033 T | 12 | 133 | 12 | 504 |

## Presolve qualification and dispositions

P03 uses the native default rule package at eight rounds. P15 and P16
enable fixed-column row folding, compact free rows, and merge parallel
rows at eight rounds. The final clean release comparison runs P15 on the
prior binary and the same options through the new kernel for P16.
Small models have a full-tree allowance. The two large witnesses keep
the root-only allowance.

| Model | P03 wall ms | P15 wall ms | P16 wall ms | P16/P15 | Matched P15/P16 | P15 → P16 exact-work charges | P16 original objective | P16 status |
|---|---:|---:|---:|---:|---:|---|---:|---|
| egout | 14.484 | 24.007 | 27.130 | 1.130× | 3/3 | 2532 → 2532 | 568.101 | optimal |
| flugpl | 65.105 | 68.058 | 63.866 | 0.938× | 3/3 | 156 → 156 | — | node_limit |
| p0548 | 778.403 | 734.513 | 724.548 | 0.986× | 3/3 | 6592 → 6592 | — | node_limit |
| rentacar | 521.722 | 643.247 | 639.443 | 0.994× | 2/2 | 54606 → 54606 | — | node_limit |
| repeated-rows | 252.590 | 22.658 | 19.172 | 0.846× | 3/3 | 51355 → 6667 | -831.000 | optimal |
| supportcase4 | 1975.044 | 1917.212 | 1820.229 | 0.949× | 2/2 | 156592 → 156592 | — | node_limit |

The patch retains the exact equal-pivot row-merge fast path.
The rule package stays opt-in. The useful settings for the repeated-row
witness were fixed_column_row_folding, mip_compact_free_rows and
parallel_row_presolve, with eight passes. The full-tree holdouts varied
by model. A lower root pivot count alone did not justify enabling that
package globally.

### C++ reference and the rentacar LP

The fresh rentacar bytes contain 41,842 stored nonzeros and differ from
the earlier integration hash. The input manifest identifies the exact
file. C++ references use HiGHS 1.16.1 and original-coordinate Python
feasibility checks. The C++ dimension fields describe the returned
presolved IR. Native dimension fields are reported separately because
its root-stage counts and the dimensions of its LP factor can differ.

| Model | C++ presolve | Reduced rows / cols / nnz | Pivots | Status | Original check |
|---|---|---|---:|---|---|
| rentacar-lp | off | 6803/9557/41842 | 5,376 | kOptimal | feasible |
| rentacar-lp | on | 949/2729/18984 | 1,225 | kOptimal | feasible |
| supportcase4 | off | 9492/3162/38036 | 7,995 | kTimeLimit | — |
| supportcase4 | on | 4370/1112/24720 | 17,800 | kTimeLimit | — |
| flugpl | off | 18/18/46 | 161 | kOptimal | feasible |
| flugpl | on | 13/14/34 | 240 | kOptimal | feasible |
| p0548 | off | 176/548/1711 | 530 | kOptimal | feasible |
| p0548 | on | 119/372/1101 | 371 | kOptimal | feasible |
| repeated-rows | off | 512/48/16512 | 721 | kOptimal | feasible |
| repeated-rows | on | 8/48/258 | 1,652 | kOptimal | feasible |

| Native LP settings on rentacar | Pivots | Median solve wall seconds | Original candidate |
|---|---:|---:|---|
| native-default | 5,353 | 0.761 | feasible |
| native-off | 5,317 | 0.808 | feasible |
| native-no-singletons | 5,363 | 0.838 | feasible |
| native-no-redundancy | 5,353 | 0.782 | feasible |
| native-config-p16 | 5,353 | 0.775 | feasible |

### What the remaining gaps look like

The warm adapter result is a modest reduction in the median paired cost
per node LP across the seven fixed-work cases. The largest two cases,
rentacar and supportcase4, each had roughly 1.2% higher paired medians
on their alternate CPUs. Those repeats preserved all checked outputs.
The sum of the primary per-case warm medians rose by 7.7%, sensitive
to the large cases. The native backend still had a clear warm-call
advantage on several small cases. This panel has seven cases and a
70-node cap, distinct from the original 59-model measurement.

The exact row-merge fast path preserves the selected rows, bounds and
merge order. It compares coefficients directly when the nonzero pivots
match, with dyadic cross-products and exact scale translation still
used for different pivots. On the repeated-row witness, the same
fold-and-merge settings took 19.2 ms with the new kernel and 22.7 ms
with the old kernel. The wider rule package achieved 19.2 ms versus
252.6 ms for the default package. Both reached the original objective
of -831. The kernel reduced exact-work charges from 51,355 to 6,667
with matching reductions, pivots, and node counts. The full-tree egout case took more pivots with the wider
profile, and rentacar's MIP root took longer, so the profile remains
an explicit option choice.

On supportcase4, the selected native profile compacted 2,048 free rows
and reported 1,024 fixed columns removed from the root LP. C++ reported
4,370 rows and 1,112 columns from its MIP presolve. That is a different
stage from the native removal counters. On the rentacar continuous
relaxation the selected MIP rule recipe left native LP work at 5,353
pivots. C++ presolve reduced the same input from 6,803 × 9,557 to
949 × 2,729 and solved it in 1,225 pivots. The broader LP reductions and
postsolve mapping remain open.

## Tests and patch

| Rust suites | Passed | Failed | Ignored |
|---|---:|---:|---:|
| native-lib | 305 | 0 | 0 |
| highs | 7 | 0 | 0 |

The ZIP includes both cumulative Git patches. The default published
Cargo pin is preserved. Benchmarking this assembly uses a local Cargo
override to pair LP-IP-craft with the supplied highs-rust patch.
