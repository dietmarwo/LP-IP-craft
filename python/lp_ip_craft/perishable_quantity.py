"""Bounded joint quantity search for a checked perishable inventory policy."""

from collections import deque
from dataclasses import dataclass
from functools import lru_cache
from math import isfinite
from random import Random
from time import monotonic

from . import perishable


@dataclass(frozen=True)
class _Cell:
    mode: int
    node: int
    item: int
    current: int
    minimum: int
    limit: int
    target: int
    priority: int

    def edit(self, quantity):
        return self.mode, self.node, self.item, quantity

    def increases(self):
        return dict.fromkeys((self.target, max(self.minimum, self.current + 1)))

    def decreases(self):
        return dict.fromkeys((max(self.current - 1, self.minimum), self.target, 0))


def _cells(problem, orders, root, window_days, preserve, deadline):
    # Only the paths to a few representative arrival nodes are traversed here.
    # These targets rank proposals. The full FIFO evaluator decides acceptance.
    @lru_cache(maxsize=1024)
    def morning(node, i):
        item = problem.items[i]
        stock = item.initial
        if node:
            parent = (node - 1) // 2
            stock, _ = perishable._consume(
                morning(parent, i), problem.demand[node - 1][i], item, False)
        source = problem.sources[node][i]
        packs = orders[1][node][i] + (orders[0][source][i] if source >= 0 else 0)
        return perishable._receive(stock, packs * item.pack)

    for offset in range(min(window_days, problem.days - problem.depth[root])):
        first = ((root + 1) << offset) - 1
        for node in range(first, first + (1 << offset)):
            day = problem.depth[node]
            active = {item.supplier for item, q in zip(problem.items, orders[0][node]) if q}
            for mode in range(2):
                if mode and preserve and not any(orders[1][node]):
                    continue
                for i, item in enumerate(problem.items):
                    if monotonic() >= deadline:
                        raise perishable._SearchLimit
                    if not mode and preserve and item.supplier not in active:
                        continue
                    current = orders[mode][node][i]
                    limit = max(current, problem.bounds[mode][day][i])
                    minimum = 1 if mode else max(1, item.minimum)
                    if limit < minimum:
                        continue
                    lead = 0 if mode else item.lead
                    first_arrival = ((node + 1) << lead) - 1
                    stride = max(1, (1 << lead) // 4)
                    deficits = []
                    for arrival in range(first_arrival, first_arrival + (1 << lead), stride):
                        without_order = sum(morning(arrival, i)) - current * item.pack
                        deficits.extend(max(0, problem.demand[e][i] - without_order)
                                        for e in (2 * arrival, 2 * arrival + 1))
                    target = (sum(deficits) + len(deficits) * item.pack - 1) // (
                        len(deficits) * item.pack)
                    target = min(limit, max(minimum, target)) if target else 0
                    priority = ((target - current) * item.pack * item.lost
                                * problem.edge_weight[node])
                    yield _Cell(mode, node, i, current, minimum, limit, target, priority)


def _exchanges(problem, orders, receivers, donors, deadline, attempts):
    room_by_row = {}
    for receiver in receivers:
        item = problem.items[receiver.item]
        key = receiver.mode, receiver.node
        if key not in room_by_row:
            receiver_row = orders[receiver.mode][receiver.node]
            used = sum(q * entry.pack_volume for q, entry in zip(receiver_row, problem.items))
            room_by_row[key] = problem.caps[receiver.mode][problem.depth[receiver.node]] - used
        room = room_by_row[key]
        for donor in donors:
            if monotonic() >= deadline:
                raise perishable._SearchLimit
            if not attempts:
                return
            attempts -= 1
            if donor.item == receiver.item:
                continue
            donor_volume = problem.items[donor.item].pack_volume
            same_row = (donor.mode, donor.node) == (receiver.mode, receiver.node)
            for quantity in receiver.increases():
                if not receiver.current < quantity <= receiver.limit:
                    continue
                added = (quantity - receiver.current) * item.pack_volume
                room_needed = added - room if same_row else added
                alternatives = list(donor.decreases())
                if donor_volume and room_needed > 0:
                    released = (room_needed + donor_volume - 1) // donor_volume
                    remaining = donor.current - released
                    alternatives.insert(0, remaining if remaining >= donor.minimum else 0)
                for reduce_to in dict.fromkeys(alternatives):
                    if not 0 <= reduce_to < donor.current:
                        continue
                    if same_row and added > room + (donor.current - reduce_to) * donor_volume:
                        continue
                    yield receiver.edit(quantity), donor.edit(reduce_to)


def _bundles(problem, orders, cells):
    # A shared order can cross its rebate threshold only as a bundle.
    groups = {}
    for cell in cells:
        supplier = problem.items[cell.item].supplier if not cell.mode else None
        groups.setdefault((cell.mode, cell.node, supplier), []).append(cell)
    for (mode, node, supplier), group in groups.items():
        increases = [cell.edit(max(cell.target, cell.minimum, cell.current + 1))
                     for cell in group if cell.current < cell.limit]
        decreases = [cell.edit(cell.target) for cell in group if cell.target < cell.current]
        for edits in (increases, decreases):
            for size in range(2, min(3, len(edits)) + 1):
                yield tuple(edits[:size])
        if supplier is None or len(increases) < 2 or not problem.suppliers[supplier].rebate:
            continue
        current_packs = sum(orders[mode][node][i] for i in problem.groups[supplier])
        gap = problem.suppliers[supplier].threshold - current_packs
        if gap > 1:
            offers = []
            for cell in group:
                quantity = min(cell.limit, max(cell.minimum, cell.current + (gap + 1) // 2))
                if quantity > cell.current:
                    offers.append(cell.edit(quantity))
            if len(offers) >= 2:
                yield tuple(offers[:2])


def _single_edits(cells):
    for cell in cells:
        for quantity in dict.fromkeys((*cell.increases(), *cell.decreases())):
            if quantity != cell.current:
                yield (cell.edit(quantity),)


def _proposals(problem, orders, root, window_days, preserve, deadline, random, budget):
    cells = list(_cells(problem, orders, root, window_days, preserve, deadline))
    random.shuffle(cells)
    helpful = sorted(cells, key=lambda cell: -cell.priority)
    receivers = [cell for cell in helpful if cell.current < cell.limit]
    donors = [cell for cell in reversed(helpful) if cell.current]
    sources = deque((_exchanges(problem, orders, receivers, donors, deadline, 16 * budget),
                     _bundles(problem, orders, helpful), _single_edits(helpful)))
    # Bound proposal generation even when most edits break a fixed activation.
    seen = set()
    for _ in range(12 * budget):
        if not sources:
            break
        if monotonic() >= deadline:
            raise perishable._SearchLimit
        source = sources.popleft()
        edits = next(source, None)
        if edits is None:
            continue
        sources.append(source)
        key = tuple(sorted(edits))
        if key not in seen:
            seen.add(key)
            yield key


def _edited_rows(problem, orders, edits, preserve):
    rows = {}
    for mode, node, i, quantity in edits:
        item = problem.items[i]
        minimum = 1 if mode else max(1, item.minimum)
        if quantity and not minimum <= quantity <= problem.bounds[mode][problem.depth[node]][i]:
            return None
        key = mode, node
        if key not in rows:
            rows[key] = orders[mode][node].copy()
        rows[key][i] = quantity
    for (mode, node), row in rows.items():
        if sum(q * item.pack_volume for q, item in zip(row, problem.items)) > (
                problem.caps[mode][problem.depth[node]]):
            return None
        if preserve:
            previous = orders[mode][node]
            if mode and bool(any(row)) != bool(any(previous)):
                return None
            if not mode:
                active = {item.supplier for q, item in zip(row, problem.items) if q}
                before = {item.supplier for q, item in zip(previous, problem.items) if q}
                if active != before:
                    return None
    return rows


def _root(problem, iteration, window_days, random):
    if iteration % 3 == 0:
        return (iteration // 3) % problem.nodes
    depth = (max(0, problem.days - window_days) if iteration % 3 == 1
             else random.randrange(problem.days))
    return (1 << depth) - 1 + random.randrange(1 << depth)


def improve(instance, starting_plan, time_limit=1.0, *, seed=0, workers=1,
            window_days=2, max_iterations=8, batch_size=24, max_batch_bytes=32_000_000,
            preserve_activations=True, on_incumbent=None):
    """Return a checked policy at least as good as ``starting_plan``.

    Search at most ``max_iterations`` batches with at most ``batch_size``
    full FIFO replays per batch. ``max_batch_bytes`` limits estimated candidate
    buffer allocations. Windows are subtrees of at most ``window_days`` levels
    (one to four). By default, regular supplier activations and express order
    days are fixed at their incumbent values. There is no optimality bound.

    A finite time limit is cooperative. Input checking, an in-flight batch
    and the final replay of its best candidate can extend it. Use
    ``time_limit=None`` for deterministic fixed work.
    The incumbent is checked even at zero time and is never mutated.
    ``on_incumbent`` receives a copy of the start and every accepted policy.
    """
    if time_limit is not None:
        if type(time_limit) not in (int, float):
            raise TypeError("time_limit must be a number of seconds or None")
        if not isfinite(time_limit) or time_limit < 0:
            raise ValueError("time_limit must be finite and nonnegative")
    for name, value, minimum in (("workers", workers, 1), ("window_days", window_days, 1),
                                 ("max_iterations", max_iterations, 0), ("batch_size", batch_size, 1),
                                 ("max_batch_bytes", max_batch_bytes, 0)):
        perishable._integer(value, name, minimum)
    if window_days > 4:
        raise ValueError("window_days must be at most 4")
    if type(preserve_activations) is not bool:
        raise TypeError("preserve_activations must be a bool")
    started = monotonic()
    deadline = float("inf") if time_limit is None else started + time_limit
    problem = perishable._Problem(instance)
    orders, objective = perishable._checked_start(problem, starting_plan)
    perishable._report(on_incumbent, orders, objective)

    # The dense incumbent is packed once per batch. Native replay materializes
    # candidate matrices in a window of at most 4 MiB, or one oversized policy.
    # Charge each candidate for its edits and worker scratch, which a worker
    # can reuse. The input, incumbent and prepared evaluator are excluded.
    dense_policy = 16 * problem.nodes * problem.width
    packed_base = 1024 + 32 * problem.nodes + dense_policy
    replay_scratch = (problem.days + 1) * 32 * sum(len(item.initial) for item in problem.items)
    per_candidate = 2048 + replay_scratch
    remaining_bytes = max_batch_bytes - packed_base
    native_window = max(4 * 1024**2, dense_policy)
    single_window = remaining_bytes // (per_candidate + dense_policy)
    multi_window = (remaining_bytes - native_window) // per_candidate
    capacity = min(batch_size, max(single_window, multi_window))
    if capacity <= 0 or not problem.nodes or not problem.width or monotonic() >= deadline:
        return perishable._solution(orders, objective)
    random = Random(seed)
    replay = None
    seconds_per_candidate = None
    reserve = 0.0
    for iteration in range(max_iterations):
        remaining = deadline - monotonic() - reserve
        if remaining <= 0:
            break
        size = capacity
        if time_limit is not None:
            if seconds_per_candidate is None:
                size = min(capacity, 4)
            else:
                affordable = remaining / seconds_per_candidate
                if affordable < capacity:
                    size = max(1, int(affordable))
        root = _root(problem, iteration, window_days, random)
        candidates = []
        try:
            for edits in _proposals(problem, orders, root, window_days,
                                    preserve_activations, deadline, random, size):
                if _edited_rows(problem, orders, edits, preserve_activations) is not None:
                    candidates.append(edits)
                    if len(candidates) == size:
                        break
            if not candidates or monotonic() + reserve >= deadline:
                continue
            if replay is None:
                replay = perishable._BatchReplay(problem)
            if monotonic() + reserve >= deadline:
                break
            before = monotonic()
            costs = replay.evaluate_replacements(orders, candidates, workers=workers)
            seconds_per_candidate = max(1e-9, (monotonic() - before) / len(candidates))
        except (perishable._SearchLimit, ValueError, RuntimeError, MemoryError, OverflowError):
            break
        best = min((i for i, cost in enumerate(costs) if cost is not None and cost < objective),
                   key=costs.__getitem__, default=None)
        if best is not None:
            rows = _edited_rows(problem, orders, candidates[best], preserve_activations)
            accepted_orders = [matrix.copy() for matrix in orders]
            for (mode, node), row in rows.items():
                accepted_orders[mode][node] = row
            before = monotonic()
            try:
                checked = perishable._evaluate(problem, accepted_orders)
            except ValueError:
                continue
            reserve = max(reserve, monotonic() - before)
            if checked != costs[best]:
                continue
            orders, objective = accepted_orders, checked
            perishable._report(on_incumbent, orders, objective)
    return perishable._solution(orders, objective)
