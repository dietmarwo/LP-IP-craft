# Structure-aware starts for LP-IP-craft

This optional Linux tool constructs MIP starts from the original numeric matrix and independently checks dispatches. The driver uses the local LP-IP-craft source tree. Its Cargo workspace and lockfile are separate. Normal solver builds do not enable the new `structure-trace` feature. The tool enables the feature on its own solver dependency to distinguish a submitted start from an observed incumbent.

## Try a development example

From the repository root, use Rust 1.85.1 or later, a system C linker, OpenSSL development files for libcrypto and Python 3.10 or later. These commands expect a fresh output directory. With pinned offline dependencies, use the ZIP's Cargo configuration as documented in its README.

```bash
cd tools/structure-primal
cargo build --release --locked
cargo test --release --workspace --locked
python3 -B bench/transfer/proposals.py
python3 -B bench/transfer/campaign.py --manifest examples/manifest.json \
  --cohort check --output runs/check --families cvrp \
  --cases n40-clustered-churn,n40-mixed-drift --arms A,D,F \
  --seeds 31001 --starts cold,prior,damaged --budgets-ms 1000 --caps-ms 20
python3 -B bench/transfer/audit.py --run runs/check
```

The example uses logical CPUs available to the process in the range 0–7. Pass `--cpus` with allowed IDs when needed. A fresh worker is launched per trial. Use `--resume` only with the same arguments and unchanged inputs. A one-second delivery includes process startup and checking. A worker timeout can coexist with a retained fallback.

| Arm | Behavior |
|---|---|
| A | Stock solver with any valid supplied prior |
| B | Scan only before native search |
| C | First proposal, early publication and native search |
| D | Construction only |
| E | Submit the portfolio start and wait for native return |
| F | Publish checked improvements immediately, submit the best start and run native search |

The active backend is `lpip`. Arm G is unavailable because the pinned solver offers no separately controllable equivalent 20 ms generic heuristic. For direct deterministic diagnostics run

```bash
target/release/transfer-driver --proposal-only lpip D examples/models/n40-clustered-churn.csr 20000000
```

The six archived CVRP cases have identity-bound valid and damaged priors and route sidecars. Three other development cases exercise assignment, flow and scheduling. Use cold starts for those cases. The expected digest sequences include both immediate publications and final returns. The latter can repeat a previously published vector. The flow and scheduling examples exercise abstention. Keep the fixture metadata and sidecars in the independent checker. The driver reads anonymous SPMOD1 input and the optional prior. The encoder is `pack_model` in `bench/golden/common.py`.

Read `runs/check/trials.csv` for `dispatch_hit`, `objective`, `selected_origin`, `start_submitted`, `start_accepted` and `solver_improved`. A blank acceptance field means no acceptance event was observed. The parent and worker JSONL traces are under each trial directory. A feasible dispatch carries no optimality claim. This tool is experimental and ships with no default activation. Check your operating conditions before deploying it.

The repository base is `e9f48b1ea5564c3272cdb7982e0c912da769262c`. The example set is for regression testing. The original transfer experiment used the two-solver research workspace and a larger, separately frozen workload.
