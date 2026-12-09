# Rust node LPs and parallel-row presolve

Measured December 9, 2026 on LP-IP-craft `70f22c9` with the opt-in adapter
crate `lp-ip-craft-highs` and a locally patched highs-rust. Reviewed and
merged December 9, 2026.

**Status.** Two changes are kept, both outside the default path. The Rust
node-LP engine of the development-only `simplex-ab` comparison reuses its
buffers and sets its node options only when they change. The opt-in
`parallel_row_presolve` pass compares rows with identical pivots directly.
Neither changes a result. The native simplex is still several times faster
per warm node LP than the Rust port on small cases, and the port's LP
presolve (highs-rust Phase 9) is still missing.

- [campaign-plan.md](campaign-plan.md): the 120 trials, 60 for warm node LPs
  and 60 for presolve, and the promotion gates.
- [campaign-log.md](campaign-log.md): every trial, the confirmation runs and
  the dispositions.
- [`evidence-highs-rust-warm-presolve.sha256`](../evidence-highs-rust-warm-presolve.sha256):
  the SHA-256 of the delivery archive and of every file in it. The 161
  evidence records are not committed.

## Results, from the log

| Track | Result |
|---|---|
| Warm node LPs, screen | 60 combinations on four models; all 240 candidate–control pairs matched in status, work, bound, objective, checked candidate and basis reuse. |
| Warm node LPs, confirmation | Per-model median of the paired warm ratio 0.971 on seven models (70 nodes each). Rust per warm node LP is still a median 4.87 times native on these cases. |
| Presolve, screen | 60 runs crossing ten rule recipes, three pass caps and two kernels; the two kernels gave the same work and outputs in every comparison that finished (3 hit the wall cap). |
| Presolve, repeated-row witness | 19.2 ms with the new kernel against 22.7 ms with the old; exact-work charges 51,355 → 6,667 with the same reductions, pivots and nodes. |
| C++ reference on the rentacar LP | HiGHS 1.16.1 presolve reduces 6,803 × 9,557 to 949 × 2,729 and solves in 1,225 pivots (5,376 without presolve). The native LP reductions leave 5,353 pivots. |

The 1.88 times native per warm node LP of the earlier adapter integration
used a different panel and budgets and is not replaced by these numbers.

## Review

- The parallel-row fast path is exact: the dyadic product is exact for every
  finite double, so with equal pivots the cross-product test reduces to
  coefficient equality and the side translation to the identity. The pass is
  off by default.
- The warm adapter keeps the same edits and the same snapshot state; the
  cached options are only skipped when unchanged.
- Checks run: `cargo fmt`, `clippy -D warnings` on the workspace and on
  `lp-ip-craft-highs` and `lp-ip-craft-python` with `simplex-ab`, the
  workspace tests (471), the adapter tests with `simplex-ab` (7), and the
  dependency audit of `lp-ip-craft-native`.

## Open

- The warm per-node cost against native on small models.
- LP presolve for the port (highs-rust stage 9a); the rentacar LP shows what
  it is worth.
- `route_baseline.py` (pinned reference, wrapper cost, presolve swap test) is
  in the repository, but no results from it are reported yet.
