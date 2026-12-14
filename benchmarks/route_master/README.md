# Two-stage route pool benchmark

This optional development experiment uses the VRPDDP interfaces of the
vrp-craft 0.3.0rc1 candidate. Use a local installation of that wheel plus
LP-IP-craft built from this checkout, highspy, NumPy and SciPy. It does
not require or redistribute competition files. Use the original
`benchmarks/vrpddp/generate.py` from the vrp-craft candidate to prepare
instances. From the LP-IP-craft root, run

~~~sh
OPENBLAS_NUM_THREADS=1 OMP_NUM_THREADS=1 python benchmarks/route_master/compare.py \
    --seeds 41 59 --seconds 2 -- low.json mixed.json high.json
~~~

The benchmark deliberately uses private adapter functions of this
particular vrp-craft revision to capture route pools before recombination.
Each arm runs the same single-worker, fixed-iteration generator. A hash
mismatch aborts the comparison. The generator runs outside the master
allowance. Both its time and total elapsed time appear in the JSON lines.

| Arm | LP relaxation | Warm start for the final binary master |
|---|---|---|
| Control | highspy | Original route cover |
| Session | Native persistent LP | Original route cover |
| Program | highspy | Checked cover after the JSON program |
| Both | Native persistent LP | Checked cover after the JSON program |

Start with a feasible prefix and append remaining columns in a second LP
solve. Check the primal, prices and objective in original units. Keep the
warm start and positive LP support, then fill the active set in reduced-cost
order. The final integer solve always uses single-threaded HiGHS. Different
optimal duals can give different restricted masters. All candidates are
rescored against the original routing data. Report this as a comparison on
restricted pools. No result certifies a global routing optimum.

Use a fresh process to measure cold imports separately. The master time
allowance is cooperative and can be exceeded during validation or cleanup.
For the same reasons the script is a diagnostic, not a competition entry.
