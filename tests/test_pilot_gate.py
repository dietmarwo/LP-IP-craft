"""Confirmation evidence must be complete, frozen and measured through cold exit."""

import json
from pathlib import Path
import subprocess
import sys
from types import SimpleNamespace

import pytest

BENCH = Path(__file__).resolve().parents[1] / "benchmarks" / "neighbourhood"


@pytest.fixture
def modules(monkeypatch):
    monkeypatch.syspath_prepend(str(BENCH))
    import campaign
    import pilot_gate
    return campaign, pilot_gate


@pytest.fixture
def evidence(modules):
    campaign, _ = modules
    manifest = dict(family="network_design", budget=9.5, cold_limit=10., split="confirmation",
                    share=.25, threads=1, cpu=8, arms=["H0", "H1", "N1"], minimum=8,
                    public_stratum="public",
                    environment={k: "frozen" for k in campaign.ENVIRONMENT_FIELDS},
                    pairs=[dict(stratum=s, seed=i, ordinal=i % 4, input_sha256=f"{i:064x}")
                           for i,s in enumerate(["source"]*8+["public"]*8+["stress"]*8)])
    rows = []
    for pair in manifest["pairs"]:
        for arm in manifest["arms"]:
            objective = 99. if arm == "N1" else 100.
            rows.append({**{k:manifest[k] for k in campaign.IDENTITY_FIELDS},
                         **manifest["environment"], **pair, "arm":arm,
                         "manifest_sha256":campaign.digest(manifest), "objective":objective,
                         "domain_objective":objective, "late":False, "process_seconds":9.9})
    return manifest, rows


@pytest.fixture
def pilot(modules):
    # The launcher locks receipts and reads RSS with POSIX-only modules.
    pytest.importorskip("fcntl")
    pytest.importorskip("resource")
    import pilot
    return pilot


def summary(modules, evidence):
    _, gate = modules
    manifest, rows = evidence
    return gate.summarize(rows, "N1", "H0", "confirmation", 9.5, 8, "public", manifest)


def test_complete_confirmation_and_missing_whole_pair(modules, evidence):
    manifest, rows = evidence
    assert summary(modules, evidence)["objective_gate_passed"]
    seed = manifest["pairs"][0]["seed"]
    result = summary(modules, (manifest, [r for r in rows if r["seed"] != seed]))
    assert result["outcomes"]["missing_row"] == 1
    assert len(result["pairs"]) == 24
    assert not result["objective_gate_passed"]


def test_confirmation_rejects_unbound_receipt(modules, evidence):
    _, rows = evidence
    for field, wrong in (("tree","another build"), ("input_sha256","0"*63+"1"),
                         ("manifest_sha256","unbound"), ("share",.40)):
        changed = rows[0][field]
        rows[0][field] = wrong
        with pytest.raises(ValueError, match="frozen"):
            summary(modules, evidence)
        rows[0][field] = changed


def test_confirmation_refuses_two_empty_or_cold_late_witnesses(modules, evidence):
    _, rows = evidence
    rows[0]["objective"] = rows[2]["objective"] = None
    result = summary(modules, evidence)
    assert result["outcomes"]["neither_valid"] == 1
    assert not result["objective_gate_passed"]
    rows[0].update(objective=100., process_seconds=9.9)
    rows[2].update(objective=99., process_seconds=10.0001)
    result = summary(modules, evidence)
    assert result["outcomes"]["lost_witness"] == result["outcomes"]["late_or_failed"] == 1
    assert not result["objective_gate_passed"]


def test_legacy_receipts_are_exploratory(modules, evidence):
    _, gate = modules
    _, rows = evidence
    data = [{k:v for k,v in row.items() if k not in ("cold_limit", "process_seconds")} for row in rows]
    report = gate.summarize(data, "N1", "H0", "confirmation", 9.5, 8, "public")
    assert not report["objective_gate_passed"]
    assert report["cold_unmeasured_rows"] == 48


def test_phase_clock_nested_checks_are_exclusive(pilot, monkeypatch):
    ticks = iter((0., 1., 2., 4., 8., 9.))
    monkeypatch.setattr(pilot.time, "monotonic", lambda: next(ticks))
    clock = pilot.PhaseClock()
    with clock.charge("solve"):
        with clock.charge("check"):
            pass
    elapsed, breakdown = clock.finish()
    assert elapsed == sum(breakdown.values()) == 9.
    assert breakdown["solve"] == 5.
    assert breakdown["check"] == 2.
    assert breakdown["other"] == 2.


def test_launcher_enforces_cold_timeout_and_records_failure(pilot, monkeypatch, tmp_path):
    monkeypatch.setattr(pilot,"identify",lambda family: {})
    expected = dict(elapsed=8., late=False, objective=1., domain_objective=1.)

    def launch(command, *, timeout, **kwargs):
        assert command[:3] == ["taskset", "-c", "8"]
        assert timeout == 10.
        return SimpleNamespace(stdout=json.dumps(expected), stderr="")

    monkeypatch.setattr(pilot.subprocess,"run",launch)
    monkeypatch.setattr(pilot.time,"monotonic", iter((0.,10.2)).__next__)
    args = ["--family","network_design","--arms","H0","--cpu","8","--out",str(tmp_path),
            "--seed","122","--budget","9.5","--cold-limit","10","--ordinals","0"]
    pilot.main(args)
    row, = [json.loads(p.read_text()) for p in tmp_path.glob("*.json")]
    assert row["late"] and row["process_seconds"] == pytest.approx(10.2)
    assert row["cold_overhead_s"] == pytest.approx(2.2)

    def timeout(command, **kwargs):
        raise subprocess.TimeoutExpired(command, kwargs["timeout"], stderr=b"timeout")

    monkeypatch.setattr(pilot.subprocess,"run",timeout)
    monkeypatch.setattr(pilot.time,"monotonic", iter((0.,10.2)).__next__)
    pilot.main(args[:-1] + ["1"])
    failed, = [r for p in tmp_path.glob("*.json") if (r := json.loads(p.read_text())).get("failure")]
    assert failed["failure"] == "TimeoutExpired" and failed["objective"] is None and failed["late"]
