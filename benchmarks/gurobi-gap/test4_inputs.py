"""Export unchanged PGLib-UC equations on short RTS-GMLC horizons (requires Pyomo)."""

import argparse
import gzip
import hashlib
import json
from pathlib import Path
import sys
from unittest.mock import patch

SOURCE = "ca340c71fe78627c3fab2a2f356b4b2ec3a650c8e9883d6ef645aa2ea1b534ea"


def export(pglib, out, date, hours):
    from pyomo.environ import Var

    source = (pglib / "uc_model.py").read_bytes()
    if hashlib.sha256(source).hexdigest() != SOURCE:
        raise ValueError("Unexpected PGLib-UC model revision")
    data = json.loads((pglib / "rts_gmlc" / f"{date}.json").read_text())
    if not 1 <= hours <= data["time_periods"]:
        raise ValueError(
            f"Horizon {hours} exceeds source horizon {data['time_periods']}"
        )
    data["time_periods"] = hours
    for key in ("demand", "reserves"):
        data[key] = data[key][:hours]
    for gen in data["renewable_generators"].values():
        for key in ("power_output_minimum", "power_output_maximum"):
            gen[key] = gen[key][:hours]
    stem = out / f"rts-gmlc-{date}-{hours}h"
    data_path = stem.with_suffix(".json")
    data_path.write_text(json.dumps(data))
    builder = source.decode().split("from pyomo.opt import SolverFactory")[0]
    scope = {}
    with patch.object(sys, "argv", ["uc_model.py", str(data_path)]):
        exec(compile(builder, "pglib-uc/uc_model.py", "exec"), scope)
    model = scope["m"]
    mps, symbols = model.write(str(stem.with_suffix(".mps")), format="mps")
    smap = model.solutions.symbol_map[symbols]
    names = {
        smap.byObject[id(v)]: v.name
        for v in model.component_data_objects(Var)
        if id(v) in smap.byObject
    }
    stem.with_suffix(".columns.json").write_text(json.dumps(names))
    content = Path(mps).read_bytes()
    stem.with_suffix(".gz").write_bytes(gzip.compress(content, mtime=0))
    print(stem.name, hashlib.sha256(content).hexdigest(), flush=True)


if __name__ == "__main__":
    cli = argparse.ArgumentParser(description=__doc__)
    cli.add_argument("pglib", type=Path)
    cli.add_argument("out", type=Path)
    cli.add_argument("date")
    cli.add_argument("hours", type=int, nargs="+")
    args = cli.parse_args()
    args.out.mkdir(parents=True, exist_ok=True)
    for h in args.hours:
        export(args.pglib, args.out, args.date, h)
