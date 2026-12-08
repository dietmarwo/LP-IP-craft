#!/usr/bin/env bash
# Run from any directory. The argument is a new or existing results directory.
set -euo pipefail
out="$(realpath -m "${1:?results directory required}")"
mkdir -p "$out"
cd "$(dirname "$0")/../.."
cargo build --locked --release -p lp-ip-craft-native \
  --example stage0_work_limits --features work-budget,decision-capture
binary="${CARGO_TARGET_DIR:-target}/release/examples/stage0_work_limits"
unset LPIP_DECISION_FILE LPIP_STAGE0_FILE

for gate in work pivots propagation probes cut_scores heuristic wall wall-tiny parallel ordinary-wall \
  propagation-partial probes-partial cut_scores-partial heuristic-partial; do
  "$binary" "$gate" > "$out/$gate.json"
done
rm -f "$out/trace.jsonl" "$out/legacy.jsonl"
"$binary" limited 30 > "$out/trace-off.json"
LPIP_STAGE0_FILE="$out/trace.jsonl" LPIP_DECISION_FILE="$out/legacy.jsonl" \
  "$binary" limited 30 > "$out/trace-on.json"
diff -u "$out/trace-off.json" "$out/trace-on.json"
test -s "$out/trace.jsonl"
test -s "$out/legacy.jsonl"

# Use a release build with neither instrumentation feature for wall timing.
cargo build --locked --release -p lp-ip-craft-native \
  --example stage0_work_limits
for trial in 1 2 3; do
  "$binary" ordinary
done > "$out/ordinary-wall-timing.jsonl"
