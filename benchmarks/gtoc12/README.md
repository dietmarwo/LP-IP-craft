# Generated fixed-path asteroid scheduling

Each generated cluster supplies ship paths and dated transfer options. For each
leg the MILP selects one transfer. The objective collects 10 kg per year
between the two visits to each counted asteroid. Independently reconstructed
schedules verify time compatibility, the per-ship fuel cap and mined mass.

The primary comparison uses identical corrected, pruned models. Give the
44-asteroid cases the same minimum-fuel start. For the native candidate set
`ordered_group_cuts=True`. This derives the time incompatibility inequalities
inside LP-IP-craft from recognized matrix rows. The `--thresholds` switch adds
them in the application model for a separate comparison. The `--integer-days`
and `--start-kind improved` experiments respectively require integer epochs
and use a per-ship label search. Use these switches on both solver arms to
compare like inputs. The latter is a primal heuristic with an explicit work
cap.

## Reproduce

Use a Python environment with NumPy 2.3.5, SciPy 1.17.0 and highspy 1.16.0. For
the native stock and candidate modules, follow the source-build instructions in
the [comparison harness](../gurobi-gap/README.md). In the following command,
`$stock` and `$candidate` point to directories containing two independent
builds of `lp_ip_craft`. The `highs=` arm uses the installed highspy wheel.

```sh
python benchmarks/gtoc12/selftest.py
python benchmarks/gtoc12/freeze.py /tmp/gtoc12-inputs
cmp benchmarks/gtoc12/frozen_manifest.json /tmp/gtoc12-inputs/manifest.json
python benchmarks/gtoc12/run.py campaign /tmp/gtoc12-inputs /tmp/gtoc12-results \
  --group holdout --repeat 5 --arms "candidate=$candidate" highs= \
  --arm-options '{"candidate":{"ordered_group_cuts":true}}'
python benchmarks/gtoc12/summarize.py /tmp/gtoc12-results
```

Use `--cpus` to schedule independent pairs across physical cores. Each solve
uses one thread, a fresh process, a 15-second default time limit, and zero
requested MIP gaps. `--trace` adds HiGHS logs and native search diagnostics.
Each JSONL file records the input, CSR and starting-point hashes, time, bound,
score, choices and independent residuals.

The historical corpus remains available at its original SHA-256
`0f04e7b2e36a98837ede1aac52d86e5dfc9a92f0b907816bebb37f6f184fd489`.
To reproduce the exact-arithmetic comparison, extract it and pass its
`gtoc12-generated` directory to `selftest.py --historical`.


## 44-asteroid comparison

Build the native wheel from this revision and use HiGHS 1.16.0 as an
independent comparator. `freeze.py <directory> --44-followup` adds the
qualification and blind partitions. Use the original corrected CSR and
minimum-fuel start for the matched solver runs. The native profile for the
initial 44-asteroid follow-up uses `ordered_group_cuts=True`,
`choice_mass_rounds=5` and `choice_route_passes=5`. Each knob defaults to
disabled. `mixed_fix_trials` caps optional shallow reduced-cost certificates.
The shared formulation probe uses `--thresholds --mining-rounds 5` on both arms.
It requires highspy explicitly and separately records the construction cost.


The 44-asteroid final campaign uses the option set in its execution log.
Each solver receives the original corrected matrix and minimum-fuel start.
On Linux, use `--cpus` to place independent pairs on distinct cores. A
cooperative solver time limit is followed by a six-second process watchdog
grace period. A worker stopped there is recorded as a missed solve with the
verified input hashes and no returned point, bound or work counters.

```sh
python benchmarks/gtoc12/audit.py /tmp/gtoc12-inputs /tmp/gtoc12-blind
python benchmarks/gtoc12/verify_native.py --options "$PROFILE"
```

## Follow-up 44-asteroid proof benchmark

Use `python benchmarks/gtoc12/freeze.py CORPUS --44-proof` to recreate the
111-case manifest. The 30 new 44-asteroid cases have seeds 60001–60030.
Previous blind cases have the `previous-blind` group and are available for
development. The attached run profile, source and input hashes, and the
numbered plans in the benchmark archive describe the proof comparison.

## Proof-search options

Use `python benchmarks/gtoc12/freeze.py CORPUS --44-suggestions` to
recreate the 141-case manifest of the proof-search follow-up. The
70001–70030 block is its fresh evaluation cohort; the 60001–60030 block
becomes `prior-blind`. The measured option sets are in `profiles/`:
`proof-120.json` is the profile of the 120-cycle campaign and
`suggestions.json` the one of the follow-up. The results and their review
are in [docs/gtoc12-44](../../docs/gtoc12-44/README.md).

```sh
python benchmarks/gtoc12/freeze.py /tmp/gtoc12-review --44-suggestions
settings=$(python -c 'import json; print(json.dumps({"candidate": json.load(open("benchmarks/gtoc12/profiles/suggestions.json"))}))')
python benchmarks/gtoc12/run.py campaign /tmp/gtoc12-review /tmp/gtoc12-review-runs \
  --group blind --sizes cluster44 --repeat 5 --seconds 15 \
  --arms candidate= highs= --arm-options "$settings"
python benchmarks/gtoc12/summarize.py /tmp/gtoc12-review-runs
```

The arms are `candidate` and other native builds, `highs=` and `gurobi=`
(gurobipy; its size-limited license covers the 44-asteroid models). The
summary pairs `candidate` with every other arm. The application report is
[docs/gtoc12-44/BENCHMARK.md](../../docs/gtoc12-44/BENCHMARK.md).

Two checks need no HiGHS: `verify_native.py --options "$(cat
benchmarks/gtoc12/profiles/suggestions.json)"` compares a profile with
exhaustive tiny schedules, and `validate_proofs.py` compares the proof
options, all forced on and as the 44-asteroid profile, with SciPy's MILP on
random exactly-one models. CI runs both.
