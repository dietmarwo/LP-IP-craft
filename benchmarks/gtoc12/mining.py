"""Independent date-scan reference for the mined-mass upper inequalities."""
from collections import defaultdict
from fractions import Fraction
from time import perf_counter

import numpy as np
from scipy.sparse import csr_matrix, vstack

from cluster import RATE, lookup
from model import outward_upper


def candidate_rows(case, matrix):
    transfers = lookup(case)
    dates = {}
    for ship, path in enumerate(case["paths"]):
        arrivals = matrix.epochs[ship][0]
        for leg, (a, b) in enumerate(zip(path, path[1:])):
            columns = matrix.choice[ship, leg]
            options = [transfers[a, b][i] for i in matrix.original_indices[ship, leg]]
            dates[arrivals[leg + 1]] = list(zip(columns, (o[2] for o in options)))
            if leg == 0:
                dates[arrivals[0]] = list(zip(columns, (o[1] for o in options)))
    rate = Fraction(RATE)
    for a, b, mass, _ in matrix.mining_pairs:
        values = dates[a] + dates[b]
        for t in sorted({date for _, date in values}):
            distances = defaultdict(Fraction)
            for column, date in values:
                distances[column] += rate * abs(Fraction(date) - Fraction(t))
            row = {j: -outward_upper(v) for j, v in distances.items() if v}
            row[mass] = 1.0
            yield mass, row


def relax(matrix):
    import highspy as h

    solver = h.Highs()
    for key, value in [("output_flag", False), ("threads", 1), ("solver", "simplex")]:
        if solver.setOptionValue(key, value) != h.HighsStatus.kOk:
            raise RuntimeError(key)
    problem = h.HighsLp()
    problem.num_col_, problem.num_row_ = len(matrix.c), len(matrix.rowlo)
    problem.col_cost_, problem.col_lower_, problem.col_upper_ = matrix.c, matrix.lb, matrix.ub
    problem.row_lower_, problem.row_upper_ = matrix.rowlo, matrix.rowhi
    problem.a_matrix_.format_ = h.MatrixFormat.kRowwise
    problem.a_matrix_.start_ = matrix.A.indptr
    problem.a_matrix_.index_ = matrix.A.indices
    problem.a_matrix_.value_ = matrix.A.data
    if (solver.passModel(problem) != h.HighsStatus.kOk
            or solver.run() != h.HighsStatus.kOk
            or solver.getModelStatus() != h.HighsModelStatus.kOptimal):
        raise RuntimeError("reference relaxation did not solve to optimality")
    return -solver.getObjectiveValue(), np.asarray(solver.getSolution().col_value)


def strengthen(case, matrix, rounds):
    """Add shared rows using an independent LP. Return bounds and setup cost."""
    start = perf_counter()
    masses, rows, cols, coeffs = [], [], [], []
    for i, (mass, terms) in enumerate(candidate_rows(case, matrix)):
        masses.append(mass)
        for j, value in sorted(terms.items()):
            rows.append(i)
            cols.append(j)
            coeffs.append(value)
    candidates = csr_matrix((coeffs, (rows, cols)), shape=(len(masses), len(matrix.c)))
    bounds, added, present = [], [], set()
    for step in range(rounds + 1):
        bound, point = relax(matrix)
        bounds.append(bound)
        if step == rounds:
            break
        violations = candidates @ point
        selected = {}
        for i, (mass, violation) in enumerate(zip(masses, violations)):
            if i not in present and violation > 1e-6:
                if mass not in selected or violation > violations[selected[mass]]:
                    selected[mass] = i
        if not selected:
            break
        indices = list(selected.values())
        present.update(indices)
        count = len(indices)
        added.append(count)
        matrix.A = vstack([matrix.A, candidates[indices]], format="csr")
        matrix.rowlo = np.r_[matrix.rowlo, np.full(count, -np.inf)]
        matrix.rowhi = np.r_[matrix.rowhi, np.zeros(count)]
    return dict(bounds_kg=bounds, rows_added=added, seconds=perf_counter() - start)
