"""Enumerate tiny schedules and compare each original-coordinate formulation."""
from itertools import product
import unittest

from model import Project, build, checked_makespan, parse, serial


def assignments(matrix, point):
    a = matrix.arrays
    for i, (low, high) in enumerate(zip(a["row_lower"], a["row_upper"])):
        value = sum(a["values"][j] * point[a["indices"][j]]
                    for j in range(a["indptr"][i], a["indptr"][i+1]))
        if low is not None and value < low or high is not None and value > high:
            return False
    return True


class MatrixTests(unittest.TestCase):
    def test_single_mode_parser_and_dag(self):
        instance = b"""PRECEDENCE RELATIONS:
1 1 2 2 3
2 1 1 4
3 1 1 4
4 1 0
****************
REQUESTS/DURATIONS:
1 1 0 0
2 1 2 1
3 1 1 1
4 1 0 0
****************
RESOURCEAVAILABILITIES:
1
****************
"""
        project = parse(instance)
        self.assertEqual(checked_makespan(project, serial(project)), 3)
        with self.assertRaises(ValueError):
            parse(instance.replace(b"3 1 1 4", b"3 1 1 3"))

    def test_formulations_match_original_schedules(self):
        instances = [
            Project((0, 2, 1, 0), ((0,), (1,), (1,), (0,)), (1,),
                    ((0, 1), (0, 2), (1, 3), (2, 3)), (0, 1, 2, 3)),
            Project((0, 2, 1, 0), ((0, 0), (1, 2), (2, 0), (0, 0)), (3, 2),
                    ((0, 1), (1, 2), (2, 3)), (0, 1, 2, 3)),
        ]
        for project in instances:
            for h in (3, 4, 5):
                for form in ("pulse", "strong", "step"):
                    matrix = build(project, h, form)
                    ranges = [range(e, l + 1) for e, l in zip(matrix.early, matrix.late)]
                    for starts in product(*ranges):
                        if starts[0]:
                            continue
                        try:
                            makespan = checked_makespan(project, starts)
                        except ValueError:
                            feasible = False
                        else:
                            feasible = True
                        x = matrix.point(starts)
                        self.assertEqual(assignments(matrix, x), feasible)
                        self.assertEqual(matrix.schedule(x), list(starts))
                        if feasible:
                            model = matrix.arrays
                            objective = model["objective_offset"] + sum(v*c for v,c in zip(x,model["objective"]))
                            self.assertEqual(objective, makespan)
