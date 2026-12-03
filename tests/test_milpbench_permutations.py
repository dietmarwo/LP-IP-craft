import argparse
import importlib.util
import json
from pathlib import Path
import sys
from types import SimpleNamespace


_PATH = Path(__file__).resolve().parents[1] / "benchmarks/milpbench/run.py"
_SPEC = importlib.util.spec_from_file_location("milpbench_benchmark_run", _PATH)
_RUN = importlib.util.module_from_spec(_SPEC)
_SPEC.loader.exec_module(_RUN)


def test_fixed_charge_order_preserves_the_sparse_model():
    original = dict(objective=[1., 2., 3., 4.], lower=[0., 1., 2., 3.],
                    upper=[1., 3., 4., 5.], kinds=["binary", "integer", "continuous", "integer"],
                    row_lower=[0., 1.], row_upper=[5., 6.],
                    indptr=[0, 3, 5], indices=[0, 1, 3, 1, 2], values=[-1., 0.5, 3., -2., 1.])

    def keyed_rows(model):
        labels = model["objective"]
        return [
            {labels[model["indices"][k]]: model["values"][k] for k in range(s, e)}
            for s, e in zip(model["indptr"], model["indptr"][1:])
        ]

    digests = set()
    for seed in _RUN.FIXED_CHARGE_ORDERS:
        permuted, digest = _RUN.permute_columns(original, seed)
        assert _RUN.permute_columns(original, seed) == (permuted, digest)
        assert sorted(zip(*(permuted[k] for k in ("objective", "lower", "upper", "kinds")))) == sorted(
            zip(*(original[k] for k in ("objective", "lower", "upper", "kinds")))
        )
        assert keyed_rows(permuted) == keyed_rows(original)
        assert permuted["row_lower"] == original["row_lower"]
        assert permuted["row_upper"] == original["row_upper"]
        digests.add(digest)
    assert len(digests) > 1


def test_summary_reports_the_median_of_three_matching_panels(tmp_path, capsys):
    rows = []
    for proofs, seed in enumerate(_RUN.FIXED_CHARGE_ORDERS):
        for case in range(2):
            proof = case < proofs
            rows.append(dict(family="fc.data", arm="native", cap=15., member=str(case), proof=proof,
                             agrees=proof, wall=1. if proof else 15., solve_seconds=1. if proof else 15.,
                             column_order_seed=seed))
    path = tmp_path / "bench.jsonl"
    path.write_text("\n".join(map(json.dumps, rows)))
    _RUN.summary(argparse.Namespace(files=[path]))
    output = [json.loads(line) for line in capsys.readouterr().out.splitlines()]
    median = next(r for r in output if r.get("aggregation") == "median")
    assert median["proofs"] == 1
    assert median["models"] == 2


def test_highs_optimum_checks_the_original_candidate(monkeypatch):
    data = dict(objective=[1.], lower=[0.], upper=[1.], kinds=["binary"],
                row_lower=[0.], row_upper=[1.], indptr=[0, 1], indices=[0], values=[1.])
    solution = SimpleNamespace(col_value=[1. + 5e-7], value_valid=True)
    highs = SimpleNamespace(
        getModelStatus=lambda: "optimal",
        getSolution=lambda: solution,
        getInfo=lambda: SimpleNamespace(mip_dual_bound=1., mip_node_count=0, simplex_iteration_count=0),
        setOptionValue=lambda name, value: None,
        run=lambda: None,
    )
    monkeypatch.setitem(sys.modules, "highspy", SimpleNamespace(HighsModelStatus=SimpleNamespace(kOptimal="optimal")))
    monkeypatch.setattr(_RUN, "parse", lambda content: (data, highs))
    result = _RUN.solve_highs(b"", 15.)
    assert result["status"] == "optimal"
    assert result["feasible"] is False
    solution.col_value = [1.]
    assert _RUN.solve_highs(b"", 15.)["feasible"] is True
