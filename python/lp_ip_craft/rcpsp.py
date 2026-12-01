"""Integer-time project scheduling with renewable capacities and a precedence DAG."""

from ._native import solve_rcpsp as solve

__all__ = ["solve"]
