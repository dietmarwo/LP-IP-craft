"""Select a tuning winner among direct controls and compiled JSON policies.

The module is pure Python. It imports neither the solver nor platform-only
modules, so the selection tests run on every CI platform.

The rule, in order:

1. Disqualify a candidate with a failed compilation, a source hash that does
   not match its source, an incomplete or duplicated set of case/seed pairs,
   a changed fixture hash, an invalid or unchecked cover, a lost checked
   start, an invalid improvement trace, an unhandled error or a hard timeout.
2. Rank the remaining candidates by the failure-first development score.
   One additional missing cover outweighs the whole quality term.
3. Break exact ties by fewer dependencies, then lower p95 wall time, then
   name. A direct control has no dependency. A JSON policy depends on the
   compiler and on every capability it requires, so a policy must score
   strictly better than the best direct control to be selected.
"""

from __future__ import annotations

import hashlib
import json
import math
from collections import Counter
from dataclasses import dataclass, field

# A cooperative overrun beyond this allowance counts as a hard timeout.
# These are engineering choices for the 25 ms development budget.
HARD_TIMEOUT_SECONDS = 0.005
HARD_TIMEOUT_FRACTION = 0.2
TRACE_LIMIT = 128
CONTROL = "direct"
# Direct controls measured in every tuning run. "direct" is the default
# heuristic with its built-in improvement phase.
BASELINE_OPTIONS = {
    CONTROL: {},
    "construct-1": {"construction_restarts": 1, "improvement_iterations": 0},
    "construct-8": {"construction_restarts": 8, "improvement_iterations": 0},
    "construct-64": {"construction_restarts": 64, "improvement_iterations": 0},
}
MAX_LISTED_PROBLEMS = 8


def source_digest(source):
    """Canonical SHA-256 of a policy source (sorted keys, compact separators)."""
    return hashlib.sha256(
        json.dumps(source, sort_keys=True, separators=(",", ":"), allow_nan=False).encode()
    ).hexdigest()


def hard_timeout_limit(budget):
    return budget + max(HARD_TIMEOUT_SECONDS, HARD_TIMEOUT_FRACTION * budget)


def score(records):
    """One additional failure always outweighs the entire quality term."""
    penalty = 0.0
    count = 0
    failures = 0
    for row in records:
        reference = row["reference_cost"]
        if reference is None:
            continue
        count += 1
        cost = row["objective"]
        if cost is None:
            failures += 1
            continue
        relative = (cost - reference) / max(1, abs(reference))
        penalty += 0.5 + math.atan(relative) / math.pi
    return failures + penalty / (count + 1)


def percentile(values, fraction=0.95):
    values = sorted(values)
    return None if not values else values[math.ceil(fraction * len(values)) - 1]


@dataclass(frozen=True)
class Candidate:
    """One arm of a tuning run with all of its development records."""

    name: str
    kind: str
    records: tuple = ()
    options: dict | None = None
    source: dict | None = None
    source_hash: str | None = None
    program_hash: str | None = None
    rejection: str | None = None
    params: tuple | None = None
    extra: dict = field(default_factory=dict)

    def __post_init__(self):
        if self.kind not in ("direct", "policy"):
            raise ValueError(f"unknown candidate kind {self.kind!r}")

    @property
    def dependencies(self):
        if self.kind == "direct":
            return 0
        requires = () if self.source is None else tuple(self.source.get("requires", ()))
        return 1 + len(requires)


def trace_problem(row):
    """Improvement objectives must decrease strictly and end at the result."""
    trace = row.get("trace")
    if trace is None:
        return None
    objectives = [event["objective"] if isinstance(event, dict) else event for event in trace]
    if row["objective"] is None:
        return "trace without a cover" if objectives else None
    if not objectives:
        return "cover without a trace"
    if any(after >= before for before, after in zip(objectives, objectives[1:])):
        return "trace objectives do not decrease"
    if objectives[-1] < row["objective"] or (
        len(objectives) < TRACE_LIMIT and objectives[-1] != row["objective"]
    ):
        return "trace ends at a different objective"
    return None


def audit(candidate, *, pairs, case_hashes=None):
    """Return the reasons that disqualify a candidate, empty if eligible."""
    problems = []
    if candidate.rejection is not None:
        problems.append(f"rejected before evaluation: {candidate.rejection}")
        return problems
    if candidate.kind == "policy":
        if candidate.source is None or candidate.source_hash is None:
            problems.append("policy without source or source hash")
        elif source_digest(candidate.source) != candidate.source_hash:
            problems.append("policy source hash mismatch")
    seen = Counter((row["case"], row["seed"]) for row in candidate.records)
    duplicates = sorted(pair for pair, count in seen.items() if count > 1)
    missing = sorted(set(pairs) - seen.keys())
    unexpected = sorted(seen.keys() - set(pairs))
    if duplicates:
        problems.append(f"duplicate pairs {duplicates[:3]}")
    if missing:
        problems.append(f"incomplete result set: {len(missing)} missing pairs")
    if unexpected:
        problems.append(f"unexpected pairs {unexpected[:3]}")
    for row in candidate.records:
        label = f"{row['case']}/{row['seed']}"
        if case_hashes is not None and row.get("case_hash") != case_hashes.get(row["case"]):
            problems.append(f"{label}: fixture hash changed")
        if row.get("error"):
            problems.append(f"{label}: unhandled error {row['error']}")
        checker = row.get("checker", "valid" if row["objective"] is not None else "none")
        if checker not in ("valid", "none") or (checker == "none" and row["objective"] is not None):
            problems.append(f"{label}: cover failed the independent check")
        start = row.get("start_cost")
        if start is not None and (row["objective"] is None or row["objective"] > start):
            problems.append(f"{label}: lost the checked start")
        problem = trace_problem(row)
        if problem is not None:
            problems.append(f"{label}: {problem}")
        budget = row.get("budget_seconds")
        if row.get("hard_timeout") or (
            budget is not None and row["wall_seconds"] > hard_timeout_limit(budget)
        ):
            problems.append(f"{label}: hard timeout at {1000 * row['wall_seconds']:.2f} ms")
    return problems


def rank_key(candidate):
    walls = [row["wall_seconds"] for row in candidate.records]
    return (score(candidate.records), candidate.dependencies, percentile(walls) or 0.0, candidate.name)


def describe(candidate):
    if candidate is None:
        return None
    walls = [row["wall_seconds"] for row in candidate.records]
    entry = {
        "name": candidate.name, "kind": candidate.kind, "score": score(candidate.records),
        "dependencies": candidate.dependencies, "p95_wall_seconds": percentile(walls),
        "runs": len(candidate.records),
        "missing_covers": sum(
            row["objective"] is None and row["reference_cost"] is not None
            for row in candidate.records
        ),
    }
    if candidate.kind == "direct":
        entry["options"] = candidate.options or {}
    else:
        entry.update(
            source=candidate.source, source_hash=candidate.source_hash,
            program_hash=candidate.program_hash, params=candidate.params,
        )
    entry.update(candidate.extra)
    return entry


def select(candidates, *, pairs, case_hashes=None):
    """Choose the overall winner and, separately, the best JSON policy."""
    names = Counter(candidate.name for candidate in candidates)
    if any(count > 1 for count in names.values()):
        raise ValueError("candidate names must be unique")
    eligible = []
    disqualified = []
    for candidate in candidates:
        problems = audit(candidate, pairs=pairs, case_hashes=case_hashes)
        if problems:
            disqualified.append({
                "name": candidate.name, "kind": candidate.kind,
                "problem_count": len(problems), "problems": problems[:MAX_LISTED_PROBLEMS],
            })
        else:
            eligible.append(candidate)
    if not any(candidate.kind == "direct" for candidate in eligible):
        raise RuntimeError("no eligible direct control; the comparison is not trustworthy")
    eligible.sort(key=rank_key)
    best_json = next((candidate for candidate in eligible if candidate.kind == "policy"), None)
    best_direct = next(candidate for candidate in eligible if candidate.kind == "direct")
    return {
        "rule": (
            "disqualify invalid candidates; minimize the failure-first score; "
            "break ties by dependencies (direct 0), p95 wall time and name"
        ),
        "selected": describe(eligible[0]),
        "best_direct": describe(best_direct),
        "best_json": describe(best_json),
        "ranking": [
            {"name": c.name, "kind": c.kind, "score": score(c.records), "dependencies": c.dependencies}
            for c in eligible
        ],
        "disqualified": disqualified,
    }
