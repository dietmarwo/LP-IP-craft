#!/usr/bin/env python3
"""Check the composed Stage 6 root prefix on lectsched-2."""

import argparse
from collections import defaultdict
from hashlib import sha256
from itertools import zip_longest
import json
import os
from pathlib import Path
import subprocess

from run_stage6_live import model_tape, parse_mps, read_text
from run_stage6_presolve import compare, number, records


LP_INPUT = {
    "root-lp-input", "root-lp-options", "root-lp-col", "root-lp-row", "root-lp-entry",
}
LP_EXACT = {
    "root-lp-rebuild", "root-lp-pivot", "root-lp-flip", "root-lp-finish",
    "root-lp-row-basis",
}
ROUNDING = {
    "root-round-start", "root-round-rank", "root-round-fix", "root-round-change",
    "root-round-reason", "search-reconvergence",
}
SEPARATION = {
    "root-fractional", "probe-side", "probe-bound", "probe-reason", "root-probe-global",
    "root-implied-cut", "root-clique-cut", "root-tableau-selected", "root-tableau-ranked",
    "root-tableau-aggregate", "root-tableau-transformed", "root-tableau-preprocessed",
    "root-tableau-lifted", "root-tableau-cut", "root-tableau-pool-count", "root-cuts-selected",
    "root-path-aggregate", "root-path-cut", "root-path-pool-count",
    "root-modk-equation", "root-modk-weight", "root-modk-cut", "root-modk-pool-count",
    "root-cut-selected",
}
SNAPSHOTS = {
    "initial-rows": "initial-sweep",
    "initial-columns": "initial-columns",
    "fast": "first-fast",
    "parallel": "parallel",
    "final": "final",
}


def read_trace(path, oracle=False):
    values = defaultdict(list)
    call = None
    separating = False
    for line in path.read_text().splitlines():
        key, *args = line.split()
        if (key == "root-round-start" and values[key]) or key == "root-next-round-start":
            break
        if key == "root-lp-call":
            call = int(args[0])
        elif key == ("root-separation" if oracle else "root-fractional"):
            separating |= not oracle or args[0] == "start"
            if oracle:
                values[key].append((args[0], *map(number, args[1:])))
                continue
        if key in LP_INPUT | LP_EXACT | {"root-lp-point"} and call is not None:
            values[call, key].append(tuple(map(number, args)))
        elif key in ROUNDING | {"root-lp-primal-violation", "root-lp-warm-bound",
                                 "root-native-pool-count"}:
            values[key].append(tuple(map(number, args)))
        elif separating:
            if key == "native-side":
                key = "probe-side"
            elif key == "native-global":
                key = "root-probe-global"
            elif key == "probe-side" and oracle:
                if args[3] != "0":
                    raise ValueError("Root probes must run with dual fixing disabled")
                args.pop(3)
            if key in SEPARATION:
                values[key].append(tuple(map(number, args)))
    return values


def read_next_round(path, oracle=False):
    values = defaultdict(list)
    rounding = 0
    separating = False
    for line in path.read_text().splitlines():
        key, *args = line.split()
        if oracle and key == "root-round-start":
            rounding += 1
            if rounding > 2:
                break
        if oracle and rounding == 2:
            if key == "root-separation" and args[0] == "start":
                separating = True
            elif key == "root-separation" and args[0] == "cliques":
                values["root-next-pool-count"].append((number(args[1]),))
                break
            elif key in ROUNDING and key != "search-reconvergence":
                values[key.replace("root-round", "root-next-round", 1)].append(
                    tuple(map(number, args)))
            elif key == "search-reconvergence" and not separating:
                values["root-next-reconvergence"].append(tuple(map(number, args)))
            elif separating:
                alias = {
                    "root-fractional": "fractional", "probe-side": "native-side",
                    "probe-bound": "probe-bound", "probe-reason": "probe-reason",
                    "root-probe-global": "native-global", "root-implied-cut": "implied-cut",
                    "root-clique-cut": "clique-cut",
                }.get(key)
                if alias:
                    if key == "probe-side":
                        if args[3] != "0":
                            raise ValueError("Root probes must run with dual fixing disabled")
                        args.pop(3)
                    values[f"root-next-{alias}"].append(tuple(map(number, args)))
        elif not oracle and key == "root-next-separators":
            break
        elif not oracle and key.startswith("root-next-"):
            values[key].append(tuple(map(number, args)))
    return values


def numeric_agreement(reference, native, tolerance, numeric_fields):
    worst = 0.0
    matched = 0
    for a, b in zip_longest(reference, native):
        if a is None or b is None or len(a) != len(b):
            return {"matched_prefix": matched, "first_difference": {"highs": a, "rust": b}}
        for i, (x, y) in enumerate(zip(a, b)):
            if x == y:
                continue
            if not numeric_fields(i) or not abs(x - y) <= tolerance:
                return {"matched_prefix": matched, "first_difference": {"highs": a, "rust": b}}
            worst = max(worst, abs(x - y))
        matched += 1
    return {"matched_prefix": matched, "maximum_absolute_delta": worst, "first_difference": None}


def read_expanded_rounds(path, limit):
    """Record each separation after an LP with active cuts and its ensuing solve."""
    rounds = []
    active = None
    with path.open() as trace:
        for line in trace:
            if not line.startswith(("root-round-start", "root-next-", "root-separation ",
                                    "root-tableau-", "root-path-", "root-modk-", "root-cut",
                                    "root-lp-")):
                continue
            key, *args = line.split()
            if key in {"root-round-start", "root-next-round-start"}:
                active = None
            elif key == "root-next-separators":
                if len(rounds) == limit:
                    break
                active = defaultdict(list)
                rounds.append(active)
            elif active is not None:
                if key == "root-separation":
                    if args[0] == "separator":
                        active["separator-pool-sizes"].append((number(args[1]),))
                    if args[0] == "end":
                        active = None
                elif key.endswith("-pool-count"):
                    active["separator-pool-sizes"].append(tuple(map(number, args)))
                elif key in SEPARATION | LP_INPUT | LP_EXACT | {"root-cut-row", "root-lp-point"}:
                    active[key].append(tuple(map(number, args)))
    return rounds


def compare_expanded_round(expected, actual, tolerance):
    coefficients = lambda i: i >= 2 and i % 2 == 0
    numeric = {
        "root-cut-row": lambda i: i >= 2,
        "root-tableau-selected": lambda i: i == 2,
        "root-tableau-ranked": lambda i: i == 2,
        "root-tableau-aggregate": lambda i: i > 0 and i % 2 == 0,
        "root-tableau-transformed": lambda i: i == 2 or (i >= 4 and i % 4 != 0),
        "root-tableau-preprocessed": lambda i: i == 2 or (i >= 6 and (i - 6) % 4 != 0),
        "root-tableau-lifted": coefficients,
        "root-tableau-cut": coefficients,
        "root-path-aggregate": lambda i: i == 1 or (i >= 4 and i % 2 == 0),
        "root-path-cut": coefficients,
        "root-modk-cut": coefficients,
        "root-cut-selected": lambda i: i % 2 == 1,
        "root-lp-point": lambda i: i == 1,
    }
    keys = set(expected) | set(actual) | {"root-cut-row", "root-lp-finish", "root-cuts-selected"}
    events = {}
    for key in sorted(keys):
        a = expected.get(key, [])
        b = actual.get(key, [])
        if key == "separator-pool-sizes":
            # The last HiGHS separator is the scheduling separator. This witness
            # has no scheduling structure, so require the pool to remain unchanged.
            b = b + b[-1:]
        events[key] = numeric_agreement(a, b, tolerance, numeric[key]) if key in numeric else compare(a, b)
    return events


def read_rounding_attempts(path, limit):
    attempts = []
    active = None
    with path.open() as trace:
        for line in trace:
            if not line.startswith(("root-round-", "root-next-round-", "search-conflict ",
                                    "search-reconvergence ", "root-next-conflict ",
                                    "root-next-reconvergence ")):
                continue
            key, *args = line.split()
            key = key.replace("root-next-round-", "root-round-", 1)
            if key == "root-round-start":
                if len(attempts) == limit:
                    break
                active = [("start", *map(number, args))]
                attempts.append(active)
            elif active is not None:
                event = key.removeprefix("root-round-")
                if event == "rank":
                    args = args[:3]
                elif key.endswith(("-conflict", "-reconvergence")):
                    event = key.rsplit("-", 1)[-1]
                active.append((event, *map(number, args)))
                if event == "end":
                    active = None
    return attempts


def read_clique_work(path, limit):
    budgets = []
    queries = []
    with path.open() as trace:
        for line in trace:
            if line.startswith(("root-clique-input ", "root-clique-budget ")):
                budgets.append(tuple(map(number, line.split()[-2:])))
            elif line.startswith("root-clique-queries "):
                queries.append(number(line.split()[1]))
                if len(queries) == limit:
                    break
    return list(zip(budgets, queries, strict=True))


def read_center_trials(path):
    center = []
    trials = []
    active = False
    with path.open() as trace:
        for line in trace:
            if line.startswith("root-central-rounding "):
                active = True
            elif active and line.startswith("root-central-end"):
                break
            elif active and line.startswith("root-central-point "):
                center = list(map(number, line.split()[1:]))
            elif active and line.startswith("root-central-alpha "):
                trials.append((number(line.split()[1]), []))
            elif active and trials and line.startswith(("search-conflict ", "search-reconvergence ")):
                key, *args = line.split()
                trials[-1][1].append((key, *map(number, args)))
    return center, trials


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    for name in ("highs", "rust", "model", "out"):
        parser.add_argument("--" + name, required=True, type=Path)
    parser.add_argument("--require-match", action="store_true")
    parser.add_argument("--require-tableau-match", action="store_true")
    parser.add_argument("--require-path-match", action="store_true")
    parser.add_argument("--require-separation-match", action="store_true")
    parser.add_argument("--require-cut-lp-match", action="store_true")
    parser.add_argument("--require-next-round-match", action="store_true")
    parser.add_argument("--separator-rounds", type=int, default=2)
    parser.add_argument("--require-expanded-rounds-match", action="store_true")
    parser.add_argument("--require-rounding-match", action="store_true")
    center_source = parser.add_mutually_exclusive_group()
    center_source.add_argument("--replay-center", action="store_true",
                               help="diagnostic replay using the reference analytic center as input")
    center_source.add_argument("--oracle-center", action="store_true",
                               help="test-only IPX calculation on the Rust presolved LP")
    center_source.add_argument("--native-center", action="store_true",
                               help="compute the center with the experimental Rust IPX path")
    args = parser.parse_args()
    if args.separator_rounds < 2:
        parser.error("--separator-rounds must include the first two rounds")
    out = args.out.resolve()
    out.mkdir(parents=True, exist_ok=True)
    model, _ = parse_mps(read_text(args.model))
    tape = ("\n".join(model_tape(model)) + "\n").encode()
    oracle_trace = out / "highs.trace"
    native_trace = out / "rust.trace"
    env = dict(os.environ, LPIP_LAYER_ROOT_LP="1", LPIP_LAYER_WARM_LP="1", LPIP_LAYER_CUT_LP="1",
               LPIP_LAYER_SEPARATOR_ROUNDS=str(args.separator_rounds),
               LPIP_LAYER_ROOT_PRESOLVE_STATE=str(out / "highs-lp"))
    subprocess.run([args.highs, "live", args.model, oracle_trace, "on", "30"],
                   check=True, env=env, timeout=90)
    env = dict(os.environ, LPIP_LAYER_ROOT_PRESOLVE_STATE=str(out / "rust-lp"),
               LPIP_LAYER_SEPARATOR_ROUNDS=str(args.separator_rounds))
    env.pop("LPIP_LAYER_CENTRE_REPLAY", None)
    env.pop("LPIP_LAYER_CENTRE_ORACLE", None)
    if args.replay_center or args.oracle_center or args.native_center:
        center, center_trials = read_center_trials(oracle_trace)
        if not center:
            raise SystemExit("The reference did not reach analytic-center rounding")
    if args.replay_center:
        center_tape = out / "center.tape"
        center_tape.write_text(" ".join(map(str, center)) + "\n")
        env["LPIP_LAYER_CENTRE_REPLAY"] = str(center_tape)
    env.pop("LPIP_LAYER_CENTRE_NATIVE", None)
    if args.native_center:
        env["LPIP_LAYER_CENTRE_NATIVE"] = "1"
    if args.oracle_center:
        env["LPIP_LAYER_CENTRE_ORACLE"] = str(args.highs.resolve())
    with native_trace.open("wb") as trace, (out / "rust.log").open("wb") as log:
        subprocess.run([args.rust, "mip-presolve-prefix", "root-lp"], input=tape,
                       stdout=trace, stderr=log, check=True, env=env, timeout=120)
    reference = read_trace(oracle_trace, oracle=True)
    native = read_trace(native_trace)
    cold = {key: compare(reference[0, key], native[0, key])
            for key in sorted(LP_INPUT | LP_EXACT)}
    warm = {key: compare(reference[1, key], native[1, key]) for key in sorted(LP_EXACT)}
    warm["root-lp-warm-bound"] = compare(
        [changed[:3] for old, changed in zip(reference[0, "root-lp-col"],
                                             reference[1, "root-lp-col"], strict=True)
         if old != changed],
        native["root-lp-warm-bound"],
    )
    rounding = {key: compare(reference[key], native[key]) for key in sorted(ROUNDING)}
    states = {a: compare(records(out / f"highs-lp.{a}"), records(out / f"rust-lp.{b}"))
              for a, b in SNAPSHOTS.items()}
    tolerance = 1e-9
    for call, events in ((0, cold), (1, warm)):
        events["root-lp-point"] = numeric_agreement(
            reference[call, "root-lp-point"], native[call, "root-lp-point"],
            tolerance, lambda i: i == 1,
        )
    separation = {
        key: compare(reference[key], native[key])
        for key in ("probe-side", "probe-bound", "probe-reason", "root-probe-global",
                    "root-implied-cut", "root-clique-cut")
    }
    for key, numeric in (
        ("root-fractional", lambda i: i == 1),
        ("root-tableau-selected", lambda i: i == 2),
        ("root-tableau-ranked", lambda i: i == 2),
        ("root-tableau-aggregate", lambda i: i > 0 and i % 2 == 0),
    ):
        expected = reference[key]
        actual = native[key]
        if key == "root-tableau-aggregate":
            # The oracle stops earlier if the score falls below its cut-dependent threshold.
            actual = actual[:len(expected)]
        separation[key] = numeric_agreement(expected, actual, tolerance, numeric)
    violation = native["root-lp-primal-violation"]
    tableau = {
        key: numeric_agreement(reference[key], native[key], tolerance, fields)
        for key, fields in (
            ("root-tableau-aggregate", lambda i: i > 0 and i % 2 == 0),
            ("root-tableau-transformed", lambda i: i == 2 or (i >= 4 and i % 4 != 0)),
            ("root-tableau-preprocessed", lambda i: i == 2 or (i >= 6 and (i - 6) % 4 != 0)),
            ("root-tableau-lifted", lambda i: i >= 2 and i % 2 == 0),
            ("root-tableau-cut", lambda i: i >= 2 and i % 2 == 0),
        )
    }
    pool_sizes = [record[1:2] for record in reference["root-separation"] if record[0] == "separator"]
    tableau["end-pool-size"] = compare(pool_sizes[:1], native["root-tableau-pool-count"])
    tableau_matches = all(item["first_difference"] is None and item["matched_prefix"] > 0
                          for item in tableau.values())
    path = {
        key: numeric_agreement(reference[key], native[key], tolerance,
                               lambda i, first=first: i >= first and i % 2 == 0)
        for key, first in (("root-path-aggregate", 4), ("root-path-cut", 2))
    }
    path["end-pool-size"] = compare(pool_sizes[1:2], native["root-path-pool-count"])
    path_matches = all(item["first_difference"] is None and item["matched_prefix"] > 0
                       for item in path.values())
    modular = {key: compare(reference[key], native[key])
               for key in ("root-modk-equation", "root-modk-weight")}
    modular["root-modk-cut"] = numeric_agreement(
        reference["root-modk-cut"], native["root-modk-cut"], tolerance,
        lambda i: i >= 2 and i % 2 == 0,
    )
    modular["end-pool-size"] = compare(pool_sizes[2:3], native["root-modk-pool-count"])
    selection = {
        "count": compare(reference["root-cuts-selected"], native["root-cuts-selected"]),
        "rows": numeric_agreement(reference["root-cut-selected"], native["root-cut-selected"],
                                  tolerance, lambda i: i % 2 == 1),
    }
    separation_matches = all(
        item["first_difference"] is None and item["matched_prefix"] > 0
        for item in [*modular.values(), *selection.values()]
    )
    cut_lp = {key: compare(reference[2, key], native[2, key])
              for key in sorted(LP_INPUT | LP_EXACT)}
    cut_lp["root-lp-point"] = numeric_agreement(
        reference[2, "root-lp-point"], native[2, "root-lp-point"],
        tolerance, lambda i: i == 1,
    )
    cut_lp_matches = all(item["first_difference"] is None and item["matched_prefix"] > 0
                         for item in cut_lp.values())
    ref_next = read_next_round(oracle_trace, oracle=True)
    rust_next = read_next_round(native_trace)
    second_round = {
        key: compare(ref_next[key], rust_next[key])
        for key in ("root-next-round-start", "root-next-round-fix", "root-next-round-change",
                    "root-next-round-reason")
    }
    # The saved order determines the next rounding attempt. Live clique degrees
    # are diagnostic fields and can change after the order was computed.
    second_round["root-next-round-rank"] = compare(
        [rank[:3] for rank in ref_next["root-next-round-rank"]],
        [rank[:3] for rank in rust_next["root-next-round-rank"]],
    )
    second_round["root-next-fractional"] = numeric_agreement(
        ref_next["root-next-fractional"], rust_next["root-next-fractional"], tolerance,
        lambda i: i == 1,
    )
    for key in ("root-next-reconvergence", "root-next-native-side", "root-next-probe-bound",
                "root-next-probe-reason", "root-next-native-global", "root-next-implied-cut",
                "root-next-clique-cut", "root-next-pool-count"):
        second_round[key] = compare(ref_next[key], rust_next[key])
    second_round_matches = all(
        item["first_difference"] is None and
        (item["matched_prefix"] > 0 or key == "root-next-native-global")
        for key, item in second_round.items()
    )
    expanded_count = args.separator_rounds - 1
    expected_rounds = read_expanded_rounds(oracle_trace, expanded_count)
    actual_rounds = read_expanded_rounds(native_trace, expanded_count)
    expanded_rounds = [compare_expanded_round(a or {}, b or {}, tolerance)
                       for a, b in zip_longest(expected_rounds, actual_rounds)]
    expanded_round_matches = [
        all(event["first_difference"] is None for event in events.values())
        and all(events[key]["matched_prefix"] > 0
                for key in ("root-cut-row", "root-lp-finish", "root-cuts-selected"))
        for events in expanded_rounds
    ]
    expanded_rounds_match = (len(expanded_round_matches) == expanded_count
                             and all(expanded_round_matches))
    clique_work = compare(read_clique_work(oracle_trace, args.separator_rounds),
                          read_clique_work(native_trace, args.separator_rounds))
    clique_work_matches = (clique_work["first_difference"] is None
                           and clique_work["matched_prefix"] == args.separator_rounds)
    attempt_count = args.separator_rounds + 1
    rounding_attempts = [compare(a or [], b or []) for a, b in zip_longest(
        read_rounding_attempts(oracle_trace, attempt_count),
        read_rounding_attempts(native_trace, attempt_count))]
    rounding_attempts_match = (len(rounding_attempts) == attempt_count and all(
        result["first_difference"] is None for result in rounding_attempts))
    groups = [*cold.values(), *warm.values(), *rounding.values(),
              *separation.values(), *states.values()]
    matched = (len(violation) == 1 and violation[0][0] <= tolerance and
               native["root-native-pool-count"] ==
               [record[1:2] for record in reference["root-separation"] if record[0] == "cliques"]
               and all(
                   item["first_difference"] is None and item["matched_prefix"] > 0
                   for item in groups if item is not warm["root-lp-flip"]
               ) and warm["root-lp-flip"]["first_difference"] is None)
    report = {
        "model_sha256": sha256(args.model.read_bytes()).hexdigest(),
        "scope": f"root relaxation and up to {args.separator_rounds} root separation rounds",
        "snapshots": states, "cold_lp": cold, "warm_lp": warm, "first_rounding": rounding,
        "first_separation": separation,
        "tableau": tableau,
        "tableau_matches": tableau_matches,
        "single_row_paths": path,
        "single_row_paths_match": path_matches,
        "modular": modular,
        "cut_selection": selection,
        "modular_and_selection_match": separation_matches,
        "cut_lp": cut_lp,
        "cut_lp_matches": cut_lp_matches,
        "next_round": second_round,
        "next_round_matches": second_round_matches,
        "expanded_rounds": expanded_rounds,
        "expanded_round_matches": expanded_round_matches,
        "expanded_rounds_match": expanded_rounds_match,
        "clique_work": clique_work,
        "clique_work_matches": clique_work_matches,
        "rounding_attempts": rounding_attempts,
        "rounding_attempts_match": rounding_attempts_match,
        "root_path_counts": {key: {"highs": len(reference[key]), "rust": len(native[key])}
                             for key in ("root-path-aggregate", "root-path-cut")},
        "absolute_comparison_tolerance": tolerance,
        "native_root_lp_violation": violation[0][0] if violation else None,
        "native_cut_pool_size": native["root-native-pool-count"],
        "first_reference_tableau_cut": reference["root-tableau-cut"][:1],
        "reference_first_round": reference["root-separation"],
        "reference_cuts_selected": reference["root-cuts-selected"],
        "matches": matched,
    }
    if args.replay_center or args.oracle_center or args.native_center:
        native_center, native_trials = read_center_trials(native_trace)
        center_results = {
            "alphas": numeric_agreement([(a,) for a, _ in center_trials],
                                         [(a,) for a, _ in native_trials], tolerance, lambda _: True),
            "learned_conflicts": compare([tuple(cuts) for _, cuts in center_trials],
                                         [tuple(cuts) for _, cuts in native_trials]),
        }
        if args.oracle_center or args.native_center:
            center_results["center_coordinates"] = numeric_agreement(
                [(x,) for x in center], [(x,) for x in native_center], tolerance, lambda _: True)
        if args.replay_center:
            report["center_source"] = "captured point"
        elif args.native_center:
            report["center_source"] = "native IPX on the Rust presolved LP"
        else:
            report["center_source"] = "pinned IPX on the Rust presolved LP"
        report["central_rounding_replay"] = center_results
        report["central_rounding_replay_matches"] = bool(center_trials) and all(
            item["first_difference"] is None for item in center_results.values())
    result = json.dumps(report, indent=2)
    (out / "report.json").write_text(result + "\n")
    print(result)
    if args.require_match and not matched:
        raise SystemExit(1)
    if args.require_tableau_match and not (matched and tableau_matches):
        raise SystemExit(1)
    if args.require_path_match and not (matched and tableau_matches and path_matches):
        raise SystemExit(1)
    if args.require_separation_match and not (
        matched and tableau_matches and path_matches and separation_matches
    ):
        raise SystemExit(1)
    if args.require_cut_lp_match and not (
        matched and tableau_matches and path_matches and separation_matches and cut_lp_matches
    ):
        raise SystemExit(1)
    if args.require_next_round_match and not (
        matched and tableau_matches and path_matches and separation_matches
        and cut_lp_matches and second_round_matches
    ):
        raise SystemExit(1)
    if args.require_expanded_rounds_match and not (
        matched and tableau_matches and path_matches and separation_matches
        and cut_lp_matches and second_round_matches and expanded_rounds_match and clique_work_matches
    ):
        raise SystemExit(1)
    if args.require_rounding_match and not (
        rounding_attempts_match and report.get("central_rounding_replay_matches", True)
    ):
        raise SystemExit(1)


if __name__ == "__main__":
    main()
