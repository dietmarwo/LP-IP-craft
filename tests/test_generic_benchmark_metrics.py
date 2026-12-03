import argparse
import importlib.util
import json
from pathlib import Path


_PATH = Path(__file__).resolve().parents[1] / "benchmarks/generic/run.py"
_SPEC = importlib.util.spec_from_file_location("generic_benchmark_run", _PATH)
_RUN = importlib.util.module_from_spec(_SPEC)
_SPEC.loader.exec_module(_RUN)


def _record(cap, sense):
    sign = 1 if sense == "minimize" else -1
    search = dict(sense=sense, first_accepted_candidate=dict(elapsed_seconds=2., objective=5. * sign))
    return dict(model="fixture", arm="native", cap=cap, status="optimal", wall=4., proof=True,
                objective=5. * sign, nodes=3, input_seconds=0.75,
                diagnostics={
                    "mip_search": json.dumps(search), "mip_search.preprocessing_seconds": "1.25",
                    "root_stages": json.dumps([dict(bound=3. * sign), dict(bound=4. * sign)]),
                })


def test_root_gap_and_primal_integral_use_original_sense_and_wall_clock():
    for sense, objective in (("minimize", 5.), ("maximize", -5.)):
        row = _record(10., sense)
        assert _RUN.quality_metrics(row, objective) == (0.5, 0.4)
        trace = json.loads(row["diagnostics"]["mip_search"])
        trace["incumbent_progress_dropped"] = 1
        row["diagnostics"]["mip_search"] = json.dumps(trace)
        assert _RUN.quality_metrics(row, objective) == (0.5, None)


def test_summary_preserves_caps_and_uses_an_independent_reference(tmp_path, capsys):
    rows = [_record(cap, "minimize") for cap in (10., 20.)]
    reference = dict(rows[0], arm="reference-label", backend="highs", diagnostics={})
    path = tmp_path / "bench.jsonl"
    path.write_text("\n".join(map(json.dumps, [*rows, reference])))
    _RUN.summary(argparse.Namespace(files=[path], reference_arm=None))
    output = [json.loads(line) for line in capsys.readouterr().out.splitlines()]
    native = {r["cap"]: r for r in output if r["arm"] == "native"}
    assert set(native) == {10., 20.}
    assert native[10.]["primal_integral"] == 0.4
    assert native[20.]["primal_integral"] == 0.2
    assert native[20.]["median_proof_nodes"] == 3
