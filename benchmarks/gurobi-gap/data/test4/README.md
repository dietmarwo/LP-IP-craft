# Test 4 unit-commitment inputs

Three eight-hour RTS-GMLC unit-commitment models in MPS format, gzip-compressed:
27 January 2020 (the benchmark case) and the held-out 9 February and
5 March 2020.

| File | Rows | Columns (binary) | SHA-256 of the uncompressed MPS |
|---|---:|---:|---|
| `rts-gmlc-2020-01-27-8h.mps.gz` | 6,610 | 7,424 (2,688) | `8f58a56d4db3e27331d7ba8e0e8fcd3d1c9d9119c46182979cf8c45d24e9f387` |
| `rts-gmlc-2020-02-09-8h.mps.gz` | 6,610 | 7,424 (2,688) | `b922902ff39119195c4b1a324a03db02b4ad9348e3c6743b2eccb35abd94f8c7` |
| `rts-gmlc-2020-03-05-8h.mps.gz` | 6,610 | 7,424 (2,688) | `86bb058da0fff564d2c847b0c6190baf44f25eade2a88fb0b585044b93cd35ad` |

## Source and changes

The models derive from [PGLib-UC](https://github.com/power-grid-lib/pglib-uc/tree/39a7f38cf4703de92f0291f0c873c2e98c789301)
(Power Grid Lib – Unit Commitment, IEEE PES Task Force on Benchmarks for
Validation of Emerging Power System Algorithms) at revision
`39a7f38cf4703de92f0291f0c873c2e98c789301`. Their generator, load and reserve
data come from the [RTS-GMLC test system](https://github.com/GridMod/RTS-GMLC):

> C. Barrows et al., "The IEEE Reliability Test System: A Proposed 2019
> Update," IEEE Transactions on Power Systems, 2019.

The data are licensed under [CC BY 4.0](https://creativecommons.org/licenses/by/4.0/);
see [PGLib-UC-LICENSE.txt](PGLib-UC-LICENSE.txt). Changes: the
`rts_gmlc/<date>.json` cases were truncated to their first eight hours. The
unchanged PGLib-UC `uc_model.py` equations were exported to MPS with Pyomo
6.11.0. Regenerate them with
[`test4_inputs.py`](../../test4_inputs.py):

```sh
python benchmarks/gurobi-gap/test4_inputs.py /path/to/pglib-uc out 2020-01-27 8
```

The exporter also writes the column map that `test4_hull.py` needs.
