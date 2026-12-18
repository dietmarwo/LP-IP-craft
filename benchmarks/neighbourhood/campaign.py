"""Confirmation manifests and immutable pilot receipt identity."""

import hashlib
import json
import math


IDENTITY_FIELDS = ("family", "budget", "cold_limit", "split", "share", "threads", "cpu")
ENVIRONMENT_FIELDS = ("repository", "tree", "source_hashes", "binary_hashes",
                      "wheel_version", "backend_version", "python_version")


def digest(value):
    payload = json.dumps(value, sort_keys=True, separators=(",", ":"), allow_nan=False)
    return hashlib.sha256(payload.encode()).hexdigest()


def pair_key(row):
    return row["stratum"], row["seed"], row["ordinal"]


def valid_budget(value):
    return type(value) in (int, float) and math.isfinite(value) and value > 0


def validate_manifest(manifest):
    fields = {*IDENTITY_FIELDS, "environment", "pairs", "arms", "minimum", "public_stratum"}
    if set(manifest) != fields or manifest["split"] != "confirmation":
        raise ValueError("expected a complete confirmation manifest")
    if (not all(valid_budget(manifest[k]) for k in ("budget", "cold_limit", "share"))
            or manifest["cold_limit"] < manifest["budget"] or manifest["share"] >= 1
            or type(manifest["cpu"]) is not int or manifest["cpu"] < 0
            or type(manifest["threads"]) is not int or manifest["threads"] != 1
            or type(manifest["minimum"]) is not int or manifest["minimum"] not in (8, 32)):
        raise ValueError("invalid frozen budget or resource policy")
    if set(manifest["environment"]) != set(ENVIRONMENT_FIELDS):
        raise ValueError("incomplete frozen source and binary identity")
    arms = manifest["arms"]
    if not isinstance(arms, list) or len(arms) != 3 or not {"H0", "H1"} < set(arms):
        raise ValueError("freeze distinct arms including H0 and H1")
    pairs = {}
    for row in manifest["pairs"]:
        if (set(row) != {"stratum", "seed", "ordinal", "input_sha256"}
                or type(row["seed"]) is not int or type(row["ordinal"]) is not int
                or row["ordinal"] < 0 or not isinstance(row["stratum"], str)
                or not isinstance(row["input_sha256"], str)
                or len(row["input_sha256"]) != 64
                or any(c not in "0123456789abcdef" for c in row["input_sha256"])):
            raise ValueError("invalid frozen pair")
        key = pair_key(row)
        if key in pairs:
            raise ValueError("duplicate frozen pair")
        pairs[key] = row["input_sha256"]
    strata = {key[0] for key in pairs}
    if (len(strata) != 3 or manifest["public_stratum"] not in strata
            or any(sum(key[0] == stratum for key in pairs) < manifest["minimum"] for stratum in strata)
            or len({key[1] for key in pairs}) != len(pairs)
            or len(set(pairs.values())) != len(pairs)):
        raise ValueError("confirmation requires three adequately sized strata and independent cases")
    return pairs


def validate_receipt(manifest, row, pairs):
    if (any(row.get(k) != manifest[k] for k in IDENTITY_FIELDS)
            or any(row.get(k) != manifest["environment"][k] for k in ENVIRONMENT_FIELDS)
            or row.get("manifest_sha256") != digest(manifest)
            or row["arm"] not in manifest["arms"] or pair_key(row) not in pairs):
        raise ValueError("receipt differs from frozen confirmation identity")
    if not row.get("failure") and row.get("input_sha256") != pairs[pair_key(row)]:
        raise ValueError("receipt differs from frozen input digest")


def timely(row):
    process = row.get("process_seconds")
    limit = row.get("cold_limit")
    return (type(process) in (int, float) and math.isfinite(process) and process >= 0
            and valid_budget(limit) and process <= limit and not row.get("late"))
