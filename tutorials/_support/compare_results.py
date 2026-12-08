"""Compare a fresh chapter summary with the recorded one.

Timing fields are ignored, and so is the LP-IP-craft package version of the
native backend (``{"name": "native", "version": "0.29.0"}``, or ``"backend":
"native"`` in a record): a release bump changes that label, not the
arithmetic, which every numerical field still checks; the backend name must
match, and any other backend's version stays exact. Integers, strings and
booleans must match exactly; floats must agree to a relative tolerance of 1e-9
and never match a null, a boolean or a string. Usage:

    python tutorials/_support/compare_results.py RECORDED.json NEW.json
"""

from __future__ import annotations

import json
import math
import sys

TIMING = ("seconds", "time", "elapsed", "wall", "duration")
RETIRED_OPTIONS = {"adaptive_cut_effort", "affine_flow_covers"}


def is_native(entry):
    """True for an entry labelled with LP-IP-craft's own native backend."""
    return entry.get("name") == "native" or entry.get("backend") == "native"


def own_version(recorded, new, key):
    """True for the version label of the native backend in both summaries."""
    return key == "version" and is_native(recorded) and is_native(new)


def is_number(value):
    return isinstance(value, (int, float)) and not isinstance(value, bool)


def differences(recorded, new, path="", out=None):
    out = [] if out is None else out
    if isinstance(recorded, dict) and isinstance(new, dict):
        for key in sorted(set(recorded) | set(new)):
            if any(t in key.lower() for t in TIMING):
                continue
            if (path.endswith("/effective_options") and key in RETIRED_OPTIONS
                    and recorded.get(key) == "false" and key not in new):
                continue
            if key not in recorded or key not in new:
                out.append(f"{path}/{key}: present in only one summary")
            elif own_version(recorded, new, key):
                continue
            else:
                differences(recorded[key], new[key], f"{path}/{key}", out)
    elif isinstance(recorded, list) and isinstance(new, list):
        if len(recorded) != len(new):
            out.append(f"{path}: length {len(recorded)} != {len(new)}")
        else:
            for i, (a, b) in enumerate(zip(recorded, new, strict=True)):
                differences(a, b, f"{path}[{i}]", out)
    elif isinstance(recorded, float) or isinstance(new, float):
        if not (is_number(recorded) and is_number(new)):
            # For example null in one summary and a number in the other.
            out.append(f"{path}: {recorded!r} != {new!r}")
        elif math.isnan(recorded) and math.isnan(new):
            pass
        elif not math.isclose(recorded, new, rel_tol=1e-9, abs_tol=1e-12):
            out.append(f"{path}: {recorded!r} != {new!r}")
    elif recorded != new:
        out.append(f"{path}: {str(recorded)[:80]!r} != {str(new)[:80]!r}")
    return out


def main(argv):
    if len(argv) != 3:
        raise SystemExit(__doc__)
    with open(argv[1]) as f:
        recorded = json.load(f)
    with open(argv[2]) as f:
        new = json.load(f)
    found = differences(recorded, new)
    for line in found[:20]:
        print(line)
    if found:
        raise SystemExit(f"{len(found)} differences from the recorded summary")
    print("matches the recorded summary")


if __name__ == "__main__":
    main(sys.argv)
