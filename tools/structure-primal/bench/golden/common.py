"""Anonymous model format and independent point checks for the pilot fixtures."""

import hashlib
import json
import math
import struct
from pathlib import Path


MAGIC = b"SPMOD1\0\0"
HEADER = struct.Struct("<8sIIBd")
KINDS = ("binary", "integer", "continuous")


def require(condition, detail):
    if not condition:
        raise ValueError(detail)


def read_json(path):
    return json.loads(Path(path).read_bytes())


def write_json(path, value):
    Path(path).write_text(json.dumps(value, separators=(",", ":"), allow_nan=False) + "\n")


def digest(data):
    return hashlib.sha256(data).hexdigest()


def file_hash(path):
    checksum = hashlib.sha256()
    with Path(path).open("rb") as stream:
        for chunk in iter(lambda: stream.read(1024 * 1024), b""):
            checksum.update(chunk)
    return checksum.hexdigest()


def vector_hash(vector):
    return digest(struct.pack(f"<{len(vector)}d", *vector))


def load_spec(path):
    manifest = Path(path).resolve()
    spec = read_json(manifest)
    require(spec["format"] == "structure-pilot-suite/1", "unknown suite format")
    return manifest, spec, manifest.parent / spec["source"]["path"]


def rows(model):
    matrix = model["matrix"]
    for index, (start, end) in enumerate(zip(matrix["indptr"], matrix["indptr"][1:])):
        yield model["row_lower"][index], model["row_upper"][index], list(
            zip(matrix["indices"][start:end], matrix["values"][start:end])
        )


def make_model(columns, model_rows, sense, offset):
    kinds, lower, upper, costs = map(list, zip(*columns))
    matrix = {"indptr": [0], "indices": [], "values": []}
    row_lower, row_upper = [], []
    for lo, hi, terms in model_rows:
        row_lower.append(lo)
        row_upper.append(hi)
        for col, value in terms:
            matrix["indices"].append(col)
            matrix["values"].append(value)
        matrix["indptr"].append(len(matrix["indices"]))
    return {
        "schema_version": "lp-ip.model/1",
        "sense": sense,
        "objective_offset": offset,
        "objective": costs,
        "variable_lower": lower,
        "variable_upper": upper,
        "kinds": kinds,
        "matrix": matrix,
        "row_lower": row_lower,
        "row_upper": row_upper,
    }


def columns(model):
    return list(zip(model["kinds"], model["variable_lower"], model["variable_upper"], model["objective"]))


def pack_model(model):
    def pack(code, values):
        return struct.pack(f"<{len(values)}{code}", *values)

    def bounds(name, infinity):
        return pack("d", [infinity if v is None else v for v in model[name]])

    sense = model["sense"]
    require(sense in ("minimize", "maximize"), f"unknown objective sense {sense}")
    return b"".join([
        HEADER.pack(MAGIC, len(model["kinds"]), len(model["row_lower"]), sense == "maximize",
                    model["objective_offset"]),
        pack("B", [KINDS.index(kind) for kind in model["kinds"]]),
        bounds("variable_lower", -math.inf),
        bounds("variable_upper", math.inf),
        pack("d", model["objective"]),
        bounds("row_lower", -math.inf),
        bounds("row_upper", math.inf),
        pack("I", model["matrix"]["indptr"]),
        pack("I", model["matrix"]["indices"]),
        pack("d", model["matrix"]["values"]),
    ])


def unpack_model(payload):
    magic, n, m, sense, offset = HEADER.unpack_from(payload)
    require(magic == MAGIC and sense in (0, 1), "invalid anonymous fixture header")
    position = HEADER.size

    def take(code, count):
        nonlocal position
        field = struct.Struct(f"<{count}{code}")
        values = list(field.unpack_from(payload, position))
        position += field.size
        return values

    def bounds(count):
        return [None if math.isinf(value) else value for value in take("d", count)]

    kinds = [KINDS[kind] for kind in take("B", n)]
    lower, upper, costs = bounds(n), bounds(n), take("d", n)
    row_lower, row_upper = bounds(m), bounds(m)
    pointers = take("I", m + 1)
    require(pointers[0] == 0 and pointers == sorted(pointers), "invalid anonymous row pointers")
    indices = take("I", pointers[-1])
    values = take("d", pointers[-1])
    require(position == len(payload) and all(col < n for col in indices), "invalid anonymous matrix")
    return {
        "schema_version": "lp-ip.model/1",
        "sense": ("minimize", "maximize")[sense],
        "objective_offset": offset,
        "objective": costs,
        "variable_lower": lower,
        "variable_upper": upper,
        "kinds": kinds,
        "row_lower": row_lower,
        "row_upper": row_upper,
        "matrix": {"indptr": pointers, "indices": indices, "values": values},
    }


def objective(model, vector):
    require(len(vector) == len(model["kinds"]), "candidate is missing variable values")
    for index, (value, (kind, lo, hi, _)) in enumerate(zip(vector, columns(model))):
        require(isinstance(value, (int, float)) and math.isfinite(value), f"nonfinite value at {index}")
        require((lo is None or value >= lo) and (hi is None or value <= hi), f"bound violation at {index}")
        if kind == "binary":
            require(value in (0, 1), f"binary violation at {index}")
        elif kind == "integer":
            require(value == int(value), f"integrality violation at {index}")
    for index, (lo, hi, terms) in enumerate(rows(model)):
        activity = math.fsum(coefficient * vector[col] for col, coefficient in terms)
        require((lo is None or activity >= lo) and (hi is None or activity <= hi), f"row violation at {index}")
    return math.fsum([model["objective_offset"], *(coef * value for coef, value in zip(model["objective"], vector))])
