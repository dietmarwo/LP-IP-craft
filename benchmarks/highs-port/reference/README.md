# Pinned HiGHS Stage 0 probe

The standalone Linux C++ probe links the unmodified HiGHS v1.16.0 release
library at `f3f113d230429a8c0014b12ab0dd1a3847e58c55`. The clean CLI links
the same library. From the LP-IP-craft repository root, with a checked-out
upstream HiGHS source tree, run:

```sh
benchmarks/highs-port/reference/build.sh ../highs-review ../reference-build
python3 benchmarks/highs-port/reference/capture.py \
  --probe ../reference-build/decision_probe
python3 benchmarks/highs-port/reference/verify_release.py \
  --probe ../reference-build/decision_probe --clean ../reference-build/bin/highs \
  --output /tmp/lpip-highs-release-check
```

The probe receives binary64 as 16 hex digits and echoes the loaded model,
candidate and node box for comparison before publication. Candidate checks
call `HighsMipSolverData::trySolution` from an empty incumbent with identity
postsolve, then record the incumbent and search and optimality limits. The
oracle for original violations and objective is `HighsMipSolver::solutionFeasible`.
The fixture producer deliberately rejects senses other than minimization.
Its `--mutate-offset` switch raises the accepted fixture's transported offset
by 1 and runs the same decision code.

The prune decision calls `HighsNodeQueue::performBounding` on the archived
scalar bound and cutoff. Its exact cutoff scope records the provenance of the
supplied cutoff. The queue applies its numerical comparison to those inputs.
The fixture in `fixtures/A-historical-nine-row.json` comes from a live native
reconstruction. The adapter checks the archived node, depth, path, box,
bound, cutoff and row duals, then checks the first eight rows after
substitution of fixed variables and positive row scaling. The archive
did not contain the generated row coefficients.

For the independent check, the probe solves both the reconstructed nine-row
relaxation and the original eight rows at the frozen node box. Each LP uses
one thread, no presolve, and a 10,000-pivot limit. The adapter computes a
rigorous boxed Lagrangian lower bound from each returned row dual, using
exact arithmetic on the binary64 inputs. The eight-row LP establishes the
prune comparison using rows valid in the original model. No generated row
validity scope is inferred from the reconstruction.

The release check compares status, objective and observed node/pivot counts
on A with offsets 0 and 16. The clean CLI solution is reported in decimal
and compared to the probe's binary64 objective with the documented
tolerances in `verify_release.py`. This tests full-solve parity of the two
entry points. The standalone decision probe exercises the fixed inputs
outside the live full solve.

## Stage 1 cutoff differential

From the repository root after building the pinned probe:

```sh
cargo build --locked -p lp-ip-craft-native --features decision-capture \
  --example stage1_cutoff_oracle
python3 benchmarks/highs-port/reference/cutoff_oracle.py \
  --probe ../reference-build/decision_probe \
  --native target/debug/examples/stage1_cutoff_oracle \
  --output /tmp/highs-cutoff.jsonl \
  --comparison /tmp/highs-rust-cutoff.json
cargo test --locked -p lp-ip-craft-native --test stage1_cutoff_oracle \
  -- --nocapture --test-threads=1
```

The probe obtains both thresholds directly from the pinned
`HighsMipSolverData::computeNewUpperLimit`. Each fixture records the user
sense and offset, the internal offset-free incumbent, both requested gaps,
the classified objective scale and the tolerances. The comparison exercises
the Rust scalar routine with the same reference spacing and separately
classifies the model with the production Rust lattice detector. Rust may
decline a lattice at a large offset when its objective-range guard triggers.

The comparison exits nonzero on unexpected differences. It permits two ULPs
at the result (covering directed last-bit clipping), or the rounding budget
for restoring the offset in a different operation order. If applying the
offset erases incumbent bits, it permits at most one lattice step plus the
last-bit arithmetic budget. The latter includes the immediately adjacent
representable input at the half-step boundary. Every Rust threshold must
remain finite and strictly below its incumbent. Add
`--mutate-native-sense` to inject a wrong maximization orientation and check
that the command exits nonzero.

The native integration test compares all 16 assignments on each of 522
four-binary models in both cold and worst-feasible-start runs, using each
of the certified and numerical policies. It also checks the original-space
snap, misleading row residuals, zero-node-limit frontier and nonzero gap
status. The nearly dependent equality fixture has an exact optimum of zero
by subtraction of its two binary64-exact coefficients. A separate three-row
fixture has different row supports. The first two rows imply `y = z`, and
the third reduces to `2^-47 * z = 0`. Both policies must return the exact
optimum or leave the solve inconclusive, including with presolve disabled
and with a tolerance-feasible start at `y = 1`.

For a deterministic active-sibling cancellation and negative mutation, run:

```sh
python3 benchmarks/highs-port/check-active-sibling-mutation.py /tmp/active-sibling-check
```

The test copies the source, requests cancellation immediately after popping
the preferred child and compares with the same source after removing that
child's requeue. In original maximization units, the active child has
upper bound 10 and the queued sibling has upper bound 1. An omission
must fail the bound assertion while leaving the cancellation status and
checked incumbent intact.
