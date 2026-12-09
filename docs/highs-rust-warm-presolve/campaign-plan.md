# LP-IP-craft performance plan for warm node LPs and presolve

9 December 2026

The starting assembly is the combined LP-IP-craft and highs-rust patch
from the previous campaign. The integration reported 1.88× median time
per warm node LP for the Rust adapter versus native simplex on its full
panel. The follow-up persistent-LP replay measured solver edits without
the branch-and-bound driver. Re-establish the comparison inside that
driver and use identical fixed work limits, serial search, and controls.

The presolve track tests LP-IP-craft's conservative native reductions.
The pinned C++ HiGHS build provides reduced dimensions and solve
references. The high-impact witness is the rentacar continuous relaxation.
Also compare the original MIP on the native side. Record input hashes
and report equivalent-model or corpus limitations. Completing the entire
HiGHS LP/MIP presolve and postsolve port is a separate implementation task.

## Warm node LPs

Each numbered iteration is a distinct source combination run through the
real comparison seam with a persistent simplex object. The three
dimensions cover request preparation, option updates, and result/tableau
extraction. The all-original iteration provides an instrumented control.
Leave the configured time limit and callback refresh in place. Compare
status, pivot and node counts, basis-reuse counters, bound and independent
original-model feasibility. Separate a fixed-work comparison from raw
elapsed time.

| Trial | Edit packets and snapshots | Option updates | Extraction |
|---:|---|---|---|
| W01 | Original edit packets and cloning | Set all node options | Original extraction |
| W02 | Original edit packets and cloning | Set all node options | Reusable basic-variable scratch |
| W03 | Original edit packets and cloning | Set all node options | Read tableau into the caller's validated output buffer |
| W04 | Original edit packets and cloning | Set all node options | Reuse basic-variable scratch and write tableau directly |
| W05 | Original edit packets and cloning | Set all node options | Reuse both buffers and extend solution slices explicitly |
| W06 | Original edit packets and cloning | Cache invariant feasibility and edge options | Original extraction |
| W07 | Original edit packets and cloning | Cache invariant feasibility and edge options | Reusable basic-variable scratch |
| W08 | Original edit packets and cloning | Cache invariant feasibility and edge options | Read tableau into the caller's validated output buffer |
| W09 | Original edit packets and cloning | Cache invariant feasibility and edge options | Reuse basic-variable scratch and write tableau directly |
| W10 | Original edit packets and cloning | Cache invariant feasibility and edge options | Reuse both buffers and extend solution slices explicitly |
| W11 | Scalar calls for one bound or cost edit | Set all node options | Original extraction |
| W12 | Scalar calls for one bound or cost edit | Set all node options | Reusable basic-variable scratch |
| W13 | Scalar calls for one bound or cost edit | Set all node options | Read tableau into the caller's validated output buffer |
| W14 | Scalar calls for one bound or cost edit | Set all node options | Reuse basic-variable scratch and write tableau directly |
| W15 | Scalar calls for one bound or cost edit | Set all node options | Reuse both buffers and extend solution slices explicitly |
| W16 | Scalar calls for one bound or cost edit | Cache invariant feasibility and edge options | Original extraction |
| W17 | Scalar calls for one bound or cost edit | Cache invariant feasibility and edge options | Reusable basic-variable scratch |
| W18 | Scalar calls for one bound or cost edit | Cache invariant feasibility and edge options | Read tableau into the caller's validated output buffer |
| W19 | Scalar calls for one bound or cost edit | Cache invariant feasibility and edge options | Reuse basic-variable scratch and write tableau directly |
| W20 | Scalar calls for one bound or cost edit | Cache invariant feasibility and edge options | Reuse both buffers and extend solution slices explicitly |
| W21 | Reusable edit-packet vectors | Set all node options | Original extraction |
| W22 | Reusable edit-packet vectors | Set all node options | Reusable basic-variable scratch |
| W23 | Reusable edit-packet vectors | Set all node options | Read tableau into the caller's validated output buffer |
| W24 | Reusable edit-packet vectors | Set all node options | Reuse basic-variable scratch and write tableau directly |
| W25 | Reusable edit-packet vectors | Set all node options | Reuse both buffers and extend solution slices explicitly |
| W26 | Reusable edit-packet vectors | Cache invariant feasibility and edge options | Original extraction |
| W27 | Reusable edit-packet vectors | Cache invariant feasibility and edge options | Reusable basic-variable scratch |
| W28 | Reusable edit-packet vectors | Cache invariant feasibility and edge options | Read tableau into the caller's validated output buffer |
| W29 | Reusable edit-packet vectors | Cache invariant feasibility and edge options | Reuse basic-variable scratch and write tableau directly |
| W30 | Reusable edit-packet vectors | Cache invariant feasibility and edge options | Reuse both buffers and extend solution slices explicitly |
| W31 | Reusable packets and scalar calls for single edits | Set all node options | Original extraction |
| W32 | Reusable packets and scalar calls for single edits | Set all node options | Reusable basic-variable scratch |
| W33 | Reusable packets and scalar calls for single edits | Set all node options | Read tableau into the caller's validated output buffer |
| W34 | Reusable packets and scalar calls for single edits | Set all node options | Reuse basic-variable scratch and write tableau directly |
| W35 | Reusable packets and scalar calls for single edits | Set all node options | Reuse both buffers and extend solution slices explicitly |
| W36 | Reusable packets and scalar calls for single edits | Cache invariant feasibility and edge options | Original extraction |
| W37 | Reusable packets and scalar calls for single edits | Cache invariant feasibility and edge options | Reusable basic-variable scratch |
| W38 | Reusable packets and scalar calls for single edits | Cache invariant feasibility and edge options | Read tableau into the caller's validated output buffer |
| W39 | Reusable packets and scalar calls for single edits | Cache invariant feasibility and edge options | Reuse basic-variable scratch and write tableau directly |
| W40 | Reusable packets and scalar calls for single edits | Cache invariant feasibility and edge options | Reuse both buffers and extend solution slices explicitly |
| W41 | Reusable packets and changed-entry snapshot writes | Set all node options | Original extraction |
| W42 | Reusable packets and changed-entry snapshot writes | Set all node options | Reusable basic-variable scratch |
| W43 | Reusable packets and changed-entry snapshot writes | Set all node options | Read tableau into the caller's validated output buffer |
| W44 | Reusable packets and changed-entry snapshot writes | Set all node options | Reuse basic-variable scratch and write tableau directly |
| W45 | Reusable packets and changed-entry snapshot writes | Set all node options | Reuse both buffers and extend solution slices explicitly |
| W46 | Reusable packets and changed-entry snapshot writes | Cache invariant feasibility and edge options | Original extraction |
| W47 | Reusable packets and changed-entry snapshot writes | Cache invariant feasibility and edge options | Reusable basic-variable scratch |
| W48 | Reusable packets and changed-entry snapshot writes | Cache invariant feasibility and edge options | Read tableau into the caller's validated output buffer |
| W49 | Reusable packets and changed-entry snapshot writes | Cache invariant feasibility and edge options | Reuse basic-variable scratch and write tableau directly |
| W50 | Reusable packets and changed-entry snapshot writes | Cache invariant feasibility and edge options | Reuse both buffers and extend solution slices explicitly |
| W51 | Move the request's owned snapshots after solving | Set all node options | Original extraction |
| W52 | Move the request's owned snapshots after solving | Set all node options | Reusable basic-variable scratch |
| W53 | Move the request's owned snapshots after solving | Set all node options | Read tableau into the caller's validated output buffer |
| W54 | Move the request's owned snapshots after solving | Set all node options | Reuse basic-variable scratch and write tableau directly |
| W55 | Move the request's owned snapshots after solving | Set all node options | Reuse both buffers and extend solution slices explicitly |
| W56 | Move the request's owned snapshots after solving | Cache invariant feasibility and edge options | Original extraction |
| W57 | Move the request's owned snapshots after solving | Cache invariant feasibility and edge options | Reusable basic-variable scratch |
| W58 | Move the request's owned snapshots after solving | Cache invariant feasibility and edge options | Read tableau into the caller's validated output buffer |
| W59 | Move the request's owned snapshots after solving | Cache invariant feasibility and edge options | Reuse basic-variable scratch and write tableau directly |
| W60 | Move the request's owned snapshots after solving | Cache invariant feasibility and edge options | Reuse both buffers and extend solution slices explicitly |

## Presolve

The 60 trials cross ten rule recipes, three presolve pass budgets, and
two kernels. The candidate kernel handles exactly equal row pivots and
scales directly, with the original exact dyadic product test for other
scales. The default rule-set recipe measures the cost when the parallel
row pass is inactive. Record applicability when a profile leaves a model
unchanged. Check original coordinates and known optima where available.

| Trial | Native profile | Pass cap | Parallel-row kernel |
|---:|---|---:|---|
| P01 | Native control rule set | 2 | original |
| P02 | Native control rule set | 2 | equal-pivot |
| P03 | Native control rule set | 8 | original |
| P04 | Native control rule set | 8 | equal-pivot |
| P05 | Native control rule set | 16 | original |
| P06 | Native control rule set | 16 | equal-pivot |
| P07 | Fold fixed rows and compact free rows | 2 | original |
| P08 | Fold fixed rows and compact free rows | 2 | equal-pivot |
| P09 | Fold fixed rows and compact free rows | 8 | original |
| P10 | Fold fixed rows and compact free rows | 8 | equal-pivot |
| P11 | Fold fixed rows and compact free rows | 16 | original |
| P12 | Fold fixed rows and compact free rows | 16 | equal-pivot |
| P13 | Fold, compact, and merge parallel rows | 2 | original |
| P14 | Fold, compact, and merge parallel rows | 2 | equal-pivot |
| P15 | Fold, compact, and merge parallel rows | 8 | original |
| P16 | Fold, compact, and merge parallel rows | 8 | equal-pivot |
| P17 | Fold, compact, and merge parallel rows | 16 | original |
| P18 | Fold, compact, and merge parallel rows | 16 | equal-pivot |
| P19 | Fold, merge parallel rows, substitute doubletons | 2 | original |
| P20 | Fold, merge parallel rows, substitute doubletons | 2 | equal-pivot |
| P21 | Fold, merge parallel rows, substitute doubletons | 8 | original |
| P22 | Fold, merge parallel rows, substitute doubletons | 8 | equal-pivot |
| P23 | Fold, merge parallel rows, substitute doubletons | 16 | original |
| P24 | Fold, merge parallel rows, substitute doubletons | 16 | equal-pivot |
| P25 | Fold, merge parallel rows, aggregate equalities | 2 | original |
| P26 | Fold, merge parallel rows, aggregate equalities | 2 | equal-pivot |
| P27 | Fold, merge parallel rows, aggregate equalities | 8 | original |
| P28 | Fold, merge parallel rows, aggregate equalities | 8 | equal-pivot |
| P29 | Fold, merge parallel rows, aggregate equalities | 16 | original |
| P30 | Fold, merge parallel rows, aggregate equalities | 16 | equal-pivot |
| P31 | Fold, merge rows, substitute doubletons and aggregate equalities | 2 | original |
| P32 | Fold, merge rows, substitute doubletons and aggregate equalities | 2 | equal-pivot |
| P33 | Fold, merge rows, substitute doubletons and aggregate equalities | 8 | original |
| P34 | Fold, merge rows, substitute doubletons and aggregate equalities | 8 | equal-pivot |
| P35 | Fold, merge rows, substitute doubletons and aggregate equalities | 16 | original |
| P36 | Fold, merge rows, substitute doubletons and aggregate equalities | 16 | equal-pivot |
| P37 | Fold and merge exact parallel rows and columns | 2 | original |
| P38 | Fold and merge exact parallel rows and columns | 2 | equal-pivot |
| P39 | Fold and merge exact parallel rows and columns | 8 | original |
| P40 | Fold and merge exact parallel rows and columns | 8 | equal-pivot |
| P41 | Fold and merge exact parallel rows and columns | 16 | original |
| P42 | Fold and merge exact parallel rows and columns | 16 | equal-pivot |
| P43 | Fold, merge rows, and merge scaled parallel columns | 2 | original |
| P44 | Fold, merge rows, and merge scaled parallel columns | 2 | equal-pivot |
| P45 | Fold, merge rows, and merge scaled parallel columns | 8 | original |
| P46 | Fold, merge rows, and merge scaled parallel columns | 8 | equal-pivot |
| P47 | Fold, merge rows, and merge scaled parallel columns | 16 | original |
| P48 | Fold, merge rows, and merge scaled parallel columns | 16 | equal-pivot |
| P49 | Fold and merge rows with short binary enumeration | 2 | original |
| P50 | Fold and merge rows with short binary enumeration | 2 | equal-pivot |
| P51 | Fold and merge rows with short binary enumeration | 8 | original |
| P52 | Fold and merge rows with short binary enumeration | 8 | equal-pivot |
| P53 | Fold and merge rows with short binary enumeration | 16 | original |
| P54 | Fold and merge rows with short binary enumeration | 16 | equal-pivot |
| P55 | Bounded probing with folding and row merge | 2 | original |
| P56 | Bounded probing with folding and row merge | 2 | equal-pivot |
| P57 | Bounded probing with folding and row merge | 8 | original |
| P58 | Bounded probing with folding and row merge | 8 | equal-pivot |
| P59 | Bounded probing with folding and row merge | 16 | original |
| P60 | Bounded probing with folding and row merge | 16 | equal-pivot |

## Execution and promotion gates

1. Use pinned real MIPs with actual warm node calls for the warm screen.
   The presolve screen includes MIP and a repeated-row witness. A separate
   cold LP check compares the presolved and unpresolved rentacar solve
   against C++ HiGHS. Keep the threads and work caps fixed.
2. Record all 120 trials with exact configuration, timing, work, status,
   incumbent verification, bound and presolve diagnostics. Rank the
   implementation families on repeatable solve improvements. Warm
   candidates must preserve node sequence and outputs on the screen.
3. Rebuild promising code without trial selection branches and repeat on
   a wider panel. Check ordinary native and adapter tests. Preserve
   existing defaults for presolve policies unless mixed-model evidence
   supports promotion. Keep the unchanged exact-rule fallback when
   comparing the optimized parallel-row path.
4. Deliver a cumulative patch ZIP against the two GitHub bases, a log
   with all decisions and limits, and this plan. A larger run that
   changes input fingerprints or timing budgets is a new benchmark
   result and does not replace the historical 1.88× ratio.
