"""Freeze source, CSR matrix and warm start hashes before solver tuning."""
from hashlib import sha256
import json
from pathlib import Path
import sys
import numpy as np

from cluster import generate, PRESETS
from model import build, minimum_fuel_start

DEVELOPMENT = (12, 37, 83, 101, 151, 211)
QUALIFICATION = tuple(range(2001, 2011))
BLIND = tuple(range(50001, 50031))
PROOF_BLIND = tuple(range(60001, 60031))
REVIEW_BLIND = tuple(range(70001, 70031))
HOLDOUT = (1009, 1013, 1019, 1021, 1031, 1033, 1039, 1049, 1051, 1061)


def sha(data):
    return sha256(data).hexdigest()


def hashes(matrix, start):
    data = sha256()
    for v, dtype in ((matrix.c, '<f8'), (matrix.lb, '<f8'), (matrix.ub, '<f8'),
                     (matrix.rowlo, '<f8'), (matrix.rowhi, '<f8'), (matrix.binary, 'u1'),
                     (matrix.A.indptr, '<i8'), (matrix.A.indices, '<i8'), (matrix.A.data, '<f8')):
        a = np.asarray(v,dtype=dtype)
        data.update(len(a).to_bytes(8,'little'))
        data.update(a.tobytes())
    if matrix.integer.any():
        data.update(np.asarray(matrix.integer,dtype='u1').tobytes())
    if matrix.score_scale != 1.:
        data.update(np.asarray([matrix.score_scale],dtype='<f8').tobytes())
    return data.hexdigest(), None if start is None else sha(np.asarray(start,dtype='<f8').tobytes())


def freeze(path, followup=False, proof=False, review=False):
    path.mkdir(parents=True,exist_ok=True)
    records = {}
    for size in PRESETS:
        seeds = DEVELOPMENT+HOLDOUT if size in ('large','cluster44') else DEVELOPMENT[:3]
        if size == 'cluster44' and (followup or proof or review):
            seeds += QUALIFICATION + BLIND
            if proof or review:
                seeds += PROOF_BLIND
            if review:
                seeds += REVIEW_BLIND
        for seed in seeds:
            case = generate(size,seed)
            name = case['name']
            content = (json.dumps(case,indent=2)+'\n').encode()
            (path/f'{name}.json').write_bytes(content)
            m = build(case,'pruned')
            matrix_hash,start_hash = hashes(m,minimum_fuel_start(case,m))
            group = (
                'blind' if seed in REVIEW_BLIND else
                ('prior-blind' if review else 'blind') if seed in PROOF_BLIND else
                ('previous-blind' if proof or review else 'blind') if seed in BLIND else
                'qualification' if seed in QUALIFICATION else
                'holdout' if seed in HOLDOUT else 'development'
            )
            records[name] = dict(input=sha(content), matrix=matrix_hash, start=start_hash, group=group)
    (path/'manifest.json').write_text(json.dumps(records,indent=2,sort_keys=True)+'\n')


if __name__ == '__main__':
    freeze(Path(sys.argv[1]), followup="--44-followup" in sys.argv[2:],
           proof="--44-proof" in sys.argv[2:], review="--44-suggestions" in sys.argv[2:])
