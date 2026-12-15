# FrontierOR task notes for the selection and assignment kernels

Step 2.0 of the WP2/WP4/WP6 plan (14 December 2026): what each task's
`feasibility_check.py` requires, read before writing the kernels. Source: the
public FrontierOR task files on Hugging Face at revision
`ef42a2eac13595453f986d9df0b62e86e75ab596`. These notes record the structure
the checkers enforce and the kernel that covers it. They contain no
reference objectives and no instance data; benchmark instances stay on the
competition server.

## How to read the table

- **Structure** is what the checker tests, not the paper's full model.
- **Kernel** names the LP-IP-craft entry point and the model features it
  needs. "Selection" is `SelectionModel` / `solve_selection`, "assignment" is
  `AssignmentModel` / `solve_assignment`, "partition" is `solve_partition`.
- **Gap** says what the kernel does not cover. A task with a gap needs an
  adapter or another tool.

| Task | Structure the checker enforces | Kernel | Gap |
|---|---|---|---|
| bettinelli2017 | Binary items, one knapsack capacity, conflict edges; maximize total profit | Selection: one row and `conflicts` | None |
| sadykov2013 | Bin packing with conflicts: every item in exactly one bin, capacity per bin, conflicting items in different bins; minimize bins; output `bins` | Assignment, `bin_count` mode: `open_costs=[1]*m` and `conflicts` | None |
| fleszar2022b | Items into m knapsacks with capacities c_k, each item at most once; objective sum of item values plus pair values v_ij when i and j share a knapsack | Assignment: `optional`, `pair_weights`, maximize | None |
| furini2019 | Maximum clique (`num_vertices`, `edges`) | Selection, clique mode: `clique_edges` | Exact proof only up to 16,384 vertices; larger graphs get the heuristic |
| furini2021 | Clique interdiction: remove at most k edges; the reported objective must equal the exact clique number of the remaining graph within 0.5 | Clique mode as the inner exact oracle | The outer interdiction search is the agent's; each inner call must be proved |
| alfieri2020 | Graph colouring; the checker rejects more colours than a greedy upper bound | Assignment, `bin_count` mode: conflicts only, `open_costs=[1]*m` | None |
| garcia2011 | p-median: rounded Euclidean costs, exactly p open, an open facility serves itself | Assignment, `open_set` mode: dense `costs`, `open_bins=(p, p)` | Self-service holds at zero self-cost; check it in the adapter |
| boland2019 | Single-source capacitated facility location; entries are combined (z1+z2)/2 Pareto points | Assignment: capacities and `open_costs` for each scalarization | The Pareto sweep is the agent's loop |
| tran2018 | Flow refuelling location: p stations, path coverage as AND-of-OR rows | Selection with general (signed) rows | Row generation from paths is the adapter's |
| gschwind2021 | s-plex partitioning / covering | Partition over a generated column pool | Column generation is not provided |
| forrest2006 | Slab design: eligibility, capacity, at most K colours per slab; objective 2·sum(w x) − sum(W z) | Assignment: `eligible`, `classes`/`max_classes`, `open_costs`, `optional` | None |
| zhang2025 | Crew set partitioning | Partition | Pairing generation is the adapter's |
| wangy2020 | Permutation; objective (sum A)(sum B) + sum C | Assignment: unit capacities and `product=(A, B)` plus `costs` | None |
| lai2021 | Groups with L_g ≤ size ≤ U_g; maximize the sum of pairwise distances within groups | Assignment: `min_loads`, capacities and a dense `pair_matrix`, maximize | None |
| gangammanavar2020 | Two-stage stochastic transshipment LP | WP6: `decomposition.ScenarioRecourse`, `benders`, `extensive_form` | None for the LP; sampling is the agent's |

## Rules the checkers share

- Objectives are recomputed by the checker. A kernel's `objective` is the
  value of its own independent check; an adapter must still write the output
  in the task's schema and should run the task's checker locally on the
  public example.
- Infeasible output scores 0. The kernels never return an unchecked point:
  without a feasible point the status is `no_incumbent`.
- Some checkers compare against a greedy bound (alfieri2020) or demand an
  exact value (furini2021). Use the proved stop reason (`"proved"`) where an
  exact value is required, and treat a time-limited answer as a heuristic.
