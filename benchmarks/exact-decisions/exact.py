"""Exact helpers shared by the capture, generator and verifier scripts.

Every number is a `fractions.Fraction`. Doubles from decision records arrive
as IEEE-754 bit patterns in hexadecimal and convert exactly. Objective values
are oriented: the verifier minimizes `sign * c @ x` with `sign = -1` for a
maximization model, matching the native records.
"""
from fractions import Fraction
import hashlib
import json
import math
from pathlib import Path
import struct

INF = math.inf


def from_hex(bits):
    """The exact value of a recorded double; +-inf stay floats."""
    v = struct.unpack(">d", bytes.fromhex(bits))[0]
    return v if math.isinf(v) else Fraction(v)


def hex_list(values):
    return [from_hex(v) for v in values]


def num(v):
    """A model JSON number (null means -inf for lower, +inf for upper)."""
    return Fraction(v) if isinstance(v, (int, float)) and math.isfinite(v) else v


def load_model(path):
    data = json.loads(Path(path).read_text())
    m = dict(data)
    m["objective"] = [Fraction(v) for v in data["objective"]]
    m["lower"] = [Fraction(v) if v is not None else -INF for v in data["lower"]]
    m["upper"] = [Fraction(v) if v is not None else INF for v in data["upper"]]
    m["row_lower"] = [Fraction(v) if v is not None else -INF for v in data["row_lower"]]
    m["row_upper"] = [Fraction(v) if v is not None else INF for v in data["row_upper"]]
    m["values"] = [Fraction(v) for v in data["values"]]
    m["start"] = [Fraction(v) for v in data["start"]]
    m["sign"] = 1 if data.get("sense", "minimize") == "minimize" else -1
    return m


def sha256(path):
    return hashlib.sha256(Path(path).read_bytes()).hexdigest()


def rows(model):
    """Rows as lists of (column, coefficient)."""
    out = []
    for i in range(len(model["row_lower"])):
        lo, hi = model["indptr"][i], model["indptr"][i + 1]
        out.append(list(zip(model["indices"][lo:hi], model["values"][lo:hi])))
    return out


def oriented_objective(model, x):
    return model["sign"] * sum(c * v for c, v in zip(model["objective"], x))


def violations(model, x, box=None):
    """Exact reasons why `x` is not a feasible point of the model (and box)."""
    bad = []
    lower, upper = (box or (model["lower"], model["upper"]))
    for j, v in enumerate(x):
        if v < max(lower[j], model["lower"][j]) or v > min(upper[j], model["upper"][j]):
            bad.append(f"column {j} = {v} outside its bounds")
        if model["kinds"][j] != "continuous" and v.denominator != 1:
            bad.append(f"column {j} = {v} not integral")
    for i, row in enumerate(rows(model)):
        a = sum(c * x[j] for j, c in row)
        if a < model["row_lower"][i] or a > model["row_upper"][i]:
            bad.append(f"row {i} activity {a} outside [{model['row_lower'][i]}, {model['row_upper'][i]}]")
    return bad


def decimal(v):
    """An exact decimal string for a dyadic rational (every double is one)."""
    if isinstance(v, float):
        assert math.isinf(v)
        return "1e+30" if v > 0 else "-1e+30"
    v = Fraction(v)
    q = v.denominator
    k = 0
    while q % 2 == 0:
        q //= 2
        k += 1
    if q != 1:
        raise ValueError(f"{v} is not dyadic")
    if k == 0:
        return str(v.numerator)
    digits = abs(v.numerator) * 5 ** k
    s = str(digits).rjust(k + 1, "0")
    out = f"{s[:-k]}.{s[-k:]}".rstrip("0").rstrip(".")
    return ("-" if v < 0 else "") + out


def write_mps(model, lower, upper, path):
    """The original rows and objective with the given column bounds, as MPS.

    All numbers are exact decimals, so SCIP's exact reader gets the same
    rationals. Infinite bounds use SCIP's default infinity (1e+20 is too small
    a marker to rely on, so free directions are written as MI/PL).
    """
    n = len(model["objective"])
    sense = "MIN" if model["sign"] == 1 else "MAX"
    out = ["NAME          region", "OBJSENSE", f"    {sense}", "ROWS", " N  obj"]
    kinds = []
    for i, (lo, hi) in enumerate(zip(model["row_lower"], model["row_upper"])):
        if lo == hi:
            kinds.append("E")
        elif lo == -INF:
            kinds.append("L")
        elif hi == INF:
            kinds.append("G")
        else:
            kinds.append("G")  # ranged: G with RANGES
        out.append(f" {kinds[-1]}  r{i}")
    columns = [[] for _ in range(n)]
    for i, row in enumerate(rows(model)):
        for j, c in row:
            if c != 0:
                columns[j].append((f"r{i}", c))
    out.append("COLUMNS")
    marker = False
    for j in range(n):
        integral = model["kinds"][j] != "continuous"
        if integral and not marker:
            out.append("    MARKER                 'MARKER'                 'INTORG'")
            marker = True
        if not integral and marker:
            out.append("    MARKER                 'MARKER'                 'INTEND'")
            marker = False
        out.append(f"    x{j}  obj  {decimal(model['objective'][j])}")
        for r, c in columns[j]:
            out.append(f"    x{j}  {r}  {decimal(c)}")
    if marker:
        out.append("    MARKER                 'MARKER'                 'INTEND'")
    out.append("RHS")
    ranges = []
    for i, (lo, hi) in enumerate(zip(model["row_lower"], model["row_upper"])):
        k = kinds[i]
        rhs = hi if k == "L" else lo
        out.append(f"    rhs  r{i}  {decimal(rhs)}")
        if k == "G" and hi != INF and lo != hi:
            ranges.append(f"    rng  r{i}  {decimal(hi - lo)}")
    if ranges:
        out.append("RANGES")
        out.extend(ranges)
    out.append("BOUNDS")
    for j in range(n):
        lo = max(lower[j], model["lower"][j])
        hi = min(upper[j], model["upper"][j])
        if lo == -INF:
            out.append(f" MI bnd  x{j}")
        else:
            out.append(f" LO bnd  x{j}  {decimal(lo)}")
        if hi == INF:
            out.append(f" PL bnd  x{j}")
        else:
            out.append(f" UP bnd  x{j}  {decimal(hi)}")
    out.append("ENDATA")
    Path(path).write_text("\n".join(out) + "\n")
