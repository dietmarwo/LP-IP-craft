# Summary

- [Introduction](introduction.md)
- [Project overview](README.md)

# Using the solver

- [Native API](docs/api.md)
- [Persistent LP sessions and programmable exact covers](docs/sessions-and-policies.md)
- [Structured binary kernels and decomposition helpers](docs/kernels.md)
- [Rust crate: model and checks](crates/core/README.md)
- [Rust crate: native solver](crates/native/README.md)
- [Python package](python/README.md)
- [Perishable inventory on a scenario tree](docs/perishable.md)
- [Conservative dual bounds](docs/safe-dual-bounds.md)
- [Dependencies](docs/dependencies.md)
- [Optional structure-aware starts](tools/structure-primal/README.md)

# Tutorials

- [Application tutorials](tutorials/README.md)
  - [LP1: Resource allocation](tutorials/resource-allocation/README.md)
  - [LP2: Battery dispatch](tutorials/battery-dispatch/README.md)
  - [LP3: Sudoku](tutorials/sudoku/README.md)
  - [LP4: Staff rostering](tutorials/staff-rostering/README.md)
  - [LP5: Transportation and marginal prices](tutorials/transportation-duals/README.md)
  - [LP6: Facility location](tutorials/facility-location/README.md)
  - [LP7: Cutting stock](tutorials/cutting-stock/README.md)
  - [LP8: Two-stage planning](tutorials/stochastic-planning/README.md)
  - [LP9: SpOC4 matching](tutorials/spoc4-matching/README.md)

# Applications

- [GTOC12 fixed-route refinement](docs/gtoc12-44/BENCHMARK.md)

# Jobs and agents

- [AI context for modeling](ai-context.md)
- [Agent cards for FrontierOR](docs/agent-cards/README.md)
  - [Selection kernel](docs/agent-cards/selection.md)
  - [Assignment kernel](docs/agent-cards/assignment.md)
  - [Exact cover](docs/agent-cards/partition.md)
  - [Repeated LP solves and decomposition](docs/agent-cards/decomposition.md)
  - [Neighbourhood search](docs/agent-cards/neighbourhood.md)
  - [FrontierOR task notes](docs/frontieror/wp2-wp4-task-notes.md)
- [Shared job API](docs/job-api.md)
  - [Jobs from checked model artifacts](tutorials/job-api/README.md)
  - [Job API validation](docs/job-api/VALIDATION.md)

# Project

- [Changelog](CHANGELOG.md)
