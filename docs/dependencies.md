# Dependencies

`lp-ip-craft` depends only on Rust's standard library. The owned native LP/MIP algorithms and independent checks remain Rust. Native execution uses exactly Rayon 1.12.0 (MIT OR Apache-2.0), with locked rayon-core, crossbeam-deque/epoch/utils and either. These supply local thread scheduling; no external optimization or linear algebra engine is used. Both project numerical crates forbid unsafe code. Rayon and its dependencies have their own internal implementation and licenses.

The native policy compiler uses serde and serde_json for bounded JSON parsing and sha2 for stable program fingerprints. These libraries are direct native dependencies even when no policy is active. The bytecode engine needs no system compiler or executable-memory allocation at runtime.

The optional Python extension uses PyO3 0.30.1 (MIT OR Apache-2.0) and its Rust macro/build dependencies. Cargo.lock is authoritative. SciPy/HiGHS are external test oracles only, never native runtime dependencies. The checked-in comparison/vendor material and ESA SpOC4 data retain their original license/attribution files; they are not linked into the solver.

Existing independent batches/components/residuals/frontiers use scoped standard-library threads. Numerical pools use pinned pure-Rust Rayon, with no global pool mutation. See `docs/parallel-028/THIRD-PARTY.md` for scheduler references/licenses and `REPRODUCE.md` for actual executed toolchains.

## Shared agent job API

The job worker `lp-ip-job-worker` is a workspace member but not a default
member, and the numerical crates do not depend on it. It uses the shared job
API crates `optimization-job-api` and `optimization-runner`, a git dependency
on [optimization-jobs](https://github.com/dietmarwo/optimization-jobs) at the
revision `Cargo.toml` pins. They add, all pure Rust and resolved through
Cargo.lock: serde and serde_json (with `float_roundtrip` and `raw_value`),
sha2, libc, fs2, clap, and tempfile, plus their transitive crates. The same
package builds `optimization-mcp`, the MCP server for agents, without further
dependencies. `cargo tree -p
lp-ip-craft-native` has no HiGHS, BLAS or LAPACK
dependency. The job layer needs Rust 1.88 and Linux; the numerical crates keep
Rust 1.85. See the [job API guide](job-api.md).

## Rust port of HiGHS (development only)

The crate `lp-ip-craft-highs` (`crates/highs`) is a workspace member but not a
default member, and it is not published. It depends on
[highs-rust](https://github.com/dietmarwo/highs-rust) 0.1.0, the exact Rust
port of HiGHS 1.16.1, through git at the revision `crates/highs/Cargo.toml`
pins. highs-rust has no Rust dependencies; like HiGHS, it calls the C
library's `snprintf` and `strtod`, six `libm` functions and `clock_gettime`,
so the adapter builds on Linux only. The published Python package does not
refer to it. The development-only manifest `crates/python-ab` builds the same
extension source with the A/B hook on the port (feature `simplex-ab`).
`cargo tree -p lp-ip-craft-native` does not contain it.
