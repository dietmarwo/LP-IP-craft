"""Deterministic synthetic LP edits. This module imports neither solver."""

from dataclasses import dataclass, replace
from hashlib import sha256
from math import inf
from random import Random

Bounds = tuple[float, float]
Support = tuple[tuple[int, float], ...]


@dataclass(frozen=True)
class Column:
    id: int
    support: Support
    cost: float
    upper: float = inf


@dataclass(frozen=True)
class Edit:
    rows: tuple[tuple[int, Bounds], ...] = ()
    bounds: tuple[tuple[int, Bounds], ...] = ()
    costs: tuple[tuple[int, float], ...] = ()
    append: tuple[Column, ...] = ()
    disable: tuple[int, ...] = ()
    compact: bool = False
    offset: float | None = None

    @property
    def kind(self):
        return "+".join(
            key for key in ("rows", "bounds", "costs", "append", "disable", "compact", "offset")
            if getattr(self, key) is not None and getattr(self, key) is not False
            and getattr(self, key) != ()
        ) or "noop"


@dataclass(frozen=True)
class Snapshot:
    rows: tuple[Bounds, ...]
    ids: tuple[int, ...]
    matrix: tuple[Support, ...]
    bounds: tuple[Bounds, ...]
    costs: tuple[float, ...]
    sense: str = "minimize"
    offset: float = 0.0
    retired: frozenset[int] = frozenset()

    @classmethod
    def from_columns(cls, rows, columns, **kwargs):
        return cls(
            tuple(rows), tuple(c.id for c in columns), tuple(c.support for c in columns),
            tuple((0.0, c.upper) for c in columns), tuple(c.cost for c in columns), **kwargs,
        )

    def apply(self, edit):
        if edit.compact:
            keep = [j for j, identifier in enumerate(self.ids) if identifier not in self.retired]
            return replace(self, retired=frozenset(), **{
                key: tuple(getattr(self, key)[j] for j in keep)
                for key in ("ids", "matrix", "bounds", "costs")
            })
        rows, bounds, costs = list(self.rows), list(self.bounds), list(self.costs)
        lookup = {identifier: j for j, identifier in enumerate(self.ids)}
        for row, pair in edit.rows:
            rows[row] = pair
        for identifier, pair in edit.bounds:
            bounds[lookup[identifier]] = pair
        for identifier in edit.disable:
            bounds[lookup[identifier]] = (0.0, 0.0)
        for identifier, cost in edit.costs:
            costs[lookup[identifier]] = cost
        return replace(
            self,
            rows=tuple(rows),
            ids=self.ids + tuple(c.id for c in edit.append),
            matrix=self.matrix + tuple(c.support for c in edit.append),
            bounds=tuple(bounds) + tuple((0.0, c.upper) for c in edit.append),
            costs=tuple(costs) + tuple(c.cost for c in edit.append),
            offset=self.offset if edit.offset is None else edit.offset,
            retired=self.retired.union(edit.disable),
        )


@dataclass(frozen=True)
class Trace:
    name: str
    seed: int
    initial: Snapshot
    edits: tuple[Edit, ...]

    @property
    def digest(self):
        return sha256(repr(self).encode("ascii")).hexdigest()

    def revisions(self):
        model = self.initial
        yield "initial", model
        for edit in self.edits:
            model = model.apply(edit)
            yield edit.kind, model


def master(seed, rows, extras, *, upper=inf):
    rng = Random(seed)
    columns = [Column(i, ((i, 1.0),), rng.randint(8, 14), upper) for i in range(rows)]
    for j in range(extras):
        support = tuple((i, 1.0) for i in sorted(rng.sample(range(rows), rng.randint(2, 4))))
        cost = 4 * len(support) + rng.randint(0, 12)
        columns.append(Column(rows + j, support, cost, upper))
    return Snapshot.from_columns([(1.0, 1.0)] * rows, columns)


def scenario_trace(seed, solves, *, family="bounded", rows=24, extras=96):
    model = master(seed, rows, extras, upper=2.0)
    rng = Random(seed + 1)
    scale = (1.0,) * rows
    if family == "scaled":
        scale = tuple(2.0 ** (4 * ((i % 9) - 4)) for i in range(rows))
        model = replace(
            model, rows=tuple((v, v) for v in scale),
            matrix=tuple(tuple((i, v * scale[i]) for i, v in col) for col in model.matrix),
            costs=tuple(c * 64.0 for c in model.costs),
        )
    elif family == "degenerate":
        model = replace(model, costs=tuple(4.0 * len(col) for col in model.matrix))
    elif family == "maximize":
        model = replace(model, sense="maximize", costs=tuple(-c for c in model.costs))
    edits = []
    for k in range(solves - 1):
        i = rng.randrange(rows)
        col = rng.randrange(rows, len(model.ids))
        amount = rng.choice((0.75, 0.875, 1.0, 1.125, 1.25)) * scale[i]
        kind = k % 10
        if family == "interruptions" and kind == 0:
            limit = 2.0 * sum(any(row == 0 for row, _ in col) for col in model.matrix)
            edits.append(Edit(rows=((0, (limit + 1.0, inf)),)))
        elif family == "interruptions" and kind == 1:
            edits.append(Edit(rows=((0, (1.0, 1.0)),)))
        elif kind <= 5:
            bounds = (amount, amount + 0.125 * scale[i]) if kind == 5 else (amount, amount)
            edits.append(Edit(rows=((i, bounds),)))
        elif kind == 6:
            edits.append(Edit(bounds=((col, (0.0, rng.choice((0.0, 0.375, 2.0)))),)))
        elif kind in (7, 8):
            factor = (1 if family != "maximize" else -1) * (64 if family == "scaled" else 1)
            edits.append(Edit(costs=((col, rng.randint(2, 19) * factor),)))
        elif k % 20 == 9:
            edits.append(Edit(offset=rng.choice((-3.0, 1.5, 4.0))))
        else:
            edits.append(Edit())
    return Trace(f"scenario-{family}", seed, model, tuple(edits))


def growing_trace(seed, updates, *, rows=24, extras=60):
    model = master(seed, rows, extras)
    rng = Random(seed + 1)
    next_id = len(model.ids)
    current = model
    edits = []
    thresholds = iter((0.20, 0.40))
    threshold = next(thresholds)
    for k in range(updates):
        inactive = len(current.retired)
        if threshold is not None and inactive / len(current.ids) >= threshold:
            edit = Edit(compact=True)
            threshold = next(thresholds, None)
        elif k % 4 in (1, 3):
            candidates = [j for j, ident in enumerate(current.ids)
                          if ident >= rows and current.bounds[j][1] != 0.0]
            count = min(len(candidates), max(1, len(current.ids) // 10))
            cheap = sorted(candidates, key=current.costs.__getitem__)[:1]
            rest = rng.sample([j for j in candidates if j not in cheap], max(0, count - 1))
            edit = Edit(disable=tuple(current.ids[j] for j in cheap + rest))
        elif k % 4 == 0:
            # Duplicate an existing support. Alternate a large price improvement
            # with a price that leaves the existing solution optimal.
            j = rng.randrange(rows, len(model.ids))
            cost = 1.0 if k % 8 == 0 else 100.0 + model.costs[j]
            edit = Edit(append=(Column(next_id, model.matrix[j], cost),))
            next_id += 1
        else:
            supports = [tuple((i, 1.0) for i in sorted(rng.sample(range(rows), rng.randint(2, 4))))
                        for _ in range(4)]
            edit = Edit(append=tuple(Column(next_id + j, col, rng.randint(1, 40))
                                     for j, col in enumerate(supports)))
            next_id += len(supports)
        current = current.apply(edit)
        edits.append(edit)
    return Trace("growing", seed, model, tuple(edits))


def golden_trace():
    columns = (Column(0, ((0, 1.0),), 4.0), Column(1, ((1, 1.0),), 5.0),
               Column(2, ((0, 1.0), (1, 1.0)), 8.0))
    model = Snapshot.from_columns(((1.0, 1.0),) * 2, columns)
    return Trace("golden", 0, model, (
        Edit(append=(Column(30, columns[2].support, 7.0),)),
        Edit(disable=(30,)), Edit(compact=True),
    ))
