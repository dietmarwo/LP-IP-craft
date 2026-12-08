"""Cancel at a fixed search checkpoint, then verify active-child omission fails."""

import argparse
import difflib
import os
from pathlib import Path
import shutil
import subprocess
import tempfile


STOP = """            if let Some(s) = stop {
                status = s;
                serial += 1;
                queue(
                    &mut open,
                    node.bound.unwrap_or(f64::NEG_INFINITY),
                    serial,
                    node,
                );
                break;
            }
            let pop_bound"""
OMIT_ACTIVE = """            if let Some(s) = stop {
                status = s;
                break;
            }
            let pop_bound"""

CANCEL = """            if node.depth == 1 && result.nodes == 3 {
                eprintln!("cancelling with active bound {:?}, queued bound {:?}",
                          node.bound, open.peek_bound().and_then(|n| n.bound));
                budget.cancel.cancel();
            }
"""

TEST = "active_sibling_keeps_the_best_valid_bound_on_interruption"


def change_once(source, before, after):
    if source.count(before) != 1:
        raise RuntimeError(f"Mutation anchor changed or ambiguous: {before!r}")
    return source.replace(before, after, 1)


def run(chart, workspace, target, output):
    env = {**os.environ, "CARGO_TARGET_DIR": str(target), "CARGO_INCREMENTAL": "0"}
    result = subprocess.run(
        ["cargo", "test", "--locked", "-p", "lp-ip-craft-native", "--test",
         "stage1_cutoff_oracle", TEST, "--", "--nocapture", "--exact"],
        cwd=workspace, env=env, stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True,
    )
    (output / f"{chart}.log").write_text(result.stdout + f"\nExit status: {result.returncode}\n")
    return result


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("output", type=Path)
    args = parser.parse_args()
    output = args.output.resolve()
    output.mkdir(parents=True, exist_ok=True)
    source_root = Path(__file__).resolve().parents[2]
    with tempfile.TemporaryDirectory(prefix="active-sibling-", dir=output.parent) as temp:
        temp = Path(temp)
        workspace = temp / "source"
        workspace.mkdir()
        for filename in ("Cargo.toml", "Cargo.lock", "LICENSE", "README.md"):
            shutil.copy2(source_root / filename, workspace)
        shutil.copytree(source_root / "crates", workspace / "crates")
        native = workspace / "crates/native/src/lib.rs"
        tests = workspace / "crates/native/tests/stage1_cutoff_oracle.rs"
        original = native.read_text()
        cancel_start = """            let stop = budget
                .stop()
                .or_else(|| {
                    (model.is_mip()"""
        instrumented = change_once(original, cancel_start, CANCEL + cancel_start)
        native.write_text(instrumented)
        test_source = tests.read_text()
        a, fixture = test_source.split(f"fn {TEST}()", 1)
        tests.write_text(a + f"fn {TEST}()" + change_once(
            fixture, "assert_eq!(result.status, Status::NodeLimit,",
            "assert_eq!(result.status, Status::Cancelled,",
        ))

        control = run("preserve-active", workspace, temp / "target", output)
        if control.returncode or "cancelling with active bound Some(" not in control.stdout:
            raise RuntimeError("Deterministic cancellation control failed")
        mutated = change_once(instrumented, STOP, OMIT_ACTIVE)
        native.write_text(mutated)
        (output / "omit-active.diff").write_text("".join(difflib.unified_diff(
            instrumented.splitlines(keepends=True), mutated.splitlines(keepends=True),
            "preserve-active", "omit-active",
        )))
        negative = run("omit-active", workspace, temp / "target", output)
        if negative.returncode != 101 or "\nreported upper bound 1\n" not in negative.stdout:
            raise RuntimeError("Active-node omission did not trigger the invalid-bound assertion")
    print("Preserved the active child when cancelled; the isolated omission exposed an invalid bound")


if __name__ == "__main__":
    main()
