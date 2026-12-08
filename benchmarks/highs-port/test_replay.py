import copy
import json
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest

import replay


def fixtures():
    events = {}
    for case, data in replay.fixture_inputs().items():
        candidate = data["kind"] == "candidate"
        accepted = data["decision"] == "accepted"
        event = dict(schema=replay.SCHEMA, case=case, sequence=0, bound=None,
                     objective=replay.bits(25.0 if accepted else 31.0) if candidate else None,
                     cutoff=replay.bits(25.0) if accepted else None,
                     cutoff_scope="exact" if accepted or not candidate else "none")
        event.update(data)
        events[case] = [event]
    return events


class ReplayTests(unittest.TestCase):
    def dump(self, events):
        with tempfile.TemporaryDirectory() as directory:
            path = Path(directory) / "trace.jsonl"
            path.write_text("".join(json.dumps(event) + "\n"
                                    for case in events.values() for event in case))
            return replay.read_trace(path)

    def test_producer_schema_and_archived_inputs(self):
        events = self.dump(fixtures())
        replay.verify_fixture(events, "native")
        self.assertEqual(replay.compare(events, copy.deepcopy(events)), [])

    def test_mutations_detected_at_target_event(self):
        checks = replay.mutation_checks(self.dump(fixtures()))
        self.assertEqual(checks["offset"]["case"], "accepted-start")
        self.assertEqual(checks["decision"]["case"], "historical-prune")

    def test_authorized_scope_difference_cannot_hide_other_differences(self):
        left = fixtures()
        right = copy.deepcopy(left)
        right["accepted-start"][0]["cutoff_scope"] = "numerical"
        authorized = replay.compare(left, right)
        self.assertEqual([d["field"] for d in authorized], ["cutoff_scope"])
        right["accepted-start"][0]["cutoff"] = replay.bits(24.0)
        left["accepted-start"].append(dict(left["accepted-start"][0], sequence=1))
        unexplained, missing = replay.reconcile(replay.compare(left, right), authorized)
        self.assertEqual([d["field"] for d in unexplained], ["cutoff", "event"])
        self.assertEqual(missing, [])

    def test_origin_mismatch_and_symmetric_truncation_fail(self):
        good = fixtures()
        altered = copy.deepcopy(good)
        altered["historical-prune"][0]["node_domain"]["upper"][12] = replay.bits(1.0)
        self.assertEqual(replay.compare(good, altered)[0]["field"], "node_domain")
        with self.assertRaisesRegex(ValueError, "node_domain differs"):
            replay.verify_fixture(altered, "reference")
        del good["rejected-start"]
        self.assertEqual(replay.compare(good, copy.deepcopy(good)), [])
        with self.assertRaisesRegex(ValueError, "expected ordered fixture cases"):
            replay.verify_fixture(good, "reference")

    def test_malformed_event_order_fails(self):
        events = fixtures()
        events["historical-prune"][0]["sequence"] = 1
        with self.assertRaisesRegex(ValueError, "expected sequence 0"):
            self.dump(events)

    def test_numeric_tolerance_does_not_cover_offset(self):
        left = fixtures()
        right = copy.deepcopy(left)
        right["accepted-start"][0]["offset"] = replay.bits(16.00000001)
        right["accepted-start"][0]["objective"] = replay.bits(25.00000001)
        delta = replay.compare(left, right, absolute=1e-7)
        self.assertEqual([d["field"] for d in delta], ["offset"])

    def test_failed_rerun_replaces_prior_success(self):
        with tempfile.TemporaryDirectory() as directory:
            output = Path(directory)
            report = output / "result.json"
            report.write_text('{"matched_expectations":true}')
            result = subprocess.run([
                sys.executable, str(replay.HERE / "stage0.py"), "--native-python",
                str(output / "missing-python"), "--native-cutoff", str(output / "missing-cutoff"),
                "--highs-probe", str(output / "missing-probe"), "--out", directory,
            ], capture_output=True, text=True)
            self.assertEqual(result.returncode, 2, result.stderr)
            failure = json.loads(report.read_text())
            self.assertIs(failure["matched_expectations"], False)
            self.assertIn("missing-python", failure["error"])

    def test_archived_prune_independently_adjudicated(self):
        result = replay.audit_history()
        self.assertEqual(result["verdict"], "sound")
        self.assertEqual(result["certificates"], "verified")
        self.assertEqual(result["proof_box_z"], "1")


if __name__ == "__main__":
    unittest.main()
