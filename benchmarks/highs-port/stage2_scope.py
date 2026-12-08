#!/usr/bin/env python3
"""Check Stage 2 scope and the deduction chain using exact binary64 arithmetic."""
import argparse
from collections import Counter
from fractions import Fraction
import json
import math
from pathlib import Path

from stage2 import digest, dump
from stage2_bound import outward, solve_box
from stage2_frozen import loaded_csv


class ExactBox:
    def __init__(self, model, lower=None, upper=None, dual=None):
        self.model = model
        self.sign = 1 if model["sense"] == "minimize" else -1
        self.lower = list(model["variable_lower"] if lower is None else lower)
        self.upper = list(model["variable_upper"] if upper is None else upper)
        self.kinds = model["kinds"]
        a = model["matrix"]
        self.rows = []
        self.by_column = [[] for _ in self.lower]
        for i, (start, end) in enumerate(zip(a["indptr"], a["indptr"][1:])):
            row = [(a["indices"][k], Fraction(a["values"][k])) for k in range(start, end)
                   if a["values"][k]]
            self.rows.append(row)
            for j, _ in row:
                self.by_column[j].append(i)
        self.costs = [(j, self.sign * Fraction(c)) for j, c in enumerate(model["objective"]) if c]
        self.offset = self.sign * Fraction(model["objective_offset"])
        self.dual_base = self.offset
        self.residual = [self.sign * Fraction(c) for c in model["objective"]]
        if dual is not None:
            for i, item in enumerate(dual):
                weight = self.sign * Fraction(item)
                side = "lower" if weight > 0 else "upper"
                bound = model[f"row_{side}"][i]
                if not weight or bound is None:
                    continue
                self.dual_base += weight * Fraction(bound)
                for j, cost in self.rows[i]:
                    self.residual[j] -= weight * cost
        self.residual_terms = [(j, cost) for j, cost in enumerate(self.residual) if cost]

    def side(self, side):
        return self.lower if side == "L" else self.upper

    def bound(self, terms, *, low=True, ignore=None, face=None):
        value = Fraction(0)
        for j, coefficient in terms:
            if j == ignore:
                continue
            side = "L" if low == (coefficient > 0) else "U"
            entry = self.side(side)[j]
            if face is not None and face[:2] == (j, side):
                entry = face[2]
            if entry is None:
                return None
            value += coefficient * Fraction(entry)
        return value

    def implied(self, i, j, side):
        row = self.rows[i]
        coefficient = next((value for k, value in row if j == k), None)
        if coefficient is None:
            return None
        high = (side == "U") == (coefficient > 0)
        rhs = self.model["row_upper" if high else "row_lower"][i]
        if rhs is None:
            return None
        bound = self.bound(row, low=high, ignore=j)
        if bound is None:
            return None
        value = (Fraction(rhs) - bound) / coefficient
        if self.kinds[j] != "continuous":
            return math.ceil(value) if side == "L" else math.floor(value)
        return value

    def excluded_score(self, reason, j, side, value):
        # Include equality for continuous columns. For integer columns the
        # first excluded value is one unit beyond the kept endpoint.
        direction = -1 if side == "L" else 1
        endpoint = Fraction(value)
        if self.kinds[j] != "continuous":
            endpoint += direction
        face = j, "U" if side == "L" else "L", endpoint
        dual = reason == "ReducedCost"
        terms = self.residual_terms if dual else self.costs
        weight = self.residual[j] if dual else dict(terms).get(j, 0)
        if weight * direction <= 0:
            return None
        floor = self.bound(terms, face=face)
        return None if floor is None else (self.dual_base if dual else self.offset) + floor

    def apply(self, j, side, value):
        vector = self.side(side)
        old = vector[j]
        if old is None or (value > old if side == "L" else value < old):
            vector[j] = value

    def model_with_box(self):
        return {**self.model, "variable_lower": self.lower, "variable_upper": self.upper}


def validates_bound(box, j, side, value, rows):
    for i in rows:
        limit = box.implied(i, j, side)
        if limit is not None and (limit >= value if side == "L" else limit <= value):
            return True
    return False


def verify_start_box(fixture, incoming_scope, stack):
    box = ExactBox(fixture["model"])
    # The reference snapshots are pre-restart and preserve original indices.
    for change in loaded_csv(stack):
        j = int(change["col"])
        side = change["side"]
        value = Fraction(float(change["value"]))
        kind = int(change["reason"])
        if kind == -7:
            score = box.excluded_score("Objective", j, side, value)
            valid = score is not None and score >= incoming_scope
        elif kind in (-3, -4):
            valid = validates_bound(box, j, side, value, [int(change["index"])])
        else:
            valid = False
        if not valid:
            raise ValueError(f"unverified input box move {change}")
        box.apply(j, side, value)
    for side, expected in (("L", fixture["lower"]), ("U", fixture["upper"])):
        for j, actual in enumerate(box.side(side)):
            claimed = expected[j]
            if actual == claimed:
                continue
            if claimed is None or not validates_bound(box, j, side, Fraction(claimed), box.by_column[j]):
                raise ValueError(f"unverified input box side {j},{side}: {actual} -> {claimed}")


def verify_native_changes(fixture, replay):
    box = ExactBox(fixture["model"], fixture["lower"], fixture["upper"], fixture["row_dual"])
    cutoff = Fraction(fixture["cutoff"])
    counts = Counter()
    for serial, change in enumerate(replay["changes"]):
        j = change["column"]
        reason = change["reason"]
        if change["cutoff"] != fixture["cutoff"]:
            raise ValueError(f"changed cutoff at native step {serial}")
        for side, label in (("L", "lower"), ("U", "upper")):
            new = change[label]
            prev = box.side(side)[j]
            if new == prev:
                continue
            if new is None or (prev is not None and (new < prev if side == "L" else new > prev)):
                raise ValueError(f"box widened at native step {serial}")
            if reason.startswith("Row("):
                valid = validates_bound(box, j, side, Fraction(new), [int(reason[4:-1])])
            else:
                score = box.excluded_score(reason.split("(")[0], j, side, new)
                valid = reason.startswith(("ReducedCost(", "Objective")) and score is not None and score >= cutoff
            if not valid:
                raise ValueError(f"unverified native step {serial}: {change}")
            counts[reason.split("(")[0]] += 1
            box.apply(j, side, new)
    if box.lower != replay["lower"] or box.upper != replay["upper"]:
        raise ValueError("replayed box differs")
    return dict(counts)


def row_closure(box, passes=32):
    changes = Counter()
    for sweep in range(passes):
        before = sum(changes.values())
        for i, row in enumerate(box.rows):
            for side in ("U", "L"):
                rhs = box.model["row_upper" if side == "U" else "row_lower"][i]
                if rhs is None:
                    continue
                low = side == "U"
                activity = box.bound(row, low=low)
                if activity is not None and (activity > rhs if low else activity < rhs):
                    return dict(row=i, side=side, activity=str(activity), rhs=rhs, sweeps=sweep + 1,
                                reason="row activity", changes=changes.total())
                for j, coefficient in row:
                    target = "U" if (coefficient > 0) == low else "L"
                    value = box.implied(i, j, target)
                    old = box.side(target)[j]
                    if value is None or (old is not None and (value <= old if target == "L" else value >= old)):
                        continue
                    box.apply(j, target, value)
                    lo, hi = box.lower[j], box.upper[j]
                    changes[target] += 1
                    if lo is not None and hi is not None and lo > hi:
                        return dict(row=i, column=j, lower=str(lo), upper=str(hi), sweeps=sweep + 1,
                                    reason="crossed endpoints", changes=changes.total())
        if before == changes.total():
            return None
    return None


def verify_prefix(fixture, replay, events, columns, incoming_scope, out):
    lines = [line.split(",") for line in events.read_text().splitlines()]
    begin = next(i for i, fields in enumerate(lines) if fields[:2] == ["state", "neighbourhood_enter"])
    end = next(i for i in range(begin, len(lines)) if lines[i][0] == "local_conflict")
    conflict = lines[end]
    prefix = []
    for fields in lines[begin:end]:
        if fields[0] == "local_restriction":
            _, score, column, side, value = fields
            prefix.append((float(score), columns[int(column)], side, float(value)))
    cap = Fraction(float(conflict[1]))
    if cap > incoming_scope:
        raise ValueError("reference conflict exceeded input cutoff scope")
    box = ExactBox(fixture["model"], replay["lower"], replay["upper"], fixture["row_dual"])
    rational_duals = [Fraction(value).limit_denominator(1000) for value in fixture["row_dual"]]
    rational_box = ExactBox(fixture["model"], replay["lower"], replay["upper"], rational_duals)
    threshold = incoming_scope
    reference_box = ExactBox(fixture["model"], replay["lower"], replay["upper"])
    for score, j, side, value in prefix:
        independently = box.excluded_score("ReducedCost", j, side, value)
        if independently is None or independently < cap or score < float(cap):
            raise ValueError(f"reference prefix moved outside exact scope at {j},{side},{value}")
        rational_score = rational_box.excluded_score("ReducedCost", j, side, value)
        if rational_score is not None:
            independently = max(independently, rational_score)
        threshold = min(threshold, independently)
        reference_box.apply(j, side, value)
    # The local LP is a control for the conflict proof. Only its alternative
    # region scores plus an independently checked integer contradiction can
    # support the carried bound.
    prefix_lp = solve_box(reference_box.model_with_box(), log=Path(f"{out}.prefix-lp.log"))
    verified = row_closure(reference_box)
    if verified is None:
        raise ValueError("exact original-row propagation did not reproduce prefix conflict")
    mutant = ExactBox(fixture["model"], replay["lower"], replay["upper"])
    for _, j, side, value in prefix[:-1]:
        mutant.apply(j, side, value)
    return dict(reference_previous_bound=float(conflict[2]), scoped_threshold=float(cap),
                reference_branch_depth=int(conflict[3]), changes=len(prefix),
                observed_last_restriction=prefix[-1], independently_derived_conflict=verified,
                independent_prefix_lp=prefix_lp,
                omit_last_mutation=dict(conflict=row_closure(mutant)),
                original_lower_bound=float(cap),
                exact_recovered_lower_bound=outward(threshold, "lower"),
                exact_recovered_lower_rational=str(threshold))


def main():
    p = argparse.ArgumentParser(description=__doc__)
    for name in ("frozen", "stack", "out"):
        p.add_argument(f"--{name}", type=Path, required=True)
    p.add_argument("--incoming-scope", type=float, required=True)
    p.add_argument("--events", type=Path)
    p.add_argument("--columns", type=Path)
    args = p.parse_args()
    raw = args.frozen.read_bytes()
    report = json.loads(raw)
    path = Path(f"{args.frozen}.input.json")
    fixture = json.loads(path.read_text())
    scope = Fraction(args.incoming_scope)
    if Fraction(fixture["cutoff"]) > scope:
        raise ValueError("deductions exceed verified incoming scope")
    verify_start_box(fixture, scope, args.stack)
    replay = report["native_replay"]
    result = dict(frozen_report_sha256=digest(raw), input_sha256=digest(path.read_bytes()),
                  input_stack_sha256=digest(args.stack.read_bytes()), incoming_scope=args.incoming_scope,
                  exact_deduction_steps=verify_native_changes(fixture, replay))
    if report["independent_after"].get("exact_infeasibility"):
        cap = fixture["cutoff"]
        lattice = all(Fraction(c).denominator == 1 and k != "continuous"
                      for c, k in zip(fixture["model"]["objective"], fixture["model"]["kinds"]) if c)
        signed_offset = (1 if fixture["model"]["sense"] == "minimize" else -1) * fixture["model"]["objective_offset"]
        lower = signed_offset + math.ceil(Fraction(cap) - Fraction(signed_offset)) if lattice else cap
        result.update(improving_box_infeasible=True, oriented_lower_bound=lower,
                      lattice_lift=lattice, excluded_cap=cap)
    if args.events:
        if not args.columns:
            p.error("--columns required with --events")
        cols = [int(row["original"]) for row in loaded_csv(args.columns)]
        result["prefix"] = verify_prefix(fixture, replay, args.events, cols, scope, args.out)
        result["events_sha256"] = digest(args.events.read_bytes())
    dump(args.out, result)


if __name__ == "__main__":
    main()
