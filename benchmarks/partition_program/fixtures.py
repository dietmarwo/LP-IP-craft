"""Seeded exact-cover fixtures and an independent, integer-cost checker."""

from __future__ import annotations

import hashlib
import json
import random
from dataclasses import dataclass
from functools import cache
from itertools import accumulate

FAMILIES = ("sparse", "clustered", "overlapping")
FOLDS = ("development", "holdout")
PAIRED_SEEDS = (7, 41, 109)
FIXTURE_SEED = 331031


@dataclass(frozen=True)
class Case:
    name: str
    family: str
    fold: str
    rows: int
    columns: tuple[tuple[int, ...], ...]
    costs: tuple[int, ...]
    planted: tuple[int, ...] | None

    @property
    def row_ids(self) -> tuple[int, ...]:
        return tuple(1009 + 13 * row for row in range(self.rows))

    @property
    def column_ids(self) -> tuple[int, ...]:
        return tuple(2003 + 17 * column for column in range(len(self.columns)))

    def snapshot(self, lp):
        return lp.PartitionSnapshot(
            model_id=self.name,
            revision=0,
            row_ids=self.row_ids,
            column_ids=self.column_ids,
            indptr=tuple(accumulate(map(len, self.columns), initial=0)),
            indices=tuple(row for column in self.columns for row in column),
            costs=self.costs,
        )

    def original_model(self, lp, *, packing=False, coefficient=1.0):
        incidence = [[] for _ in range(self.rows)]
        for column, support in enumerate(self.columns):
            for row in support:
                incidence[row].append(column)
        indices = [column for row in incidence for column in row]
        values = [1.0] * len(indices)
        values[0] = coefficient
        return lp.Model(
            sense="minimize",
            objective=self.costs,
            lower=[0.0] * len(self.columns),
            upper=[1.0] * len(self.columns),
            kinds=["binary"] * len(self.columns),
            row_lower=[float("-inf") if packing else 1.0] * self.rows,
            row_upper=[1.0] * self.rows,
            indptr=list(accumulate(map(len, incidence), initial=0)),
            indices=indices,
            values=values,
        )

    def digest(self):
        return hashlib.sha256(
            json.dumps((self.name, self.rows, self.columns, self.costs, self.planted)).encode()
        ).hexdigest()


def check_cover(case: Case, ids) -> int:
    """Check against the original, unmerged columns and recompute the exact cost."""
    by_id = dict(zip(case.column_ids, zip(case.columns, case.costs)))
    covered = set()
    objective = 0
    seen = set()
    for column_id in ids:
        if column_id in seen or column_id not in by_id:
            raise ValueError(f"{case.name}: repeated or unknown column ID {column_id}")
        seen.add(column_id)
        support, cost = by_id[column_id]
        if covered.intersection(support):
            raise ValueError(f"{case.name}: overlapping rows at column {column_id}")
        covered.update(support)
        objective += cost
    if covered != set(range(case.rows)):
        raise ValueError(f"{case.name}: incomplete cover")
    return objective


@cache
def exhaustive_optimum(case: Case) -> int | None:
    """Enumerate all exact covers on a tiny matrix, with no search-kernel calls."""
    if case.rows > 15:
        raise ValueError("exhaustive oracle is restricted to tiny fixtures")
    row_choices = [[] for _ in range(case.rows)]
    for support, cost in zip(case.columns, case.costs):
        mask = sum(1 << row for row in support)
        for row in support:
            row_choices[row].append((mask, cost))

    @cache
    def visit(free):
        if free == 0:
            return 0
        first_free = (free & -free).bit_length() - 1
        best = None
        for mask, cost in row_choices[first_free]:
            if mask & free != mask:
                continue
            suffix = visit(free ^ mask)
            if suffix is not None and (best is None or cost + suffix < best):
                best = cost + suffix
        return best

    return visit((1 << case.rows) - 1)


def _finish(rng, name, family, fold, rows, entries, planted_count):
    order = list(range(len(entries)))
    rng.shuffle(order)
    columns, costs = zip(*(entries[index] for index in order))
    planted = (
        None if planted_count is None
        else tuple(2003 + 17 * index for index, source in enumerate(order) if source < planted_count)
    )
    case = Case(name, family, fold, rows, columns, costs, planted)
    if planted is not None:
        check_cover(case, planted)
    return case


def _synthetic(family, fold, ordinal, rng):
    name = f"{family}-{fold}-{ordinal:02}"
    if ordinal == 0:
        # The first three rows form an odd exact-cover cycle with no singletons.
        # Its LP relaxation is feasible at x=(0.5, 0.5, 0.5).
        entries = [((0, 1), 1), ((1, 2), 1), ((0, 2), 1), ((3, 4), -2), ((3, 4), 6)]
        return _finish(rng, name, family, fold, 5, entries, None)
    if ordinal == 1:
        # Forcing row 0 removes the conflicting column on rows (1, 2).
        # Two disconnected components include ties and negative duplicates.
        entries = [((0, 1), 3), ((2, 3), -1), ((4,), 2), ((5,), 2), ((6,), -3)]
        entries += [((1, 2), -50), ((2, 3), 6), ((4, 5), 4), ((6,), -3)]
        return _finish(rng, name, family, fold, 7, entries, 5)

    rows = 8 + 2 * (ordinal - 2) if ordinal < 4 else 16 + 8 * ordinal
    blocks = [tuple(range(start, min(start + 4, rows))) for start in range(0, rows, 4)]
    entries = []
    for block in blocks:
        if len(block) < 4:
            entries.append((block, 12 * len(block)))
        else:
            entries.extend(((block[:2], 23), (block[2:], 24)))
    planted_count = len(entries)
    singletons = ordinal % 2 == 0
    ties = ordinal in (3, 7)
    if singletons:
        entries.extend(((row,), rng.randint(10, 20)) for row in range(rows))
    for _ in range(rows * {"sparse": 2, "clustered": 5, "overlapping": 10}[family]):
        candidates = list(range(rows))
        max_width = 3
        if family == "clustered":
            block = rng.randrange(len(blocks))
            if rng.randrange(8):
                start = (block // 2) * 8
                candidates = list(range(start, min(start + 8, rows)))
            max_width = 5
        if family == "overlapping":
            max_width = 8
            if rng.randrange(3):
                pivot = rng.randrange(rows)
                candidates = list(range(max(0, pivot - 5), min(rows, pivot + 6)))
        width = rng.randint(2, min(max_width, len(candidates)))
        support = tuple(sorted(rng.sample(candidates, width)))
        cost = 12 * width if ties else rng.randint(6 * width, 16 * width)
        entries.append((support, cost))
    if ties:
        entries = [(support, 12 * len(support)) for support, _ in entries]
    return _finish(rng, name, family, fold, rows, entries, planted_count)


def fixtures(fold=None):
    for family_index, family in enumerate(FAMILIES):
        for fold_index, member in enumerate(FOLDS):
            if fold is not None and member != fold:
                continue
            for ordinal in range(10):
                rng = random.Random(FIXTURE_SEED + 1000 * family_index + 100 * fold_index + ordinal)
                yield _synthetic(family, member, ordinal, rng)


def crew_transfer():
    """Contiguous duties plus optional single-leg fallbacks on six rosters."""
    for roster in range(3):
        for singletons in (False, True):
            rng = random.Random(FIXTURE_SEED + 7000 + 2 * roster + singletons)
            rows = 36 + 12 * roster
            entries = [(tuple(range(start, start + 3)), 35) for start in range(0, rows, 3)]
            planted_count = len(entries)
            for start in range(rows):
                for width in range(2, 7):
                    if start + width <= rows:
                        entries.append((tuple(range(start, start + width)), 10 + 8 * width + rng.randint(0, 9)))
                if start % 6 < 3 and start + 4 < rows:
                    entries.append(((start, start + 2, start + 4), 38 + rng.randint(0, 12)))
            if singletons:
                entries.extend(((row,), 22 + rng.randint(0, 5)) for row in range(rows))
            label = "singletons" if singletons else "no-singletons"
            yield _finish(rng, f"crew-{roster}-{label}", "crew", "transfer", rows, entries, planted_count)


def reference(case):
    if case.rows <= 15:
        return "exhaustive_optimum", exhaustive_optimum(case)
    return "planted_cover", check_cover(case, case.planted)
