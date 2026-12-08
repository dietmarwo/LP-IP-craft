# Stage 0 native decision replay

Baseline LP-IP-craft tree `181e4cb5e042c4c44ef1e39f31cc321ed0adde98`.
Build from the same checkout as the replay script. The diagnostic feature
uses separate raw capture via `LPIP_STAGE0_FILE` and leaves the historic
`LPIP_DECISION_FILE` format available to the exact-decision verifier.

From the LP-IP-craft checkout with a Python environment containing Maturin:

```sh
maturin build --release --locked --features decision-capture -o /tmp/lpip-stage0-wheels
python -m pip install --force-reinstall --no-deps /tmp/lpip-stage0-wheels/lp_ip_craft-*.whl
cargo build --release --locked -p lp-ip-craft-native --features decision-capture --example stage0_cutoff
python benchmarks/highs-port/native/replay.py --cutoff-replay target/release/examples/stage0_cutoff --capture-dir /tmp/lpip-stage0-native
```

The adapter emits one normalized JSONL event per case. Its raw sidecars
contain the actual start checks, native root/search state, and frozen working
LP. SHA-256 input hashes use compact sorted-key JSON of the observed model
with fixture metadata and explicit objective offset, excluding the start.
The start digest hashes the compact JSON vector. Binary64 values use
16 lowercase hexadecimal digits containing the IEEE-754 bits.

| Case | Observed native event |
| --- | --- |
| `accepted-start` | Model A with offset 16. Native accepts the checked original start and certifies a cutoff of 25. |
| `rejected-start` | Same model with column 0 changed to 2 in the start. The original root admission gate rejects it, and no cutoff comes from that point. |
| `historical-prune` | Model A with offset 0. The scalar binary calls the same bound comparison as the live after-optimum path. Index 2 (the third line) of `A-gtoc12-feasible.jsonl` supplies the operands. |

The historical replay verifies the live node domain, depth, decision path,
bound, cutoff, and proof vectors against the archive. The live reconstruction
supplies all nine rows in working coordinates, including the generated row and
the two strengthened original rows. A standalone native LP solve uses those
exact rows and the recorded node domain to calculate an objective of 1. The
historical certified cutoff is about −4.90909. The native numerical incumbent
check and the independently certified pruning cutoff have separate meanings.
The requested gap is tested against the incumbent and current frontier, so
the trace leaves the separately stored optimality-limit fields null.

The serial run compares trace on/off with a binding 12-pivot cap and the
requested wall limit. The matching result includes the stop reason, processed
nodes, pivots, incumbent and frontier bound. This case checks the native pivot
limit. The separate deterministic work-budget feature covers additional
phases.
