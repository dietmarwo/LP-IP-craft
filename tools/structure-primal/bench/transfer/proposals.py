"""Recheck the frozen stage 7 proposal sequences without a solver run."""
import json
from pathlib import Path
import subprocess

from campaign import PATH_FIELDS, PINNED
from evaluation import PROJECT, Model, close, file_hash, require


def main():
    directory = PROJECT / "examples"
    fixtures = json.loads((directory / "manifest.json").read_text())["cases"]
    expected = json.loads((directory / "expected.json").read_text())
    require(set(expected) == {case["id"] for case in fixtures}, "fixture list changed")
    driver = PROJECT / "target/release/transfer-driver"
    backend, = PINNED
    total = 0
    for case in fixtures:
        for field, checksum in PATH_FIELDS.items():
            if field in case:
                require(file_hash(directory / case[field]) == case[checksum], "fixture identity mismatch")
        model = Model(directory, case)
        command = [driver, "--proposal-only", backend, "D", model.path, "20000000"]
        events = [json.loads(row) for row in subprocess.check_output(command, timeout=30).splitlines()]
        require(events and events[-1]["event"] == "final", "incomplete proposal run")
        points = []
        for event in events:
            if event["event"] != "point":
                continue
            check = model.check(event["point"])
            require(close(check["objective"], event["objective"]), "objective mismatch")
            require(check["vector_sha256"] == event["vector_digest"], "wrong vector digest")
            points.append(check["vector_sha256"])
        require(points == expected[case["id"]], f"proposal sequence changed for {case['id']}")
        total += len(points)
        print(case["id"], len(points))
    print(f"{len(fixtures)} cases matched, {total} points independently checked")


if __name__ == "__main__":
    main()
