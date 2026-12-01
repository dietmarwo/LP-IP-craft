"""Exact integer window cuts and dominance controls for the three Test 2 MPS files."""
from fractions import Fraction
import math
import re


def sparse_rows(model):
    a = model["matrix"]
    for i in range(len(model["row_lower"])):
        lo, hi = a["indptr"][i:i + 2]
        yield dict(zip(a["indices"][lo:hi], a["values"][lo:hi], strict=True))


def append_rows(model, rows):
    a = model["matrix"]
    result = {
        **model, "row_lower": list(model["row_lower"]), "row_upper": list(model["row_upper"]),
        "matrix": {key: list(values) for key, values in a.items()},
    }
    target = result["matrix"]
    for coefficients, rhs in rows:
        for j, c in sorted(coefficients.items()):
            if c:
                target["indices"].append(j)
                target["values"].append(float(c))
        target["indptr"].append(len(target["indices"]))
        result["row_lower"].append(float(rhs))
        result["row_upper"].append(None)
    return result


def chains(model, names):
    """Recognize the benchmark's balance identities before using any names."""
    columns = {name.rstrip("."): j for j, name in enumerate(names["columns"])}
    row_ids = {name.rstrip("."): i for i, name in enumerate(names["rows"])}
    rows = list(sparse_rows(model))
    lower, upper = model["variable_lower"], model["variable_upper"]
    vub = {}
    for i, row in enumerate(rows):
        if model["row_upper"][i] != 0 or len(row) != 2:
            continue
        (x, a), (y, b) = sorted(row.items(), key=lambda t: -t[1])
        if a != 1 or b >= 0 or not float(b).is_integer():
            continue
        if model["kinds"][y] != "continuous" and (lower[y], upper[y]) == (0, 1):
            vub[x] = (y, int(-b))

    products = {}
    for name in columns:
        if re.fullmatch(r"X\d{4}", name):
            products.setdefault(name[1:3], set()).add(int(name[3:5]))
    for product, periods in products.items():
        end = len(periods)
        if periods != set(range(1, end + 1)):
            raise ValueError(f"noncontiguous chain {product}")
        chain = []
        for t in range(1, end + 1):
            current = product + f"{t:02d}"
            prev = product + f"{t-1:02d}"
            row = "PP" + current
            if row not in row_ids:
                row += f"{t:02d}"
            i = row_ids[row]
            x = columns["X" + current]
            s0, r0 = (columns.get(k + prev) for k in "SR")
            s1, r1 = (columns.get(k + current) for k in "SR")
            expected = {x: 1}
            expected.update({j: c for j, c in ((s0, 1), (r0, -1), (s1, -1), (r1, 1))
                             if j is not None})
            rhs = model["row_lower"][i]
            if (rows[i] != expected or rhs != model["row_upper"][i] or rhs is None
                    or rhs < 0 or not float(rhs).is_integer()
                    or any(lower[j] != 0 for j in expected) or x not in vub):
                raise ValueError(f"unexpected balance or link in {row}")
            if (t == 1 and (s0 is not None or r0 is not None)
                    or (t == end and (s1 is not None or r1 is not None))):
                raise ValueError(f"unexpected initial or terminal stock in {row}")
            y, capacity = vub[x]
            chain.append((x, y, capacity, int(rhs), s0, r0, r1, s1))
        yield chain


def reversed_chain(chain):
    # Reverse the balance identities and exchange stock and backlog.
    return [(x, y, u, demand, r1, s1, s0, r0)
            for x, y, u, demand, s0, r0, r1, s1 in reversed(chain)]


def separate_windows(products, values, seen, limit=96):
    """For each interval, select the cheapest valid term at the LP point.

    For period t, use X[t], U[t] Y[t], or demand[t..end] Y[t] + R[t-1].
    If every selected term covers its X[t], sum the balance identities.
    Otherwise the earliest discounted term must be the third type with Y=1.
    Its R[t-1] plus stock at interval start and the preceding terms cover
    demand before t. Its Y coefficient covers the remaining demand.
    """
    candidates = {}
    for product in products:
        for start in range(len(product)):
            for end in range(start + 1, len(product) + 1):
                total = sum(period[3] for period in product[start:end])
                if total <= 0:
                    continue
                coefficients = {}
                initial_stock, final_backlog = product[start][4], product[end - 1][6]
                for j in (initial_stock, final_backlog):
                    if j is not None:
                        coefficients[j] = 1
                remains = total
                for x, y, u, demand, _, backlog, _, _ in product[start:end]:
                    options = [
                        (values[x], [(x, 1)]),
                        (u * values[y], [(y, u)]),
                        (remains * values[y] + (values[backlog] if backlog is not None else 0),
                         [(y, remains)] + ([(backlog, 1)] if backlog is not None else [])),
                    ]
                    terms = min(options, key=lambda term: term[0])[1]
                    for j, c in terms:
                        if c:
                            coefficients[j] = coefficients.get(j, 0) + c
                    remains -= demand
                violation = total - sum(values[j] * c for j, c in coefficients.items())
                if violation > 1e-7:
                    key = (tuple(sorted(coefficients.items())), total)
                    if key not in seen:
                        length = math.sqrt(sum(c * c for c in coefficients.values()))
                        candidates[key] = violation / max(1, length)
    keys = sorted(candidates, key=lambda key: (-candidates[key], key))[:limit]
    seen.update(keys)
    return [(dict(terms), rhs) for terms, rhs in keys]


def dominant_caps(model, names, case):
    """Caps for a canonical optimum. The original optimal value is retained."""
    products = list(chains(model, names))
    upper = model["variable_upper"].copy()
    if case == "pp08a":
        # The original plant balances contain the only incidences of these
        # stock/backlog pairs. Check the joint decreasing direction before
        # removing simultaneous stock and backlog.
        rows = list(sparse_rows(model))
        for chain in products:
            inventory = backlog = 0
            for _, _, capacity, demand, s0, r0, _, _ in chain:
                if s0 is not None and r0 is not None:
                    if any(row.get(s0, 0) + row.get(r0, 0) for row in rows):
                        raise ValueError("cancellation is invalid on this model")
                    if (model["objective"][s0] + model["objective"][r0]) <= 0:
                        raise ValueError("cancellation does not improve the objective")
                    upper[s0], upper[r0] = max(0, inventory - backlog), backlog
                inventory += capacity
                backlog += demand
    elif case == "set1ch":
        for chain in products:
            remaining = sum(period[3] for period in chain)
            for x, _, capacity, demand, s0, _, _, _ in chain:
                if s0 is not None:
                    upper[s0] = remaining
                upper[x] = min(capacity, remaining)
                remaining -= demand
        columns = names["columns"]
        rows = list(sparse_rows(model))
        incident = {j: [] for j, name in enumerate(columns) if name.startswith("O")}
        for i, row in enumerate(rows):
            for j in row.keys() & incident.keys():
                incident[j].append(i)
        for j, occurrences in incident.items():
            if len(occurrences) != 1 or model["objective"][j] <= 0 or model["variable_lower"][j] != 0:
                raise ValueError("unexpected overtime column")
            i = occurrences[0]
            row = rows[i]
            if row[j] != -1 or model["row_lower"][i] is not None:
                raise ValueError("unexpected overtime row")
            activity = -Fraction(model["row_upper"][i])
            for k, c in row.items():
                if k != j:
                    end = upper[k] if c > 0 else model["variable_lower"][k]
                    activity += Fraction(c) * Fraction(end)
            rounded = max(0., float(activity))
            if Fraction(rounded) < activity:
                rounded = math.nextafter(rounded, math.inf)
            upper[j] = rounded
    else:
        raise ValueError("the supplied pp08aCUTS rows need a separate dominance proof")
    return {**model, "variable_upper": upper}
