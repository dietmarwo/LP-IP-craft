# Numerical reoptimization across siblings

Measured December 10, 2026 on LP-IP-craft `69eeaa4` with the opt-in
adapter crate `lp-ip-craft-highs` and a patched highs-rust. Reviewed and
merged December 10, 2026: highs-rust `e4dad2f` (PR #4) is now the pin.

**Status.** The port's new option `rust_node_reoptimization` (off by
default) lets the development-only `simplex-ab` node engine keep the
factor, primal values, prices and pricing weights for a queued sibling.
Complete bases now reach the port's cache-aware basis path; the adapter
previously sent every basis as alien. Median warm node LP time on the
six-model panel was 1.76 times native (2.75 times with the previous
port). The port is faster than native on `neos18` and `supportcase4`, and
still 1.5–3.5 times slower on the other four. The same pin brings
the port's LP presolve (highs-rust Phase 9a).

- [campaign-log.md](campaign-log.md): the live panel, the fixed node
  replay, the implementation and the 22 iterations.
- [`evidence-highs-rust-sibling-reoptimization.sha256`](../evidence-highs-rust-sibling-reoptimization.sha256):
  the SHA-256 of the delivery archive and of the 345 files in it. The
  evidence records are not committed.

## Results, from the log

| Track | Result |
|---|---|
| Live warm-node panel | Six models, five repeats, 70-node cap: median 1.76× native per warm LP (prior port 2.75×); median paired port-time reduction 28%. |
| Fixed node replay | 830 of 830 statuses agree over 166 distinct requests; checked bound or Farkas margin on 820 pairs; largest paired objective difference 7.1e-08. |
| Search path | `p0548` needs 84 nodes with the new port (69 with the previous port, 157 native) and misses the 70-node cap the previous port met. |

## Review

- The fixed replay was rerun here from the captures in the archive with
  the final port: 830 of 830 statuses, 820 checked pairs, largest port
  primal residual 3.0e-11, largest objective difference 7.1e-08. Timings
  were not compared: the review machine has two shared cores.
- The adapter turns the option on and ignores the status, so it also
  works with a port that lacks it. A returned optimum is checked against
  the original bounds; on failure the adapter rebuilds from an alien
  basis once, then reports a numerical failure.
- The native default path is unchanged: its changes are feature-gated or
  equivalent refactors.
- The highs-rust review is in that repository's PR #4: one postsolve
  deviation from the C++ fixed, gate cases added, and Phase 9a's structure
  (not a function-by-function port) left as an open decision.
- Checks run: `cargo fmt`, `clippy -D warnings` on the workspace and with
  `simplex-node-replay` and `simplex-ab`, the workspace tests, the adapter
  tests with `simplex-node-replay`, the native tests with `simplex-ab` and
  `decision-capture`, and the dependency audit of `lp-ip-craft-native`.

## Open

- The `p0548` search-path regression at 70 nodes.
- Per-call and pivot cost on small LPs (`egout`, `flugpl`, `lseu`).
- Fixed requests whose incoming basis differs from the port's current one
  still pay cold pricing and factor work.
