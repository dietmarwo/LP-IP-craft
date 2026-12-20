"""Whole-tree item coordinate search for perishable inventory policies."""

from math import isfinite
from random import Random
from time import monotonic

from . import _native, perishable

__all__ = ["improve"]

_MAX_STATES = 850_000
_MAX_ITEM_SECONDS = 2.75
_MAX_SWEEPS = 8
_NATIVE_STATUS = {0: "complete", 1: "state_limit", 2: "item_wall_limit",
                  3: "baseline_mismatch"}
_MODES = ("regular", "express")


class _UnsupportedItem(Exception):
    pass


class _DeadlineReached(Exception):
    pass


def _copy_plan(plan, objective):
    return {"regular": [list(row) for row in plan["regular"]],
            "express": [list(row) for row in plan["express"]],
            "objective_value": objective}


def _item_replay(instance, plan, index, deadline):
    """Return morning volumes and the inventory part of the path cost."""
    item = instance["items"][index]
    days = instance["days"]
    count = len(plan["regular"])
    carry = [list(item["initial"])] + [None] * (count - 1)
    volume = [0] * count
    cost = 0
    regular, express = (plan[mode] for mode in _MODES)
    lead, pack = item["lead"], item["pack"]
    lost, hold, expire = item["lost"], item["hold"], item["expire"]
    for node, stock in enumerate(carry):
        if node % 32 == 0 and monotonic() >= deadline:
            raise _DeadlineReached
        day = (node + 1).bit_length() - 1
        weight = 1 << (days - day - 1)
        packs = express[node][index]
        if lead <= day:
            packs += regular[((node + 1) >> lead) - 1][index]
        stock[-1] += packs * pack
        volume[node] = sum(stock) * item["volume"]
        terminal = node >= count // 2
        for edge in (2 * node, 2 * node + 1):
            missing = instance["demand"][edge][index]
            after_sales = []
            for units in stock:
                sold = min(units, missing)
                after_sales.append(units - sold)
                missing -= sold
            remaining = after_sales[1:]
            cost += weight * (missing * lost + after_sales[0] * expire
                              + sum(remaining) * (hold + expire * terminal))
            if not terminal:
                carry[edge + 1] = remaining + [0]
    return volume, cost


def _lifetime_demand(demands, life):
    """Maximum demand from each receipt node before its new units expire."""
    count = len(demands) // 2
    totals = [0] * len(demands) + [0]
    for _ in range(life):
        totals[:count] = [max(demands[left] + totals[left + 1],
                              demands[left + 1] + totals[left + 2])
                         for left in range(0, len(demands), 2)]
    return totals[:count]


def _supplier_charge(packs, supplier):
    if not packs:
        return 0
    rebate = packs * supplier["rebate"] if packs >= supplier["threshold"] else 0
    return supplier["fee"] - rebate


def _prepare(instance, plan, index, cold, total_cold, inventory_cost, pack_volumes, deadline):
    """Build native rows and the incumbent cost with the other items fixed."""
    item = instance["items"][index]
    supplier = instance["suppliers"][item["supplier"]]
    days = instance["days"]
    count = len(plan["regular"])
    volume, pack, lead = item["volume"], item["pack"], item["lead"]
    pack_volume = pack_volumes[index]
    express_fee = instance["express_fee"]
    residual_cold = [(instance["cold_capacity"] - (total - used)) // volume
                     for total, used in zip(total_cold, cold)]
    if any(not 0 <= qty <= 255 for qty in residual_cold):
        raise _UnsupportedItem
    demands = [row[index] for row in instance["demand"]]
    if max(demands) >= 1 << 50:
        raise _UnsupportedItem
    lifetime = _lifetime_demand(demands, len(item["initial"]))
    other_express = [sum(qty > 0 for qty in row) > (row[index] > 0)
                     for row in plan["express"]]
    other_future_express = [0] * count
    for node in range(count // 2 - 1, -1, -1):
        left, right = 2 * node + 1, 2 * node + 2
        other_future_express[node] = max(other_future_express[left] + other_express[left],
                                         other_future_express[right] + other_express[right])

    group = [i for i, row in enumerate(instance["items"])
             if i != index and row["supplier"] == item["supplier"]]
    config, prices = [], []
    bound = 0
    baseline = inventory_cost
    for node, (regular, express) in enumerate(zip(plan["regular"], plan["express"])):
        if node % 32 == 0 and monotonic() >= deadline:
            raise _DeadlineReached
        day = (node + 1).bit_length() - 1
        weight = 1 << (days - day)
        old_regular, old_express = regular[index], express[index]
        regular_volume = sum(q * v for q, v in zip(regular, pack_volumes))
        express_volume = sum(q * v for q, v in zip(express, pack_volumes))
        regular_room = instance["regular_capacity"][day] - regular_volume + old_regular * pack_volume
        express_room = instance["express_capacity"][day] - express_volume + old_express * pack_volume
        other_packs = sum(regular[i] for i in group)
        express_cap = min(express_room // pack_volume, residual_cold[node] // pack)
        # FIFO can use at most the lifetime demand from a new lot. Retain
        # the incumbent and any quantity needed for regular minimums and rebates.
        express_cap = min(express_cap, max(1, (lifetime[node] + pack - 1) // pack, old_express))
        regular_cap = 0
        if day + lead < days:
            first = ((node + 1) << lead) - 1
            last = first + (1 << lead)
            regular_cap = min(regular_room // pack_volume, min(residual_cold[first:last]) // pack)
            if item["regular"] >= supplier["rebate"]:
                cover = (max(lifetime[first:last]) + pack - 1) // pack
                regular_cap = min(regular_cap, max(1, cover, item["minimum"], old_regular,
                                                   supplier["threshold"] - other_packs))
        if not (0 <= old_regular <= regular_cap <= 255 and 0 <= old_express <= express_cap <= 255):
            raise _UnsupportedItem
        fixed_charge = _supplier_charge(other_packs, supplier)
        regular_prices = [q * item["regular"] + _supplier_charge(other_packs + q, supplier) - fixed_charge
                          for q in range(regular_cap + 1)]
        demand = demands[2 * node:2 * node + 2]
        bound += weight * (max(map(abs, regular_prices)) + express_cap * item["express"] + express_fee
                           + max(demand) * item["lost"]
                           + residual_cold[node] * (item["hold"] + 2 * item["expire"]))
        if bound >= 1 << 60:
            raise _UnsupportedItem
        baseline += weight * (regular_prices[old_regular] + old_express * item["express"]
                              + (express_fee if old_express and not other_express[node] else 0))
        config.extend((weight, residual_cold[node], *demand, regular_cap, express_cap,
                       int(other_express[node]), other_future_express[node], old_regular, old_express))
        prices.extend(regular_prices)
    return config, prices, baseline


def _coordinate(kernel, instance, plan, index, cold, total_cold, inventory_cost,
                pack_volumes, deadline, max_states, item_seconds):
    item = instance["items"][index]
    initial = item["initial"]
    charges = [item[key] for key in ("express", "lost", "hold", "expire")]
    fee = instance["express_fee"]
    if (not 1 <= item["lead"] <= 8 or not 1 <= len(initial) <= 8
            or item["pack"] > 255 or not item["volume"] or item["minimum"] > 255
            or max(initial) > 255 or max(*charges, fee) >= 1 << 50):
        raise _UnsupportedItem
    config, prices, baseline = _prepare(instance, plan, index, cold, total_cold,
                                         inventory_cost, pack_volumes, deadline)
    remaining = deadline - monotonic()
    if remaining < 0.001:
        raise _DeadlineReached
    settings = [int(1000 * min(item_seconds, remaining)), max_states, len(initial), item["lead"],
                item["pack"], item["minimum"], min(instance["express_days"], instance["days"]),
                charges[0], fee, *charges[1:]]
    try:
        code, cost, states, output = kernel(settings, config, prices, list(initial))
    except (ValueError, OverflowError) as error:
        raise _UnsupportedItem from error
    except RuntimeError:
        return "verification_failed", 0, None, []
    status = _NATIVE_STATUS[code]
    if code == 0 and (cost is None or cost > baseline):
        return "baseline_mismatch", states, None, []
    if code == 3 or cost is None:
        return status, states, None, []
    return status, states, baseline - cost, output


def _proposal(plan, index, output, objective):
    candidate = _copy_plan(plan, objective)
    for node, (regular, express) in enumerate(zip(candidate["regular"], candidate["express"])):
        regular[index] = output[2 * node]
        express[index] = output[2 * node + 1]
    return candidate


def _seconds(value, name, maximum=None):
    if type(value) not in (int, float):
        raise TypeError(f"{name} must be a number of seconds")
    if not isfinite(value) or value < 0:
        raise ValueError(f"{name} must be finite and nonnegative")
    if maximum is not None and value > maximum:
        raise ValueError(f"{name} must be at most {maximum}")


def improve(instance, starting_plan, *, time_limit=1.0, seed=0, on_incumbent=None,
            max_states=_MAX_STATES, item_seconds=_MAX_ITEM_SECONDS):
    """Return a replay-checked policy and statistics for bounded item sweeps.

    Each coordinate changes one item's orders across the whole scenario tree.
    The incumbent is checked even at zero time and is never mutated. The
    optional callback receives a copy of the checked start and each strict
    improvement. Time limits are cooperative and full replay can extend them.
    ``max_states`` and ``item_seconds`` cap each native search at 850,000 states
    and 2.75 seconds respectively. A zero cap immediately limits that search.

    The native search supports positive leads and shelf lives up to eight,
    up to ten tree days, and byte-sized state quantities. Unsupported
    coordinates retain their incumbent quantities. ``stats["rounds"]`` records
    the gain, accepted count, and completion of each sweep and its coordinates.
    ``coordinate_optimum`` means a complete sweep found no single-item gain.
    The search gives no global bound.
    """
    _seconds(time_limit, "time_limit")
    _seconds(item_seconds, "item_seconds", _MAX_ITEM_SECONDS)
    if type(max_states) is not int or not 0 <= max_states <= _MAX_STATES:
        raise ValueError(f"max_states must be an integer from 0 to {_MAX_STATES}")

    started = monotonic()
    deadline = started + time_limit
    stats = {"accepted": 0, "status": "unsupported", "rounds": []}
    objective = perishable.evaluate(instance, starting_plan)
    check_time = monotonic() - started
    plan = _copy_plan(starting_plan, objective)
    if on_incumbent is not None:
        on_incumbent(_copy_plan(plan, objective))
    if monotonic() >= deadline:
        stats["status"] = "case_wall_limit"
        return plan, stats

    count = len(plan["regular"])
    items = instance["items"]
    if (not 1 <= instance["days"] <= 10 or not items or count * len(items) > 18_000
            or count * sum(len(item["initial"]) for item in items) > 120_000):
        return plan, stats
    kernel = getattr(_native, "perishable_item_dp", None)
    if kernel is None:
        stats["status"] = "native_unavailable"
        return plan, stats

    order = list(range(len(items)))
    if seed:
        Random(seed).shuffle(order)
    pack_volumes = [item["pack"] * item["volume"] for item in items]
    stats["status"] = "sweep_limit"
    try:
        cold, inventory = map(list, zip(*(_item_replay(instance, plan, index, deadline)
                                         for index in range(len(items)))))
        total_cold = [sum(volumes) for volumes in zip(*cold)]
        for _ in range(_MAX_SWEEPS):
            round_stats = {"accepted": 0, "gain": 0, "exact": False, "coordinates": []}
            stats["rounds"].append(round_stats)
            for index in order:
                verification_deadline = deadline - max(0.001, 1.25 * check_time)
                if monotonic() >= verification_deadline:
                    raise _DeadlineReached
                try:
                    status, states, gain, output = _coordinate(
                        kernel, instance, plan, index, cold[index], total_cold, inventory[index],
                        pack_volumes, verification_deadline, max_states, item_seconds,
                    )
                except _UnsupportedItem:
                    status, states, gain, output = "unsupported", 0, None, []

                entry = {"item": index, "status": status, "states": states, "gain": 0}
                round_stats["coordinates"].append(entry)
                if gain is None or gain < 0 or (gain == 0 and status != "complete"):
                    continue
                if len(output) != 2 * count:
                    entry["status"] = "verification_failed"
                    continue
                orders = zip(plan["regular"], plan["express"])
                if not gain and all(output[2 * node] == regular[index]
                                    and output[2 * node + 1] == express[index]
                                    for node, (regular, express) in enumerate(orders)):
                    continue
                # The native search may use time up to verification_deadline;
                # the reserve after it is for this replay.
                if monotonic() >= deadline:
                    entry["status"] = "case_wall_limit"
                    raise _DeadlineReached
                candidate = _proposal(plan, index, output, objective - gain)
                check_start = monotonic()
                try:
                    candidate_cost = perishable.evaluate(instance, candidate)
                except ValueError:
                    entry["status"] = "verification_failed"
                    continue
                finally:
                    check_time = max(check_time, monotonic() - check_start)
                if not gain:
                    continue

                plan, objective = candidate, candidate_cost
                stats["accepted"] += 1
                round_stats["accepted"] += 1
                round_stats["gain"] += gain
                entry["gain"] = gain
                if on_incumbent is not None:
                    on_incumbent(_copy_plan(plan, objective))
                new_cold, inventory[index] = _item_replay(instance, plan, index, deadline)
                total_cold = [total + new - old
                              for total, new, old in zip(total_cold, new_cold, cold[index])]
                cold[index] = new_cold

            entries = round_stats["coordinates"]
            round_stats["exact"] = all(entry["status"] == "complete" for entry in entries)
            if not round_stats["gain"]:
                if round_stats["exact"]:
                    stats["status"] = "coordinate_optimum"
                elif all(entry["status"] == "unsupported" for entry in entries):
                    stats["status"] = "unsupported"
                else:
                    stats["status"] = "no_gain_with_limits"
                break
    except _DeadlineReached:
        stats["status"] = "case_wall_limit"
    return plan, stats
