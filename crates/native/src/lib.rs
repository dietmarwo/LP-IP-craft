//! Native Rust LP/MIP solver (pure Rust; Rayon for bounded parallel work): a
//! bounded-variable dual revised simplex on a sparse LU basis factorization,
//! inside best-bound branch and bound with diving, pseudocost branching and
//! independently checked results.
#![forbid(unsafe_code)]
mod active;
pub mod assignment;
mod balance_chain;
mod batch;
mod binary_enumeration;
mod block_symmetry;
mod boolean_feasibility;
mod boxed;
mod certified_cuts;
mod choice_mass;
mod choice_route;
mod cliques;
mod components;
mod cut_effort;
mod cutoff_policy;
mod cutpool;
mod cuts;
#[doc(hidden)]
#[cfg(feature = "structure-trace")]
pub mod cvrp_trace;
#[cfg(feature = "decision-capture")]
#[doc(hidden)]
pub mod decision_capture;
mod dense;
mod diagnostics;
mod domain;
mod dominated;
mod dyadic;
#[cfg(feature = "highs-layers")]
mod early_feasibility;
mod edge_coloring;
mod fix_propagate;
mod frontier;
mod ft;
mod gate_reduction;
mod graph;
mod group_conflicts;
mod grouped;
mod heuristic_budget;
pub mod heuristic_program;
#[cfg(feature = "highs-layers")]
#[doc(hidden)]
pub mod highs_layers;
mod implications;
mod incumbent;
mod integer_equality;
mod integral_slack;
mod jump;
mod jump_sweep;
mod local_mip;
#[cfg(feature = "local-mip-bench")]
#[doc(hidden)]
pub mod local_mip_bench;
#[cfg(not(feature = "local-mip-bench"))]
mod local_mip_bench;
mod lot_sizing;
mod lp;
mod lp_postsolve;
mod lu;
mod mip_presolve;
mod mixed;
mod mixed_cover;
mod multiple_subset_sum;
mod objective_feasibility;
mod one_sided;
mod ordered;
mod ordering;
mod packing;
pub mod parallel;
#[cfg(feature = "parallel-bench")]
#[doc(hidden)]
pub mod parallel_bench;
mod parallel_columns;
mod parallel_rows;
pub mod partition;
mod path_cmir;
pub mod perishable;
mod postsolve;
mod presolve;
mod primal;
mod primal_points;
mod probing_cliques;
pub mod profile;
mod proof_conflicts;
mod propagate;
mod propagation_conflicts;
mod rational;
pub mod rcpsp;
#[cfg(feature = "basis-replay")]
pub mod replay;
mod restart_progress;
mod root;
mod root_fix;
pub mod selection;
pub use root_fix::{Deduction, DeductionReason, RootDeductionReplay, replay_root_deductions};
mod root_incumbent;
mod root_policy;
mod root_rc_conflict;
mod rootcuts;
mod serial_root;
pub mod session;
#[cfg(feature = "simplex-ab")]
#[doc(hidden)]
pub mod simplex_ab;
mod stage3_row_cliques;
mod stage6_primal;
mod submip;
mod transform;
mod tree;
mod weighted_stock;
mod witness;
#[cfg(feature = "work-budget")]
mod work_budget;
mod zero_half;
#[cfg(feature = "work-budget")]
pub use work_budget::{WorkKind, WorkLimits, WorkReport};

pub use balance_chain::BalanceChainCuts;
pub use components::ComponentProgress;
pub use cutoff_policy::IncumbentPolicy;
use lp::{Basis, Lp};
use lp_ip_craft::{
    BackendReport, Bounds, CancellationToken, Duals, Error, LpIpSolver, Model, Options, Result,
    Sense, SolveResult, StartStatus, Status, WarmStart, check, safe_dual_bound_with_bounds,
};
use std::sync::Arc;
use std::time::Instant;

const DEFAULT_ROOT_REDUCED_COST_SUBMIP_NODES: u64 = 64;

/// Basis-update strategy. Auto chooses from measured factor/update sparsity.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum BasisUpdate {
    #[default]
    Auto,
    /// Product-form column eta file.
    Eta,
    /// Forrest–Tomlin row updates; unsafe updates fall back to eta and rebuild.
    ForrestTomlin,
}
impl BasisUpdate {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Eta => "eta",
            Self::ForrestTomlin => "forrest_tomlin",
        }
    }
}

/// Symbolic column-ordering advice for threshold Markowitz LU.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum FactorOrdering {
    #[default]
    Auto,
    Natural,
    MinDegree,
}
impl FactorOrdering {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Natural => "natural",
            Self::MinDegree => "min_degree",
        }
    }
}

/// Opt-in bounded MIP presolve and its individual rule profiles.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Stage3Presolve {
    /// Use the usual presolve settings.
    #[default]
    Off,
    /// Run enumeration, fixed-column folding and probing.
    Full,
    /// Run short binary row enumeration.
    Enumeration,
    /// Run fixed-column folding.
    Fold,
    /// Run bounded binary probing.
    Probe,
    /// Run fixed-column folding and bounded binary probing.
    FoldProbe,
}

impl Stage3Presolve {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::Full => "full",
            Self::Enumeration => "enumeration",
            Self::Fold => "fold",
            Self::Probe => "probe",
            Self::FoldProbe => "fold_probe",
        }
    }

    pub(crate) const fn enumeration(self) -> bool {
        matches!(self, Self::Full | Self::Enumeration)
    }

    pub(crate) const fn fold(self) -> bool {
        matches!(self, Self::Full | Self::Fold | Self::FoldProbe)
    }

    pub(crate) const fn probe(self) -> bool {
        matches!(self, Self::Full | Self::Probe | Self::FoldProbe)
    }
}

impl std::str::FromStr for Stage3Presolve {
    type Err = Error;

    fn from_str(value: &str) -> Result<Self> {
        match value {
            "off" => Ok(Self::Off),
            "full" => Ok(Self::Full),
            "enumeration" => Ok(Self::Enumeration),
            "fold" => Ok(Self::Fold),
            "probe" => Ok(Self::Probe),
            "fold_probe" => Ok(Self::FoldProbe),
            _ => Err(Error::InvalidInput(
                "stage3_presolve must be off, full, enumeration, fold, probe or fold_probe".into(),
            )),
        }
    }
}

/// Native controls.
#[derive(Clone, Debug, PartialEq)]
pub struct NativeOptions {
    /// Which independently checked incumbent endpoint can close a MIP region.
    pub incumbent_policy: IncumbentPolicy,
    /// Whole-call cooperative wall-time limit, including conversion/checks.
    pub time_limit_seconds: Option<f64>,
    /// Number of LP relaxations processed in a MIP.
    pub node_limit: Option<u64>,
    /// Finish the general MIP root before stopping at the first child.
    pub root_only: bool,
    /// Relative MIP gap limit, |incumbent-bound|/|incumbent|; off by default.
    /// Zero retains a complete solve. Ignored for continuous LPs.
    pub mip_relative_gap: Option<f64>,
    /// Absolute MIP gap limit in original objective units; off by default.
    pub mip_absolute_gap: Option<f64>,
    /// Absolute gap for pruning a node against a certified incumbent. Off by default.
    pub mip_plateau_tolerance: Option<f64>,
    /// Total simplex iterations across the solve, including all MIP nodes.
    pub iteration_limit: Option<u64>,
    /// Smallest pivot-row entry accepted by the scaled dual ratio test.
    pub pivot_tolerance: f64,
    /// Independent relative duality and dual-sign acceptance threshold.
    pub dual_tolerance: f64,
    /// Cap on stored LU and eta entries of one basis factorization.
    pub max_factor_entries: usize,
    /// Maximum basis updates before rebuilding LU; excessive eta fill rebuilds sooner.
    pub refactor_interval: usize,
    /// Maximum basis replacements when restoring a queued node without rebuilding.
    pub basis_restore_update_limit: usize,
    /// Rebuild large dense bases using accumulated update-work estimates.
    pub adaptive_refactor: bool,
    /// Basis-update strategy; auto adapts to observed update and factor fill.
    pub basis_update: BasisUpdate,
    /// Markowitz candidates examined after a feasible pivot is found (1..=64).
    pub factor_pivot_search: usize,
    /// Optional bounded minimum-degree advice for sparse pivot selection.
    pub factor_ordering: FactorOrdering,
    /// Dual steepest-edge pricing; false prices by largest infeasibility.
    pub steepest_edge: bool,
    /// Drop free rows and feasible empty rows before simplex.
    pub presolve: bool,
    /// Also drop rows whose activity over the root box is conservatively feasible.
    pub redundant_rows: bool,
    /// Scan row redundancy only when m/n reaches this threshold; zero forces scanning.
    pub redundant_row_min_ratio: f64,
    /// Reoptimize branch-and-bound children from the parent basis.
    pub node_reoptimization: bool,
    /// Bounded root lookahead on eligible multi-constraint MIPs.
    pub strong_branching: bool,
    /// Bounded early-node probes until directional pseudocosts are reliable.
    pub reliability_branching: bool,
    /// Use directional reliability and live probe scores in general MIP branching.
    pub stage5_branching: bool,
    /// Try a bounded primal heuristic before the general MIP tree.
    pub stage6_primal_portfolio: bool,
    /// Try a private, independently certified solve for a constant-objective MIP.
    /// Requires a build with the `highs-layers` feature.
    pub early_mip_feasibility: bool,
    /// Try a bounded Boolean search on short integral binary rows after presolve.
    pub boolean_feasibility: bool,
    /// Test integer endpoints against fixed anchors in the Stage 6 dive.
    pub stage6_endpoint_learning: bool,
    /// Budget strong branching by tree LP work and suppress degenerate probes.
    pub adaptive_branching: bool,
    /// Prefer the child whose bounds are nearer to the original root LP point.
    pub root_solution_diving: bool,
    pub reliability_threshold: u32,
    pub reliability_max_probes: u64,
    /// Fix integer bound values using conservative opposite-domain dual bounds.
    pub reduced_cost_fixing: bool,
    /// Maximum opposite-branch certificates at a shallow mixed MIP node.
    /// Zero preserves the baseline reduced-cost fixing policy.
    pub mixed_fix_trials: usize,
    /// Maximum stored binary clauses proved from dual cutoffs.
    pub proof_conflict_limit: usize,
    /// Maximum primal conflict clauses learned by exact propagation replay.
    pub propagation_conflict_limit: u64,
    /// Search-node interval between global mining separation attempts.
    pub choice_tree_cut_interval: u64,
    /// Total global mining cuts separated below the shallow tree.
    pub choice_tree_cut_limit: usize,
    /// Rank strong-branch candidates using their pseudocosts.
    pub branch_probe_score: bool,
    /// Keep verified child bounds and infeasibility proofs from strong branching.
    pub branch_probe_proofs: bool,
    /// Maximum incumbent-opposite LP probes after root separation.
    pub root_probe_limit: usize,
    /// Return to the best-bound queue after this many consecutive dive nodes.
    pub dive_node_limit: usize,
    /// Prefer the child with the smaller estimated directional gain.
    pub estimated_diving: bool,
    /// Repair rejected rounded leaves or preserve their remaining search domains.
    pub repair_integral_leaves: bool,
    /// Check a likely verified cutoff after this many warm simplex pivots. Zero disables it.
    pub dual_cutoff_interval: u64,
    /// Number of mining rounds before the first generic separation round.
    pub root_cut_delay: usize,
    /// Skip generic root cuts when the certified absolute gap is at most this value.
    pub root_cut_gap: f64,
    /// Relative improvement that resets the root separation stagnation counter.
    pub root_cut_progress: f64,
    /// Time share for the general root separation phase. Zero uses the whole solve limit.
    pub root_cut_time_share: f64,
    /// Judge separation stagnation using smoothed movement of the certified bound.
    pub root_cut_smooth_progress: bool,
    /// Record a direction observation when a warm LP produces a safe cutoff.
    pub cutoff_pseudocosts: bool,
    /// Add one probe pivot per this many other pivots. Replaces the maximum probe count when positive.
    pub branch_probe_pivot_share: u64,
    /// Charge spent probe pivots rather than their reservation.
    pub branch_probe_actual_work: bool,
    /// Last depth for mixed reduced-cost fixing. Zero admits every depth.
    pub mixed_fix_depth: usize,
    /// Root reoptimization rounds after incumbent-preserving mixed fixings.
    pub mixed_root_rounds: usize,
    /// Revisit the root dual when the content of the certified incumbent improves.
    pub root_refit_sweeps: usize,
    /// Reuse certified opposite-face bounds from the first checked root LP.
    pub retained_root_fixing: bool,
    /// Number of incumbent-guided root reoptimizations before tree search.
    pub root_incumbent_rounds: usize,
    /// Use checked incumbent-conditioned deductions in the root experiment.
    pub root_incumbent_fixing: bool,
    /// Rebuild and presolve the root LP when enough integer columns are fixed.
    pub root_incumbent_restart: bool,
    /// Infer integrality of a roundable, sole objective carrier during root restart.
    pub root_incumbent_presolve_rule: bool,
    /// Try a bounded, original-model improving-region proof from a certified start.
    pub checked_start_root_proof: bool,
    /// Check reduced-cost prefix conflicts at the unrestricted root.
    pub root_reduced_cost_conflicts: bool,
    /// Allow conservative root fixing and affine probing on one-sided models.
    pub one_sided_root_fixing: bool,
    /// Restart the general tree once when a certified root refit fixes this
    /// fraction of its previously free integers. Zero disables restarts.
    pub tree_restart_fixing_rate: f64,
    /// Minimum processed nodes before a root-refit restart can fire.
    pub tree_restart_min_nodes: u64,
    /// Vote for one tree restart when estimated work is large and the gap stalls.
    pub tree_restart_progress: bool,
    /// Minimum improvement as a fraction of the initial root gap.
    pub root_refit_fraction: f64,
    /// Propagate chronological and fuel support below this depth, 0 disables it.
    pub choice_route_depth: usize,
    /// Propagate epoch, sign and mass intervals below this depth, 0 disables it.
    pub choice_pair_depth: usize,
    /// Check additional mass cuts in a separate LP below this depth.
    pub choice_local_depth: usize,
    /// Limit a shallow node's mass separation to this many rounds.
    pub choice_local_rounds: usize,
    /// Certify a likely node cutoff before accepting its primal relaxation.
    pub safe_node_pruning: bool,
    /// Tighten mining pairs whose clock order follows from choice precedence.
    pub choice_order_presolve: bool,
    /// Independently checked rounding and bounded unit-move incumbents.
    pub incumbent_heuristic: bool,
    /// Exact rational fixed-integer boundary witnesses, bounded by dimension/bit caps.
    pub rational_certification: bool,
    /// Repair an improving original-model witness after an exact row or box rejection.
    pub certified_active_face_repair: bool,
    /// Allow the bounded sparse rational witness pass on larger inputs.
    pub large_rational_witness: bool,
    /// Bounded serial root Feasibility Jump prototype.
    pub feasibility_jump: bool,
    pub feasibility_jump_steps: u64,
    /// Use the sampled, breakpoint-sweep Feasibility Jump before and after the root.
    pub feasibility_jump_sweep: bool,
    /// Work allowance for Feasibility Jump after presolve and before the root LP.
    pub preroot_jump_effort: u64,
    /// Check zero, endpoint and lock-directed starts before solving the root LP.
    pub preroot_trivial_points: bool,
    /// Root LP rounding trials with propagation. Zero disables this heuristic.
    pub root_random_rounds: usize,
    /// Repair a near-feasible Feasibility Jump point using earned sub-MIP work.
    pub sweep_neighborhood_repair: bool,
    /// Try root RINS and feasible local moves to improve a checked incumbent.
    pub root_incumbent_improvement: bool,
    /// Work allowance for bounded binary fix-and-propagate. Zero disables it.
    pub fix_propagate_effort: u64,
    /// Maximum attempts to revisit a committed binary decision.
    pub fix_propagate_backtracks: u64,
    /// Coefficient visits for an experimental tight-move search at the serial MIP root.
    /// Zero disables it. The local wall limit is 250 ms, including setup.
    pub local_mip_effort: u64,
    /// Reproducible sampling and tie breaking for LocalMIP.
    pub local_mip_seed: u64,
    /// Tighten conservative bounds to a verified integral objective lattice.
    pub objective_lattice: bool,
    /// Use the certified integer objective lattice at mixed-node pruning decisions.
    pub mixed_lattice_pruning: bool,
    /// Split independent restricted-row components before solving.
    pub decompose: bool,
    /// Run the full root pipeline separately inside independent components.
    pub component_root_loop: bool,
    /// Skip graph discovery below this variable count.
    pub decomposition_min_variables: usize,
    /// Maximum workers for independent components, 1 through 16.
    pub component_threads: usize,
    /// Component visiting for limited decomposed solves: `SmallFirst` visits
    /// small serial components first, `Dominant` skips the split when only
    /// one part has rows. Partial results are recovered in every mode.
    pub component_progress: ComponentProgress,
    /// Solve components serially unless their average size (nonzeros plus
    /// rows plus columns) reaches this value; zero forces workers.
    pub component_parallel_min_entries: usize,
    /// Add bounded exact binary cover cuts before building LP caches.
    pub root_cuts: bool,
    /// LP-directed root cover separation, rebuilding caches before search.
    pub root_separation: bool,
    /// MIP root presolve: bounded exact/outward bound propagation, probing
    /// on binaries, and removal of rows the box proves redundant (rows are
    /// freed, not renumbered). Keeps every feasible point. On by default.
    pub mip_presolve: bool,
    /// Extra bounded presolve for MIPs when `presolve` and `mip_presolve` are on.
    pub stage3_presolve: Stage3Presolve,
    /// Bounded residue propagation on certified short integer equalities.
    pub integer_equality_presolve: bool,
    /// Try an exact local-value proof on a guarded common-slack MIP structure.
    pub integral_slack_reduction: bool,
    /// Optional exact cardinality cuts on bounded stock balances.
    pub balance_chain_cuts: BalanceChainCuts,
    /// Attempt a capacity-aware primal schedule in the bound-only mode.
    pub balance_chain_heuristic: bool,
    /// Opt in to branch-and-price for eligible weighted production-stock chains.
    pub weighted_stock_search: bool,
    /// Allow a certified incumbent to supply finite bounds for MIP admission.
    /// Requires presolve and root propagation.
    pub objective_cutoff_bounds: bool,
    /// Admit a serial MIP with bounded discrete and one-sided continuous
    /// columns after root inference. Uses checked open-domain certificates.
    pub one_sided_mip: bool,
    /// Retry on the checked one-sided path after a finite-box admission failure.
    pub one_sided_mip_fallback: bool,
    /// Try shrinking dual prices before checking them on open domains.
    pub one_sided_shrink_first: bool,
    /// Retry an unverifiable one-sided Farkas ray with rounded row prices.
    pub one_sided_farkas_repair: bool,
    /// Choose bounded root separation for general MIPs.
    pub adaptive_root: bool,
    /// Exact big-M coefficient tightening on unfixed binary columns of
    /// one-sided rows; keeps every integer-feasible point. On by default.
    pub coefficient_tightening: bool,
    /// Objective-directed fixing of empty and singleton columns. Preserves an
    /// optimum, not the feasible set.
    pub dual_presolve: bool,
    /// Eliminate certified dominated binary literals in dual presolve.
    pub dominated_column_presolve: bool,
    /// Merge exactly proportional rows whose translated sides are representable.
    pub parallel_row_presolve: bool,
    /// Exact doubleton equality substitution, with original point reconstruction.
    pub doubleton_presolve: bool,
    /// Aggregate short equality rows on a provably implied-free pivot.
    pub equality_aggregation: bool,
    /// Maximum reversible equality and column reductions recorded per solve.
    pub postsolve_reduction_limit: usize,
    /// Merge exact equal or opposite columns with compatible integrality.
    pub parallel_column_presolve: bool,
    /// Extend parallel-column presolve to exactly representable nonunit scales.
    pub scaled_parallel_columns: bool,
    /// Mark continuous columns implied integer by exact equalities.
    pub implied_integer_presolve: bool,
    /// Enumerate short integral binary rows for additional fixings and cliques.
    pub small_binary_enumeration: bool,
    /// Tighten the presolve box using the union of propagated short-row assignments.
    pub propagated_row_enumeration: bool,
    /// Fold fixed coefficients into exactly representable row sides during MIP presolve.
    pub fixed_column_row_folding: bool,
    /// Fix columns when the objective and every row allow the same movement.
    pub monotone_dual_fixing: bool,
    /// Presolve passes, 0 through 32.
    pub mip_presolve_rounds: usize,
    /// Stop the presolve-only binary probe after this many consecutive
    /// trials without a fixing. Zero disables this limit.
    pub mip_probe_patience: usize,
    /// Stop before a new trial after this many exact propagation term visits.
    /// Zero disables this limit.
    pub mip_probe_terms: u64,
    /// Maximum share of the whole-call time budget for the binary probe pass.
    /// Zero disables this limit and an unset whole-call time leaves it unbounded.
    pub mip_probe_time_share: f64,
    /// Add pair conflicts proved by binary probes to the root clique table.
    pub mip_probe_cliques: bool,
    /// Physically remove fully free rows from the presolved MIP matrix.
    pub mip_compact_free_rows: bool,
    /// Apply exact singleton reduction to rows with one unfixed column.
    pub mip_fold_fixed_singletons: bool,
    /// Gomory mixed-integer root cuts, derived exactly from advisory
    /// optimal-tableau rows.
    pub gmi_cuts: bool,
    /// Try exact affine bound substitution in root GMI derivations.
    pub gmi_affine_bounds: bool,
    /// Include binary-probe affine bounds in exact affine GMI and path c-MIR.
    pub probing_affine_bounds: bool,
    /// Stop affine probing after this many consecutive probes without a link. Zero disables the stop.
    pub probing_affine_patience: usize,
    /// Mixed-integer rounding root cuts on model rows, with exact
    /// variable-upper-bound substitution.
    pub mir_cuts: bool,
    /// Include coefficients of wide integer columns among the first MIR divisors.
    pub mir_integer_divisors: bool,
    /// Separate exact single-node flow covers from capacity rows and VUBs.
    pub flow_cover_cuts: bool,
    /// Separate exact threshold covers from mixed rows and bounded integers.
    pub mixed_integer_cover_cuts: bool,
    /// Bound-substituted lifted covers and c-MIR from single root row sides.
    pub single_row_cover_cuts: bool,
    /// Separate exact lifted binary covers from transformed single rows.
    pub source_binary_cover_cuts: bool,
    /// Separate exact covers from row pairs that eliminate a continuous column.
    pub aggregated_cover_cuts: bool,
    /// Reserve one third of the root cut slots for each of GMI and MIR
    /// when both are active. Unused slots go to the highest efficacy cuts.
    pub root_cut_family_quota: bool,
    /// Re-optimize between groups of root cuts when several families are active.
    pub root_cut_reoptimize: bool,
    /// Propagate the root box after each nonempty staged cut batch.
    pub root_cut_propagation: bool,
    /// Root separation rounds for recognized lot-sizing balances, at most 32.
    pub lot_sizing_cut_rounds: usize,
    /// Interval cuts selected per lot-sizing root round, 1 through 512.
    pub lot_sizing_cut_limit: usize,
    /// Maximum number of tight zero-price root cuts to keep after lot-sizing separation.
    pub lot_sizing_zero_dual_limit: Option<usize>,
    /// Maximum binary word length for root ordering of matrix-identical blocks.
    pub block_symmetry_bits: usize,
    /// Root cut rounds for GMI/MIR, 0 through 50. Rounds also stop after
    /// three with under 0.1% objective change.
    pub mip_cut_rounds: usize,
    /// Cuts selected per round, 1 through 64.
    pub mip_cut_limit: usize,
    /// Exact-arithmetic work per separation round, in charged limb
    /// operations, at most 100,000,000. Also bounds coefficient tightening.
    pub cut_exact_work: u64,
    /// Recover transformed path cuts by dropping small terms with exact box compensation.
    pub path_cut_range_recovery: bool,
    /// Compare a lifted cover with c-MIR on multirow transformed path aggregates.
    pub path_cover_cuts: bool,
    /// Try exact endpoint compensation on GMI cuts above the support limit.
    pub gmi_support_recovery: bool,
    /// Checked root rounding, guided diving and L1 feasibility-pump
    /// projections. Their LPs never supply bounds.
    pub root_heuristics: bool,
    /// Prioritize the feasibility pump and use linear distances for binary columns.
    pub root_binary_pump: bool,
    /// Try a work-limited root neighborhood using adverse reduced costs.
    pub root_reduced_cost_submip: bool,
    /// Work nodes per reduced-cost root child. Zero skips the child.
    pub root_reduced_cost_submip_nodes: u64,
    /// Bounded LP-guided sub-MIPs for disjoint exactly-one binary groups.
    pub grouped_heuristics: bool,
    /// Add incompatibility cliques from comparisons of exactly-one group values.
    pub ordered_group_cuts: bool,
    /// Separate clique cuts at the root from rows that link two exactly-one
    /// groups, directly or through defined dates (for example precedence rows
    /// of time-indexed schedules). Opt-in; inactive on models without such
    /// rows.
    pub group_conflict_cuts: bool,
    /// Root LP rounds of `group_conflict_cuts`.
    pub group_conflict_rounds: usize,
    /// Cuts added per round by `group_conflict_cuts`.
    pub group_conflict_limit: usize,
    /// Bounded root rounds for verified absolute differences of one-hot choices.
    pub choice_mass_rounds: usize,
    /// Incumbent improvement passes over recognized chains of one-hot choices.
    pub choice_route_passes: usize,
    /// Number of deterministic route orders in the incumbent heuristic.
    pub choice_route_restarts: usize,
    /// LP solves the root heuristics may use, 0 through 128.
    pub heuristic_lp_calls: usize,
    /// Optional total pivot cap for root diving, pump, RENS and reduced-cost search.
    pub root_heuristic_pivot_limit: Option<u64>,
    /// Pseudocost score: `weighted_sum` (0.8 min + 0.2 max, the default),
    /// `product`, or `highs`: the normalized product of the down and up
    /// pseudocost gains plus small inference and cutoff terms, as in HiGHS.
    pub branching_score: String,
    /// Run RINS every this many tree nodes once an incumbent exists: the
    /// sub-MIP that fixes every integer column whose node LP value agrees
    /// with the incumbent, when at least half of them agree. Zero (the
    /// default) disables it. Its pivots stay within 5% of the search's
    /// pivots plus 10000, as HiGHS's `mip_heuristic_effort` default.
    pub rins_interval: u64,
    /// Run experimental RENS/RINS neighborhoods through presolve and root cuts.
    pub full_heuristic_submip: bool,
    /// Fraction of accumulated tree LP pivots available to adaptive RINS/RENS.
    /// Zero uses the original fixed-interval RINS policy, if enabled.
    pub heuristic_effort: f64,
    /// Share an earned LP-pivot allowance between root and tree heuristics.
    pub heuristic_shared_work: bool,
    /// Space unsuccessful adaptive RENS/RINS attempts by parent search nodes.
    pub submip_backoff: bool,
    /// Root restart: when the root stage (root heuristics with
    /// `mixed_root_rounds` or `root_probe_limit`) has fixed at least this
    /// fraction of the free integer columns, MIP presolve and the root stage
    /// run once more on the fixed model, as HiGHS restarts (it uses 0.025
    /// and 0.10). Zero (the default) disables it.
    pub restart_fixing_rate: f64,
    /// Root c-MIR cuts on aggregations of up to six rows that cancel
    /// continuous columns strictly inside their bounds (HiGHS's path
    /// separator), derived exactly like `mir_cuts`.
    pub path_cuts: bool,
    /// Root path cut implementation: `classic` or `transformed`.
    pub path_cut_strategy: String,
    /// Root clique cuts from a conflict graph of binary literals extracted
    /// from the rows, for at most `mip_cut_rounds` rounds.
    pub clique_cuts: bool,
    /// Separate exact sparse zero-half cuts at the root.
    pub zero_half_cuts: bool,
    /// Price globally valid cuts and generate exact MIR at nodes taken
    /// from the general search queue. Off by default.
    pub node_separation: bool,
    /// Node separator sources: `both`, `root_pool`, or `mir`.
    pub node_cut_source: String,
    /// Retire inactive, zero-priced pool rows from the node LP.
    pub node_cut_aging: bool,
    /// Allow active pool rows to propagate bounds in the node box.
    pub node_cut_propagation: bool,
    /// Retain root probing implications and propagate them in the general tree.
    pub mip_implications: bool,
    /// Price exact two-column implied-bound cuts from root probing.
    pub implied_bound_cuts: bool,
    /// Maximum separation rounds per queued node, in 1..=4.
    pub node_cut_rounds: usize,
    /// Open-node selection: `best_bound` (the default) or `hybrid`, which
    /// takes the node with the smallest `0.5 · bound + 0.5 · estimate` and
    /// every tenth time the best-bound node.
    pub node_selection: String,
    /// After a node is taken from the queue, at most this many nodes of its
    /// subtree are processed depth-first (dives and plunges to the newest
    /// open sibling) before the queue rule applies again. Zero keeps the
    /// child dives only.
    pub plunge_limit: usize,
    /// Floor on the branching step when normalizing pseudocost gains, in
    /// 0..=0.5; zero keeps the unclamped gain.
    pub pseudocost_min_step: f64,
    /// Branching decisions recorded in `diagnostics.branch_trace`, 0
    /// through 256.
    pub branch_trace_limit: usize,
    /// LP-directed cover separation rounds for `root_separation`, 0 through 4.
    pub root_cut_rounds: usize,
    /// Lift the covers found by `root_separation`.
    pub cover_lifting: bool,
    /// Infer sound mixed MIP root bounds before finite-domain admission.
    pub root_propagation: bool,
    /// Conservative node propagation for finite mixed/nonintegral rows.
    pub mixed_propagation: bool,
    /// Remove exactly reversible singleton rows before factorization.
    pub singleton_presolve: bool,
    /// Substitute continuous singleton columns from exact equalities in LPs.
    pub lp_singleton_columns: bool,
    /// Keep large near-monolithic models in a single numerical solve.
    pub avoid_dominant_components: bool,
    /// Use temporary costs when starting a cold LP and carry them through
    /// Phase I when the basis is dual feasible for the true bounds.
    pub cold_start_perturbation: bool,
    /// Use bounded Devex-style approximate weights instead of exact DSE maintenance.
    pub devex: bool,
    /// Choose column pricing for dense BTRAN support when estimated work is lower.
    pub adaptive_pricing: bool,
    /// Seed entering-column FTRAN from the matrix support, with this reach
    /// cap as a percentage of basis rows. Zero uses the original path.
    pub seeded_ftran_limit: usize,
    /// Reuse sparse BTRAN and edge-weight input support up to this row percentage.
    pub seeded_update_solve_limit: usize,
    /// Replay validated numerical pivots for identical basis signatures.
    pub factor_replay: bool,
    /// Collect bounded observational MIP search diagnostics in backend metadata.
    pub mip_diagnostics: bool,
    /// Maximum retained search events (0 means summaries only, at most 4096).
    pub mip_trace_limit: usize,
    // Opt-in controls for binary unit-packing models (maximize, nonnegative
    // weights, rows `sum x <= 1`), bounded probing and the disjoint frontier.
    // All are off by default; docs/spoc4-025 and docs/spoc4-026 give details.
    /// Greedy incumbent plus a factorization-free primal-dual root pass whose
    /// prices give a checked upper bound. Also enables the packing driver.
    pub packing_root: bool,
    /// First-order root steps, at most 100000.
    pub packing_root_iterations: usize,
    /// Root work cap in matrix/vector units, `2*nnz+4*n+4*m` per step.
    pub packing_root_work: u64,
    /// Residual repair tasks per round, at most 4096; positive enables the
    /// packing driver.
    pub packing_neighborhoods: usize,
    /// Maximum columns per residual, 4..=1024.
    pub packing_neighborhood_size: usize,
    /// Residual workers, 1..=16. Fixed-work results do not depend on it.
    pub packing_workers: usize,
    /// Node ceiling per residual task, at most 100000.
    pub packing_neighborhood_nodes: u64,
    /// Hint-directed triangle and odd-cycle cuts before the proof search.
    pub packing_cuts: bool,
    /// Edge-visit cap of that separator, at most 100000000.
    pub packing_cut_work: u64,
    /// Merge compatible improving repairs of one snapshot batch.
    pub packing_combine_repairs: bool,
    /// Repair rounds, 1..=32; `packing_neighborhoods * packing_rounds <= 4096`.
    pub packing_rounds: usize,
    /// Extra residual columns per round, at most 1024 (capacity saturates at 1024).
    pub packing_neighborhood_growth: usize,
    /// Repair seeds: `"incumbent"`, `"rejected"` or `"mixed"`.
    pub packing_seed_strategy: String,
    /// Local clique cuts inside each residual before it is solved.
    pub packing_residual_cliques: bool,
    /// Operation cap of the local clique separator per task, at most 1000000.
    pub packing_clique_work: u64,
    /// Report the best checked root prices as `diagnostics.packing_root_prices`.
    pub packing_price_diagnostics: bool,
    /// Wall-time cap of the repair phase (finite, nonnegative; 0 skips it).
    pub packing_repair_seconds: Option<f64>,
    /// Wall-time cap of the exact search after repairs (finite,
    /// nonnegative; 0 skips it and returns `time_limit`).
    pub packing_proof_seconds: Option<f64>,
    /// Conservative bound from current prices of an interrupted simplex solve.
    pub partial_dual_bounds: bool,
    /// Reliability probing on a bounded shortlist, without the old size gate.
    pub scalable_branching: bool,
    /// Shortlist size of scalable probing, 1..=16.
    pub branch_probe_candidates: usize,
    /// Pivots reserved per probe direction, at most 1024.
    pub branch_probe_pivots: u64,
    /// Cumulative probe-work reservation per serial search, at most 1e10.
    pub branch_probe_work: u64,
    /// Workers for the disjoint binary frontier, 1..=16 (1 disables it).
    pub tree_threads: usize,
    /// Frontier depth, at most 8: `2^depth` disjoint subtrees (0 disables it).
    pub tree_split_depth: usize,
}
impl Default for NativeOptions {
    fn default() -> Self {
        Self {
            incumbent_policy: IncumbentPolicy::Certified,
            time_limit_seconds: None,
            node_limit: Some(100_000),
            root_only: false,
            mip_relative_gap: None,
            mip_absolute_gap: None,
            mip_plateau_tolerance: None,
            iteration_limit: Some(1_000_000),
            pivot_tolerance: 1e-9,
            dual_tolerance: 1e-7,
            max_factor_entries: 4_000_000,
            refactor_interval: 256,
            basis_restore_update_limit: 16,
            adaptive_refactor: true,
            basis_update: BasisUpdate::Auto,
            factor_pivot_search: 4,
            factor_ordering: FactorOrdering::Auto,
            steepest_edge: true,
            presolve: true,
            redundant_rows: true,
            redundant_row_min_ratio: 1.0,
            node_reoptimization: true,
            strong_branching: false,
            reliability_branching: false,
            stage5_branching: false,
            stage6_primal_portfolio: false,
            early_mip_feasibility: false,
            boolean_feasibility: false,
            stage6_endpoint_learning: false,
            adaptive_branching: false,
            root_solution_diving: false,
            reliability_threshold: 2,
            reliability_max_probes: 64,
            reduced_cost_fixing: true,
            mixed_fix_trials: 0,
            proof_conflict_limit: 0,
            propagation_conflict_limit: 0,
            choice_tree_cut_interval: 64,
            choice_tree_cut_limit: 0,
            branch_probe_score: false,
            branch_probe_proofs: false,
            root_probe_limit: 0,
            dive_node_limit: 0,
            estimated_diving: false,
            repair_integral_leaves: true,
            dual_cutoff_interval: 0,
            root_cut_delay: 0,
            root_cut_gap: 0.,
            root_cut_progress: 0.001,
            root_cut_time_share: 0.,
            root_cut_smooth_progress: false,
            cutoff_pseudocosts: false,
            branch_probe_pivot_share: 0,
            branch_probe_actual_work: false,
            mixed_fix_depth: 8,
            mixed_root_rounds: 0,
            root_refit_sweeps: 0,
            retained_root_fixing: true,
            root_incumbent_rounds: 0,
            root_incumbent_fixing: true,
            root_incumbent_restart: true,
            root_incumbent_presolve_rule: true,
            checked_start_root_proof: false,
            root_reduced_cost_conflicts: false,
            one_sided_root_fixing: false,
            tree_restart_fixing_rate: 0.,
            tree_restart_min_nodes: 32,
            tree_restart_progress: false,
            root_refit_fraction: 0.05,
            choice_route_depth: 0,
            choice_pair_depth: 0,
            choice_local_depth: 0,
            choice_local_rounds: 1,
            safe_node_pruning: false,
            choice_order_presolve: false,
            incumbent_heuristic: true,
            rational_certification: true,
            certified_active_face_repair: false,
            large_rational_witness: false,
            feasibility_jump: false,
            feasibility_jump_steps: 2000,
            feasibility_jump_sweep: false,
            preroot_jump_effort: 0,
            preroot_trivial_points: false,
            root_random_rounds: 0,
            sweep_neighborhood_repair: false,
            root_incumbent_improvement: false,
            fix_propagate_effort: 0,
            fix_propagate_backtracks: 128,
            local_mip_effort: 0,
            local_mip_seed: 0,
            objective_lattice: true,
            mixed_lattice_pruning: false,
            decompose: true,
            component_root_loop: false,
            decomposition_min_variables: 32,
            component_threads: 16,
            component_progress: ComponentProgress::Off,
            component_parallel_min_entries: 2048,
            root_cuts: false,
            root_separation: false,
            mip_presolve: true,
            stage3_presolve: Stage3Presolve::Off,
            integer_equality_presolve: false,
            integral_slack_reduction: false,
            balance_chain_cuts: BalanceChainCuts::Off,
            balance_chain_heuristic: false,
            weighted_stock_search: false,
            objective_cutoff_bounds: false,
            one_sided_mip: false,
            one_sided_mip_fallback: true,
            one_sided_shrink_first: false,
            one_sided_farkas_repair: false,
            adaptive_root: false,
            coefficient_tightening: true,
            dual_presolve: false,
            dominated_column_presolve: false,
            parallel_row_presolve: false,
            doubleton_presolve: false,
            equality_aggregation: false,
            postsolve_reduction_limit: 8,
            parallel_column_presolve: false,
            scaled_parallel_columns: false,
            implied_integer_presolve: false,
            small_binary_enumeration: false,
            propagated_row_enumeration: false,
            fixed_column_row_folding: false,
            monotone_dual_fixing: false,
            mip_presolve_rounds: 8,
            mip_probe_patience: 0,
            mip_probe_terms: 0,
            mip_probe_time_share: 0.,
            mip_probe_cliques: false,
            mip_compact_free_rows: false,
            mip_fold_fixed_singletons: false,
            gmi_cuts: false,
            gmi_affine_bounds: false,
            probing_affine_bounds: false,
            probing_affine_patience: 0,
            mir_cuts: false,
            mir_integer_divisors: false,
            flow_cover_cuts: false,
            mixed_integer_cover_cuts: false,
            single_row_cover_cuts: false,
            source_binary_cover_cuts: false,
            aggregated_cover_cuts: false,
            root_cut_family_quota: false,
            root_cut_reoptimize: false,
            root_cut_propagation: false,
            lot_sizing_cut_rounds: 0,
            lot_sizing_cut_limit: 96,
            lot_sizing_zero_dual_limit: None,
            block_symmetry_bits: 0,
            mip_cut_rounds: 8,
            mip_cut_limit: 16,
            cut_exact_work: 4_000_000,
            path_cut_range_recovery: false,
            path_cover_cuts: false,
            gmi_support_recovery: false,
            root_heuristics: false,
            root_binary_pump: false,
            root_reduced_cost_submip: false,
            root_reduced_cost_submip_nodes: DEFAULT_ROOT_REDUCED_COST_SUBMIP_NODES,
            grouped_heuristics: false,
            ordered_group_cuts: false,
            group_conflict_cuts: false,
            group_conflict_rounds: 32,
            group_conflict_limit: 256,
            choice_mass_rounds: 0,
            choice_route_passes: 0,
            choice_route_restarts: 1,
            heuristic_lp_calls: 16,
            root_heuristic_pivot_limit: None,
            branching_score: "weighted_sum".into(),
            clique_cuts: false,
            zero_half_cuts: false,
            node_separation: false,
            node_cut_source: "both".into(),
            node_cut_aging: false,
            node_cut_propagation: false,
            mip_implications: false,
            implied_bound_cuts: false,
            node_cut_rounds: 1,
            path_cuts: false,
            path_cut_strategy: "classic".into(),
            restart_fixing_rate: 0.,
            rins_interval: 0,
            full_heuristic_submip: false,
            heuristic_effort: 0.,
            heuristic_shared_work: false,
            submip_backoff: false,
            node_selection: "best_bound".into(),
            plunge_limit: 0,
            pseudocost_min_step: 0.,
            branch_trace_limit: 0,
            root_cut_rounds: 2,
            cover_lifting: true,
            root_propagation: true,
            mixed_propagation: false,
            singleton_presolve: true,
            lp_singleton_columns: false,
            avoid_dominant_components: true,
            cold_start_perturbation: false,
            devex: false,
            adaptive_pricing: true,
            seeded_ftran_limit: 0,
            seeded_update_solve_limit: 0,
            factor_replay: false,
            mip_diagnostics: false,
            mip_trace_limit: 256,
            packing_root: false,
            packing_root_iterations: 1000,
            packing_root_work: 200_000_000,
            packing_neighborhoods: 0,
            packing_neighborhood_size: 192,
            packing_workers: 1,
            packing_neighborhood_nodes: 128,
            packing_cuts: false,
            packing_cut_work: 2_000_000,
            packing_combine_repairs: false,
            packing_rounds: 1,
            packing_neighborhood_growth: 0,
            packing_seed_strategy: "incumbent".into(),
            packing_residual_cliques: false,
            packing_clique_work: 50_000,
            packing_price_diagnostics: false,
            packing_repair_seconds: None,
            packing_proof_seconds: None,
            partial_dual_bounds: false,
            scalable_branching: false,
            branch_probe_candidates: 4,
            branch_probe_pivots: 32,
            branch_probe_work: 2_000_000,
            tree_threads: 1,
            tree_split_depth: 2,
        }
    }
}
impl NativeOptions {
    pub(crate) fn effective_stage3_presolve(&self) -> Stage3Presolve {
        if self.presolve && self.mip_presolve {
            self.stage3_presolve
        } else {
            Stage3Presolve::Off
        }
    }

    /// Opt into the measured generic MIP root and primal portfolio.
    pub fn foundation() -> Self {
        Self {
            one_sided_mip: true,
            feasibility_jump: true,
            feasibility_jump_sweep: true,
            feasibility_jump_steps: 20000,
            preroot_trivial_points: true,
            root_random_rounds: 8,
            root_heuristics: true,
            heuristic_lp_calls: 4,
            root_heuristic_pivot_limit: Some(4096),
            heuristic_effort: 0.05,
            submip_backoff: true,
            full_heuristic_submip: true,
            heuristic_shared_work: true,
            sweep_neighborhood_repair: true,
            root_incumbent_improvement: true,
            gmi_cuts: true,
            mir_cuts: true,
            flow_cover_cuts: true,
            clique_cuts: true,
            mixed_integer_cover_cuts: true,
            implied_bound_cuts: true,
            path_cuts: true,
            path_cut_strategy: "transformed".into(),
            probing_affine_bounds: true,
            root_cut_time_share: 0.15,
            mip_cut_rounds: 32,
            mip_cut_limit: 48,
            root_cut_smooth_progress: true,
            root_cut_propagation: true,
            root_cut_progress: 1e-05,
            root_cut_family_quota: true,
            single_row_cover_cuts: true,
            gmi_support_recovery: true,
            ..Self::default()
        }
    }

    fn tolerance_aware_path_cuts(&self) -> bool {
        // The tree disables path generation after building its root model.
        self.path_cut_strategy == "transformed"
            && (self.path_cover_cuts || self.path_cut_range_recovery)
    }

    fn serial_root_eligible(&self, model: &Model, options: &Options) -> bool {
        self.checked_start_root_proof
            && self.presolve
            && self.incumbent_policy == IncumbentPolicy::Certified
            && options.threads == 1
            && self.tree_threads == 1
            && self.node_limit != Some(0)
            && !self.packing_root
            && self.packing_neighborhoods == 0
            && !self.packing_cuts
            && !self.weighted_stock_search
            && presolve::supported_arithmetic()
            && model.is_mip()
            && root_incumbent::integral_carrier(model).is_some()
    }

    /// Validate settings before cancellation or numerical work.
    /// Whether a positive gap limit requests early MIP termination.
    pub fn has_gap_limit(&self) -> bool {
        self.mip_relative_gap.is_some_and(|v| v > 0.0)
            || self.mip_absolute_gap.is_some_and(|v| v > 0.0)
            || self.mip_plateau_tolerance.is_some_and(|v| v > 0.0)
    }

    pub fn validate(&self) -> Result<()> {
        if self.early_mip_feasibility && !cfg!(feature = "highs-layers") {
            return Err(Error::Unsupported(
                "early_mip_feasibility requires the highs-layers build feature".into(),
            ));
        }
        for (name, value) in [
            ("mip_relative_gap", self.mip_relative_gap),
            ("mip_absolute_gap", self.mip_absolute_gap),
            ("mip_plateau_tolerance", self.mip_plateau_tolerance),
        ] {
            if value.is_some_and(|v| !v.is_finite() || v < 0.0) {
                return Err(Error::InvalidInput(format!(
                    "{name} must be finite and nonnegative"
                )));
            }
        }
        for (valid, message) in [
            (
                self.seeded_ftran_limit <= 25,
                "seeded_ftran_limit must be at most 25 percent",
            ),
            (
                self.seeded_update_solve_limit <= 25,
                "seeded_update_solve_limit must be at most 25 percent",
            ),
            (
                self.probing_affine_patience <= crate::implications::PROBES,
                "probing_affine_patience must be at most 128",
            ),
            (
                self.mip_presolve_rounds <= 32,
                "mip_presolve_rounds must be at most 32",
            ),
            (
                self.postsolve_reduction_limit <= 128,
                "postsolve_reduction_limit must be at most 128",
            ),
            (
                self.choice_route_depth <= 256 && self.choice_pair_depth <= 256,
                "choice_route_depth and choice_pair_depth must be at most 256",
            ),
            (
                self.choice_local_depth <= 8 && (1..=3).contains(&self.choice_local_rounds),
                "choice_local_depth must be at most 8 and choice_local_rounds in 1..=3",
            ),
            (
                self.root_refit_sweeps <= 32 && (0. ..=1.).contains(&self.root_refit_fraction),
                "root_refit_sweeps must be at most 32 and root_refit_fraction must be in [0, 1]",
            ),
            (
                self.choice_tree_cut_limit <= 256
                    && (8..=4096).contains(&self.choice_tree_cut_interval)
                    && self.proof_conflict_limit <= 256,
                "tree cut and conflict limits must be at most 256 and tree cut interval in 8..=4096",
            ),
            (
                self.root_probe_limit <= 4096 && self.dual_cutoff_interval <= 256,
                "root_probe_limit must be at most 4096 and dual_cutoff_interval at most 256",
            ),
            (
                self.branch_probe_pivot_share <= 1024
                    && (self.branch_probe_pivot_share == 0 || self.branch_probe_actual_work),
                "branch_probe_pivot_share must be at most 1024 and requires branch_probe_actual_work",
            ),
            (
                (0. ..=1.).contains(&self.root_cut_progress)
                    && self.root_cut_gap.is_finite()
                    && self.root_cut_gap >= 0.
                    && self.root_cut_delay <= 16,
                "invalid root cut progress, gap, or starting round",
            ),
            (
                self.mixed_fix_trials <= 128 && self.mixed_root_rounds <= 6,
                "mixed_fix_trials must be at most 128 and mixed_root_rounds at most 6",
            ),
            (
                self.choice_route_passes <= 12 && (1..=6).contains(&self.choice_route_restarts),
                "choice_route_passes must be at most 12 and choice_route_restarts within 1..=6",
            ),
            (
                self.mip_cut_rounds <= 50 && self.choice_mass_rounds <= 16,
                "mip_cut_rounds must be at most 50 and choice_mass_rounds at most 16",
            ),
            (
                self.block_symmetry_bits <= 8,
                "block_symmetry_bits must be at most 8",
            ),
            (
                self.lot_sizing_cut_rounds <= 32,
                "lot_sizing_cut_rounds must be at most 32",
            ),
            (
                (1..=512).contains(&self.lot_sizing_cut_limit),
                "lot_sizing_cut_limit must lie in 1..=512",
            ),
            (
                self.lot_sizing_zero_dual_limit
                    .is_none_or(|limit| limit <= 512),
                "lot_sizing_zero_dual_limit must be at most 512",
            ),
            (
                (1..=64).contains(&self.mip_cut_limit),
                "mip_cut_limit must lie in 1..=64",
            ),
            (
                self.cut_exact_work <= 100_000_000,
                "cut_exact_work must be at most 100000000",
            ),
            (
                self.heuristic_lp_calls <= 128,
                "heuristic_lp_calls must be at most 128",
            ),
            (
                self.branch_trace_limit <= 256,
                "branch_trace_limit must be at most 256",
            ),
            (
                ["weighted_sum", "product", "highs"].contains(&self.branching_score.as_str()),
                "branching_score must be weighted_sum, product or highs",
            ),
            (
                ["best_bound", "hybrid"].contains(&self.node_selection.as_str()),
                "node_selection must be best_bound or hybrid",
            ),
            (
                self.plunge_limit <= 100_000,
                "plunge_limit must be at most 100000",
            ),
            (
                self.restart_fixing_rate.is_finite()
                    && (0.0..=1.0).contains(&self.restart_fixing_rate),
                "restart_fixing_rate must be finite in 0..=1",
            ),
            (
                self.pseudocost_min_step.is_finite()
                    && (0.0..=0.5).contains(&self.pseudocost_min_step),
                "pseudocost_min_step must be finite in 0..=0.5",
            ),
        ] {
            if !valid {
                return Err(Error::InvalidInput(message.into()));
            }
        }
        if !self.heuristic_effort.is_finite() || !(0.0..=0.5).contains(&self.heuristic_effort) {
            return Err(Error::InvalidInput(
                "heuristic_effort must lie in 0..=0.5".into(),
            ));
        }
        if !self.tree_restart_fixing_rate.is_finite()
            || !(0.0..=1.0).contains(&self.tree_restart_fixing_rate)
        {
            return Err(Error::InvalidInput(
                "tree_restart_fixing_rate must lie in 0..=1".into(),
            ));
        }
        let phase = |t: Option<f64>| t.is_none_or(|t| t.is_finite() && t >= 0.);
        for (ok, message) in [
            (
                self.propagation_conflict_limit <= 256,
                "propagation_conflict_limit must be at most 256",
            ),
            (
                (1..=4).contains(&self.node_cut_rounds),
                "node_cut_rounds must lie in 1..=4",
            ),
            (
                ["both", "root_pool", "mir"].contains(&self.node_cut_source.as_str()),
                "node_cut_source must be both, root_pool or mir",
            ),
            (
                ["classic", "transformed"].contains(&self.path_cut_strategy.as_str()),
                "path_cut_strategy must be classic or transformed",
            ),
            (
                (1..=32).contains(&self.packing_rounds),
                "packing_rounds must lie in 1..=32",
            ),
            (
                self.packing_neighborhoods
                    .saturating_mul(self.packing_rounds)
                    <= 4096,
                "packing_neighborhoods * packing_rounds must be at most 4096",
            ),
            (
                self.packing_neighborhood_growth <= 1024,
                "packing_neighborhood_growth must be at most 1024",
            ),
            (
                self.packing_clique_work <= 1_000_000,
                "packing_clique_work must be at most 1000000",
            ),
            (
                ["incumbent", "rejected", "mixed"].contains(&self.packing_seed_strategy.as_str()),
                "packing_seed_strategy must be incumbent, rejected or mixed",
            ),
            (
                phase(self.packing_repair_seconds),
                "packing_repair_seconds must be finite and nonnegative",
            ),
            (
                phase(self.packing_proof_seconds),
                "packing_proof_seconds must be finite and nonnegative",
            ),
            (
                self.packing_root_iterations <= 100_000,
                "packing_root_iterations must be at most 100000",
            ),
            (
                self.packing_root_work <= 10_000_000_000,
                "packing_root_work must be at most 10000000000",
            ),
            (
                self.packing_neighborhoods <= 4096,
                "packing_neighborhoods must be at most 4096",
            ),
            (
                (4..=1024).contains(&self.packing_neighborhood_size),
                "packing_neighborhood_size must lie in 4..=1024",
            ),
            (
                (1..=16).contains(&self.packing_workers),
                "packing_workers must lie in 1..=16",
            ),
            (
                self.packing_neighborhood_nodes <= 100_000,
                "packing_neighborhood_nodes must be at most 100000",
            ),
            (
                self.packing_cut_work <= 100_000_000,
                "packing_cut_work must be at most 100000000",
            ),
            (
                (1..=16).contains(&self.branch_probe_candidates),
                "branch_probe_candidates must lie in 1..=16",
            ),
            (
                self.branch_probe_pivots <= 1024,
                "branch_probe_pivots must be at most 1024",
            ),
            (
                self.branch_probe_work <= 10_000_000_000,
                "branch_probe_work must be at most 10000000000",
            ),
            (
                (1..=16).contains(&self.tree_threads),
                "tree_threads must lie in 1..=16",
            ),
            (
                self.tree_split_depth <= 8,
                "tree_split_depth must be at most 8",
            ),
        ] {
            if !ok {
                return Err(Error::InvalidInput(message.into()));
            }
        }
        if !(1..=16).contains(&self.reliability_threshold) || self.reliability_max_probes > 1024 {
            return Err(Error::InvalidInput(
                "reliability threshold must be 1..=16 and max probes at most 1024".into(),
            ));
        }
        if self.feasibility_jump_steps > 1_000_000 {
            return Err(Error::InvalidInput(
                "feasibility_jump_steps must be at most 1000000".into(),
            ));
        }
        if self.root_random_rounds > 64 {
            return Err(Error::InvalidInput(
                "root_random_rounds must be at most 64".into(),
            ));
        }
        if self.root_incumbent_rounds > 16 {
            return Err(Error::InvalidInput(
                "root_incumbent_rounds must be at most 16".into(),
            ));
        }
        if self.root_cut_rounds > 4 {
            return Err(Error::InvalidInput(
                "root_cut_rounds must be at most 4".into(),
            ));
        }
        if self.mip_trace_limit > 4096 {
            return Err(Error::InvalidInput(
                "mip_trace_limit must be at most 4096".into(),
            ));
        }
        if self
            .time_limit_seconds
            .is_some_and(|v| !v.is_finite() || v < 0.0)
        {
            return Err(Error::InvalidInput(
                "time_limit_seconds must be finite and nonnegative".into(),
            ));
        }
        if !self.pivot_tolerance.is_finite()
            || self.pivot_tolerance <= 0.0
            || self.pivot_tolerance >= 0.01
        {
            return Err(Error::InvalidInput(
                "pivot_tolerance must lie in (0, .01)".into(),
            ));
        }
        if !self.dual_tolerance.is_finite() || self.dual_tolerance <= 0.0 {
            return Err(Error::InvalidInput(
                "dual_tolerance must be positive and finite".into(),
            ));
        }
        if !self.redundant_row_min_ratio.is_finite() || self.redundant_row_min_ratio < 0. {
            return Err(Error::InvalidInput(
                "redundant_row_min_ratio must be finite and nonnegative".into(),
            ));
        }
        if !(1..=16).contains(&self.component_threads) {
            return Err(Error::InvalidInput(
                "component_threads must lie in 1..=16".into(),
            ));
        }
        if self.decomposition_min_variables == 0 {
            return Err(Error::InvalidInput(
                "decomposition_min_variables must be positive".into(),
            ));
        }
        if !(1..=64).contains(&self.factor_pivot_search) {
            return Err(Error::InvalidInput(
                "factor_pivot_search must be between 1 and 64".into(),
            ));
        }
        if !self.mip_probe_time_share.is_finite()
            || !(0. ..=1.).contains(&self.mip_probe_time_share)
        {
            return Err(Error::InvalidInput(
                "mip_probe_time_share must lie in 0..=1".into(),
            ));
        }
        if !self.root_cut_time_share.is_finite() || !(0. ..=1.).contains(&self.root_cut_time_share)
        {
            return Err(Error::InvalidInput(
                "root_cut_time_share must lie in 0..=1".into(),
            ));
        }
        if self.max_factor_entries == 0 || self.refactor_interval == 0 {
            return Err(Error::InvalidInput(
                "max_factor_entries and refactor_interval must be positive".into(),
            ));
        }
        if self.basis_restore_update_limit > 64 {
            return Err(Error::InvalidInput(
                "basis_restore_update_limit must be at most 64".into(),
            ));
        }
        Ok(())
    }
}
pub(crate) struct Budget<'a> {
    pub start: Instant,
    pub settings: &'a NativeOptions,
    pub cancel: &'a CancellationToken,
    pub pivots: u64,
}
impl Budget<'_> {
    fn stop(&self) -> Option<Status> {
        #[cfg(feature = "work-budget")]
        if work_budget::active() {
            if self.cancel.is_cancelled() {
                return Some(Status::Cancelled);
            }
            if let Some(status) = work_budget::stop() {
                return Some(status);
            }
            return self
                .settings
                .iteration_limit
                .filter(|&p| self.pivots >= p)
                .map(|_| Status::IterationLimit);
        }
        if self.cancel.is_cancelled() {
            Some(Status::Cancelled)
        } else if self
            .settings
            .time_limit_seconds
            .is_some_and(|t| self.start.elapsed().as_secs_f64() >= t)
        {
            Some(Status::TimeLimit)
        } else if self
            .settings
            .iteration_limit
            .is_some_and(|p| self.pivots >= p)
        {
            Some(Status::IterationLimit)
        } else {
            None
        }
    }

    /// A time or pivot limit can stop bound inference before the model is
    /// admitted. In this case preserve the limit status and a checked start.
    fn admission_failure(
        &self,
        error: Error,
        model: &Model,
        options: &Options,
        start: Option<&WarmStart>,
    ) -> Result<SolveResult> {
        let Some(status) = self.stop() else {
            return Err(error);
        };
        let mut report = BackendReport::new("native");
        report.version = Some(env!("CARGO_PKG_VERSION").into());
        report.effective_options = effective_options(self.settings);
        report.start_status = match start {
            None => StartStatus::NotProvided,
            Some(_) if model.is_mip() => StartStatus::Evaluated,
            Some(_) => StartStatus::Rejected,
        };
        let mut result = SolveResult::empty(
            status,
            "Native solve stopped during bound inference",
            report,
        );
        if let Some(start) = start.filter(|_| model.is_mip()) {
            let evaluation = check::evaluate(model, &start.primal, &options.tolerances)?;
            if evaluation.feasible_candidate {
                result.candidate = Some(start.primal.clone());
                result.evaluation = Some(evaluation);
            }
        }
        result.iterations = self.pivots;
        result.backend.total_seconds = self.start.elapsed().as_secs_f64();
        result.backend.time_budget_exceeded = self
            .settings
            .time_limit_seconds
            .is_some_and(|t| result.backend.total_seconds > t);
        Ok(result)
    }
}

/// Solver with a single-thread simplex kernel and optional parallel
/// components. Independent instances can share immutable input models.
#[derive(Clone, Debug, Default)]
pub struct NativeSolver {
    /// Engine controls.
    pub settings: NativeOptions,
}
impl NativeSolver {
    /// Construct a solver with explicit controls.
    pub fn new(settings: NativeOptions) -> Self {
        Self { settings }
    }
}

fn oriented(model: &Model, v: f64) -> f64 {
    if model.sense() == Sense::Minimize {
        v
    } else {
        -v
    }
}
fn objective_scale(model: &Model) -> f64 {
    1.0 + model
        .objective()
        .iter()
        .fold(0.0_f64, |a, &b| a.max(b.abs()))
}
fn accepted(
    model: &Model,
    bounds: &Bounds,
    x: &[f64],
    duals: &lp_ip_craft::Duals,
    options: &Options,
    settings: &NativeOptions,
) -> bool {
    let Ok(r) = check::lp_residuals_with_bounds(model, bounds, x, duals) else {
        return false;
    };
    let scale = objective_scale(model);
    r.primal <= options.tolerances.feasibility
        && r.dual_sign <= settings.dual_tolerance * scale
        && r.stationarity <= settings.dual_tolerance * scale
        && r.duality_gap <= settings.dual_tolerance
}

struct Incumbents<'a, 't> {
    best: f64,
    upper: f64,
    certified: Option<(Vec<f64>, lp_ip_craft::Evaluation)>,
    numerical: Option<cutoff_policy::NumericalCutoff>,
    numerical_stats: cutoff_policy::NumericalStats,
    numerical_settings: Option<&'a NativeOptions>,
    started: Instant,
    trace: Option<diagnostics::SearchDiagnostics>,
    original_model: &'a Model,
    repair_integer_point: bool,
    pivots: u64,
    pilot: Option<&'a mut local_mip_bench::Trace<'t>>,
    // A first feasible local-search point can otherwise suppress all tree rounding.
    rounding_trials_left: u8,
}
#[derive(Clone, Copy, PartialEq, Eq)]
enum PruneScope {
    Certified,
    Numerical,
}

impl Incumbents<'_, '_> {
    fn search_upper(&self) -> f64 {
        self.numerical
            .as_ref()
            .map_or(self.upper, |n| n.upper.min(self.upper))
    }

    fn classify(&self, bound: f64) -> Option<PruneScope> {
        if bound == f64::INFINITY || (bound.is_finite() && verified_cutoff(bound, self.upper)) {
            Some(PruneScope::Certified)
        } else if self.numerical.as_ref().is_some_and(|n| bound >= n.upper) {
            Some(PruneScope::Numerical)
        } else {
            None
        }
    }

    fn prune(&mut self, bound: f64) -> Option<PruneScope> {
        if self.numerical.is_some() {
            self.numerical_stats.eligible_regions += 1;
        }
        let scope = self.classify(bound)?;
        self.numerical_stats.prunes += u64::from(scope == PruneScope::Numerical);
        Some(scope)
    }

    fn qualify_numerical(&mut self, model: &Model, point: &[f64], options: &Options, nodes: u64) {
        let Some(settings) = self.numerical_settings else {
            return;
        };
        let checked = cutoff_policy::qualify_with_reason(
            self.original_model,
            model,
            point,
            options,
            settings,
        );
        if let Ok(next) = &checked {
            if next.certified_upper < self.upper {
                self.upper = next.certified_upper;
                self.certified = Some((next.point.clone(), next.evaluation.clone()));
            }
        }
        self.record_numerical(checked, nodes);
    }

    fn record_numerical(
        &mut self,
        checked: std::result::Result<cutoff_policy::NumericalCutoff, cutoff_policy::Rejection>,
        nodes: u64,
    ) {
        match checked {
            Ok(next) if self.numerical.as_ref().is_none_or(|n| next.upper < n.upper) => {
                self.numerical = Some(next);
                self.numerical_stats.updates += 1;
                self.numerical_stats.last_node = nodes;
                self.numerical_stats.last_pivot = self.pivots;
                self.numerical_stats.last_seconds = self.started.elapsed().as_secs_f64();
            }
            Err(reason) => self.numerical_stats.qualification_rejections[reason as usize] += 1,
            Ok(_) => {}
        }
    }
}

fn verified_cutoff(bound: f64, upper: f64) -> bool {
    bound >= upper
}

fn consider(
    model: &Model,
    x: Vec<f64>,
    options: &Options,
    result: &mut SolveResult,
    pool: &mut Incumbents<'_, '_>,
    source: &'static str,
) -> Result<bool> {
    let e = check::evaluate(model, &x, &options.tolerances)?;
    if !e.feasible_candidate {
        #[cfg(feature = "structure-trace")]
        if source == "start" {
            cvrp_trace::emit(cvrp_trace::Event::StartRejected {
                model: pool.original_model,
                point: &x,
            });
        }
        #[cfg(feature = "decision-capture")]
        decision_capture::candidate(
            model,
            &x,
            options,
            pool,
            result.nodes,
            source,
            "rejected",
            pool.upper,
        );
        return Ok(false);
    }
    // All node and root model rewrites here preserve column coordinates.
    // Rows removed or tightened in those models cannot certify incumbents.
    let original = if std::ptr::eq(model, pool.original_model) {
        None
    } else {
        let checked = check::evaluate(pool.original_model, &x, &options.tolerances)?;
        if !checked.feasible_candidate {
            pool.numerical_stats.original_rejections += 1;
            if let Some(trace) = &mut pool.trace {
                trace.original_check_rejections += 1;
            }
            if let Some(trace) = &mut pool.pilot {
                trace.event(
                    "original_check_rejection",
                    source,
                    (result.nodes, pool.pivots),
                    None,
                    None,
                );
            }
            #[cfg(feature = "decision-capture")]
            decision_capture::candidate(
                model,
                &x,
                options,
                pool,
                result.nodes,
                source,
                "rejected",
                pool.upper,
            );
            return Ok(false);
        }
        Some(checked)
    };
    let previous_upper = pool.upper;
    let obj = oriented(model, e.objective);
    if pool.numerical_settings.is_some()
        && pool.numerical.as_ref().is_none_or(|n| {
            obj <= oriented(model, n.evaluation.objective)
                + cutoff_policy::objective_margin(pool.original_model, options)
        })
    {
        pool.qualify_numerical(model, &x, options, result.nodes);
    }
    if let Some(upper) = incumbent::upper(pool.original_model, &x) {
        if upper < pool.upper {
            pool.upper = upper;
            pool.certified = Some((x.clone(), e.clone()));
        }
    }
    if pool.trace.is_some() || pool.pilot.is_some() {
        let checked = original.as_ref().unwrap_or(&e);
        let proof = (pool.upper < previous_upper).then(|| oriented(model, pool.upper));
        if let Some(trace) = &mut pool.trace {
            trace.candidate(checked.objective, proof, source, result.nodes, pool.pivots);
        }
        if let Some(trace) = &mut pool.pilot {
            let work = (result.nodes, pool.pivots);
            trace.candidate(checked.objective, source, work);
            if proof.is_some() {
                trace.event(
                    "certified_incumbent",
                    source,
                    work,
                    Some(checked.objective),
                    proof,
                );
            }
        }
    }
    #[cfg(feature = "decision-capture")]
    {
        let improved = obj < pool.best || pool.upper < previous_upper;
        decision_capture::candidate(
            model,
            &x,
            options,
            pool,
            result.nodes,
            source,
            if improved { "accepted" } else { "kept" },
            previous_upper,
        );
        if improved {
            decision_capture::incumbent(result.nodes, source, e.objective, pool.upper, &x);
        }
    }
    if obj < pool.best {
        #[cfg(feature = "structure-trace")]
        cvrp_trace::emit(cvrp_trace::Event::Incumbent {
            model: pool.original_model,
            source,
            objective: original.as_ref().unwrap_or(&e).objective,
            nodes: result.nodes,
            pivots: pool.pivots,
            point: &x,
        });
        pool.best = obj;
        result.candidate = Some(x);
        result.evaluation = Some(e);
    }
    Ok(true)
}
/// Publish an original-model witness after checking the displayed point in
/// both coordinate domains. Its objective remains the verified endpoint.
fn accept_witness(
    model: &Model,
    options: &Options,
    result: &mut SolveResult,
    pool: &mut Incumbents<'_, '_>,
    witness: witness::Witness,
    pivots: u64,
    source: &'static str,
) -> Result<bool> {
    if let Some(settings) = pool.numerical_settings {
        let checked =
            cutoff_policy::qualify_witness(pool.original_model, model, &witness, options, settings);
        pool.pivots = pivots;
        pool.record_numerical(checked, result.nodes);
    }
    let witness::Witness { point, upper } = witness;
    if upper >= pool.upper {
        return Ok(false);
    }
    let evaluation = check::evaluate(model, &point, &options.tolerances)?;
    if !evaluation.feasible_candidate
        || !check::evaluate(pool.original_model, &point, &options.tolerances)?.feasible_candidate
    {
        return Ok(false);
    }
    pool.upper = upper;
    pool.certified = Some((point.clone(), evaluation.clone()));
    let objective = oriented(model, evaluation.objective);
    if objective < pool.best {
        #[cfg(feature = "structure-trace")]
        cvrp_trace::emit(cvrp_trace::Event::Incumbent {
            model: pool.original_model,
            source,
            objective: evaluation.objective,
            nodes: result.nodes,
            pivots,
            point: &point,
        });
        pool.best = objective;
        result.candidate = Some(point);
        result.evaluation = Some(evaluation);
    }
    let value = oriented(model, objective);
    let checked_upper = Some(oriented(model, upper));
    if let Some(trace) = &mut pool.trace {
        trace.candidate(value, checked_upper, source, result.nodes, pivots);
    }
    if let Some(trace) = &mut pool.pilot {
        let work = (result.nodes, pivots);
        trace.candidate(value, source, work);
        trace.event(
            "certified_incumbent",
            source,
            work,
            Some(value),
            checked_upper,
        );
    }
    Ok(true)
}
/// Re-solves the continuous part of the best tolerance-feasible incumbent
/// on a copy of the LP whose rows and continuous boxes are shrunk inward,
/// so that its point can pass the outward-rounded certification and justify
/// pruning. Each distinct candidate is tried once, at most
/// `MAX_CERTIFICATIONS` times per solve.
struct Certifier {
    lp: Option<Lp>,
    attempts: u64,
    certified: u64,
    last: Option<Vec<f64>>,
    lp_attempts: u64,
    witness_attempts: u64,
    witness_successes: u64,
    face_retries: u64,
    face_successes: u64,
    witness_work: u64,
    witness_outcome: witness::Outcome,
    witness_assignment: Option<u64>,
    polished_assignments: std::collections::BTreeSet<Vec<u64>>,
    bound_move_assignments: std::collections::BTreeSet<Vec<u64>>,
    polish_pivots: u64,
    polish_cutoffs: u64,
    correction_attempts: u64,
    correction_successes: u64,
    correction_work: u64,
    correction_outcome: witness::Outcome,
    correction_seconds: f64,
    polish_seconds: f64,
    near_frontier_polishes: u64,
}
const MAX_CERTIFICATIONS: u64 = 64;
/// Exact-arithmetic limb operations for all rational witness attempts of one
/// solve; see [`witness::ATTEMPT_WORK`] for the per-attempt cap.
const WITNESS_WORK: u64 = 64_000_000;

#[allow(clippy::too_many_arguments)]
fn certify(
    model: &Model,
    options: &Options,
    frontier_bound: Option<f64>,
    keep: &[bool],
    certifier: &mut Certifier,
    pool: &mut Incumbents<'_, '_>,
    result: &mut SolveResult,
    budget: &mut Budget<'_>,
) -> Result<()> {
    let Some(x) = result.candidate.as_ref() else {
        return Ok(());
    };
    let settings = budget.settings;
    let ordinary_polish_limit = 8;
    let small_face = pool
        .original_model
        .n()
        .saturating_add(pool.original_model.m())
        <= witness::BOUND_MOVE_AXES;
    let close_to_frontier = pool.numerical_settings.is_some()
        && (small_face || certifier.polished_assignments.len() >= ordinary_polish_limit)
        && frontier_bound.is_some_and(|bound| {
            (pool.best - bound).abs()
                <= cutoff_policy::objective_margin(pool.original_model, options)
        });
    // Preserve a few bounded original-face retries for much later incumbents
    // when their independently valid frontier has already met the margin.
    let polish_limit = ordinary_polish_limit + usize::from(close_to_frontier) * 4;
    if pool.numerical_settings.is_some()
        && pool.numerical.as_ref().is_none_or(|n| {
            pool.best
                < oriented(model, n.evaluation.objective)
                    - cutoff_policy::objective_margin(pool.original_model, options)
        })
        && (certifier.polished_assignments.len() < polish_limit
            || (small_face && close_to_frontier && certifier.bound_move_assignments.len() < 4))
        && budget.stop().is_none()
    {
        let original = pool.original_model;
        let assignment: Vec<_> = x
            .iter()
            .zip(original.kinds())
            .filter(|(_, kind)| kind.is_integral())
            .map(|(&value, _)| value.round().to_bits())
            .collect();
        let primary = certifier.polished_assignments.len() < polish_limit
            && certifier.polished_assignments.insert(assignment.clone());
        let secondary = small_face
            && close_to_frontier
            && certifier.polished_assignments.contains(&assignment)
            && certifier.bound_move_assignments.len() < 4
            && !certifier.bound_move_assignments.contains(&assignment);
        if primary || secondary {
            certifier.near_frontier_polishes +=
                u64::from(primary && certifier.polished_assignments.len() > ordinary_polish_limit);
            let mut fixed = x.clone();
            for (value, kind) in fixed.iter_mut().zip(original.kinds()) {
                if kind.is_integral() {
                    *value = value.round();
                }
            }
            let remaining = WITNESS_WORK
                .saturating_sub(certifier.witness_work)
                .min(witness::ATTEMPT_WORK);
            if settings.rational_certification && remaining != 0 {
                let mut remaining = remaining;
                for move_bound in [false, true] {
                    if remaining == 0 {
                        break;
                    }
                    if (move_bound && !secondary) || (!move_bound && !primary) {
                        continue;
                    }
                    let work_limit = if move_bound {
                        certifier.bound_move_assignments.insert(assignment.clone());
                        remaining.min(witness::ATTEMPT_WORK / 4)
                    } else {
                        remaining
                    };
                    certifier.correction_attempts += 1;
                    let started = Instant::now();
                    let (corrected, work, outcome) = witness::correct_active_face(
                        original, &fixed, budget, work_limit, move_bound,
                    );
                    certifier.correction_seconds += started.elapsed().as_secs_f64();
                    certifier.witness_work += work;
                    certifier.correction_work += work;
                    remaining = remaining.saturating_sub(work);
                    certifier.correction_outcome = outcome;
                    if let Some(witness) = corrected {
                        let before = pool.numerical_stats.updates;
                        if accept_witness(
                            original,
                            options,
                            result,
                            pool,
                            witness,
                            budget.pivots,
                            "numerical_active_face_correction",
                        )? {
                            certifier.correction_successes += 1;
                            certifier.polish_cutoffs += pool.numerical_stats.updates - before;
                            return Ok(());
                        }
                    }
                }
            }
            if primary {
                let before = budget.pivots;
                let started = Instant::now();
                let point = solve_fixed_assignment_limited(
                    original,
                    original.variables(),
                    &fixed,
                    &vec![true; original.m()],
                    options,
                    budget,
                    2048,
                )?;
                certifier.polish_seconds += started.elapsed().as_secs_f64();
                certifier.polish_pivots += budget.pivots - before;
                if let Some(point) = point {
                    let before = pool.numerical_stats.updates;
                    pool.pivots = budget.pivots;
                    consider(
                        original,
                        point,
                        options,
                        result,
                        pool,
                        "numerical_original_face",
                    )?;
                    certifier.polish_cutoffs += pool.numerical_stats.updates - before;
                }
            }
        }
    }
    let x = result
        .candidate
        .as_ref()
        .expect("polishing retains the incumbent");
    let try_integer_point = pool.repair_integer_point && settings.rational_certification;
    if pool.best >= pool.upper
        || (!try_integer_point && certifier.attempts >= MAX_CERTIFICATIONS)
        || certifier.last.as_ref() == Some(x)
        || budget.stop().is_some()
    {
        return Ok(());
    }
    certifier.last = Some(x.clone());
    if let Some(point) = try_integer_point
        .then(|| incumbent::near_integer_point(x, options.tolerances.feasibility))
        .flatten()
    {
        // Keep the cheap check available after the LP repair budget is spent.
        // For scaled equalities a point may need exact activity evaluation.
        let witness = match incumbent::upper(pool.original_model, &point) {
            Some(upper) => Some(witness::Witness { upper, point }),
            None => {
                let limit = WITNESS_WORK
                    .saturating_sub(certifier.witness_work)
                    .min(witness::ATTEMPT_WORK);
                let (witness, work) =
                    witness::verify_integer_point(pool.original_model, &point, budget, limit);
                certifier.witness_work += work;
                witness
            }
        };
        if let Some(witness) = witness {
            if accept_witness(
                model,
                options,
                result,
                pool,
                witness,
                budget.pivots,
                "integer_point_repair",
            )? {
                return Ok(());
            }
        }
    }
    if certifier.attempts >= MAX_CERTIFICATIONS {
        return Ok(());
    }
    let x = result.candidate.as_ref().unwrap();
    certifier.attempts += 1;
    let started = pool.pilot.as_ref().map(|_| Instant::now());
    let work_before = (result.nodes, budget.pivots);
    let remaining = WITNESS_WORK.saturating_sub(certifier.witness_work);
    let witness_started = pool.trace.as_ref().map(|_| Instant::now());
    let mut witness_rejected = false;
    let witness = if settings.rational_certification && remaining > 0 {
        certifier.witness_attempts += 1;
        let limit = remaining.min(witness::ATTEMPT_WORK);
        let (witness, work, outcome) = witness::upper(pool.original_model, x, budget, limit);
        witness_rejected = matches!(outcome, witness::Outcome::Bound | witness::Outcome::Row);
        certifier.witness_outcome = outcome;
        if pool.trace.is_some() {
            use std::hash::{Hash, Hasher};
            let mut hash = std::collections::hash_map::DefaultHasher::new();
            for (j, value) in pool
                .original_model
                .kinds()
                .iter()
                .zip(x)
                .enumerate()
                .filter_map(|(j, (kind, value))| kind.is_integral().then_some((j, value)))
            {
                (j, value.round() as i64).hash(&mut hash);
            }
            certifier.witness_assignment = Some(hash.finish());
        }
        certifier.witness_work += work;
        witness
    } else {
        None
    };
    if let Some((trace, started)) = pool.trace.as_mut().zip(witness_started) {
        trace.witness_seconds += started.elapsed().as_secs_f64();
    }
    if let Some(witness) = witness {
        if accept_witness(
            model,
            options,
            result,
            pool,
            witness,
            budget.pivots,
            "rational_witness",
        )? {
            certifier.witness_successes += 1;
            if let Some((trace, started)) = pool.pilot.as_deref_mut().zip(started) {
                trace.stage(
                    "certification",
                    (result.nodes, budget.pivots),
                    work_before,
                    started,
                );
            }
            return Ok(());
        }
    }
    let repair_limit = WITNESS_WORK
        .saturating_sub(certifier.witness_work)
        .min(500_000);
    if settings.certified_active_face_repair
        && pool.numerical_settings.is_none()
        && pool.upper.is_finite()
        && pool.best + options.tolerances.feasibility < pool.upper
        && witness_rejected
        && certifier.correction_attempts < 8
        && repair_limit > 0
        && budget.stop().is_none()
    {
        certifier.correction_attempts += 1;
        let (exact, work, outcome) = witness::correct_active_face(
            pool.original_model,
            result.candidate.as_ref().unwrap(),
            budget,
            repair_limit,
            false,
        );
        certifier.witness_work += work;
        certifier.correction_work += work;
        certifier.correction_outcome = outcome;
        if let Some(exact) = exact {
            if accept_witness(
                model,
                options,
                result,
                pool,
                exact,
                budget.pivots,
                "certified_active_face_repair",
            )? {
                certifier.correction_successes += 1;
                return Ok(());
            }
        }
    }
    let x = result.candidate.as_ref().unwrap();
    if settings.mip_plateau_tolerance.is_some_and(|t| t > 0.) {
        if let Some(witness) =
            retry_original_face(pool.original_model, x, options, certifier, budget)?
        {
            if accept_witness(
                model,
                options,
                result,
                pool,
                witness,
                budget.pivots,
                "original_face_witness",
            )? {
                certifier.face_successes += 1;
                if let Some((trace, started)) = pool.pilot.as_deref_mut().zip(started) {
                    trace.stage(
                        "certification",
                        (result.nodes, budget.pivots),
                        work_before,
                        started,
                    );
                }
                return Ok(());
            }
        }
    }
    let x = result.candidate.as_ref().unwrap();
    let integral: Vec<bool> = model.kinds().iter().map(|k| k.is_integral()).collect();
    let rounded: Vec<f64> = x
        .iter()
        .zip(&integral)
        .map(|(&v, &i)| if i { v.round() } else { v })
        .collect();
    certifier.lp_attempts += 1;
    let lp = match &mut certifier.lp {
        Some(lp) => lp,
        none => {
            let columns = presolve::kept_columns(model, model.variables(), settings);
            let mut lp = Lp::new(model, keep, &columns, controls(model, options, settings))?;
            lp.shrink_rows(model);
            none.insert(lp)
        }
    };
    lp.fix_for_certification(&rounded, &integral, model.variables())?;
    let solved = lp.solve(budget, true)?;
    if let Some((trace, started)) = pool.pilot.as_deref_mut().zip(started) {
        trace.stage(
            "certification",
            (result.nodes, budget.pivots),
            work_before,
            started,
        );
    }
    if solved != Status::Optimal {
        return Ok(());
    }
    let mut point = lp.point();
    for j in (0..model.n()).filter(|&j| integral[j]) {
        point[j] = rounded[j];
    }
    let before = pool.upper;
    pool.pivots = budget.pivots;
    consider(model, point, options, result, pool, "certification")?;
    if pool.upper < before {
        certifier.certified += 1;
    }
    Ok(())
}

fn retry_original_face(
    original: &Model,
    candidate: &[f64],
    options: &Options,
    certifier: &mut Certifier,
    budget: &mut Budget<'_>,
) -> Result<Option<witness::Witness>> {
    let remaining = WITNESS_WORK.saturating_sub(certifier.witness_work);
    if !matches!(
        certifier.witness_outcome,
        witness::Outcome::Bound | witness::Outcome::Row | witness::Outcome::InconsistentRows
    ) || candidate.len() != original.n()
        || certifier.face_retries >= 4
        || remaining == 0
        || budget.stop().is_some()
    {
        return Ok(None);
    }
    let mut assignment = candidate.to_vec();
    for (value, kind) in assignment.iter_mut().zip(original.kinds()) {
        if kind.is_integral() {
            *value = value.round();
        }
    }
    certifier.face_retries += 1;
    let Some(point) = solve_fixed_assignment(
        original,
        original.variables(),
        &assignment,
        &vec![true; original.m()],
        options,
        budget,
    )?
    else {
        return Ok(None);
    };
    let limit = remaining.min(witness::ATTEMPT_WORK);
    let (witness, work, outcome) = witness::upper(original, &point, budget, limit);
    certifier.witness_work += work;
    certifier.witness_outcome = outcome;
    Ok(witness)
}

fn heuristic(
    model: &Model,
    node_bounds: &Bounds,
    x: &[f64],
    options: &Options,
    result: &mut SolveResult,
    pool: &mut Incumbents<'_, '_>,
    budget: &Budget<'_>,
) -> Result<u64> {
    let mut found = 0;
    if let Some(trace) = &mut pool.trace {
        trace.heuristic_calls += 1;
    }
    let mut order: Vec<_> = (0..model.n())
        .filter(|&j| model.kinds()[j].is_integral())
        .collect();
    order.sort_by(|&a, &b| {
        model.objective()[b]
            .abs()
            .total_cmp(&model.objective()[a].abs())
            .then(a.cmp(&b))
    });
    for mode in 0..3 {
        if budget.stop().is_some() {
            break;
        }
        let mut point = x.to_vec();
        if let Some(trace) = &mut pool.trace {
            trace.rounding_attempts += 1;
        }
        for &j in &order {
            point[j] = match mode {
                0 => point[j].round(),
                1 => point[j].floor(),
                _ => point[j].ceil(),
            };
            point[j] = point[j]
                .max(node_bounds.lower[j].ceil())
                .min(node_bounds.upper[j].floor());
        }
        if !consider(model, point.clone(), options, result, pool, "rounding")? {
            continue;
        }
        found += 1;
        for &j in order.iter().take(64) {
            if budget.stop().is_some() {
                break;
            }
            let c = oriented(model, model.objective()[j]);
            if c == 0.0 {
                continue;
            }
            let old = point[j];
            point[j] += if c < 0.0 { 1.0 } else { -1.0 };
            if point[j] < node_bounds.lower[j]
                || point[j] > node_bounds.upper[j]
                || !consider(model, point.clone(), options, result, pool, "unit_move")?
            {
                point[j] = old;
            } else {
                found += 1;
            }
        }
    }
    Ok(found)
}

fn root_local_search(
    model: &Model,
    (bounds, point): (&Bounds, &[f64]),
    options: &Options,
    budget: &Budget<'_>,
    result: &mut SolveResult,
    pool: &mut Incumbents<'_, '_>,
    near: &mut Option<jump_sweep::NearPoint>,
) -> Result<jump::Stats> {
    use heuristic_budget::{Meter, Stop};

    let settings = budget.settings;
    let controls = pool
        .pilot
        .as_ref()
        .map_or_else(local_mip_bench::Controls::default, |t| t.controls);
    let mut jump_stats = jump::Stats::default();
    if settings.feasibility_jump
        && controls.matched_fj_effort == 0
        && !controls.replace_root_fj
        && budget.stop().is_none()
    {
        let started = pool.pilot.as_ref().map(|_| Instant::now());
        let (proposal, stats, source) = if settings.feasibility_jump_sweep {
            let mut meter = jump_sweep::meter(budget, model);
            let mut root_near = None;
            let (proposal, stats) = jump_sweep::search_near(
                model,
                bounds,
                point,
                &options.tolerances,
                settings.feasibility_jump_steps,
                &mut meter,
                settings.sweep_neighborhood_repair.then_some(&mut root_near),
            );
            jump_sweep::NearPoint::keep_best(near, root_near);
            let proposal = proposal.and_then(|x| {
                if meter.valid_point(model, pool.original_model, &x, &options.tolerances)? {
                    Ok(x)
                } else {
                    Err(Stop::Numerical)
                }
            });
            let stop = proposal.as_ref().err().copied().unwrap_or(Stop::Feasible);
            meter.report(
                &mut result.backend.effective_options,
                "feasibility_jump_sweep",
                stop,
                &[("moves", stats.steps), ("proposals", stats.proposals)],
            );
            (proposal.ok(), stats, "feasibility_jump_sweep")
        } else {
            let (proposal, stats) = jump::search(
                model,
                bounds,
                point,
                budget,
                settings.feasibility_jump_steps,
            );
            (proposal, stats, "feasibility_jump")
        };
        jump_stats = stats;
        if let Some(x) = proposal {
            let first = !pool.best.is_finite();
            if consider(model, x, options, result, pool, source)?
                && first
                && settings.feasibility_jump_sweep
            {
                pool.rounding_trials_left = 8;
            }
        }
        if let Some((trace, started)) = pool.pilot.as_deref_mut().zip(started) {
            let work = (result.nodes, budget.pivots);
            trace.stage("feasibility_jump", work, work, started);
        }
    }

    let matched_fj = controls.matched_fj_effort != 0;
    let effort = if matched_fj {
        controls.matched_fj_effort
    } else {
        settings.local_mip_effort
    };
    let skip = if effort == 0 {
        "disabled"
    } else if options.threads != 1 || !settings.presolve {
        "ineligible_path"
    } else if budget.stop().is_some() || settings.node_limit.is_some_and(|n| result.nodes >= n) {
        "global_stop_before_dispatch"
    } else {
        "dispatched"
    };
    if let Some(trace) = &mut pool.pilot {
        trace.skip = skip;
    }
    if skip != "dispatched" {
        // A caller who asked for the search learns why it did not run.
        if settings.local_mip_effort != 0 {
            result
                .backend
                .effective_options
                .push(("diagnostics.root_local_search.skip".into(), skip.into()));
        }
        return Ok(jump_stats);
    }

    let started = pool.pilot.as_ref().map(|_| Instant::now());
    let mut meter = Meter::new(budget, effort, effort / 4);
    let source = if matched_fj {
        "feasibility_jump_metered"
    } else {
        "local_mip"
    };
    let mut local_stats = local_mip::Stats::default();
    let proposal = if matched_fj {
        let (proposal, stats) = jump::search_metered(
            model,
            bounds,
            point,
            budget,
            settings.feasibility_jump_steps,
            &mut meter,
        );
        jump_stats = stats;
        proposal.and_then(|x| {
            if meter.valid_point(model, pool.original_model, &x, &options.tolerances)? {
                Ok(x)
            } else {
                Err(Stop::Numerical)
            }
        })
    } else {
        let (proposal, stats) = local_mip::search(
            model,
            pool.original_model,
            bounds,
            point,
            &options.tolerances,
            &mut meter,
            settings.local_mip_seed,
        );
        local_stats = stats;
        proposal
    };
    let previous_best = pool.best;
    let stop = match proposal {
        Ok(x) => {
            let first = !pool.best.is_finite();
            if consider(model, x, options, result, pool, source)? && first {
                pool.rounding_trials_left = 8;
            }
            Stop::Feasible
        }
        Err(reason) => reason,
    };
    // A feasible point that is worse than the incumbent ends the attempt too.
    let improved = u64::from(pool.best < previous_best);
    meter.report(
        &mut result.backend.effective_options,
        source,
        stop,
        &[
            ("improved_incumbent", improved),
            (
                "proposals",
                if matched_fj {
                    jump_stats.proposals
                } else {
                    local_stats.proposals
                },
            ),
            (
                "moves",
                if matched_fj {
                    jump_stats.steps
                } else {
                    local_stats.moves
                },
            ),
            (
                "weight_bumps",
                if matched_fj {
                    jump_stats.bumps
                } else {
                    local_stats.weight_bumps
                },
            ),
        ],
    );
    if let Some((trace, started)) = pool.pilot.as_deref_mut().zip(started) {
        let work = (result.nodes, budget.pivots);
        trace.stage(source, work, work, started);
    }
    Ok(jump_stats)
}

/// Spend the same earned pivot credit as adaptive tree neighborhoods. A
/// child contributes candidates only, and every point goes through consider.
#[allow(clippy::too_many_arguments)]
fn new_root_primal(
    model: &Model,
    bounds: &Bounds,
    root_point: &[f64],
    options: &Options,
    budget: &mut Budget<'_>,
    result: &mut SolveResult,
    pool: &mut Incumbents<'_, '_>,
    near: Option<jump_sweep::NearPoint>,
    root_work: submip::WorkCredit,
    node_pivots: u64,
    effort: &mut submip::Effort,
) -> Result<()> {
    let settings = budget.settings;
    if settings.root_incumbent_improvement {
        if let Some(incumbent) = result.candidate.as_deref() {
            if let Some(point) = jump_sweep::improve_incumbent(
                model,
                bounds,
                incumbent,
                options.tolerances.feasibility,
                budget,
            ) {
                consider(model, point, options, result, pool, "root_flip_swap")?;
            }
        }
    }
    if !settings.heuristic_shared_work || settings.heuristic_effort <= 0. {
        return Ok(());
    }
    enum Trial {
        Repair,
        ExpandedRepair,
        Improvement,
    }
    let mut repaired = false;
    for trial in [Trial::Repair, Trial::ExpandedRepair, Trial::Improvement] {
        let allowance = submip::WorkCredit {
            lp_pivots: root_work.lp_pivots.saturating_add(node_pivots),
            heuristic_pivots: root_work.heuristic_pivots.saturating_add(effort.pivots),
        }
        .remaining(settings.heuristic_effort)
        .min(4096);
        if allowance == 0 || budget.stop().is_some() {
            break;
        }
        let (neighborhood, source) = match trial {
            Trial::Repair | Trial::ExpandedRepair
                if settings.sweep_neighborhood_repair && !repaired =>
            {
                let Some(near) = near.as_ref() else { continue };
                let expand = matches!(trial, Trial::ExpandedRepair);
                let Some(neighborhood) = submip::repair_neighborhood(
                    model,
                    bounds,
                    near,
                    options.tolerances.feasibility,
                    expand,
                ) else {
                    continue;
                };
                (
                    neighborhood,
                    if expand {
                        "sweep_neighborhood_expanded"
                    } else {
                        "sweep_neighborhood_repair"
                    },
                )
            }
            Trial::Improvement if settings.root_incumbent_improvement => {
                let start = result.candidate.as_deref();
                let neighborhood = submip::neighborhood(model, bounds, root_point, start);
                // RENS also replaces a general-integer domain with the two
                // endpoints around the LP point. With no incumbent, give a
                // bounded wide neighborhood the same shared pivot allowance.
                let wide_rens = start.is_none()
                    && neighborhood.free <= 4096
                    && neighborhood.fixed >= neighborhood.free.div_ceil(7);
                if neighborhood.fixed == 0 || (neighborhood.fixed < neighborhood.free && !wide_rens)
                {
                    continue;
                }
                (
                    neighborhood,
                    if start.is_some() {
                        "root_rins"
                    } else {
                        "root_rens"
                    },
                )
            }
            _ => continue,
        };
        let limit = settings
            .node_limit
            .map_or(128, |n| n.saturating_sub(result.nodes).min(128));
        let Some(child) = submip::solve(neighborhood.data, options, budget, limit, Some(allowance))
        else {
            continue;
        };
        effort.calls += 1;
        effort.rens_calls += u64::from(source == "root_rens");
        result.nodes += child.nodes;
        effort.nodes += child.nodes;
        effort.pivots += child.iterations;
        pool.pivots = budget.pivots;
        let mut accepted = false;
        if let Some(point) = child.candidate {
            accepted = consider(model, point, options, result, pool, source)?;
        }
        if matches!(trial, Trial::Repair | Trial::ExpandedRepair) {
            repaired |= accepted;
        }
        effort.found += u64::from(accepted);
        result.backend.effective_options.extend([
            (
                format!("diagnostics.{source}.pivots"),
                child.iterations.to_string(),
            ),
            (
                format!("diagnostics.{source}.fixed"),
                neighborhood.fixed.to_string(),
            ),
            (
                format!("diagnostics.{source}.free"),
                neighborhood.free.to_string(),
            ),
            (
                format!("diagnostics.{source}.accepted"),
                u64::from(accepted).to_string(),
            ),
            (
                format!("diagnostics.{source}.status"),
                child.status.as_str().into(),
            ),
        ]);
    }
    Ok(())
}

/// One bound change on the path from the root; shared by all descendants,
/// so an open node costs O(1) memory for its box.
struct Branch {
    parent: Option<Arc<Branch>>,
    j: usize,
    lower: f64,
    upper: f64,
}

/// A branch-and-bound node: its box (as a chain of changes), the parent's
/// conservative bound and, when stored, the parent's optimal basis.
struct Node {
    branch: Option<Arc<Branch>>,
    depth: usize,
    bound: Option<f64>,
    basis: Option<Arc<Basis>>,
    origin: Option<Origin>,
    /// The parent's pseudocost estimate of the best integer objective below
    /// it; only `node_selection = hybrid` reads it.
    estimate: Option<f64>,
}

/// How a child was created, to learn pseudocosts once it is solved.
#[derive(Clone, Copy)]
struct Origin {
    j: usize,
    up: bool,
    distance: f64,
    parent_objective: f64,
}

/// Average LP objective degradation per unit of bound change, by variable
/// and direction (down, up).
struct Pseudocosts {
    sum: Vec<[f64; 2]>,
    count: Vec<[u32; 2]>,
    total: [f64; 2],
    total_count: [u32; 2],
    min_step: f64,
    /// Bound changes that propagation made after a branch, summed and
    /// counted by variable and direction; they only feed `branching_score =
    /// highs`.
    inferences: Vec<[f64; 2]>,
    inference_count: Vec<[u32; 2]>,
    inference_total: f64,
    inference_total_count: u32,
    /// Children that were infeasible or cut off by bound.
    cutoffs: Vec<[u32; 2]>,
    cutoff_total: u32,
    conflicts: Option<Vec<[u32; 2]>>,
    conflict_total: u32,
}
impl Pseudocosts {
    fn new(n: usize) -> Self {
        Self {
            sum: vec![[0.0; 2]; n],
            count: vec![[0; 2]; n],
            total: [0.0; 2],
            total_count: [0; 2],
            min_step: 0.,
            inferences: vec![[0.0; 2]; n],
            inference_count: vec![[0; 2]; n],
            inference_total: 0.,
            inference_total_count: 0,
            cutoffs: vec![[0; 2]; n],
            cutoff_total: 0,
            conflicts: None,
            conflict_total: 0,
        }
    }
    fn infer(&mut self, origin: Origin, changes: usize) {
        let d = usize::from(origin.up);
        self.inferences[origin.j][d] += changes as f64;
        self.inference_count[origin.j][d] += 1;
        self.inference_total += changes as f64;
        self.inference_total_count += 1;
    }
    fn cutoff(&mut self, origin: Origin) {
        self.cutoffs[origin.j][usize::from(origin.up)] += 1;
        self.cutoff_total += 1;
    }
    fn conflict(&mut self, branch: Origin) {
        if let Some(conflicts) = &mut self.conflicts {
            conflicts[branch.j][usize::from(branch.up)] += 1;
            self.conflict_total += 1;
        }
    }
    /// HiGHS's branching score (`HighsPseudocost::getScore`).
    /// Each statistic is the product of its down and up
    /// values normalized by the squared mean and mapped by
    /// `s ↦ 1 − 1/(1 + s)`; cost has weight 1, cutoff rate and inferences
    /// 1e-4 each.
    fn highs_score(&self, j: usize, down_cost: f64, up_cost: f64) -> f64 {
        const MIN: f64 = 1e-6;
        let map = |s: f64| 1.0 - 1.0 / (1.0 + s);
        let samples = self.total_count[0] + self.total_count[1];
        let mean = if samples > 0 {
            (self.total[0] + self.total[1]) / f64::from(samples)
        } else {
            1.
        };
        let cost = down_cost.max(MIN) * up_cost.max(MIN) / (mean * mean).max(MIN);
        let average = |sum: f64, n: u32| if n > 0 { sum / f64::from(n) } else { 0. };
        let inference_mean = average(self.inference_total, self.inference_total_count);
        let inference = average(self.inferences[j][0], self.inference_count[j][0]).max(MIN)
            * average(self.inferences[j][1], self.inference_count[j][1]).max(MIN)
            / (inference_mean * inference_mean).max(MIN);
        let rate = |d: usize| {
            let c = f64::from(self.cutoffs[j][d]);
            c / (c + f64::from(self.count[j][d])).max(1.)
        };
        let total_rate = f64::from(self.cutoff_total)
            / (f64::from(self.cutoff_total) + f64::from(samples)).max(1.);
        let cutoff = rate(0).max(MIN) * rate(1).max(MIN) / (total_rate * total_rate).max(MIN);
        let mut score = map(cost) + 1e-4 * (map(cutoff) + map(inference));
        if let Some(counts) = &self.conflicts {
            let [down, up] = counts[j].map(f64::from);
            let mean = f64::from(self.conflict_total) / (2. * counts.len() as f64).max(1.);
            score += 0.01 * map(down * up / (mean * mean).max(MIN));
        }
        score
    }
    fn record(&mut self, origin: Origin, objective: f64) {
        let gain =
            (objective - origin.parent_objective).max(0.0) / origin.distance.max(self.min_step);
        if gain.is_finite() && origin.distance > 0.0 {
            let d = usize::from(origin.up);
            self.sum[origin.j][d] += gain;
            self.count[origin.j][d] += 1;
            self.total[d] += gain;
            self.total_count[d] += 1;
        }
    }
    fn known(&self) -> bool {
        self.total_count[0] + self.total_count[1] > 0
    }
    /// Variable observations smoothed by two observations of the global mean.
    fn estimate(&self, j: usize, up: bool) -> f64 {
        let d = usize::from(up);
        let prior = if self.total_count[d] > 0 {
            self.total[d] / f64::from(self.total_count[d])
        } else {
            1.
        };
        // Two global observations keep a single degenerate child from making
        // a variable appear permanently free to branch on in one direction.
        (self.sum[j][d] + 2. * prior) / (f64::from(self.count[j][d]) + 2.)
    }
}

/// Observational lower bound in internally minimized objective units. The
/// heap puts every missing bound first; no scan or estimate is needed.
fn diagnostic_frontier_bound(
    closed: f64,
    all_closed_known: bool,
    open: &frontier::Frontier<Node>,
    current: Option<Option<f64>>,
) -> Option<f64> {
    if !all_closed_known {
        return None;
    }
    let mut bound = closed;
    if let Some(node) = open.peek_bound() {
        bound = bound.min(node.bound?);
    }
    if let Some(node_bound) = current {
        bound = bound.min(node_bound?);
    }
    bound.is_finite().then_some(bound)
}
/// Compare a known global frontier with a certified incumbent. Unknown,
/// contradictory, overflowing and zero gaps never create a gap-limit status.
fn gap_reached(
    settings: &NativeOptions,
    model: &Model,
    pool: &Incumbents<'_, '_>,
    result: &SolveResult,
    bound: Option<f64>,
) -> bool {
    if !settings.has_gap_limit() {
        return false;
    }
    let Some(bound) = bound else {
        return false;
    };
    let evaluation = if pool.numerical_settings.is_some() {
        pool.numerical
            .as_ref()
            .map(|n| &n.evaluation)
            .or_else(|| pool.certified.as_ref().map(|(_, e)| e))
    } else {
        result.evaluation.as_ref()
    };
    let Some(e) = evaluation else {
        return false;
    };
    // When the policy accepts a numerical cutoff, the requested gap is
    // measured against the checked original objective and evaluated with
    // the caller's actual gap. It never authorizes a strict bound prune.
    let upper = if let Some(numerical) = &pool.numerical {
        numerical.certified_upper
    } else if pool.upper.is_finite() {
        pool.upper
    } else if e.feasible_candidate {
        oriented(model, e.objective)
    } else {
        return false;
    };
    let within = |gap: lp_ip_craft::Gap| {
        gap.absolute.is_finite()
            && gap.absolute > 0.0
            && (settings
                .mip_absolute_gap
                .is_some_and(|limit| limit > 0.0 && gap.absolute <= limit)
                || settings
                    .mip_relative_gap
                    .is_some_and(|limit| limit > 0.0 && gap.relative <= limit))
    };
    within(lp_ip_craft::Gap::new(Sense::Minimize, upper, bound))
        && within(lp_ip_craft::Gap::new(
            Sense::Minimize,
            oriented(model, e.objective),
            bound,
        ))
}

fn plateau_gap(bound: f64, upper: f64, tolerance: f64) -> bool {
    let gap = upper - bound;
    gap > 0. && gap.is_finite() && gap <= tolerance
}

/// Queues an open node under its bound `key`.
fn queue(open: &mut frontier::Frontier<Node>, key: f64, serial: u64, node: Node) {
    open.push(key, node.depth, node.estimate, serial, node);
}

/// Memory for basis snapshots held by open nodes; beyond it, open nodes
/// start from the current basis (dual feasible for boxed MIP columns).
const SNAPSHOT_BUDGET_BYTES: usize = 256 << 20;

/// The box of the current node: root bounds plus the applied changes.
struct NodeBox {
    bounds: Bounds,
    changed: Vec<usize>,
    path: Vec<(usize, f64, f64)>,
    previous: Vec<usize>,
}
impl NodeBox {
    /// Moves to `branch`, updating the LP bounds of every touched variable.
    fn enter(&mut self, root: &Bounds, branch: &Option<Arc<Branch>>, lp: &mut Lp) -> Result<bool> {
        for &j in &self.changed {
            self.bounds.lower[j] = root.lower[j];
            self.bounds.upper[j] = root.upper[j];
        }
        self.path.clear();
        let mut at = branch.as_deref();
        while let Some(b) = at {
            self.path.push((b.j, b.lower, b.upper));
            at = b.parent.as_deref();
        }
        std::mem::swap(&mut self.previous, &mut self.changed);
        self.changed.clear();
        for &(j, l, u) in self.path.iter().rev() {
            self.bounds.lower[j] = self.bounds.lower[j].max(l);
            self.bounds.upper[j] = self.bounds.upper[j].min(u);
            self.changed.push(j);
        }
        for &j in self.previous.iter().chain(&self.changed) {
            // Update every consistent touched column, even when this path
            // conflicts with the global improving domain.
            if self.bounds.lower[j] <= self.bounds.upper[j] {
                lp.set_bound(j, self.bounds.lower[j], self.bounds.upper[j])?;
            }
        }
        Ok(self
            .changed
            .iter()
            .all(|&j| self.bounds.lower[j] <= self.bounds.upper[j]))
    }
}

struct RootRefit {
    duals: Duals,
    basis: Option<Arc<Basis>>,
    last_upper: f64,
    min_gain: f64,
}

#[derive(Default)]
struct Counters {
    warm_nodes: u64,
    cold_solves: u64,
    fallbacks: u64,
    unweighted_retries: u64,
    unverified_infeasible: u64,
    heuristic_candidates: u64,
    rins_calls: u64,
    rins_found: u64,
    rins_nodes: u64,
    rins_pivots: u64,
    pruned_nodes: u64,
    propagated_infeasible: u64,
    implied_bounds: u64,
    strong_probes: u64,
    strong_pivots: u64,
    node_lp_pivots: u64,
    adaptive_probe_skips: u64,
    strong_work: u64,
    strong_work_exits: u64,
    reliable_probe_directions_skipped: u64,
    probe_gate_skips: [u64; 5],
    reduced_cost_fixings: u64,
    mixed_fix_tests: u64,
    root_refit: root_fix::Stats,
    root_refit_sweeps: usize,
    tree_restarts: u64,
    tree_restart_fixed_integers: u64,
    tree_restart_discarded_nodes: u64,
    root_refit_conflicts: u64,
    choice_route_bounds: u64,
    choice_pair_bounds: u64,
    choice_local_rounds: u64,
    choice_local_cuts: u64,
    choice_local_prunes: u64,
    safe_node_prunes: u64,
    dual_cutoff_prunes: u64,
    residual_polish_attempts: u64,
    residual_resplits: u64,
    numerical_resplits: u64,
    contradictory_recession_retries: u64,
    plateau_prunes: u64,
    probe_proof_prunes: u64,
    probe_proof_fixings: u64,
    choice_tree_cuts: usize,
    leaf_repair_attempts: u64,
    leaf_repaired: u64,
    leaf_resplits: u64,
    leaf_open: u64,
    original_fixed_leaf_rechecks: u64,
    original_fixed_leaf_closures: u64,
    branch_events: Vec<String>,
}

impl NativeSolver {
    fn solve_internal(
        &mut self,
        model: &Model,
        options: &Options,
        start: Option<&WarmStart>,
        cancel: &CancellationToken,
        diagnostic_original: &Model,
        pilot: Option<&mut local_mip_bench::Trace<'_>>,
    ) -> Result<SolveResult> {
        self.solve_bounded(
            model,
            options,
            start,
            cancel,
            diagnostic_original,
            pilot,
            None,
            None,
            submip::WorkCredit::default(),
            cutpool::Pool::default(),
        )
    }

    /// `known_bound` is an independently derived lower bound (minimization
    /// orientation) on every feasible point of `model`. The tree prunes open
    /// nodes on it without solving their LPs once a certified incumbent
    /// attains it.
    #[allow(clippy::too_many_arguments)]
    fn solve_bounded(
        &mut self,
        model: &Model,
        options: &Options,
        start: Option<&WarmStart>,
        cancel: &CancellationToken,
        diagnostic_original: &Model,
        pilot: Option<&mut local_mip_bench::Trace<'_>>,
        mut known_bound: Option<f64>,
        mut near: Option<jump_sweep::NearPoint>,
        root_work: submip::WorkCredit,
        mut cut_pool: cutpool::Pool,
    ) -> Result<SolveResult> {
        options.validate()?;
        self.settings.validate()?;
        if let Some(s) = start {
            if s.primal.len() != model.n() || s.primal.iter().any(|v| !v.is_finite()) {
                return Err(Error::InvalidInput(
                    "start must contain n finite values".into(),
                ));
            }
        }
        let call_started = Instant::now();
        let one_sided = match one_sided::admitted(model, &self.settings) {
            Ok(admitted) => admitted,
            Err(error) => {
                return Budget {
                    start: call_started,
                    settings: &self.settings,
                    cancel,
                    pivots: 0,
                }
                .admission_failure(error, diagnostic_original, options, start);
            }
        };
        if self.settings.presolve && model.m() == 0 && !model.is_mip() {
            return boxed::solve(model, options, &self.settings, start, cancel, call_started);
        }
        let original_model = model;
        let strengthened = if self.settings.presolve
            && !cancel.is_cancelled()
            && self.settings.time_limit_seconds != Some(0.)
        {
            presolve::strengthen_integer_rows(model, options.tolerances.feasibility)?
        } else {
            None
        };
        let model = strengthened.as_ref().unwrap_or(model);
        // A tolerance-feasible start can violate an exact MIP strengthening.
        // Preserve it under the original contract and classify any conflict
        // in the single solve, rather than losing it in component conversion.
        let preserve_start = match (strengthened.as_ref(), start) {
            (Some(_), Some(s)) => {
                check::evaluate(original_model, &s.primal, &options.tolerances)?.feasible_candidate
                    && !check::evaluate(model, &s.primal, &options.tolerances)?.feasible_candidate
            }
            _ => false,
        };
        let pool_enabled = model.is_mip()
            && (self.settings.node_separation || self.settings.implied_bound_cuts)
            && !one_sided
            && presolve::supported_arithmetic();
        let serial_search =
            pool_enabled || one_sided || (model.is_mip() && self.settings.has_gap_limit());
        // Whole-model cuts and structural bounds use the full column space.
        if self.settings.decompose
            && !serial_search
            && known_bound.is_none()
            && (!self.settings.presolve || self.settings.root_incumbent_rounds == 0)
            && !preserve_start
            && model.nnz() > 0
            && model.n() >= self.settings.decomposition_min_variables
            && !cancel.is_cancelled()
            && self.settings.time_limit_seconds != Some(0.)
        {
            if let Some(mut out) = components::solve_if_separable(
                &self.settings,
                model,
                diagnostic_original,
                options,
                start,
                cancel,
                call_started,
            )? {
                if strengthened.is_some() {
                    if let Some(x) = &out.candidate {
                        out.evaluation =
                            Some(check::evaluate(original_model, x, &options.tolerances)?);
                    }
                }
                return Ok(out);
            }
        }
        let settings = &self.settings;
        let mut budget = Budget {
            start: call_started,
            settings,
            cancel,
            pivots: 0,
        };
        let mut report = BackendReport::new("native");
        report.version = Some(env!("CARGO_PKG_VERSION").into());
        report.effective_options = effective_options(settings);
        if model.is_mip() && settings.has_gap_limit() {
            report.effective_options.retain(|(k, _)| k != "decompose");
            report
                .effective_options
                .push(("decompose".into(), "false".into()));
            report
                .effective_options
                .push(("gap_limit_scope".into(), "whole_model".into()));
        } else if model.is_mip() && (known_bound.is_some() || serial_search) {
            report.effective_options.retain(|(k, _)| k != "decompose");
            report
                .effective_options
                .push(("decompose".into(), "false".into()));
        }
        report.start_status = match start {
            None => StartStatus::NotProvided,
            Some(_) if model.is_mip() => StartStatus::Evaluated,
            Some(_) => StartStatus::Rejected,
        };
        let mut result = SolveResult::empty(Status::Unknown, "", report);
        let mut pool = Incumbents {
            best: f64::INFINITY,
            upper: f64::INFINITY,
            certified: None,
            numerical: None,
            numerical_stats: cutoff_policy::NumericalStats::default(),
            numerical_settings: (model.is_mip()
                && !one_sided
                && settings.incumbent_policy == IncumbentPolicy::Numerical)
                .then_some(settings),
            started: call_started,
            trace: (settings.mip_diagnostics && model.is_mip()).then(|| {
                diagnostics::SearchDiagnostics::new(model, call_started, settings.mip_trace_limit)
            }),
            original_model: diagnostic_original,
            repair_integer_point: one_sided,
            pivots: 0,
            pilot,
            rounding_trials_left: 0,
        };
        let lattice = settings.objective_lattice && incumbent::integer_lattice(model);
        // Rounding mixed-node priorities creates ties in the open queue and
        // can delay the first incumbent. Strengthen only the returned bound
        // on these models, preserving the original branching and fixing.
        let tree_lattice = lattice && model.kinds().iter().all(|k| k.is_integral());
        let mixed_lattice = lattice && !tree_lattice && settings.mixed_lattice_pruning;
        let cutoff_lattice = tree_lattice || mixed_lattice;
        let objective_spacing = tree_lattice
            .then(|| cutoff_policy::objective_lattice(model))
            .flatten()
            .filter(|&step| step > 1.);

        #[cfg(feature = "decision-capture")]
        {
            decision_capture::search_header(model, original_model, lattice, tree_lattice);
            decision_capture::stage0_search(model, diagnostic_original, options);
        }
        #[cfg(feature = "decision-capture")]
        if one_sided {
            decision_capture::model_record("LPIP_TREE_MODEL_FILE", "tree", model);
        }
        let mut counters = Counters::default();
        let mut certificates = one_sided::Certificates::default();
        let mut jump_stats = jump::Stats::default();
        if model.is_mip() {
            if let Some(s) = start {
                consider(
                    original_model,
                    s.primal.clone(),
                    options,
                    &mut result,
                    &mut pool,
                    "start",
                )?;
            }
        }
        let mut incumbent_root = root_incumbent::State::default();
        // A certified start and a whole-model bound already close the root.
        let mut incumbent_root_bound = if known_bound
            .is_some_and(|bound| pool.classify(bound) == Some(PruneScope::Certified))
        {
            None
        } else {
            root_incumbent::run(
                diagnostic_original,
                options,
                &mut result,
                &mut pool,
                &mut budget,
                &mut incumbent_root,
            )?
        };
        let initial_root_upper = pool.search_upper();
        let mut rearmed_incumbent_root = false;
        known_bound = known_bound
            .into_iter()
            .chain(incumbent_root_bound)
            .reduce(f64::max);
        let mut domain = propagate::Domain::with_equalities(
            model,
            settings.presolve,
            options.tolerances.feasibility,
            (settings.integer_equality_presolve && presolve::supported_arithmetic())
                .then_some(&options.tolerances),
        );
        let mut mixed = mixed::Domain::new(
            model,
            settings.presolve && settings.mixed_propagation,
            options.tolerances.feasibility,
        );
        if pool.trace.is_some() && settings.presolve {
            domain.enable_statistics();
        }
        let supported_choice_arithmetic = model.is_mip()
            && (settings.choice_route_depth > 0 || settings.choice_pair_depth > 0)
            && presolve::supported_arithmetic();
        let mut choice_domain = (supported_choice_arithmetic && settings.choice_route_depth > 0)
            .then(|| choice_route::Domain::read(model, &budget));
        let mut pair_domain = (model.is_mip()
            && ((supported_choice_arithmetic && settings.choice_pair_depth > 0)
                || settings.choice_local_depth > 0))
            .then(|| choice_mass::Separator::new(model, &budget));
        let implications_enabled = model.is_mip()
            && !one_sided
            && (settings.mip_implications
                || settings.implied_bound_cuts
                || settings.small_binary_enumeration)
            && presolve::supported_arithmetic();
        let mut implications = implications_enabled.then(|| {
            if settings.mip_implications || settings.implied_bound_cuts {
                mip_presolve::implications(model, options.tolerances.feasibility, &budget)
            } else {
                implications::Store::new(model.n())
            }
        });
        let mut clique_table = (implications_enabled
            && (settings.mip_implications || settings.small_binary_enumeration))
            .then(|| cliques::Table::extract(model, options.tolerances.feasibility, &budget));
        if let Some((store, table)) = implications
            .as_ref()
            .zip(clique_table.as_mut())
            .filter(|_| settings.mip_probe_cliques)
        {
            table.add_pairs(store.binary_conflicts(model, &budget));
        }
        let mut enumerated_rows = 0;
        if let Some((store, table)) = implications
            .as_mut()
            .zip(clique_table.as_mut())
            .filter(|_| settings.small_binary_enumeration)
        {
            let facts = binary_enumeration::extract(model, options.tolerances.feasibility, &budget);
            enumerated_rows = facts.rows;
            store.add_fixed(facts.fixed);
            table.add_pairs(facts.conflicts);
        }
        let mut clique_propagated = 0;
        let global_cut_model = model;
        let mut tree_model = None::<Model>;
        let mut separation_retry = None::<(usize, Option<f64>)>;
        let mut tree_separator = (model.is_mip() && settings.choice_tree_cut_limit > 0)
            .then(|| choice_mass::Separator::new(model, &budget));
        let mut conflicts = proof_conflicts::Pool::default();
        let mut conflict_replay = (model.is_mip()
            && settings.propagation_conflict_limit > 0
            && presolve::supported_arithmetic())
        .then(|| {
            propagation_conflicts::Replay::new(global_cut_model, options.tolerances.feasibility)
        });
        let mut root = domain::Global::new(model.variables());
        let mut root_refit = None::<RootRefit>;
        let mut retained_root = None::<root_fix::RetainedBounds>;
        let tree_restart = model.is_mip()
            && !one_sided
            && (settings.tree_restart_fixing_rate > 0. || settings.tree_restart_progress)
            && !postsolve::requires_original_layout(settings);
        let mut restart_progress = (tree_restart && settings.tree_restart_progress)
            .then(|| restart_progress::Progress::new(settings.tree_restart_min_nodes));
        let mut progress_restarts = 0u64;
        let refit_limit = if tree_restart && settings.tree_restart_fixing_rate > 0. {
            settings.root_refit_sweeps.max(4)
        } else {
            settings.root_refit_sweeps
        };
        let mut node_box = NodeBox {
            bounds: (*root).clone(),
            changed: Vec::new(),
            path: Vec::new(),
            previous: Vec::new(),
        };
        let mut open = frontier::Frontier::<Node>::new(settings.node_selection == "hybrid");
        // Plunging: the serial of the last node taken from the queue and the
        // nodes processed since.
        let (mut plunge_floor, mut plunge_nodes) = (0u64, 0usize);
        let (mut serial, mut snapshot_bytes) = (0u64, 0usize);
        let mut dive = Some(Node {
            branch: None,
            depth: 0,
            bound: if one_sided || incumbent_root_bound.is_some() {
                known_bound
            } else {
                None
            },
            basis: None,
            origin: None,
            estimate: None,
        });
        let probe_structure = settings
            .scalable_branching
            .then(|| branching_structure(model));
        let mut pseudocosts = Pseudocosts::new(model.n());
        pseudocosts.min_step = settings.pseudocost_min_step;
        pseudocosts.conflicts = settings.adaptive_branching.then(|| vec![[0; 2]; model.n()]);
        let mut root_solution: Option<Vec<f64>> = None;
        let mut certifier = Certifier {
            lp: None,
            attempts: 0,
            certified: 0,
            last: None,
            lp_attempts: 0,
            witness_attempts: 0,
            witness_successes: 0,
            face_retries: 0,
            face_successes: 0,
            witness_work: 0,
            witness_outcome: witness::Outcome::NotAttempted,
            witness_assignment: None,
            polished_assignments: std::collections::BTreeSet::new(),
            bound_move_assignments: std::collections::BTreeSet::new(),
            polish_pivots: 0,
            polish_cutoffs: 0,
            correction_attempts: 0,
            correction_successes: 0,
            correction_work: 0,
            correction_outcome: witness::Outcome::NotAttempted,
            correction_seconds: 0.0,
            polish_seconds: 0.0,
            near_frontier_polishes: 0,
        };
        let mut keep = presolve::kept_rows(model, &root, settings);
        let mut closed_bound = f64::INFINITY;
        let plateau_tolerance = settings.mip_plateau_tolerance.unwrap_or(0.);
        let mut plateau_bound = f64::INFINITY;
        let mut all_bounds = true;
        let mut unresolved_leaf = f64::INFINITY;
        let mut consecutive_dive = 0usize;
        let mut submip_effort = submip::Effort::default();
        let mut stage6_primal = stage6_primal::Schedule::default();
        let mut stage6_point_adopted = false;
        let mut status = Status::Optimal;
        // Which check ended the solve with `numerical_failure`; reported in
        // the message and as `diagnostics.failure_site`.
        let mut failure_site: Option<&'static str> = None;
        let mut lp: Option<Lp> = None;
        let (mut removed_rows, mut removed_columns) = (0usize, 0usize);
        loop {
            let model = tree_model.as_ref().unwrap_or(model);
            if settings.stage6_primal_portfolio
                && pool.upper.is_finite()
                && (unresolved_leaf >= pool.upper
                    || (lattice && incumbent::lattice_ceil(unresolved_leaf) >= pool.upper))
                && diagnostic_frontier_bound(
                    closed_bound,
                    all_bounds,
                    &open,
                    dive.as_ref().map(|node| node.bound),
                )
                .is_some_and(|bound| {
                    bound >= pool.upper || (lattice && incumbent::lattice_ceil(bound) >= pool.upper)
                })
                && budget.stop().is_none()
                && settings.node_limit.is_none_or(|limit| result.nodes < limit)
            {
                // Every remaining region already meets the verified cutoff.
                // Leave the frontier in place for the final bound and audit.
                result.backend.effective_options.push((
                    "diagnostics.certified_frontier_closed".into(),
                    "true".into(),
                ));
                break;
            }
            if let Some(trace) = &mut pool.trace {
                trace.checkpoint(
                    result.nodes,
                    budget.pivots,
                    diagnostic_frontier_bound(
                        closed_bound,
                        all_bounds,
                        &open,
                        dive.as_ref().map(|n| n.bound),
                    )
                    .map(|b| oriented(model, b)),
                    open.len() + usize::from(dive.is_some()),
                );
            }
            let retry = separation_retry.take();
            let mut from_queue = false;
            let mut node = match dive.take() {
                Some(node) => {
                    consecutive_dive += 1;
                    plunge_nodes += 1;
                    node
                }
                None => {
                    let plunged = (settings.plunge_limit > 0
                        && plunge_nodes < settings.plunge_limit)
                        .then(|| open.pop_newest(plunge_floor))
                        .flatten();
                    let popped = if plunged.is_some() {
                        plunge_nodes += 1;
                        plunged
                    } else {
                        plunge_floor = serial;
                        plunge_nodes = 0;
                        from_queue = true;
                        open.pop()
                    };
                    match popped {
                        Some(node) => {
                            consecutive_dive = 0;
                            if let Some(basis) = &node.basis {
                                snapshot_bytes -= basis.bytes();
                            }
                            node
                        }
                        None => break,
                    }
                }
            };
            let stop = budget
                .stop()
                .or_else(|| {
                    (model.is_mip()
                        && ((settings.root_only && node.depth != 0)
                            || settings.node_limit.is_some_and(|n| result.nodes >= n)))
                    .then_some(Status::NodeLimit)
                })
                .or_else(|| {
                    (model.is_mip()
                        && (!one_sided || pool.upper.is_finite())
                        && gap_reached(
                            settings,
                            model,
                            &pool,
                            &result,
                            diagnostic_frontier_bound(
                                closed_bound,
                                all_bounds,
                                &open,
                                Some(node.bound),
                            ),
                        ))
                    .then_some(Status::GapLimit)
                });
            if let Some(s) = stop {
                status = s;
                serial += 1;
                queue(
                    &mut open,
                    node.bound.unwrap_or(f64::NEG_INFINITY),
                    serial,
                    node,
                );
                break;
            }
            let pop_bound = match (node.bound, known_bound) {
                (Some(b), Some(k)) => Some(b.max(k)),
                (b, k) => b.or(k),
            };
            let plateau = plateau_tolerance > 0.
                && pop_bound.is_some_and(|b| plateau_gap(b, pool.upper, plateau_tolerance));
            if let Some(b) = pop_bound.filter(|&b| pool.prune(b).is_some() || plateau) {
                if let Some(trace) = &mut pool.trace {
                    trace.enter_node(node.depth, open.len() + 1);
                    trace.bound_prune(true, result.nodes, budget.pivots);
                }
                if plateau {
                    plateau_bound = plateau_bound.min(b);
                    counters.plateau_prunes += 1;
                }
                closed_bound = closed_bound.min(b);
                counters.pruned_nodes += 1;
                continue;
            }
            if let Some(trace) = &mut pool.trace {
                trace.enter_node(node.depth, open.len() + 1);
            }
            let conversion = Instant::now();
            let fresh = lp.is_none();
            let lp = match &mut lp {
                Some(lp) => lp,
                None => {
                    let columns = presolve::kept_columns(model, &root, settings);
                    let built = lp.insert(Lp::new(
                        model,
                        &keep,
                        &columns,
                        controls(model, options, settings),
                    )?);
                    removed_rows = built.removed_rows(model);
                    removed_columns = built.removed_columns();
                    #[cfg(feature = "decision-capture")]
                    decision_capture::root_lp_shape(
                        model.n() - removed_columns,
                        model.m() - removed_rows,
                    );
                    built
                }
            };
            let progress_restart = restart_progress.as_mut().is_some_and(|progress| {
                if counters.tree_restarts != 0
                    || !progress.due(result.nodes)
                    || open.len() == 0
                    || root_refit
                        .as_ref()
                        .is_none_or(|refit| refit.basis.is_none())
                {
                    return false;
                }
                let gap =
                    diagnostic_frontier_bound(closed_bound, all_bounds, &open, Some(pop_bound))
                        .map(|bound| pool.upper - known_bound.map_or(bound, |old| bound.max(old)));
                let depths = open
                    .values()
                    .map(|n| n.depth)
                    .chain(std::iter::once(node.depth));
                progress.check(result.nodes, gap, depths)
            });
            let mut restart = progress_restart;
            let mut restart_fixings = 0;
            // Rust 1.85 (the MSRV) has no let chains: match the pair, then test.
            let sweep = match (&mut root_refit, &pool.certified) {
                (Some(refit), Some((seed, _)))
                    if counters.root_refit_sweeps < refit_limit
                        && pool.upper < refit.last_upper
                        && refit.last_upper - pool.upper >= refit.min_gain =>
                {
                    Some((refit, seed))
                }
                _ => None,
            };
            let mut tightened_root = None;
            if let Some((refit, seed)) = sweep {
                refit.last_upper = pool.upper;
                counters.root_refit_sweeps += 1;
                let tight = root_fix::narrow_box(
                    model,
                    &root,
                    seed,
                    pool.upper,
                    &refit.duals,
                    &budget,
                    &mut counters.root_refit,
                )?
                .filter(|tight| {
                    seed.iter()
                        .enumerate()
                        .all(|(j, &v)| tight.lower[j] <= v && v <= tight.upper[j])
                });
                if let Some(tight) = tight {
                    let (mut free, mut fixed) = (0u64, 0u64);
                    if tree_restart
                        && counters.tree_restarts == 0
                        && result.nodes >= settings.tree_restart_min_nodes
                    {
                        for (j, kind) in model.kinds().iter().enumerate() {
                            if kind.is_integral() && root.lower[j] < root.upper[j] {
                                free += 1;
                                fixed += u64::from(tight.lower[j] == tight.upper[j]);
                            }
                        }
                    }
                    restart |= settings.tree_restart_fixing_rate > 0.
                        && fixed > 0
                        && fixed as f64 >= settings.tree_restart_fixing_rate * free as f64;
                    restart_fixings = fixed;
                    tightened_root = Some(tight);
                    counters.root_refit.applied += 1;
                }
            }
            let cached = retained_root
                .as_mut()
                .zip(pool.certified.as_ref())
                .and_then(|(bounds, (seed, _))| {
                    bounds.tighten(tightened_root.as_ref().unwrap_or(&root), seed, pool.upper)
                });
            if let Some(tight) = cached.or(tightened_root) {
                // Keep the certificate for the discarded part of the old
                // frontier, including older queued branches.
                closed_bound = closed_bound.min(pool.upper);
                lp.set_bounds(&tight.lower, &tight.upper)?;
                root.replace(tight, domain::Reason::Cutoff(pool.upper));
                node_box.bounds = (*root).clone();
                node_box.changed.clear();
                // Reinitialize base activity caches in the stable row space.
                // Active pool rows have their own small cache.
                let mut data = if pool_enabled && settings.node_cut_aging {
                    global_cut_model
                } else {
                    model
                }
                .data()
                .clone();
                data.variables = (*root).clone();
                let narrowed = Model::new(data)?;
                domain = propagate::Domain::with_equalities(
                    &narrowed,
                    settings.presolve,
                    options.tolerances.feasibility,
                    (settings.integer_equality_presolve && presolve::supported_arithmetic())
                        .then_some(&options.tolerances),
                );
                mixed = mixed::Domain::new(
                    &narrowed,
                    settings.presolve && settings.mixed_propagation,
                    options.tolerances.feasibility,
                );
                if pool.trace.is_some() && settings.presolve {
                    domain.enable_statistics();
                }
                if settings.node_cut_propagation {
                    cut_pool.reset_propagation(
                        global_cut_model,
                        &root,
                        options.tolerances.feasibility,
                    )?;
                }
            }
            if restart {
                let restart_basis = root_refit.as_ref().and_then(|refit| refit.basis.clone());
                progress_restarts += u64::from(progress_restart);
                let inherited =
                    diagnostic_frontier_bound(closed_bound, all_bounds, &open, Some(node.bound))
                        .filter(|b| b.is_finite());
                known_bound = [known_bound, inherited]
                    .into_iter()
                    .flatten()
                    .reduce(f64::max);
                counters.tree_restarts += 1;
                counters.tree_restart_fixed_integers += restart_fixings;
                counters.tree_restart_discarded_nodes += open.len() as u64 + 1;
                open = frontier::Frontier::new(settings.node_selection == "hybrid");
                snapshot_bytes = 0;
                consecutive_dive = 0;
                plunge_nodes = 0;
                plunge_floor = serial;
                root_solution = None;
                dive = Some(Node {
                    branch: None,
                    depth: 0,
                    bound: known_bound,
                    basis: restart_basis,
                    origin: None,
                    estimate: None,
                });
                // A root LP snapshot precedes appended tree cuts.
                // Lp::restore grows it with logicals for those rows.
                result.backend.conversion_seconds += conversion.elapsed().as_secs_f64();
                continue;
            }
            if !node_box.enter(&root, &node.branch, lp)? {
                counters.root_refit_conflicts += 1;
                continue;
            }
            let before = node_box.changed.len();
            let mut feasible = domain.apply(&mut node_box.bounds, &mut node_box.changed, &budget);
            if feasible && settings.mixed_propagation {
                for _ in 0..2 {
                    let previous = node_box.changed.len();
                    feasible =
                        mixed.apply(model, &mut node_box.bounds, &mut node_box.changed, &budget)
                            && domain.apply(&mut node_box.bounds, &mut node_box.changed, &budget);
                    if !feasible || previous == node_box.changed.len() {
                        break;
                    }
                }
            }
            if let Some(store) = implications.as_mut().filter(|_| {
                feasible && (settings.mip_implications || settings.small_binary_enumeration)
            }) {
                let prior = node_box.changed.len();
                feasible = store.apply(&mut node_box.bounds, &mut node_box.changed, &budget);
                if let Some(table) = clique_table.as_ref().filter(|_| feasible) {
                    let before_cliques = node_box.changed.len();
                    feasible =
                        table.propagate(&mut node_box.bounds, &mut node_box.changed, &budget);
                    clique_propagated += (node_box.changed.len() - before_cliques) as u64;
                }
                if feasible && node_box.changed.len() != prior {
                    feasible = domain.apply(&mut node_box.bounds, &mut node_box.changed, &budget);
                }
            }
            if feasible && pool_enabled && settings.node_cut_propagation {
                let prior = node_box.changed.len();
                feasible = cut_pool.propagate(&mut node_box.bounds, &mut node_box.changed, &budget);
                if feasible && node_box.changed.len() != prior {
                    feasible = domain.apply(&mut node_box.bounds, &mut node_box.changed, &budget);
                }
            }
            if let Some(routes) = choice_domain
                .as_mut()
                .filter(|_| feasible && node.depth < settings.choice_route_depth)
            {
                let previous = node_box.changed.len();
                feasible = routes.apply(&mut node_box.bounds, &mut node_box.changed, &budget);
                counters.choice_route_bounds += (node_box.changed.len() - previous) as u64;
            }
            if let Some(pairs) = pair_domain.as_ref().filter(|_| {
                feasible && supported_choice_arithmetic && node.depth < settings.choice_pair_depth
            }) {
                let previous = node_box.changed.len();
                feasible =
                    pairs.propagate(model, &mut node_box.bounds, &mut node_box.changed, &budget);
                counters.choice_pair_bounds += (node_box.changed.len() - previous) as u64;
            }
            if feasible
                && (node.depth < settings.choice_pair_depth
                    || node.depth < settings.choice_route_depth)
            {
                feasible = domain.apply(&mut node_box.bounds, &mut node_box.changed, &budget);
            }
            if feasible && (settings.proof_conflict_limit > 0 || conflict_replay.is_some()) {
                let prior = node_box.changed.len();
                feasible = conflicts.apply(
                    &mut node_box.bounds,
                    &mut node_box.changed,
                    &mut closed_bound,
                );
                if feasible && node_box.changed.len() != prior {
                    feasible = domain.apply(&mut node_box.bounds, &mut node_box.changed, &budget);
                }
            }
            if let Some(origin) = node.origin {
                pseudocosts.infer(origin, node_box.changed.len() - before);
                if !feasible {
                    pseudocosts.cutoff(origin);
                }
            }
            if !feasible {
                if let Some(replay) = conflict_replay.as_mut().filter(|_| {
                    node.depth > 0 && conflicts.primal_learned < settings.propagation_conflict_limit
                }) {
                    if let Some(clause) = replay.learn(global_cut_model, &node_box.path, &budget) {
                        if conflicts.add_primal(clause) {
                            if let Some(branch) = node.origin {
                                pseudocosts.conflict(branch);
                            }
                        }
                    }
                }
                counters.propagated_infeasible += 1;
                if node.depth == 0 {
                    status = if result.candidate.is_some() {
                        failure_site = Some("root_propagation_infeasible_with_incumbent");
                        Status::NumericalFailure
                    } else {
                        Status::Infeasible
                    };
                    break;
                }
                continue;
            }
            for &j in &node_box.changed[before..] {
                lp.set_bound(j, node_box.bounds.lower[j], node_box.bounds.upper[j])?;
            }
            counters.implied_bounds += (node_box.changed.len() - before) as u64;
            let warm = if !settings.node_reoptimization {
                if !fresh {
                    lp.reset_to_slack();
                }
                false
            } else {
                if let Some(basis) = &node.basis {
                    lp.restore(basis);
                }
                !fresh
            };
            result.backend.conversion_seconds += conversion.elapsed().as_secs_f64();
            #[cfg(all(feature = "simplex-ab", feature = "decision-capture"))]
            if warm && simplex_ab::active() {
                lp.record_node_replay();
            }
            #[cfg(feature = "structure-trace")]
            if node.depth == 0 {
                cvrp_trace::emit(cvrp_trace::Event::RootLpStart {
                    columns: model.n() - removed_columns,
                    rows: model.m() - removed_rows,
                });
            }
            let solve = Instant::now();
            let before_pivots = budget.pivots;
            if warm {
                counters.warm_nodes += 1;
            } else {
                counters.cold_solves += 1;
            }
            let node_bounds = &node_box.bounds;
            let proof_node = one_sided::Node {
                model,
                bounds: node_bounds,
                #[cfg(feature = "decision-capture")]
                index: result.nodes + 1,
                depth: node.depth,
            };
            #[cfg(feature = "decision-capture")]
            decision_capture::begin_node();
            let (mut s, mut cutoff) =
                if warm && settings.dual_cutoff_interval > 0 && pool.search_upper().is_finite() {
                    let upper = pool.search_upper();
                    lp.solve_verified_cutoff(
                        &mut budget,
                        model,
                        node_bounds,
                        upper,
                        cutoff_lattice && upper == pool.upper,
                    )?
                } else {
                    (lp.solve(&mut budget, !warm)?, None)
                };
            let simplex_cutoff = cutoff.is_some();
            let mut checked_solution = None;
            let mut checked_bound = None;
            let mut checked_infeasible = false;
            if warm && budget.stop().is_none() {
                let retry = match s {
                    Status::Optimal => {
                        let point = lp.point();
                        let duals = lp.duals(model);
                        if (settings.safe_node_pruning || pool.numerical.is_some())
                            && pool.search_upper().is_finite()
                        {
                            let objective = oriented(
                                model,
                                model.objective_offset()
                                    + model
                                        .objective()
                                        .iter()
                                        .zip(&point)
                                        .map(|(c, v)| c * v)
                                        .sum::<f64>(),
                            );
                            let screen = if pool.numerical.is_some() {
                                pool.search_upper()
                                    .min(incumbent::cutoff_screen(pool.upper, cutoff_lattice))
                            } else {
                                incumbent::cutoff_screen(pool.upper, cutoff_lattice)
                            };
                            let margin = 1e-8 * (1. + pool.search_upper().abs());
                            if objective >= screen - margin {
                                let bound =
                                    node_dual_bound(model, node_bounds, &duals, tree_lattice)?;
                                checked_bound = Some(bound);
                                cutoff = bound
                                    .map(|b| {
                                        if mixed_lattice {
                                            incumbent::lattice_ceil(b)
                                        } else {
                                            b
                                        }
                                    })
                                    .filter(|&b| pool.classify(b).is_some());
                                #[cfg(feature = "decision-capture")]
                                if let Some(b) = cutoff.filter(|&b| {
                                    pool.classify(b) == Some(PruneScope::Certified)
                                        && decision_capture::proofs_enabled()
                                }) {
                                    decision_capture::push(decision_capture::Proof {
                                        source: "after_optimum",
                                        j: None,
                                        side: None,
                                        value: None,
                                        sequence: None,
                                        lower: node_bounds.lower.clone(),
                                        upper: node_bounds.upper.clone(),
                                        bound: b,
                                        raw: node_dual_bound(model, node_bounds, &duals, false)?,
                                        row_duals: duals.row_duals.clone(),
                                    });
                                }
                            }
                        }
                        if cutoff.is_some() {
                            false
                        } else if accepted(model, node_bounds, &point, &duals, options, settings) {
                            checked_solution = Some((point, duals));
                            false
                        } else {
                            checked_bound = None;
                            true
                        }
                    }
                    Status::Infeasible if one_sided => {
                        checked_infeasible = one_sided::infeasible(
                            &proof_node,
                            lp,
                            &budget,
                            Some(&mut certificates),
                        )?;
                        !checked_infeasible
                    }
                    Status::Infeasible => !lp.infeasibility_verified(),
                    Status::NumericalFailure => true,
                    _ => false,
                };
                if retry {
                    counters.fallbacks += 1;
                    counters.cold_solves += 1;
                    lp.reset_to_slack();
                    s = lp.solve(&mut budget, true)?;
                    if let Some(trace) = &mut pool.trace {
                        trace.node_lp_solves += 1;
                    }
                }
            }
            let recession_bound = if one_sided && s == Status::Unbounded {
                one_sided::checked_recession_bound(
                    &proof_node,
                    &lp.duals(model).row_duals,
                    &budget,
                )?
            } else {
                None
            };
            let pop_bound = pop_bound
                .into_iter()
                .chain(recession_bound)
                .reduce(f64::max);
            if budget.stop().is_none()
                && (recession_bound.is_some()
                    || (s == Status::NumericalFailure && model.is_mip() && settings.steepest_edge))
            {
                counters.cold_solves += 1;
                counters.unweighted_retries += 1;
                counters.contradictory_recession_retries += u64::from(recession_bound.is_some());
                if let Some(trace) = &mut pool.trace {
                    trace.node_lp_solves += 1;
                }
                s = lp.retry_unweighted(&mut budget)?;
                if s == Status::Infeasible && !one_sided && !lp.infeasibility_verified() {
                    s = Status::NumericalFailure;
                }
            }
            if s == Status::Optimal && cutoff.is_none() && checked_solution.is_none() {
                let (x, duals) = (lp.point(), lp.duals(model));
                if accepted(model, node_bounds, &x, &duals, options, settings) {
                    checked_solution = Some((x, duals));
                } else if budget.stop().is_none() {
                    #[cfg(feature = "decision-capture")]
                    {
                        decision_capture::model_record(
                            "LPIP_REJECTED_MODEL_FILE",
                            "rejected",
                            model,
                        );
                        decision_capture::node_residual_record(
                            "LPIP_REJECTED_NODE_FILE",
                            result.nodes + 1,
                            node.depth,
                            node_bounds,
                            &x,
                            &duals,
                        );
                    }
                    counters.residual_polish_attempts += 1;
                    let polished = lp.polish_residuals(&mut budget)?;
                    #[cfg(feature = "decision-capture")]
                    if polished == Status::Optimal
                        && std::env::var_os("LPIP_POLISHED_NODE_FILE").is_some()
                    {
                        decision_capture::node_residual_record(
                            "LPIP_POLISHED_NODE_FILE",
                            result.nodes + 1,
                            node.depth,
                            node_bounds,
                            &lp.point(),
                            &lp.duals(model),
                        );
                    }
                    // This recovery only supplies a new optimal point to check.
                    // An unsuccessful polish cannot close the node as infeasible.
                    s = if polished == Status::Optimal {
                        Status::Optimal
                    } else {
                        budget.stop().unwrap_or(Status::NumericalFailure)
                    };
                }
            }
            if s == Status::Infeasible {
                if one_sided {
                    if checked_infeasible
                        || one_sided::infeasible(&proof_node, lp, &budget, Some(&mut certificates))?
                    {
                        certificates.farkas_verified += 1;
                    } else {
                        certificates.farkas_rejected += 1;
                        s = Status::NumericalFailure;
                    }
                } else if !lp.infeasibility_verified() {
                    counters.unverified_infeasible += 1;
                }
            }
            #[cfg(feature = "simplex-ab")]
            if node.depth > 0 && warm {
                simplex_ab::record(solve, budget.pivots - before_pivots, true);
            }
            let node_seconds = solve.elapsed().as_secs_f64();
            #[cfg(feature = "structure-trace")]
            if node.depth == 0 {
                cvrp_trace::emit(cvrp_trace::Event::RootLpEnd {
                    status: s,
                    pivots: budget.pivots - before_pivots,
                });
            }
            #[cfg(feature = "structure-trace")]
            if model.is_mip() && (result.nodes + 1).is_power_of_two() {
                cvrp_trace::emit(cvrp_trace::Event::NodeProgress {
                    nodes: result.nodes + 1,
                    pivots: budget.pivots,
                });
            }
            counters.node_lp_pivots += budget.pivots - before_pivots;
            result.backend.solve_seconds += node_seconds;
            if let Some(trace) = &mut pool.trace {
                trace.node_lp_solves += 1;
                trace.node_lp_pivots += budget.pivots - before_pivots;
                trace.node_lp_seconds += node_seconds;
                if node.depth == 0 {
                    trace.root_lp(s, budget.pivots - before_pivots, node_seconds);
                }
                if s == Status::Infeasible {
                    trace.infeasible_lps += 1;
                }
            }
            if model.is_mip() {
                result.nodes += 1;
                if node.depth == 0 {
                    if let Some(trace) = &mut pool.pilot {
                        trace.stage(
                            "search_root_lp",
                            (result.nodes, budget.pivots),
                            (result.nodes - 1, before_pivots),
                            solve,
                        );
                    }
                }
            }
            let checks = Instant::now();
            if let Some(bound) = cutoff {
                let numerical = pool.prune(bound) == Some(PruneScope::Numerical);
                if let Some(origin) = node.origin {
                    pseudocosts.cutoff(origin);
                }
                if !numerical && settings.proof_conflict_limit > 0 && result.nodes % 16 == 0 {
                    conflicts.learn(
                        model,
                        &root,
                        node_bounds,
                        &lp.duals(model),
                        pool.upper,
                        &budget,
                    )?;
                }
                if let Some(origin) = node.origin.filter(|_| settings.cutoff_pseudocosts) {
                    pseudocosts.record(
                        origin,
                        bound.min(pool.search_upper()) - oriented(model, model.objective_offset()),
                    );
                }
                if let Some(trace) = &mut pool.trace {
                    trace.bound_prune(false, result.nodes, budget.pivots);
                }
                #[cfg(feature = "decision-capture")]
                if !numerical && decision_capture::proofs_enabled() {
                    let path = if simplex_cutoff {
                        "in_simplex"
                    } else {
                        "after_optimum"
                    };
                    decision_capture::stage0_prune(
                        result.nodes,
                        &node,
                        model,
                        node_bounds,
                        lp,
                        path,
                        bound,
                        &pool,
                        budget.pivots,
                    );
                    decision_capture::write(
                        "cutoff",
                        format!(
                            "\"path\":\"{path}\",\"lattice\":{cutoff_lattice},\"bound\":{},{},\"proofs\":{}",
                            decision_capture::hex(bound),
                            decision_capture::context(
                                result.nodes,
                                node.depth,
                                node_bounds,
                                pool.upper,
                                pool.certified.as_ref().map(|(x, _)| x.as_slice()),
                                model,
                            ),
                            decision_capture::pending_json(|p| p.source == path),
                        ),
                    );
                }
                closed_bound = closed_bound.min(bound);
                counters.pruned_nodes += 1;
                if simplex_cutoff {
                    counters.dual_cutoff_prunes += 1;
                } else {
                    counters.safe_node_prunes += 1;
                }
                result.backend.check_seconds += checks.elapsed().as_secs_f64();
                continue;
            }
            if s == Status::Infeasible {
                if let Some(origin) = node.origin {
                    pseudocosts.cutoff(origin);
                }
                if model.is_mip() && node.depth == 0 {
                    status = if result.candidate.is_some() {
                        failure_site = Some("root_lp_infeasible_with_incumbent");
                        Status::NumericalFailure
                    } else {
                        Status::Infeasible
                    };
                    break;
                }
                if !model.is_mip() {
                    status = s;
                    break;
                }
                continue;
            }
            if s != Status::Optimal {
                if one_sided {
                    node.bound = certificates.bound(
                        &proof_node,
                        &lp.duals(model).row_duals,
                        pop_bound,
                        None,
                        options,
                        &mut budget,
                    )?;
                    if s == Status::Unbounded
                        && recession_bound.is_none()
                        && budget.stop().is_none()
                    {
                        let mut base = lp.point();
                        for (j, v) in base.iter_mut().enumerate() {
                            if model.kinds()[j].is_integral() {
                                *v = v.round();
                            }
                        }
                        consider(model, base, options, &mut result, &mut pool, "ray_base")?;
                        certify(
                            model,
                            options,
                            None,
                            &keep,
                            &mut certifier,
                            &mut pool,
                            &mut result,
                            &mut budget,
                        )?;
                        if pool.upper.is_finite()
                            && lp.recession().is_some_and(|d| {
                                one_sided::improving_direction(diagnostic_original, d, &budget)
                            })
                        {
                            if let Some((point, e)) = pool.certified.take() {
                                result.candidate = Some(point);
                                result.evaluation = Some(e);
                            }
                            status = Status::Unbounded;
                            break;
                        }
                    }
                } else if settings.partial_dual_bounds {
                    let duals = lp.duals(model);
                    if duals.row_duals.iter().all(|v| v.is_finite()) {
                        if let Some(value) =
                            safe_dual_bound_with_bounds(model, node_bounds, &duals.row_duals)?.bound
                        {
                            let b = oriented(model, value);
                            let b = if tree_lattice {
                                incumbent::lattice_ceil(b)
                            } else {
                                b
                            };
                            node.bound = Some(node.bound.map_or(b, |old| old.max(b)));
                            if !model.is_mip() {
                                result.best_bound = Some(oriented(model, b));
                            }
                        }
                    }
                }
                if one_sided
                    && (s == Status::NumericalFailure
                        || (s == Status::Unbounded && recession_bound.is_some()))
                    && budget.stop().is_none()
                {
                    certificates.unresolved_nodes += 1;
                    unresolved_leaf = unresolved_leaf.min(node.bound.unwrap_or(f64::NEG_INFINITY));
                    if let Some(b) = node.bound {
                        closed_bound = closed_bound.min(b);
                    } else {
                        all_bounds = false;
                    }
                    continue;
                }
                if !one_sided
                    && s == Status::NumericalFailure
                    && node.depth > 0
                    && settings.repair_integral_leaves
                    && counters.numerical_resplits < 16
                    && budget.stop().is_none()
                {
                    let point = lp.point();
                    if let Some((column, split)) = numerical_resplit(model, node_bounds, &point) {
                        // The relaxation failed. Cover its domain with a
                        // disjoint integer split and inherit only the earlier bound.
                        let inherited = node.bound.into_iter().chain(pop_bound).reduce(f64::max);
                        let (down, up) =
                            split_integral_box(&node, node_bounds, column, split, inherited);
                        serial += 1;
                        queue(
                            &mut open,
                            inherited.unwrap_or(f64::NEG_INFINITY),
                            serial,
                            down,
                        );
                        dive = Some(up);
                        counters.numerical_resplits += 1;
                        continue;
                    }
                }
                status = if one_sided {
                    budget.stop().unwrap_or(if s == Status::Unbounded {
                        Status::Unknown
                    } else {
                        s
                    })
                } else if model.is_mip() && s == Status::Unbounded {
                    Status::Unknown
                } else {
                    s
                };
                if status == Status::NumericalFailure {
                    failure_site = Some("node_lp_numerical_failure");
                }
                serial += 1;
                queue(
                    &mut open,
                    node.bound.unwrap_or(f64::NEG_INFINITY),
                    serial,
                    Node {
                        basis: None,
                        ..node
                    },
                );
                break;
            }
            let checked = checked_solution.is_some();
            let (x, duals) = checked_solution.unwrap_or_else(|| (lp.point(), lp.duals(model)));
            if !checked && !accepted(model, node_bounds, &x, &duals, options, settings) {
                #[cfg(feature = "kernel-profile")]
                if std::env::var_os("LPIP_TRACE_SIMPLEX").is_some() {
                    eprintln!(
                        "acceptance failure {:?}",
                        check::lp_residuals_with_bounds(model, node_bounds, &x, &duals)
                    );
                }
                if one_sided {
                    let b = certificates.bound(
                        &proof_node,
                        &duals.row_duals,
                        pop_bound,
                        None,
                        options,
                        &mut budget,
                    )?;
                    certificates.unresolved_nodes += 1;
                    unresolved_leaf = unresolved_leaf.min(b.unwrap_or(f64::NEG_INFINITY));
                    if let Some(b) = b {
                        closed_bound = closed_bound.min(b);
                    } else {
                        all_bounds = false;
                    }
                    if let Some(limit) = budget.stop() {
                        status = limit;
                        break;
                    }
                    continue;
                }
                if model.is_mip() && settings.repair_integral_leaves && budget.stop().is_none() {
                    let assignment: Vec<_> = x.iter().map(|value| value.round()).collect();
                    if let Some((j, split)) = integral_resplit(model, node_bounds, &assignment) {
                        // The failed LP supplies only a branching suggestion.
                        // Both children cover the parent box and inherit its
                        // previously verified bound.
                        let (down, up) =
                            split_integral_box(&node, node_bounds, j, split, pop_bound);
                        serial += 1;
                        queue(
                            &mut open,
                            pop_bound.unwrap_or(f64::NEG_INFINITY),
                            serial,
                            down,
                        );
                        dive = Some(up);
                        counters.residual_resplits += 1;
                        continue;
                    }
                }
                status = Status::NumericalFailure;
                failure_site = Some("node_lp_rejected_by_checks");
                all_bounds = false;
                break;
            }
            let mut bound = if one_sided {
                let lp_objective = oriented(
                    model,
                    model.objective_offset()
                        + model
                            .objective()
                            .iter()
                            .zip(&x)
                            .map(|(c, v)| c * v)
                            .sum::<f64>(),
                );
                certificates.bound(
                    &proof_node,
                    &duals.row_duals,
                    pop_bound,
                    Some(lp_objective),
                    options,
                    &mut budget,
                )?
            } else {
                match checked_bound {
                    Some(bound) => bound,
                    None => node_dual_bound(model, node_bounds, &duals, tree_lattice)?,
                }
            };
            if let Some(step) = objective_spacing {
                bound = bound.map(|b| incumbent::coarse_lattice_ceil(b, step));
            }
            #[cfg(feature = "structure-trace")]
            if node.depth == 0 {
                cvrp_trace::emit(cvrp_trace::Event::RootBound {
                    nodes: result.nodes,
                    pivots: budget.pivots,
                    bound: bound.map(|b| oriented(model, b)),
                });
            }
            #[cfg(feature = "decision-capture")]
            let lp_bound = bound;
            if !model.is_mip() {
                result.evaluation = Some(check::evaluate(model, &x, &options.tolerances)?);
                if let Some(trace) = &mut pool.pilot {
                    trace.checked_point(&x, options, "lp_solution", (result.nodes, budget.pivots));
                }
                result.candidate = Some(x);
                result.duals = Some(duals);
                result.best_bound = bound.map(|b| oriented(model, b));
                result.backend.check_seconds += checks.elapsed().as_secs_f64();
                break;
            }
            let objective = oriented(
                model,
                model.objective().iter().zip(&x).map(|(c, v)| c * v).sum(),
            );
            // The restarted root covers the full domain again. Its own LP
            // can be weaker than the certified bound of the old frontier.
            if retry.is_some() || counters.tree_restarts > 0 {
                bound = [bound, pop_bound].into_iter().flatten().reduce(f64::max);
            }
            let rounds = if from_queue {
                settings.node_cut_rounds
            } else {
                0
            };
            let rounds = retry.map_or(rounds, |(remaining, previous)| {
                if previous.is_none_or(|value| {
                    objective - value
                        >= (1e-6 * (1. + value.abs())).max(0.01 * cut_pool.root_progress)
                }) {
                    remaining
                } else {
                    0
                }
            });
            if pool_enabled
                && rounds > 0
                && budget.stop().is_none()
                && settings.node_limit.is_none_or(|n| result.nodes < n)
                && bound.is_none_or(|b| b < pool.upper)
                && x.iter().zip(model.kinds()).any(|(&v, k)| {
                    k.is_integral() && (v - v.round()).abs() > options.tolerances.integrality
                })
            {
                if settings.node_cut_aging && from_queue {
                    let retired = cut_pool.age_active(&x, &duals.row_duals);
                    if !retired.is_empty() {
                        let mut retain = vec![true; model.m()];
                        for &row in &retired {
                            retain[row] = false;
                        }
                        let compacted = rootcuts::retain_rows(model, &retain)?;
                        let mask: Vec<_> = keep
                            .iter()
                            .zip(&retain)
                            .filter_map(|(&k, &retained)| retained.then_some(k))
                            .collect();
                        if let Ok(mut compact_lp) = lp.rebuild_rows(&compacted, &mask) {
                            compact_lp.set_bounds(&node_bounds.lower, &node_bounds.upper)?;
                            *lp = compact_lp;
                            keep = mask;
                            if let Some(refit) = &mut root_refit {
                                refit.duals.row_duals = refit
                                    .duals
                                    .row_duals
                                    .iter()
                                    .zip(&retain)
                                    .filter_map(|(&price, &retained)| retained.then_some(price))
                                    .collect();
                            }
                            for queued in open.values_mut() {
                                queued.basis = None;
                            }
                            snapshot_bytes = 0;
                            certifier.lp = None;
                            cut_pool.retire(&retired);
                            if settings.node_cut_propagation {
                                cut_pool.reset_propagation(
                                    global_cut_model,
                                    &root,
                                    options.tolerances.feasibility,
                                )?;
                            }
                            node.basis = None;
                            // Valid cuts certify scalar bounds even after
                            // their LP rows are removed.
                            node.bound = [bound, pop_bound].into_iter().flatten().reduce(f64::max);
                            dive = Some(node);
                            tree_model = Some(compacted);
                            separation_retry = Some((rounds, None));
                            result.backend.check_seconds += checks.elapsed().as_secs_f64();
                            continue;
                        }
                    }
                }
                let implied = implications
                    .as_ref()
                    .filter(|_| settings.implied_bound_cuts)
                    .map_or_else(Vec::new, |store| store.separate(model, &x));
                let cuts = if cut_pool.available(&settings.node_cut_source, !implied.is_empty()) {
                    cut_pool.separate(
                        global_cut_model,
                        model,
                        &x,
                        implied,
                        &budget,
                        options.tolerances.feasibility,
                    )
                } else {
                    Vec::new()
                };
                if !cuts.is_empty() && budget.stop().is_none() {
                    let mut extended = model.clone();
                    // Identical insertion semantics to the existing choice
                    // cuts. Queued bases still describe a matrix prefix.
                    certified_cuts::append(&mut extended, &cuts)?;
                    match lp.extend_rows(&extended, model.m()) {
                        Ok(mut added) => {
                            added.set_bounds(&node_bounds.lower, &node_bounds.upper)?;
                            *lp = added;
                            keep.resize(extended.m(), true);
                            if let Some(refit) = &mut root_refit {
                                refit.duals.row_duals.resize(extended.m(), 0.);
                            }
                            certifier.lp = None;
                            cut_pool.activate(&cuts, model.m());
                            if settings.node_cut_propagation {
                                cut_pool.reset_propagation(
                                    global_cut_model,
                                    &root,
                                    options.tolerances.feasibility,
                                )?;
                            }
                            node.basis = None;
                            node.bound = [bound, pop_bound].into_iter().flatten().reduce(f64::max);
                            dive = Some(node);
                            tree_model = Some(extended);
                            separation_retry = Some((rounds - 1, Some(objective)));
                            result.backend.check_seconds += checks.elapsed().as_secs_f64();
                            continue;
                        }
                        Err(_) => cut_pool.extend_failures += 1,
                    }
                }
            }
            pool.pivots = budget.pivots;
            if let Some(trace) = &mut pool.trace {
                trace.checkpoint(
                    result.nodes,
                    budget.pivots,
                    diagnostic_frontier_bound(closed_bound, all_bounds, &open, Some(bound))
                        .map(|b| oriented(model, b)),
                    open.len() + 1,
                );
                if node.depth == 0 {
                    let fractional = (0..model.n())
                        .filter(|&j| {
                            model.kinds()[j].is_integral()
                                && (x[j] - x[j].round()).abs() > options.tolerances.integrality
                        })
                        .count();
                    trace.root_solution(
                        result.nodes,
                        budget.pivots,
                        model.objective_offset() + oriented(model, objective),
                        bound.map(|b| oriented(model, b)),
                        fractional,
                    );
                }
            }
            if settings.root_solution_diving && node.depth == 0 && root_solution.is_none() {
                root_solution = Some(x.clone());
            }
            if let Some(origin) = node.origin {
                pseudocosts.record(origin, objective);
            }
            let branch =
                branching_variable(model, node_bounds, &x, options, &pseudocosts, settings);
            if branch.is_some()
                && settings.incumbent_heuristic
                && (node.depth == 0 || !pool.upper.is_finite() || pool.rounding_trials_left > 0)
            {
                let found = heuristic(
                    model,
                    node_bounds,
                    &x,
                    options,
                    &mut result,
                    &mut pool,
                    &budget,
                )?;
                counters.heuristic_candidates += found;
                pool.rounding_trials_left = if found > 0 {
                    0
                } else {
                    pool.rounding_trials_left.saturating_sub(1)
                };
            }
            if branch.is_some()
                && settings.heuristic_effort > 0.
                && from_queue
                && !one_sided
                && (node.depth != 0
                    || !(settings.sweep_neighborhood_repair || settings.root_incumbent_improvement))
            {
                let interval = if settings.rins_interval == 0 {
                    16
                } else {
                    settings.rins_interval
                };
                let backoff = settings.submip_backoff || settings.heuristic_shared_work;
                let allowance = if settings.heuristic_shared_work {
                    submip::WorkCredit {
                        lp_pivots: root_work.lp_pivots.saturating_add(counters.node_lp_pivots),
                        heuristic_pivots: root_work
                            .heuristic_pivots
                            .saturating_add(submip_effort.pivots),
                    }
                    .remaining(settings.heuristic_effort)
                    .min(4096)
                } else {
                    submip_effort.allowance(settings.heuristic_effort, counters.node_lp_pivots)
                };
                // Schedule against an actual queue handoff. The first attempt
                // may run immediately and later attempts are budget spaced.
                let schedule_node = if backoff {
                    result.nodes.saturating_sub(submip_effort.nodes)
                } else {
                    result.nodes
                };
                let next = submip_effort.next_node;
                if schedule_node >= next && allowance >= 32 && budget.stop().is_none() {
                    submip_effort.next_node = schedule_node.saturating_add(interval);
                    let incumbent = result.candidate.as_deref();
                    let is_rens = incumbent.is_none();
                    let neighborhood = submip::neighborhood(model, &root, &x, incumbent);
                    if submip_effort.permits(&neighborhood) {
                        let local_nodes = settings
                            .node_limit
                            .map_or(128, |cap| cap.saturating_sub(result.nodes).min(128));
                        let before = budget.pivots;
                        let previous_incumbent = (pool.best, pool.upper);
                        if let Some(sub) = submip::solve(
                            neighborhood.data,
                            options,
                            &mut budget,
                            local_nodes,
                            Some(allowance),
                        ) {
                            submip_effort.calls += 1;
                            submip_effort.rens_calls += u64::from(is_rens);
                            submip_effort.nodes += sub.nodes;
                            result.nodes += sub.nodes;
                            submip_effort.pivots += budget.pivots - before;
                            pool.pivots = budget.pivots;
                            if let Some(point) = sub.candidate.filter(|x| {
                                check::evaluate(diagnostic_original, x, &options.tolerances)
                                    .is_ok_and(|e| e.feasible_candidate)
                            }) {
                                let source = if is_rens { "tree_rens" } else { "rins" };
                                consider(model, point, options, &mut result, &mut pool, source)?;
                            }
                            let improved = pool.best < previous_incumbent.0
                                || pool.upper < previous_incumbent.1;
                            submip_effort.found += u64::from(improved);
                            submip_effort.learn(improved, backoff.then_some(interval));
                        } else if settings.heuristic_shared_work {
                            submip_effort.learn(false, Some(interval));
                        }
                    }
                }
            }
            if branch.is_some()
                && settings.heuristic_effort == 0.
                && settings.rins_interval > 0
                && result.nodes % settings.rins_interval == 0
                && counters.rins_pivots <= budget.pivots / 20 + 10_000
            {
                if let Some(incumbent) = result.candidate.clone() {
                    let before = budget.pivots;
                    let allowed = if settings.full_heuristic_submip {
                        settings
                            .node_limit
                            .map_or(500, |n| n.saturating_sub(result.nodes).min(500))
                    } else {
                        500
                    };
                    if let Some(sub) =
                        rins(model, &root, &x, &incumbent, options, &mut budget, allowed)
                    {
                        if settings.full_heuristic_submip {
                            result.nodes += sub.nodes;
                        }
                        if settings.full_heuristic_submip || sub.candidate.is_some() {
                            counters.rins_nodes += sub.nodes;
                        }
                        if let Some(point) = sub.candidate {
                            let improves = check::evaluate(model, &point, &options.tolerances)
                                .is_ok_and(|e| {
                                    result.evaluation.as_ref().is_none_or(|old| {
                                        oriented(model, e.objective)
                                            < oriented(model, old.objective)
                                    })
                                });
                            if improves
                                && consider(model, point, options, &mut result, &mut pool, "rins")?
                            {
                                counters.rins_found += 1;
                            }
                        }
                    }
                    counters.rins_calls += 1;
                    counters.rins_pivots += budget.pivots - before;
                }
            }
            if node.depth == 0 {
                if let Some(trace) = &mut pool.pilot {
                    trace.skip = if branch.is_some() {
                        "disabled"
                    } else {
                        "integral_root"
                    };
                    trace.event(
                        "root_relaxation",
                        "search_root_lp",
                        (result.nodes, budget.pivots),
                        Some(model.objective_offset() + oriented(model, objective)),
                        bound.map(|b| oriented(model, b)),
                    );
                }
                if branch.is_some() && settings.root_random_rounds > 0 && budget.stop().is_none() {
                    let (candidate, trials) = primal_points::randomized_rounding(
                        model,
                        pool.original_model,
                        node_bounds,
                        &x,
                        &options.tolerances,
                        &budget,
                        settings.root_random_rounds,
                    );
                    let mut accepted = false;
                    if let Some(point) = candidate {
                        let first = !pool.best.is_finite();
                        accepted = consider(
                            model,
                            point,
                            options,
                            &mut result,
                            &mut pool,
                            "randomized_rounding",
                        )?;
                        if accepted && first {
                            pool.rounding_trials_left = 8;
                        }
                    }
                    result.backend.effective_options.extend([
                        ("diagnostics.root_random_rounds".into(), trials.to_string()),
                        (
                            "diagnostics.root_random_accepted".into(),
                            u64::from(accepted).to_string(),
                        ),
                    ]);
                }
                if branch.is_some()
                    && (settings.feasibility_jump
                        || settings.local_mip_effort != 0
                        || pool.pilot.is_some())
                {
                    jump_stats = root_local_search(
                        model,
                        (node_bounds, &x),
                        options,
                        &budget,
                        &mut result,
                        &mut pool,
                        &mut near,
                    )?;
                }
                if branch.is_some()
                    && (settings.sweep_neighborhood_repair || settings.root_incumbent_improvement)
                    && budget.stop().is_none()
                {
                    new_root_primal(
                        model,
                        node_bounds,
                        &x,
                        options,
                        &mut budget,
                        &mut result,
                        &mut pool,
                        near.take(),
                        root_work,
                        counters.node_lp_pivots,
                        &mut submip_effort,
                    )?;
                }
                if branch.is_some() && settings.fix_propagate_effort > 0 && budget.stop().is_none()
                {
                    let (point, stats) = fix_propagate::search(
                        model,
                        pool.original_model,
                        node_bounds,
                        &x,
                        &options.tolerances,
                        &budget,
                        clique_table.as_ref(),
                    );
                    let improved = match point {
                        Some(point) => consider(
                            model,
                            point,
                            options,
                            &mut result,
                            &mut pool,
                            "fix_propagate",
                        )?,
                        None => false,
                    };
                    result.backend.effective_options.extend(
                        [
                            ("trials", stats.trials),
                            ("backtracks", stats.backtracks),
                            ("terms", stats.terms),
                            ("improved", u64::from(improved)),
                        ]
                        .map(|(key, value)| {
                            (
                                format!("diagnostics.fix_propagate_{key}"),
                                value.to_string(),
                            )
                        }),
                    );
                }
            }
            if branch.is_some()
                && (node.depth == 0 || from_queue)
                && !one_sided
                && bound.is_none_or(|b| pool.classify(b).is_none())
                && options.threads == 1
                && settings.tree_threads == 1
                && stage6_primal.due(&result, node.depth == 0, &budget)
            {
                let attempt = stage6_primal.run(
                    model,
                    diagnostic_original,
                    lp,
                    node_bounds,
                    &x,
                    options,
                    &mut budget,
                    &mut result,
                    clique_table.as_ref(),
                );
                pool.pivots = budget.pivots;
                if let Some(point) = attempt.candidate {
                    stage6_point_adopted = consider(
                        diagnostic_original,
                        point,
                        options,
                        &mut result,
                        &mut pool,
                        stage6_primal::SOURCE,
                    )?;
                }
            }
            certify(
                model,
                options,
                diagnostic_frontier_bound(closed_bound, all_bounds, &open, Some(bound)),
                &keep,
                &mut certifier,
                &mut pool,
                &mut result,
                &mut budget,
            )?;
            if settings.root_incumbent_rounds > 0
                && settings.root_incumbent_fixing
                && node.depth == 0
                && !rearmed_incumbent_root
                && pool.search_upper() < initial_root_upper
                && bound.is_none_or(|b| pool.classify(b).is_none())
            {
                rearmed_incumbent_root = true;
                incumbent_root_bound = root_incumbent::run(
                    diagnostic_original,
                    options,
                    &mut result,
                    &mut pool,
                    &mut budget,
                    &mut incumbent_root,
                )?;
                known_bound = known_bound
                    .into_iter()
                    .chain(incumbent_root_bound)
                    .reduce(f64::max);
                bound = bound.into_iter().chain(known_bound).reduce(f64::max);
            }
            if let Some(separator) = pair_domain.as_mut().filter(|_| {
                branch.is_some()
                    && node.depth < settings.choice_local_depth
                    && !bound.is_some_and(|b| b >= pool.upper)
                    && budget.stop().is_none()
            }) {
                let local = separator.shallow_bound(model, node_bounds, (lp, &x), &mut budget)?;
                counters.choice_local_rounds += local.rounds;
                counters.choice_local_cuts += local.cuts;
                if let Some(local_bound) = local.bound {
                    bound = Some(bound.map_or(local_bound, |b| b.max(local_bound)));
                    if local_bound >= pool.upper {
                        counters.choice_local_prunes += 1;
                    }
                }
            }
            if let Some(b) = bound.filter(|_| (refit_limit > 0 || tree_restart) && node.depth == 0)
            {
                root_refit = Some(RootRefit {
                    duals: duals.clone(),
                    basis: tree_restart.then(|| Arc::new(lp.snapshot())),
                    last_upper: pool.upper,
                    min_gain: if pool.upper.is_finite() {
                        settings.root_refit_fraction * (pool.upper - b).max(0.)
                    } else {
                        0.
                    },
                });
            }
            if settings.retained_root_fixing
                && (!one_sided || settings.one_sided_root_fixing)
                && node.depth == 0
                && retained_root.is_none()
                && branch.is_some()
                && budget.stop().is_none()
            {
                retained_root = Some(root_fix::RetainedBounds::prepare(
                    model, &root, &x, &duals, &budget,
                )?);
            }
            if pool.numerical_settings.is_some() {
                if let Some(limit) = budget.stop() {
                    node.bound = bound.or(pop_bound);
                    serial += 1;
                    queue(
                        &mut open,
                        node.bound.unwrap_or(f64::NEG_INFINITY),
                        serial,
                        node,
                    );
                    status = limit;
                    break;
                }
            }
            let mut stop_after_root = false;
            if node.depth == 0 && branch.is_some() {
                if let Some(trace) = &mut pool.pilot {
                    trace.root_end((result.nodes, budget.pivots));
                    stop_after_root = trace.controls.stop_at_root;
                }
            }
            if stop_after_root
                || ((!one_sided || pool.upper.is_finite())
                    && gap_reached(
                        settings,
                        model,
                        &pool,
                        &result,
                        diagnostic_frontier_bound(closed_bound, all_bounds, &open, Some(bound)),
                    ))
            {
                node.bound = bound;
                serial += 1;
                queue(&mut open, bound.unwrap_or(f64::NEG_INFINITY), serial, node);
                status = if stop_after_root {
                    Status::Unknown
                } else {
                    Status::GapLimit
                };
                break;
            }
            // With mixed_lattice_pruning, a mixed model whose objective is
            // integral on every feasible point prunes on the lattice-rounded
            // node bound; queue priorities keep the raw bound.
            let prune_bound = if mixed_lattice {
                bound.map(incumbent::lattice_ceil)
            } else {
                bound
            };
            let plateau = plateau_tolerance > 0.
                && prune_bound.is_some_and(|b| plateau_gap(b, pool.upper, plateau_tolerance));
            if let Some(b) = prune_bound.filter(|&b| pool.prune(b).is_some() || plateau) {
                let numerical = pool.classify(b) == Some(PruneScope::Numerical);
                #[cfg(feature = "decision-capture")]
                if !plateau && !one_sided && !numerical && decision_capture::enabled() {
                    decision_capture::write(
                        "cutoff",
                        format!(
                            "\"path\":\"after_lp\",\"lattice\":{},\"bound\":{},{},\"proofs\":[{{\"source\":\"after_lp\",\"box\":{},\"bound\":{},\"row_duals\":{}}}]",
                            tree_lattice || mixed_lattice,
                            decision_capture::hex(b),
                            decision_capture::context(
                                result.nodes,
                                node.depth,
                                node_bounds,
                                pool.upper,
                                pool.certified.as_ref().map(|(x, _)| x.as_slice()),
                                model,
                            ),
                            decision_capture::boxed(node_bounds),
                            decision_capture::hex(lp_bound.unwrap_or(f64::NEG_INFINITY)),
                            decision_capture::floats(&duals.row_duals),
                        ),
                    );
                }
                if !plateau
                    && !numerical
                    && settings.proof_conflict_limit > 0
                    && result.nodes % 16 == 0
                {
                    conflicts.learn(model, &root, node_bounds, &duals, pool.upper, &budget)?;
                }
                if let Some(trace) = &mut pool.trace {
                    trace.bound_prune(false, result.nodes, budget.pivots);
                }
                if plateau {
                    plateau_bound = plateau_bound.min(b);
                    counters.plateau_prunes += 1;
                }
                closed_bound = closed_bound.min(b);
                counters.pruned_nodes += 1;
                result.backend.check_seconds += checks.elapsed().as_secs_f64();
                continue;
            }
            if let Some(separator) = tree_separator.as_mut().filter(|_| {
                branch.is_some()
                    && node.depth >= 4
                    && counters.choice_tree_cuts < settings.choice_tree_cut_limit
                    && result.nodes % settings.choice_tree_cut_interval == 0
                    && budget.stop().is_none()
            }) {
                let mut cuts = separator.separate(&x, &budget);
                cuts.truncate((settings.choice_tree_cut_limit - counters.choice_tree_cuts).min(8));
                if !cuts.is_empty() {
                    let mut extended = model.clone();
                    certified_cuts::append(&mut extended, &cuts)?;
                    if let Ok(mut added) = lp.extend_rows(&extended, model.m()) {
                        added.set_bounds(&node_bounds.lower, &node_bounds.upper)?;
                        *lp = added;
                        keep.resize(extended.m(), true);
                        if let Some(refit) = &mut root_refit {
                            refit.duals.row_duals.resize(extended.m(), 0.);
                        }
                        counters.choice_tree_cuts += cuts.len();
                        certifier.lp = None;
                        node.basis = None;
                        node.bound = bound;
                        dive = Some(node);
                        tree_model = Some(extended);
                        continue;
                    }
                }
            }
            let reliable = settings.stage5_branching
                || settings.reliability_branching
                || settings.scalable_branching;
            let probe_requested = reliable || settings.strong_branching;
            let probe_degeneracy = if settings.adaptive_branching
                && branch.is_some()
                && probe_requested
                && node.depth <= 8
            {
                lp.branching_degeneracy()
            } else {
                1.
            };
            counters.adaptive_probe_skips += u64::from(probe_degeneracy >= 10.);
            let mut probe_seconds = 0.;
            let mut probe_bounds = Vec::new();
            let probe_allowed = branch.is_some() && probe_requested && {
                let in_scope =
                    (reliable && node.depth <= 8 && probe_count_available(settings, &counters))
                        || (node.depth == 0 && settings.strong_branching);
                let size_allowed = reliable || eligible_strong_branching(model);
                let denied = [
                    settings.root_only,
                    probe_degeneracy >= 10.,
                    !in_scope,
                    !settings.node_reoptimization,
                    !size_allowed,
                ];
                if let Some(reason) = denied.iter().position(|&blocked| blocked) {
                    if settings.mip_diagnostics {
                        counters.probe_gate_skips[reason] += 1;
                    }
                    false
                } else {
                    true
                }
            };
            let branch = if probe_allowed {
                let probe_started = Instant::now();
                let chosen = strong_branch(
                    model,
                    node_bounds,
                    &x,
                    objective,
                    options,
                    lp,
                    &mut pseudocosts,
                    &mut budget,
                    &mut result.nodes,
                    &mut counters,
                    probe_structure.as_deref(),
                    &mut probe_bounds,
                    one_sided.then_some(node.depth),
                    probe_degeneracy,
                )?;
                probe_seconds = probe_started.elapsed().as_secs_f64();
                result.backend.solve_seconds += probe_seconds;
                probe_bounds
                    .iter()
                    .max_by_key(|(_, sides)| {
                        sides
                            .iter()
                            .filter(|b| b.is_some_and(|v| v >= pool.upper))
                            .count()
                    })
                    .filter(|(_, sides)| sides.iter().any(|b| b.is_some_and(|v| v >= pool.upper)))
                    .map(|(j, _)| *j)
                    .or(chosen)
                    .or(branch)
            } else {
                branch
            };
            if let Some(j) = branch {
                if counters.branch_events.len() < settings.branch_trace_limit {
                    let mut columns = vec![j];
                    columns.extend(
                        (0..model.n())
                            .filter(|&k| {
                                k != j
                                    && model.kinds()[k].is_integral()
                                    && (x[k] - x[k].round()).abs() > options.tolerances.integrality
                            })
                            .take(15),
                    );
                    // JSON has no infinities: non-finite values become null.
                    let number = |v: f64| {
                        if v.is_finite() {
                            v.to_string()
                        } else {
                            "null".into()
                        }
                    };
                    let candidates = columns
                        .iter()
                        .map(|&k| {
                            format!(
                                "{{\"column\":{k},\"value\":{},\"down_sum\":{},\"up_sum\":{},\"down_count\":{},\"up_count\":{},\"down_estimate\":{},\"up_estimate\":{}}}",
                                number(x[k]),
                                number(pseudocosts.sum[k][0]),
                                number(pseudocosts.sum[k][1]),
                                pseudocosts.count[k][0],
                                pseudocosts.count[k][1],
                                number(pseudocosts.estimate(k, false)),
                                number(pseudocosts.estimate(k, true))
                            )
                        })
                        .collect::<Vec<_>>()
                        .join(",");
                    counters.branch_events.push(format!(
                        "{{\"node\":{},\"chosen\":{j},\"candidates\":[{candidates}]}}",
                        result.nodes
                    ));
                }
                let limit = if tree_lattice {
                    16
                } else {
                    settings.mixed_fix_trials.min(128)
                };
                let fix_depth = if tree_lattice {
                    8
                } else {
                    settings.mixed_fix_depth
                };
                let search_upper = pool.search_upper();
                let fixings_before = pool.numerical_stats.fixings;
                let fixes = if settings.reduced_cost_fixing
                    && limit > 0
                    && (fix_depth == 0 || node.depth <= fix_depth)
                {
                    let (fixes, tests) = reduced_cost_fixes(
                        model,
                        node_bounds,
                        &x,
                        &duals,
                        (search_upper, bound),
                        limit,
                        &budget,
                    )?;
                    if !tree_lattice {
                        counters.mixed_fix_tests += tests;
                    }
                    fixes
                } else {
                    Vec::new()
                };
                let mut child_parent = node.branch.clone();
                #[cfg(feature = "decision-capture")]
                let rc_applied = fixes.len();
                if !fixes.is_empty() {
                    // The independent opposite-face proof bounds the removed
                    // region even if the objective target itself is numerical.
                    closed_bound = closed_bound.min(search_upper);
                    if search_upper < pool.upper {
                        pool.numerical_stats.fixings += fixes.len() as u64;
                    }
                    counters.reduced_cost_fixings += fixes.len() as u64;
                    for (column, value) in fixes {
                        child_parent = Some(Arc::new(Branch {
                            parent: child_parent,
                            j: column,
                            lower: value,
                            upper: value,
                        }));
                    }
                }
                for &(k, sides) in probe_bounds.iter().filter(|(k, _)| *k != j) {
                    let [down, up] = sides;
                    if let Some(b) = down.filter(|&b| pool.classify(b).is_some()) {
                        closed_bound = closed_bound.min(b);
                        counters.probe_proof_fixings += 1;
                        pool.numerical_stats.fixings +=
                            u64::from(pool.classify(b) == Some(PruneScope::Numerical));
                        child_parent = Some(Arc::new(Branch {
                            parent: child_parent,
                            j: k,
                            lower: x[k].ceil(),
                            upper: node_bounds.upper[k],
                        }));
                    } else if let Some(b) = up.filter(|&b| pool.classify(b).is_some()) {
                        closed_bound = closed_bound.min(b);
                        counters.probe_proof_fixings += 1;
                        pool.numerical_stats.fixings +=
                            u64::from(pool.classify(b) == Some(PruneScope::Numerical));
                        child_parent = Some(Arc::new(Branch {
                            parent: child_parent,
                            j: k,
                            lower: node_bounds.lower[k],
                            upper: x[k].floor(),
                        }));
                    }
                }
                let _ = fixings_before;
                #[cfg(feature = "decision-capture")]
                let applied = {
                    let mut chain = Vec::new();
                    let mut current = child_parent.clone();
                    while let Some(b) = current {
                        if node.branch.as_ref().is_some_and(|nb| Arc::ptr_eq(nb, &b)) {
                            break;
                        }
                        chain.push(format!(
                            "{{\"j\":{},\"lower\":{},\"upper\":{}}}",
                            b.j,
                            decision_capture::hex(b.lower),
                            decision_capture::hex(b.upper)
                        ));
                        current = b.parent.clone();
                    }
                    chain.reverse();
                    format!("[{}]", chain.join(","))
                };
                #[cfg(feature = "decision-capture")]
                if decision_capture::enabled()
                    && applied != "[]"
                    && pool.numerical_stats.fixings == fixings_before
                {
                    let upper = pool.upper;
                    decision_capture::write(
                        "fixings",
                        format!(
                            "\"reduced_cost_count\":{rc_applied},\"applied\":{applied},{},\"proofs\":{}",
                            decision_capture::context(
                                result.nodes,
                                node.depth,
                                node_bounds,
                                pool.upper,
                                pool.certified.as_ref().map(|(x, _)| x.as_slice()),
                                model,
                            ),
                            decision_capture::pending_json(|p| {
                                p.source == "reduced_cost"
                                    || (p.source == "probe" && p.bound >= upper)
                            }),
                        ),
                    );
                }
                let sides = probe_bounds
                    .iter()
                    .find(|(k, _)| *k == j)
                    .map_or([None; 2], |(_, v)| *v);
                let (l, u) = (node_bounds.lower[j], node_bounds.upper[j]);
                let (floor, ceil) = (x[j].floor(), x[j].ceil());
                // HiGHS's best estimate (`computeBestEstimate`): the LP value
                // plus, per fractional integer, the cheaper pseudocost side.
                let estimate = (settings.node_selection == "hybrid").then(|| {
                    objective
                        + oriented(model, model.objective_offset())
                        + (0..model.n())
                            .filter(|&k| {
                                model.kinds()[k].is_integral()
                                    && (x[k] - x[k].round()).abs() > options.tolerances.integrality
                            })
                            .map(|k| {
                                let down = pseudocosts.estimate(k, false) * (x[k] - x[k].floor());
                                let up = pseudocosts.estimate(k, true) * (x[k].ceil() - x[k]);
                                down.min(up)
                            })
                            .sum::<f64>()
                });
                let mut child = |lower: f64, upper: f64, up: bool| {
                    let child_bound = match (bound, sides[usize::from(up)]) {
                        (Some(a), Some(b)) => Some(a.max(b)),
                        (a, b) => a.or(b),
                    };
                    if let Some(b) = child_bound.filter(|&b| pool.prune(b).is_some()) {
                        #[cfg(feature = "decision-capture")]
                        if pool.classify(b) == Some(PruneScope::Certified)
                            && decision_capture::enabled()
                        {
                            let side = if up { "up" } else { "down" };
                            decision_capture::write(
                                "probe_prune",
                                format!(
                                    "\"j\":{j},\"side\":\"{side}\",\"child_lower\":{},\"child_upper\":{},\"applied\":{applied},\"bound\":{},\"node_bound\":{},{},\"proofs\":{}",
                                    decision_capture::hex(lower),
                                    decision_capture::hex(upper),
                                    decision_capture::hex(b),
                                    bound.map_or_else(|| "null".into(), decision_capture::hex),
                                    decision_capture::context(
                                        result.nodes,
                                        node.depth,
                                        node_bounds,
                                        pool.upper,
                                        pool.certified.as_ref().map(|(x, _)| x.as_slice()),
                                        model,
                                    ),
                                    decision_capture::pending_json(|p| {
                                        p.source == "probe"
                                            && p.j == Some(j)
                                            && p.side == Some(side)
                                    }),
                                ),
                            );
                        }
                        closed_bound = closed_bound.min(b);
                        counters.probe_proof_prunes += 1;
                        return None;
                    }
                    (lower <= upper).then(|| Node {
                        branch: Some(Arc::new(Branch {
                            parent: child_parent.clone(),
                            j,
                            lower,
                            upper,
                        })),
                        depth: node.depth + 1,
                        bound: child_bound,
                        basis: None,
                        estimate,
                        origin: Some(Origin {
                            j,
                            up,
                            distance: if up { ceil - x[j] } else { x[j] - floor },
                            parent_objective: objective,
                        }),
                    })
                };
                let (down, up) = (child(l, u.min(floor), false), child(l.max(ceil), u, true));
                #[cfg(feature = "structure-trace")]
                if down.is_some() || up.is_some() {
                    cvrp_trace::emit(cvrp_trace::Event::Branch {
                        column: j,
                        nodes: result.nodes,
                        pivots: budget.pivots,
                    });
                }
                let prefer_up = if let Some(root) = &root_solution {
                    root[j] >= floor + 0.5
                } else if settings.estimated_diving {
                    let up_gain = pseudocosts.estimate(j, true) * (ceil - x[j]);
                    let down_gain = pseudocosts.estimate(j, false) * (x[j] - floor);
                    up_gain < down_gain || (up_gain == down_gain && x[j] - floor >= 0.5)
                } else {
                    x[j] - floor >= 0.5
                };
                // Dive into the child nearer to the LP value, which starts
                // from the unchanged factorized basis; the other waits.
                let (next, other) = if prefer_up { (up, down) } else { (down, up) };
                let mut sibling_basis = None;
                if let Some(mut other) = other {
                    let size = lp.snapshot_bytes();
                    if settings.node_reoptimization
                        && snapshot_bytes + size <= SNAPSHOT_BUDGET_BYTES
                    {
                        let basis = Arc::new(lp.snapshot_for_branch());
                        sibling_basis = Some(Arc::clone(&basis));
                        other.basis = Some(basis);
                        snapshot_bytes += size;
                    }
                    serial += 1;
                    queue(
                        &mut open,
                        other.bound.unwrap_or(f64::NEG_INFINITY),
                        serial,
                        other,
                    );
                }
                match next {
                    // A bounded dive returns to the best-bound queue.
                    Some(mut next)
                        if settings.dive_node_limit > 0
                            && consecutive_dive >= settings.dive_node_limit =>
                    {
                        let size = lp.snapshot_bytes();
                        if settings.node_reoptimization
                            && snapshot_bytes + size <= SNAPSHOT_BUDGET_BYTES
                        {
                            // Both siblings were generated from the same LP.
                            // Charge each queued reference to keep budget accounting local.
                            next.basis =
                                Some(sibling_basis.unwrap_or_else(|| Arc::new(lp.snapshot())));
                            snapshot_bytes += size;
                        }
                        serial += 1;
                        queue(
                            &mut open,
                            next.bound.unwrap_or(f64::NEG_INFINITY),
                            serial,
                            next,
                        );
                    }
                    next => dive = next,
                }
            } else {
                pool.pivots = budget.pivots;
                if let Some(trace) = &mut pool.trace {
                    trace.integral_leaves += 1;
                }
                let mut point = x;
                for (j, v) in point.iter_mut().enumerate() {
                    if model.kinds()[j].is_integral() {
                        *v = v.round();
                    }
                }
                let accepted_point = consider(
                    model,
                    point,
                    options,
                    &mut result,
                    &mut pool,
                    "integral_leaf",
                )?;
                if accepted_point
                    && (one_sided
                        || (pool.numerical_settings.is_some()
                            && bound.is_none_or(|b| pool.classify(b).is_none())))
                {
                    certify(
                        model,
                        options,
                        diagnostic_frontier_bound(closed_bound, all_bounds, &open, Some(bound)),
                        &keep,
                        &mut certifier,
                        &mut pool,
                        &mut result,
                        &mut budget,
                    )?;
                }
                let certified_close = |upper: f64| {
                    upper.is_finite()
                        && bound.is_some_and(|b| {
                            upper - b <= settings.dual_tolerance * (1. + upper.abs())
                        })
                };
                let leaf_needs_proof = pool.numerical_settings.is_some()
                    && bound.is_none_or(|b| pool.classify(b).is_none());
                if !accepted_point
                    || (one_sided && !certified_close(pool.upper))
                    || leaf_needs_proof
                {
                    if !settings.repair_integral_leaves {
                        if leaf_needs_proof {
                            unresolved_leaf =
                                unresolved_leaf.min(bound.unwrap_or(f64::NEG_INFINITY));
                            if let Some(b) = bound {
                                closed_bound = closed_bound.min(b);
                            } else {
                                all_bounds = false;
                            }
                            counters.leaf_open += 1;
                            continue;
                        }
                        status = Status::NumericalFailure;
                        failure_site = Some("integral_leaf_rejected");
                        if one_sided {
                            if let Some(b) = bound {
                                closed_bound = closed_bound.min(b);
                            } else {
                                all_bounds = false;
                            }
                        } else {
                            all_bounds = false;
                        }
                        break;
                    }
                    let mut assignment = lp.point();
                    for (j, value) in assignment.iter_mut().enumerate() {
                        if model.kinds()[j].is_integral() {
                            *value = value.round();
                        }
                    }
                    counters.leaf_repair_attempts += 1;
                    let repaired =
                        if (!accepted_point || leaf_needs_proof) && budget.stop().is_none() {
                            repair_leaf(
                                model,
                                pool.original_model,
                                node_bounds,
                                &assignment,
                                &keep,
                                options,
                                &mut budget,
                            )?
                        } else {
                            None
                        };
                    // A checked repair is an incumbent even when it does not
                    // close the leaf; the leaf is then split as below.
                    let mut closed_by_repair = false;
                    if let Some(point) = repaired {
                        let objective = oriented(
                            model,
                            model.objective_offset()
                                + model
                                    .objective()
                                    .iter()
                                    .zip(&point)
                                    .map(|(c, v)| c * v)
                                    .sum::<f64>(),
                        );
                        let closes = bound.is_some_and(|b| {
                            objective - b <= settings.dual_tolerance * (1. + objective.abs())
                        });
                        let accepted_repair = consider(
                            model,
                            point,
                            options,
                            &mut result,
                            &mut pool,
                            "repaired_leaf",
                        )?;
                        if one_sided && accepted_repair {
                            certify(
                                model,
                                options,
                                diagnostic_frontier_bound(
                                    closed_bound,
                                    all_bounds,
                                    &open,
                                    Some(bound),
                                ),
                                &keep,
                                &mut certifier,
                                &mut pool,
                                &mut result,
                                &mut budget,
                            )?;
                        }
                        if accepted_repair
                            && (if pool.numerical_settings.is_some() {
                                bound.is_some_and(|b| pool.classify(b).is_some())
                            } else if one_sided {
                                certified_close(pool.upper)
                            } else {
                                closes
                            })
                        {
                            counters.leaf_repaired += 1;
                            closed_by_repair = true;
                        }
                    }
                    if closed_by_repair {
                        // Falls through to certification and closes the leaf.
                    } else if let Some((j, split)) =
                        integral_resplit(model, node_bounds, &assignment)
                    {
                        let (down, up) = split_integral_box(&node, node_bounds, j, split, bound);
                        serial += 1;
                        queue(&mut open, bound.unwrap_or(f64::NEG_INFINITY), serial, down);
                        dive = Some(up);
                        counters.leaf_resplits += 1;
                        continue;
                    } else {
                        // An original LP on this entire fixed-integer box
                        // can strengthen the remaining regional certificate.
                        // A heuristic restricted assignment cannot do that.
                        if pool.numerical.is_some() && counters.original_fixed_leaf_rechecks < 16 {
                            if let Some(fixed) =
                                fixed_integer_region(pool.original_model, node_bounds)
                            {
                                counters.original_fixed_leaf_rechecks += 1;
                                let original = pool.original_model;
                                let checked_face = solve_continuous_face(
                                    original,
                                    &fixed,
                                    &vec![true; original.m()],
                                    options,
                                    &mut budget,
                                    384,
                                )?;
                                if let Some(limit) = budget.stop() {
                                    node.bound =
                                        bound.into_iter().chain(pop_bound).reduce(f64::max);
                                    serial += 1;
                                    queue(
                                        &mut open,
                                        node.bound.unwrap_or(f64::NEG_INFINITY),
                                        serial,
                                        node,
                                    );
                                    status = limit;
                                    break;
                                }
                                if let Some(lp) = checked_face {
                                    if let Some(proven) = node_dual_bound(
                                        original,
                                        &fixed,
                                        &lp.duals(original),
                                        false,
                                    )? {
                                        let lower = bound.map_or(proven, |old| old.max(proven));
                                        bound = Some(lower);
                                        if pool.prune(lower).is_some() {
                                            closed_bound = closed_bound.min(lower);
                                            counters.original_fixed_leaf_closures += 1;
                                            continue;
                                        }
                                    }
                                }
                            }
                        }
                        let residual = bound.unwrap_or(f64::NEG_INFINITY);
                        unresolved_leaf = unresolved_leaf.min(residual);
                        if let Some(b) = bound {
                            closed_bound = closed_bound.min(b);
                        } else {
                            all_bounds = false;
                        }
                        counters.leaf_open += 1;
                        continue;
                    }
                }
                if pool.numerical_settings.is_some() {
                    if let Some(b) = bound {
                        pool.prune(b);
                    }
                }
                pool.rounding_trials_left = 0;
                certify(
                    model,
                    options,
                    diagnostic_frontier_bound(closed_bound, all_bounds, &open, Some(bound)),
                    &keep,
                    &mut certifier,
                    &mut pool,
                    &mut result,
                    &mut budget,
                )?;
                if let Some(b) = bound {
                    closed_bound = closed_bound.min(b);
                } else {
                    all_bounds = false;
                }
            }
            result.backend.check_seconds +=
                (checks.elapsed().as_secs_f64() - probe_seconds).max(0.);
        }
        if model.is_mip() && status != Status::Unbounded {
            if status == Status::Optimal && unresolved_leaf < pool.search_upper() {
                status = if one_sided {
                    budget.stop().unwrap_or(Status::NumericalFailure)
                } else {
                    Status::NumericalFailure
                };
                failure_site = Some(if one_sided {
                    "one_sided_unresolved_node_or_leaf"
                } else {
                    "unresolved_leaf_below_incumbent"
                });
            }
            if status == Status::Optimal
                && unresolved_leaf.is_finite()
                && pool.classify(unresolved_leaf) == Some(PruneScope::Numerical)
            {
                pool.numerical_stats.prunes += 1;
            }
            if let Some(trace) = &mut pool.trace {
                trace.finish_frontier(
                    open.values()
                        .map(|n| n.bound)
                        .chain(dive.iter().map(|n| n.bound)),
                    closed_bound,
                    all_bounds,
                    unresolved_leaf,
                    pool.upper,
                );
            }
            for o in open.values().chain(dive.as_ref()) {
                if let Some(b) = o.bound {
                    closed_bound = closed_bound.min(b);
                } else {
                    all_bounds = false;
                }
            }
            let frontier_bound = (all_bounds && closed_bound.is_finite()).then_some(closed_bound);
            let restart_bound = (counters.tree_restarts > 0)
                .then_some(known_bound)
                .flatten();
            if let Some(bound) = [frontier_bound, restart_bound, incumbent_root_bound]
                .into_iter()
                .flatten()
                .reduce(f64::max)
            {
                let bound = if lattice && pool.numerical_settings.is_some() {
                    cutoff_policy::preserve_lattice_bound(bound)
                } else if lattice {
                    incumbent::lattice_ceil(bound)
                } else {
                    bound
                };
                result.best_bound = Some(oriented(model, bound));
            }
            if status == Status::Optimal && result.candidate.is_none() {
                status = Status::Infeasible;
            }
            if status == Status::Optimal && plateau_bound < pool.upper {
                let display = result.best_bound.map(|b| oriented(model, b));
                if display.is_none_or(|b| b < pool.upper) {
                    status = Status::Unknown;
                    if display.is_some_and(|b| plateau_gap(b, pool.upper, plateau_tolerance)) {
                        if let Some((point, evaluation)) = &pool.certified {
                            result.candidate = Some(point.clone());
                            result.evaluation = Some(evaluation.clone());
                            let gap = pool.upper - display.unwrap_or(f64::NEG_INFINITY);
                            status = if gap.is_finite()
                                && gap <= settings.dual_tolerance * (1. + pool.upper.abs())
                            {
                                Status::Optimal
                            } else {
                                Status::GapLimit
                            };
                        }
                    }
                }
            }
        }
        if one_sided {
            certificates.report(&mut result.backend, diagnostic_original, model);
        }
        if status == Status::GapLimit && pool.numerical_settings.is_some() {
            let candidate = pool
                .numerical
                .as_ref()
                .map(|n| (&n.point, &n.evaluation))
                .or_else(|| {
                    pool.certified
                        .as_ref()
                        .map(|(point, evaluation)| (point, evaluation))
                });
            if let Some((point, evaluation)) = candidate {
                result.candidate = Some(point.clone());
                result.evaluation = Some(evaluation.clone());
            }
        }
        if status == Status::Optimal && pool.numerical_settings.is_some() {
            // Any reported optimum must come from the qualified/verified
            // candidate that can support the closure, not a better-looking
            // tolerance-only incumbent observed along the way.
            let certified = pool.certified.as_ref().map(|(x, e)| (x, e, pool.upper));
            let numerical = pool
                .numerical
                .as_ref()
                .map(|n| (&n.point, &n.evaluation, n.upper));
            let selected = match (certified, numerical) {
                (Some(c), Some(n)) => Some(if c.2 <= n.2 { c } else { n }),
                (c, n) => c.or(n),
            };
            let allowance = cutoff_policy::objective_margin(pool.original_model, options);
            if let (Some((point, evaluation, upper)), Some(bound)) =
                (selected, result.best_bound.map(|b| oriented(model, b)))
            {
                let value = oriented(model, evaluation.objective);
                if bound - value > allowance {
                    status = Status::NumericalFailure;
                    failure_site = Some("numerical_cutoff_frontier_contradiction");
                } else if bound < upper {
                    status = Status::NumericalFailure;
                    failure_site = Some("numerical_cutoff_uncovered_frontier");
                } else {
                    result.candidate = Some(point.clone());
                    result.evaluation = Some(evaluation.clone());
                }
            } else {
                status = Status::NumericalFailure;
                failure_site = Some("numerical_cutoff_no_verified_incumbent_or_frontier");
            }
        }
        if status == Status::Optimal {
            if stage6_point_adopted && pool.numerical_settings.is_none() {
                if let (Some(raw_point), Some((witness, _))) = (&result.candidate, &pool.certified)
                {
                    let original = pool.original_model;
                    let margin = cutoff_policy::objective_margin(original, options);
                    let raw = check::evaluate(original, raw_point, &options.tolerances)?;
                    let checked = check::evaluate(original, witness, &options.tolerances)?;
                    if root::original_residual_issue(original, raw_point, &raw, options, margin)
                        && checked.feasible_candidate
                        && !root::original_residual_issue(
                            original, witness, &checked, options, margin,
                        )
                    {
                        result.candidate = Some(witness.clone());
                        result.evaluation = Some(checked);
                        result.backend.effective_options.push((
                            "diagnostics.stage6_rens.returned_certified_incumbent".into(),
                            "true".into(),
                        ));
                    }
                }
            }
            if one_sided {
                if let Some((point, evaluation)) = pool.certified.take() {
                    result.candidate = Some(point);
                    result.evaluation = Some(evaluation);
                }
            }
            if let (Some(e), Some(b)) = (&result.evaluation, result.best_bound) {
                let gap = oriented(model, e.objective) - oriented(model, b);
                if gap < -settings.dual_tolerance * (1.0 + e.objective.abs()) {
                    if let Some((x, e)) = pool.certified {
                        let gap = oriented(model, e.objective) - oriented(model, b);
                        if gap >= -settings.dual_tolerance * (1.0 + e.objective.abs()) {
                            result.candidate = Some(x);
                            result.evaluation = Some(e);
                        } else {
                            status = Status::NumericalFailure;
                            failure_site = Some("incumbent_below_bound");
                        }
                    } else {
                        status = Status::NumericalFailure;
                        failure_site = Some("incumbent_below_bound");
                    }
                }
            }
        }
        if status == Status::Optimal
            && model.is_mip()
            && result.candidate.as_ref().is_some_and(|point| {
                parallel_rows::weak_equality_residual(
                    pool.original_model,
                    point,
                    options.tolerances.feasibility,
                )
            })
        {
            status = Status::NumericalFailure;
            failure_site = Some("ill_conditioned_original_equalities");
        }
        if settings.incumbent_policy == IncumbentPolicy::Numerical && one_sided {
            result
                .backend
                .effective_options
                .retain(|(key, _)| key != "incumbent_policy");
            result.backend.effective_options.extend([
                ("incumbent_policy".into(), "certified".into()),
                (
                    "diagnostics.incumbent.requested_policy".into(),
                    "numerical".into(),
                ),
                (
                    "diagnostics.incumbent.policy_fallback".into(),
                    "one_sided_certificate_route".into(),
                ),
            ]);
        }
        if settings.incumbent_policy == IncumbentPolicy::Numerical && model.is_mip() {
            let numerical = pool.numerical.as_ref();
            let stats = &pool.numerical_stats;
            let original = |v: f64| {
                if v.is_finite() {
                    oriented(model, v).to_string()
                } else {
                    "none".into()
                }
            };
            let close_reason = match status {
                Status::Optimal if stats.prunes > 0 || stats.fixings > 0 => {
                    "numerical_cutoff_frontier_exhausted"
                }
                Status::Optimal => "frontier_exhausted",
                Status::NumericalFailure => failure_site.unwrap_or("numerical_failure"),
                _ => status.as_str(),
            };
            result.backend.effective_options.extend(
                [
                    (
                        "cutoff_scope",
                        if numerical.is_some_and(|n| n.upper < pool.upper) {
                            "numerical".into()
                        } else if pool.upper.is_finite() {
                            "certified".into()
                        } else {
                            "none".into()
                        },
                    ),
                    (
                        "numerical_cutoff",
                        original(numerical.map_or(f64::INFINITY, |n| n.upper)),
                    ),
                    ("certified_cutoff", original(pool.upper)),
                    (
                        "optimality_limit",
                        original(numerical.map_or(f64::INFINITY, |n| n.optimality_limit)),
                    ),
                    ("numerical_prunes", stats.prunes.to_string()),
                    ("numerical_fixings", stats.fixings.to_string()),
                    ("eligible_regions", stats.eligible_regions.to_string()),
                    ("cutoff_updates", stats.updates.to_string()),
                    ("last_update_node", stats.last_node.to_string()),
                    ("last_update_pivot", stats.last_pivot.to_string()),
                    ("last_update_seconds", stats.last_seconds.to_string()),
                    (
                        "original_candidate_rejections",
                        stats.original_rejections.to_string(),
                    ),
                    (
                        "qualification_rejections",
                        stats
                            .qualification_rejections
                            .iter()
                            .sum::<u64>()
                            .to_string(),
                    ),
                    (
                        "qualification_rejections_by_reason",
                        format!("{:?}", stats.qualification_rejections),
                    ),
                    (
                        "polish_attempts",
                        certifier.polished_assignments.len().to_string(),
                    ),
                    ("polish_pivots", certifier.polish_pivots.to_string()),
                    (
                        "polish_cutoff_updates",
                        certifier.polish_cutoffs.to_string(),
                    ),
                    (
                        "correction_attempts",
                        certifier.correction_attempts.to_string(),
                    ),
                    (
                        "correction_successes",
                        certifier.correction_successes.to_string(),
                    ),
                    ("correction_work", certifier.correction_work.to_string()),
                    (
                        "correction_outcome",
                        certifier.correction_outcome.as_str().into(),
                    ),
                    (
                        "correction_seconds",
                        certifier.correction_seconds.to_string(),
                    ),
                    ("polish_seconds", certifier.polish_seconds.to_string()),
                    (
                        "near_frontier_polishes",
                        certifier.near_frontier_polishes.to_string(),
                    ),
                    ("close_reason", close_reason.into()),
                ]
                .map(|(key, value)| (format!("diagnostics.incumbent.{key}"), value)),
            );
        }
        let model = tree_model.as_ref().unwrap_or(model);
        let stats = lp.as_ref().map(|lp| lp.stats).unwrap_or_default();
        result.backend.effective_options.extend(
            [
                ("factor_peak_entries", stats.peak_entries as u64),
                ("refactorizations", stats.refactors),
                ("phase_one_pivots", stats.phase_one_pivots),
                ("degenerate_pivots", stats.degenerate_pivots),
                ("weight_resets", stats.weight_resets),
                ("row_pricings", stats.row_pricings),
                ("column_pricings", stats.column_pricings),
                ("replayed_pivots", stats.replayed_pivots),
                ("basis_updates", stats.updates),
                ("forrest_tomlin_updates", stats.ft_updates),
                ("bound_flips", stats.bound_flips),
                ("basis_repairs", stats.repairs),
                ("basis_restores", stats.restores),
                ("warm_basis_restores", stats.warm_restores),
                ("cost_perturbations", stats.perturbations),
                ("cost_shifts", stats.cost_shifts),
                ("component_count", 1),
                ("component_workers", 1),
                ("reoptimized_nodes", counters.warm_nodes),
                ("presolve_removed_rows", removed_rows as u64),
                ("presolve_removed_columns", removed_columns as u64),
                ("cold_lp_solves", counters.cold_solves),
                ("cold_fallbacks", counters.fallbacks),
                ("unweighted_node_retries", counters.unweighted_retries),
                (
                    "unverified_infeasible_nodes",
                    counters.unverified_infeasible,
                ),
                ("heuristic_candidates", counters.heuristic_candidates),
                ("mixed_propagation_rows", mixed.stats.rows),
                ("mixed_propagation_visits", mixed.stats.visits),
                ("mixed_propagation_terms", mixed.stats.terms),
                ("mixed_propagation_changes", mixed.stats.changes),
                ("mixed_propagation_infeasibilities", mixed.stats.infeasible),
                ("mixed_propagation_work_limits", mixed.stats.limits),
                ("feasibility_jump_steps", jump_stats.steps),
                ("feasibility_jump_work", jump_stats.work),
                ("feasibility_jump_candidates", jump_stats.feasible),
                ("feasibility_jump_weight_bumps", jump_stats.bumps),
                ("pruned_nodes", counters.pruned_nodes),
                (
                    "propagated_infeasible_nodes",
                    counters.propagated_infeasible,
                ),
                ("implied_bounds", counters.implied_bounds),
                ("strong_branch_probes", counters.strong_probes),
                ("strong_branch_pivots", counters.strong_pivots),
                ("strong_branch_work", counters.strong_work),
                ("strong_branch_work_exits", counters.strong_work_exits),
                (
                    "reliable_probe_directions_skipped",
                    counters.reliable_probe_directions_skipped,
                ),
                ("reduced_cost_fixings", counters.reduced_cost_fixings),
                ("mixed_fix_tests", counters.mixed_fix_tests),
                ("root_refit_sweeps", counters.root_refit_sweeps as u64),
                ("root_refit_tests", counters.root_refit.tests),
                ("root_refit_certified", counters.root_refit.certified),
                ("root_refit_implied", counters.root_refit.implied),
                ("root_refit_applied", counters.root_refit.applied),
                ("root_refit_conflicts", counters.root_refit_conflicts),
                ("choice_route_bounds", counters.choice_route_bounds),
                ("choice_pair_bounds", counters.choice_pair_bounds),
                ("choice_local_rounds", counters.choice_local_rounds),
                ("choice_local_cuts", counters.choice_local_cuts),
                ("choice_local_prunes", counters.choice_local_prunes),
                ("safe_node_prunes", counters.safe_node_prunes),
                ("dual_cutoff_prunes", counters.dual_cutoff_prunes),
                ("probe_proof_prunes", counters.probe_proof_prunes),
                ("probe_proof_fixings", counters.probe_proof_fixings),
                ("choice_tree_cuts", counters.choice_tree_cuts as u64),
                ("conflict_learned", conflicts.learned),
                ("conflict_prunes", conflicts.prunes),
                ("conflict_implications", conflicts.implications),
                ("leaf_repair_attempts", counters.leaf_repair_attempts),
                ("leaf_repaired", counters.leaf_repaired),
                ("leaf_resplits", counters.leaf_resplits),
                ("leaf_open", counters.leaf_open),
                (
                    "original_fixed_leaf_rechecks",
                    counters.original_fixed_leaf_rechecks,
                ),
                (
                    "original_fixed_leaf_closures",
                    counters.original_fixed_leaf_closures,
                ),
                ("certification_solves", certifier.lp_attempts),
                ("rational_witness_attempts", certifier.witness_attempts),
                ("original_face_witness_retries", certifier.face_retries),
                ("original_face_witness_successes", certifier.face_successes),
                ("rational_witness_successes", certifier.witness_successes),
                ("rational_witness_work", certifier.witness_work),
                ("certified_incumbents", certifier.certified),
            ]
            .map(|(k, v)| (format!("diagnostics.{k}"), v.to_string())),
        );
        result
            .backend
            .effective_options
            .push(("diagnostics.objective_lattice".into(), lattice.to_string()));
        if settings.mip_diagnostics {
            for (reason, count) in [
                "root_only",
                "degeneracy",
                "depth_or_count",
                "reoptimization",
                "size",
            ]
            .into_iter()
            .zip(counters.probe_gate_skips)
            {
                if count > 0 {
                    result.backend.effective_options.push((
                        format!("diagnostics.branch_probe_skipped.{reason}"),
                        count.to_string(),
                    ));
                }
            }
        }
        if let Some(x) = result.candidate.as_ref().filter(|_| strengthened.is_some()) {
            result.evaluation = Some(check::evaluate(original_model, x, &options.tolerances)?);
        }
        result.status = status;
        result.iterations = budget.pivots;
        for (key, value, enabled) in [
            (
                "residual_polish_attempts",
                counters.residual_polish_attempts,
                false,
            ),
            ("residual_resplits", counters.residual_resplits, false),
            ("numerical_resplits", counters.numerical_resplits, false),
            (
                "contradictory_recession_retries",
                counters.contradictory_recession_retries,
                false,
            ),
            (
                "plateau_prunes",
                counters.plateau_prunes,
                plateau_tolerance > 0.,
            ),
            (
                "phase_one_cost_carries",
                stats.phase_one_cost_carries,
                settings.cold_start_perturbation,
            ),
        ] {
            if enabled || value != 0 {
                result
                    .backend
                    .effective_options
                    .push((format!("diagnostics.{key}"), value.to_string()));
            }
        }
        if counters.plateau_prunes > 0 {
            result.backend.effective_options.push((
                "diagnostics.plateau_tolerance_used".into(),
                plateau_tolerance.to_string(),
            ));
        }
        if settings.certified_active_face_repair && pool.numerical_settings.is_none() {
            result.backend.effective_options.extend(
                [
                    ("attempts", certifier.correction_attempts),
                    ("successes", certifier.correction_successes),
                    ("work", certifier.correction_work),
                ]
                .map(|(key, value)| {
                    (
                        format!("diagnostics.certified_active_face_{key}"),
                        value.to_string(),
                    )
                }),
            );
        }
        if pool.trace.is_some() {
            result.backend.effective_options.push((
                "diagnostics.rational_witness_outcome".into(),
                certifier.witness_outcome.as_str().into(),
            ));
            if let Some(hash) = certifier.witness_assignment {
                result.backend.effective_options.push((
                    "diagnostics.rational_witness_assignment".into(),
                    format!("{hash:016x}"),
                ));
            }
        }
        if let Some(trace) = pool.trace.take() {
            trace.finish(&mut result, domain.statistics(), diagnostic_original, model);
        }
        if let Some(replay) = &conflict_replay {
            for (key, value) in [
                ("propagation_conflict_replays", replay.attempts),
                ("propagation_conflict_explained_replays", replay.explained),
                ("propagation_conflict_reason_cores", replay.reason_cores),
                ("propagation_conflict_general_cores", replay.general_cores),
                ("propagation_conflicts_learned", conflicts.primal_learned),
            ] {
                result
                    .backend
                    .effective_options
                    .push((format!("diagnostics.{key}"), value.to_string()));
            }
        }
        if settings.retained_root_fixing {
            if let Some(bounds) = &retained_root {
                for (key, value) in [
                    ("retained_root_tests", bounds.tests),
                    ("retained_root_certificates", bounds.certificates() as u64),
                    ("retained_root_sweeps", bounds.sweeps),
                    ("retained_root_fixings", bounds.applied),
                ] {
                    result
                        .backend
                        .effective_options
                        .push((format!("diagnostics.{key}"), value.to_string()));
                }
            }
        }
        if (settings.root_refit_sweeps > 0 || settings.retained_root_fixing) && model.is_mip() {
            result.backend.effective_options.push((
                "diagnostics.global_domain_epoch".into(),
                root.epoch.to_string(),
            ));
            result.backend.effective_options.push((
                "diagnostics.global_domain_cutoff_changes".into(),
                root.changes.cutoff.to_string(),
            ));
            if let Some(value) = root.changes.cutoff_value {
                result.backend.effective_options.push((
                    "diagnostics.global_domain_last_cutoff".into(),
                    value.to_string(),
                ));
            }
        }
        if let Some(store) = &implications {
            for (key, value) in [
                ("implication_probes", store.probes),
                ("implications_stored", store.count() as u64),
                ("implication_bounds", store.propagated),
                ("implication_conflicts", store.conflicts),
                ("clique_propagation_bounds", clique_propagated),
                ("small_binary_rows_enumerated", enumerated_rows),
            ] {
                result
                    .backend
                    .effective_options
                    .push((format!("diagnostics.{key}"), value.to_string()));
            }
        }
        if (settings.node_separation || settings.implied_bound_cuts) && model.is_mip() {
            result.backend.effective_options.push((
                "diagnostics.node_separation_active".into(),
                pool_enabled.to_string(),
            ));
            for (index, enabled) in [
                settings.source_binary_cover_cuts,
                settings.aggregated_cover_cuts,
            ]
            .into_iter()
            .enumerate()
            {
                if enabled {
                    let family = cut_effort::STAGE4[index];
                    result.backend.effective_options.push((
                        format!("diagnostics.node_cuts_from_root.{family}"),
                        cut_pool.stage4_reused[index].to_string(),
                    ));
                }
            }
            for (key, value) in [
                ("node_cut_rounds", cut_pool.rounds),
                ("node_cuts_added", cut_pool.added),
                ("node_cuts_from_root", cut_pool.reused),
                ("node_cuts_expired", cut_pool.expired),
                ("node_cuts_retired", cut_pool.retired),
                ("node_cut_propagated", cut_pool.propagated),
                (
                    "node_cut_propagation_conflicts",
                    cut_pool.propagation_conflicts,
                ),
                ("node_cut_exact_work", cut_pool.exact_work),
                ("node_cut_extend_failures", cut_pool.extend_failures),
            ] {
                result
                    .backend
                    .effective_options
                    .push((format!("diagnostics.{key}"), value.to_string()));
            }
        }
        if settings.tree_restart_fixing_rate > 0. || settings.tree_restart_progress {
            for (key, value) in [
                ("tree_restarts", counters.tree_restarts),
                (
                    "tree_restart_fixed_integers",
                    counters.tree_restart_fixed_integers,
                ),
                (
                    "tree_restart_discarded_nodes",
                    counters.tree_restart_discarded_nodes,
                ),
            ] {
                result
                    .backend
                    .effective_options
                    .push((format!("diagnostics.{key}"), value.to_string()));
            }
        }
        if let Some(progress) = restart_progress {
            for (key, value) in [
                ("tree_restart_progress_checks", progress.checks),
                ("tree_restart_progress_votes", progress.votes),
                ("tree_restart_progress_restarts", progress_restarts),
            ] {
                result
                    .backend
                    .effective_options
                    .push((format!("diagnostics.{key}"), value.to_string()));
            }
            if let Some(estimate) = progress.estimated_nodes {
                result.backend.effective_options.push((
                    "diagnostics.tree_restart_estimated_nodes".into(),
                    estimate.to_string(),
                ));
            }
        }
        if settings.adaptive_branching {
            result.backend.effective_options.push((
                "diagnostics.adaptive_probe_degenerate_nodes".into(),
                counters.adaptive_probe_skips.to_string(),
            ));
        }
        if settings.heuristic_effort > 0. {
            for (key, value) in [
                ("adaptive_submip_calls", submip_effort.calls),
                ("adaptive_rens_calls", submip_effort.rens_calls),
                ("adaptive_submip_nodes", submip_effort.nodes),
                ("adaptive_submip_pivots", submip_effort.pivots),
                ("adaptive_submip_incumbents", submip_effort.found),
            ] {
                result
                    .backend
                    .effective_options
                    .push((format!("diagnostics.{key}"), value.to_string()));
            }
        }
        if settings.heuristic_shared_work {
            for (key, value) in [
                ("shared_heuristic_root_lp_pivots", root_work.lp_pivots),
                ("shared_heuristic_tree_lp_pivots", counters.node_lp_pivots),
                ("shared_heuristic_root_pivots", root_work.heuristic_pivots),
                ("shared_heuristic_tree_pivots", submip_effort.pivots),
            ] {
                result
                    .backend
                    .effective_options
                    .push((format!("diagnostics.{key}"), value.to_string()));
            }
        }
        if settings.rins_interval > 0 {
            for (key, value) in [
                ("rins_calls", counters.rins_calls),
                ("rins_found", counters.rins_found),
                ("rins_nodes", counters.rins_nodes),
                ("rins_pivots", counters.rins_pivots),
            ] {
                result
                    .backend
                    .effective_options
                    .push((format!("diagnostics.{key}"), value.to_string()));
            }
        }
        if settings.node_selection != "best_bound" || settings.plunge_limit > 0 {
            for (key, value) in [
                ("node_selections_best_bound", open.counts[0]),
                ("node_selections_hybrid", open.counts[1]),
                ("node_selections_plunge", open.counts[2]),
            ] {
                result
                    .backend
                    .effective_options
                    .push((format!("diagnostics.{key}"), value.to_string()));
            }
        }
        if settings.branch_trace_limit > 0 {
            result.backend.effective_options.push((
                "diagnostics.branch_trace".into(),
                format!("[{}]", counters.branch_events.join(",")),
            ));
        }
        result.message = format!(
            "Native dual simplex numerical solve: {} (not an exact certificate)",
            status.as_str()
        );
        if let Some(site) = failure_site.filter(|_| status == Status::NumericalFailure) {
            result.message.push_str(&format!("; failed check: {site}"));
            result
                .backend
                .effective_options
                .push(("diagnostics.failure_site".into(), site.into()));
        }
        result.backend.raw_status = Some(status.as_str().into());
        result.backend.total_seconds = budget.start.elapsed().as_secs_f64();
        result.backend.time_budget_exceeded = settings
            .time_limit_seconds
            .is_some_and(|t| result.backend.total_seconds > t);
        Ok(result)
    }
}

/// RINS (Danna, Rothberg and Le Pape 2005; HiGHS `HighsPrimalHeuristics::RINS`):
/// the sub-MIP of `model` in the root box `root` in which every integer
/// column whose LP value `x` rounds to the incumbent's value is fixed there.
/// It runs only when at least half of the unfixed integer columns agree,
/// with 500 nodes and the remaining limits. Returns the sub-MIP's best point
/// (feasible for `model`, still checked by the caller) and its nodes.
fn rins(
    model: &Model,
    root: &Bounds,
    x: &[f64],
    incumbent: &[f64],
    options: &Options,
    budget: &mut Budget<'_>,
    allowed: u64,
) -> Option<SolveResult> {
    let neighborhood = submip::neighborhood(model, root, x, Some(incumbent));
    if neighborhood.free == 0 || neighborhood.fixed < neighborhood.free {
        return None;
    }
    submip::solve(neighborhood.data, options, budget, allowed, None)
}

fn repair_leaf(
    model: &Model,
    original: &Model,
    bounds: &Bounds,
    assignment: &[f64],
    kept_rows: &[bool],
    options: &Options,
    budget: &mut Budget<'_>,
) -> Result<Option<Vec<f64>>> {
    let valid = |x: &[f64]| -> Result<bool> {
        let tolerance = options.tolerances.feasibility;
        Ok(x.iter()
            .enumerate()
            .all(|(j, &v)| bounds.lower[j] - tolerance <= v && v <= bounds.upper[j] + tolerance)
            && check::evaluate(model, x, &options.tolerances)?.feasible_candidate
            && check::evaluate(original, x, &options.tolerances)?.feasible_candidate)
    };
    if budget.settings.rational_certification {
        if let (Some(witness), _, _) =
            witness::upper(model, assignment, budget, witness::ATTEMPT_WORK)
        {
            if valid(&witness.point)? {
                return Ok(Some(witness.point));
            }
        }
    }
    if let Some(point) =
        solve_fixed_assignment(model, bounds, assignment, kept_rows, options, budget)?
    {
        if valid(&point)? {
            return Ok(Some(point));
        }
    }
    // A scaled cut can make an integral leaf's LP point miss the original
    // tolerance while the same integer assignment has a feasible original
    // continuous slice. Reoptimize only that assignment under the shared
    // budget and check the point against both models before admitting it.
    if !std::ptr::eq(model, original) {
        let original_rows = vec![true; original.m()];
        if let Some(point) = solve_fixed_assignment(
            original,
            bounds,
            assignment,
            &original_rows,
            options,
            budget,
        )? {
            if valid(&point)? {
                return Ok(Some(point));
            }
        }
    }
    Ok(None)
}

fn fixed_integer_region(model: &Model, bounds: &Bounds) -> Option<Bounds> {
    if model.n() != bounds.lower.len() {
        return None;
    }
    let mut fixed = bounds.clone();
    for (j, kind) in model.kinds().iter().enumerate() {
        let lower = fixed.lower[j].max(model.variables().lower[j]);
        let upper = fixed.upper[j].min(model.variables().upper[j]);
        let (lower, upper) = if kind.is_integral() {
            let lower = lower.ceil();
            let upper = upper.floor();
            if !lower.is_finite() || lower != upper {
                return None;
            }
            (lower, upper)
        } else {
            (lower, upper)
        };
        if lower > upper {
            return None;
        }
        fixed.lower[j] = lower;
        fixed.upper[j] = upper;
    }
    Some(fixed)
}

fn solve_fixed_assignment(
    model: &Model,
    bounds: &Bounds,
    assignment: &[f64],
    kept_rows: &[bool],
    options: &Options,
    budget: &mut Budget<'_>,
) -> Result<Option<Vec<f64>>> {
    solve_fixed_assignment_limited(model, bounds, assignment, kept_rows, options, budget, 384)
}

fn solve_fixed_assignment_limited(
    model: &Model,
    bounds: &Bounds,
    assignment: &[f64],
    kept_rows: &[bool],
    options: &Options,
    budget: &mut Budget<'_>,
    pivot_limit: u64,
) -> Result<Option<Vec<f64>>> {
    if budget.stop().is_some() {
        return Ok(None);
    }
    let mut fixed = bounds.clone();
    for (j, &value) in assignment
        .iter()
        .enumerate()
        .filter(|(j, _)| model.kinds()[*j].is_integral())
    {
        if value < fixed.lower[j] || value > fixed.upper[j] {
            return Ok(None);
        }
        fixed.lower[j] = value;
        fixed.upper[j] = value;
    }
    Ok(
        solve_continuous_face(model, &fixed, kept_rows, options, budget, pivot_limit)?
            .map(|lp| lp.point()),
    )
}

fn solve_continuous_face(
    model: &Model,
    bounds: &Bounds,
    kept_rows: &[bool],
    options: &Options,
    budget: &mut Budget<'_>,
    pivot_limit: u64,
) -> Result<Option<Lp>> {
    if budget.stop().is_some() {
        return Ok(None);
    }
    let settings = NativeOptions {
        iteration_limit: Some(
            budget
                .settings
                .iteration_limit
                .unwrap_or(u64::MAX)
                .min(budget.pivots.saturating_add(pivot_limit)),
        ),
        ..budget.settings.clone()
    };
    let mut attempt = Budget {
        settings: &settings,
        ..*budget
    };
    let columns = presolve::kept_columns(model, model.variables(), &settings);
    let mut lp = Lp::new(
        model,
        kept_rows,
        &columns,
        controls(model, options, &settings),
    )?;
    lp.set_bounds(&bounds.lower, &bounds.upper)?;
    let solved = lp.solve(&mut attempt, true)?;
    budget.pivots = attempt.pivots;
    Ok((solved == Status::Optimal).then_some(lp))
}

fn integral_resplit(model: &Model, bounds: &Bounds, point: &[f64]) -> Option<(usize, f64)> {
    point.iter().enumerate().find_map(|(j, &v)| {
        if !model.kinds()[j].is_integral() || bounds.lower[j] == bounds.upper[j] {
            None
        } else {
            let split = if v < bounds.upper[j] { v } else { v - 1. };
            (bounds.lower[j] <= split && split + 1. <= bounds.upper[j]).then_some((j, split))
        }
    })
}

/// Use a failed LP's point only to order disjoint integer splits.
fn numerical_resplit(model: &Model, bounds: &Bounds, point: &[f64]) -> Option<(usize, f64)> {
    point
        .iter()
        .enumerate()
        .filter_map(|(j, &value)| {
            let lower = bounds.lower[j].ceil();
            let upper = bounds.upper[j].floor();
            if !model.kinds()[j].is_integral()
                || lower >= upper
                || lower.abs().max(upper.abs()) >= (1_u64 << 52) as f64
                || !value.is_finite()
            {
                return None;
            }
            let split = value.floor().clamp(lower, upper - 1.);
            let fractionality = (value - value.round()).abs();
            Some((j, split, fractionality, upper - lower))
        })
        .max_by(|a, b| {
            a.2.total_cmp(&b.2)
                .then(a.3.total_cmp(&b.3))
                .then(b.0.cmp(&a.0))
        })
        .map(|(column, split, _, _)| (column, split))
}

fn split_integral_box(
    node: &Node,
    bounds: &Bounds,
    j: usize,
    split: f64,
    bound: Option<f64>,
) -> (Node, Node) {
    let child = |lower, upper| Node {
        bound,
        branch: Some(Arc::new(Branch {
            parent: node.branch.clone(),
            j,
            lower,
            upper,
        })),
        depth: node.depth + 1,
        basis: None,
        origin: None,
        estimate: node.estimate,
    };
    (
        child(bounds.lower[j], split),
        child(split + 1., bounds.upper[j]),
    )
}

fn node_dual_bound(
    model: &Model,
    bounds: &Bounds,
    duals: &Duals,
    lattice: bool,
) -> Result<Option<f64>> {
    Ok(
        safe_dual_bound_with_bounds(model, bounds, &duals.row_duals)?
            .bound
            .map(|b| {
                let b = oriented(model, b);
                if lattice {
                    incumbent::lattice_ceil(b)
                } else {
                    b
                }
            }),
    )
}

/// Each removed opposite domain has a conservative bound >= the certified
/// incumbent. Combining these fixings therefore preserves every improving
/// integer point. No floating-point reduced cost is used as a pruning proof.
fn reduced_cost_fixes(
    model: &Model,
    bounds: &Bounds,
    x: &[f64],
    duals: &Duals,
    (upper, parent_bound): (f64, Option<f64>),
    limit: usize,
    budget: &Budget<'_>,
) -> Result<(Vec<(usize, f64)>, u64)> {
    let Some(parent_bound) = parent_bound.filter(|_| upper.is_finite()) else {
        return Ok((Vec::new(), 0));
    };
    let _fixing = crate::profile::enter("reduced_cost_fixing");
    let gap = (upper - parent_bound).max(0.);
    let mut trials = Vec::new();
    for (j, &value) in x.iter().enumerate() {
        if !model.kinds()[j].is_integral()
            || value.fract() != 0.
            || bounds.upper[j] - bounds.lower[j] < 1.
        {
            continue;
        }
        let rc = oriented(model, duals.reduced_costs[j]);
        let gain = if value == bounds.lower[j] {
            rc
        } else if value == bounds.upper[j] {
            -rc
        } else {
            continue;
        };
        if gain.is_finite() && gain > 0. && gain >= 0.9 * gap {
            trials.push((j, value, gain));
        }
    }
    trials.sort_by(|a, b| b.2.total_cmp(&a.2).then(a.0.cmp(&b.0)));
    trials.truncate(limit);
    if trials.is_empty() {
        return Ok((Vec::new(), 0));
    }
    let mut prepared = if trials.len() >= 2 {
        let _prepare = crate::profile::enter("fixing_prepare");
        Some(lp_ip_craft::PreparedDualBound::new(
            model,
            bounds,
            &duals.row_duals,
        )?)
    } else {
        None
    };
    let mut opposite = bounds.clone();
    let mut fixes = Vec::new();
    let mut tests = 0;
    for (j, value, _) in trials {
        if budget.stop().is_some() {
            break;
        }
        let (lo, hi) = (opposite.lower[j], opposite.upper[j]);
        if value == lo {
            opposite.lower[j] = lo + 1.;
        } else {
            opposite.upper[j] = hi - 1.;
        }
        tests += 1;
        let proof = {
            let _bound = crate::profile::enter("fixing_bound");
            let report = if let Some(cache) = &mut prepared {
                cache.set_bound(j, opposite.lower[j], opposite.upper[j])?;
                cache.bound()
            } else {
                safe_dual_bound_with_bounds(model, &opposite, &duals.row_duals)?
            };
            report.bound.map(|v| oriented(model, v))
        };
        if proof.is_some_and(|b| b >= upper) {
            #[cfg(feature = "decision-capture")]
            decision_capture::push(decision_capture::Proof {
                source: "reduced_cost",
                j: Some(j),
                side: Some(if value == lo { "lower" } else { "upper" }),
                value: Some(value),
                sequence: Some(fixes.len()),
                lower: opposite.lower.clone(),
                upper: opposite.upper.clone(),
                bound: proof.unwrap(),
                raw: None,
                row_duals: duals.row_duals.clone(),
            });
            opposite.lower[j] = value;
            opposite.upper[j] = value;
            fixes.push((j, value));
        } else {
            opposite.lower[j] = lo;
            opposite.upper[j] = hi;
        }
        if let Some(cache) = &mut prepared {
            cache.set_bound(j, opposite.lower[j], opposite.upper[j])?;
        }
    }
    Ok((fixes, tests))
}

/// Limit lookahead to models where several coupled long rows can justify it.
fn eligible_strong_branching(model: &Model) -> bool {
    (12..=256).contains(&model.n())
        && model.m() <= 512
        && model.nnz() <= 10000
        && model
            .matrix()
            .pattern
            .indptr
            .windows(2)
            .filter(|w| w[1] - w[0] > 8)
            .take(2)
            .count()
            == 2
}

fn branching_structure(model: &Model) -> Vec<f64> {
    let mut structure = vec![0.; model.n()];
    let a = model.matrix();
    for range in a.pattern.indptr.windows(2) {
        let degree = (range[1] - range[0]).max(1) as f64;
        for &j in &a.pattern.indices[range[0]..range[1]] {
            structure[j] += 1. / degree;
        }
    }
    structure
}

fn adaptive_probe_left(counters: &Counters) -> u64 {
    let accrued = counters.node_lp_pivots;
    let budget = 100_000u64.saturating_add(accrued / 2);
    let limit = if accrued < 100_000 {
        budget / 4
    } else {
        budget
    };
    limit.saturating_sub(counters.strong_pivots.max(counters.strong_probes))
}

fn probe_count_available(settings: &NativeOptions, counters: &Counters) -> bool {
    if settings.adaptive_branching {
        return adaptive_probe_left(counters) > 0;
    }
    settings.branch_probe_pivot_share > 0
        || counters.strong_probes < settings.reliability_max_probes
}

fn probe_work_available(model: &Model, budget: &Budget<'_>, counters: &Counters) -> (u64, u64) {
    let unit = (model.nnz() + model.n() + model.m()).max(1) as u64;
    let settings = budget.settings;
    let extra = budget
        .pivots
        .saturating_sub(counters.strong_pivots)
        .checked_div(settings.branch_probe_pivot_share)
        .unwrap_or(0);
    let left = settings
        .branch_probe_work
        .saturating_add(extra.saturating_mul(unit))
        .saturating_sub(counters.strong_work);
    (settings.branch_probe_pivots.min(left / unit), unit)
}

#[allow(clippy::too_many_arguments)]
fn strong_branch(
    model: &Model,
    bounds: &Bounds,
    x: &[f64],
    objective: f64,
    options: &Options,
    lp: &mut Lp,
    pseudocosts: &mut Pseudocosts,
    budget: &mut Budget<'_>,
    nodes: &mut u64,
    counters: &mut Counters,
    structure: Option<&[f64]>,
    proofs: &mut Vec<(usize, [Option<f64>; 2])>,
    open_parent_depth: Option<usize>,
    degeneracy: f64,
) -> Result<Option<usize>> {
    let directional = budget.settings.stage5_branching;
    let reliable =
        directional || budget.settings.reliability_branching || budget.settings.scalable_branching;
    if reliable && probe_work_available(model, budget, counters).0 == 0 {
        counters.strong_work_exits += 1;
        return Ok(None);
    }
    let threshold = if budget.settings.adaptive_branching {
        ((f64::from(budget.settings.reliability_threshold) / degeneracy.max(1.)).ceil() as u32)
            .max(1)
    } else {
        budget.settings.reliability_threshold
    };
    let eligible = |j: usize| {
        model.kinds()[j].is_integral()
            && (x[j] - x[j].round()).abs() > options.tolerances.integrality
            && (!reliable || pseudocosts.count[j].iter().any(|&n| n < threshold))
    };
    let limit = if directional || structure.is_some() {
        budget.settings.branch_probe_candidates
    } else {
        2
    };
    let score = |j: usize| {
        let fraction = (x[j] - x[j].round()).abs();
        if directional && pseudocosts.known() {
            return branching_score(j, x[j], fraction, pseudocosts, budget.settings);
        }
        if let Some(structure) = structure {
            if budget.settings.branch_probe_score && pseudocosts.known() {
                let down = x[j] - x[j].floor();
                let a = pseudocosts.estimate(j, false) * down;
                let b = pseudocosts.estimate(j, true) * (1. - down);
                if budget.settings.branching_score == "product" {
                    (a * b).sqrt()
                } else {
                    0.8 * a.min(b) + 0.2 * a.max(b)
                }
            } else {
                fraction * (1. + structure[j])
            }
        } else {
            fraction
        }
    };
    let mut candidates = Vec::new();
    for j in (0..model.n()).filter(|&j| eligible(j)) {
        let rating = score(j);
        let at = candidates
            .iter()
            .position(|&(_, other)| rating > other)
            .unwrap_or(candidates.len());
        if at < limit {
            candidates.insert(at, (j, rating));
            candidates.truncate(limit);
        }
    }
    // One unreliable candidate is worth probing for its pseudocosts; the
    // legacy root rule keeps its 0.23 behaviour and probes only a real choice.
    if candidates.is_empty() || (!reliable && candidates.len() < 2) {
        return Ok(None);
    }
    let basis = lp.snapshot();
    let mut best = None;
    let mut best_score = -1.;
    let mut box_for_proof = budget.settings.branch_probe_proofs.then(|| bounds.clone());
    for (j, _) in candidates {
        let mut sides = [None; 2];
        let mut gains = [0.; 2];
        let mut complete = true;
        for (d, gain) in gains.iter_mut().enumerate() {
            if directional && pseudocosts.count[j][d] >= threshold {
                // Reliability is directional. A known side still belongs to
                // the live tree and retains the parent's inherited bound.
                counters.reliable_probe_directions_skipped += 1;
                complete = false;
                continue;
            }
            if budget.stop().is_some()
                || (reliable && !probe_count_available(budget.settings, counters))
                || budget.settings.node_limit.is_some_and(|cap| *nodes >= cap)
            {
                complete = false;
                break;
            }
            let up = d == 1;
            let (lo, hi) = if up {
                (bounds.lower[j].max(x[j].ceil()), bounds.upper[j])
            } else {
                (bounds.lower[j], bounds.upper[j].min(x[j].floor()))
            };
            if lo > hi {
                complete = false;
                break;
            }
            let (mut probe_cap, unit) = if reliable {
                let (cap, unit) = probe_work_available(model, budget, counters);
                if cap == 0 {
                    counters.strong_work_exits += 1;
                    complete = false;
                    break;
                }
                if !budget.settings.branch_probe_actual_work {
                    counters.strong_work += cap * unit;
                }
                (cap, unit)
            } else {
                (32, 0)
            };
            if budget.settings.adaptive_branching {
                probe_cap = probe_cap.min(adaptive_probe_left(counters));
                if probe_cap == 0 {
                    complete = false;
                    break;
                }
            }
            #[cfg(feature = "work-budget")]
            if !work_budget::charge(WorkKind::Probe, 1) {
                complete = false;
                break;
            }
            lp.set_bound(j, lo, hi)?;
            let mut settings = budget.settings.clone();
            settings.iteration_limit = Some(
                settings
                    .iteration_limit
                    .unwrap_or(u64::MAX)
                    .min(budget.pivots.saturating_add(probe_cap)),
            );
            let mut probe = Budget {
                start: budget.start,
                settings: &settings,
                cancel: budget.cancel,
                pivots: budget.pivots,
            };
            let status = lp.solve(&mut probe, false);
            let spent = probe.pivots - budget.pivots;
            counters.strong_pivots += spent;
            if budget.settings.branch_probe_actual_work {
                // A probe still constructs and checks a basis when it pivots zero times.
                counters.strong_work = counters.strong_work.saturating_add(spent.max(1) * unit);
            }
            budget.pivots = probe.pivots;
            *nodes += 1;
            counters.strong_probes += 1;
            if let Some(probe_box) = &mut box_for_proof {
                #[cfg(feature = "decision-capture")]
                let probe_duals = lp.duals(model).row_duals;
                probe_box.lower[j] = lo;
                probe_box.upper[j] = hi;
                sides[d] = match status.as_ref() {
                    Ok(Status::Optimal) => {
                        node_dual_bound(model, probe_box, &lp.duals(model), false)?
                    }
                    Ok(Status::Infeasible) => {
                        let verified = if let Some(depth) = open_parent_depth {
                            one_sided::infeasible(
                                &one_sided::Node {
                                    model,
                                    bounds: probe_box,
                                    #[cfg(feature = "decision-capture")]
                                    index: *nodes,
                                    depth: depth + 1,
                                },
                                lp,
                                budget,
                                None,
                            )?
                        } else {
                            lp.infeasibility_verified()
                        };
                        verified.then_some(f64::INFINITY)
                    }
                    _ => None,
                };
                probe_box.lower[j] = bounds.lower[j];
                probe_box.upper[j] = bounds.upper[j];
                #[cfg(feature = "decision-capture")]
                if let Some(b) = sides[d] {
                    let (mut lower, mut upper) = (bounds.lower.clone(), bounds.upper.clone());
                    lower[j] = lo;
                    upper[j] = hi;
                    decision_capture::push(decision_capture::Proof {
                        source: "probe",
                        j: Some(j),
                        side: Some(if up { "up" } else { "down" }),
                        value: None,
                        sequence: None,
                        lower,
                        upper,
                        bound: b,
                        raw: None,
                        row_duals: probe_duals,
                    });
                }
            }
            if status.as_ref().is_ok_and(|s| *s == Status::Optimal) {
                let point = lp.point();
                let value = oriented(
                    model,
                    model
                        .objective()
                        .iter()
                        .zip(&point)
                        .map(|(c, v)| c * v)
                        .sum(),
                );
                *gain = (value - objective).max(0.);
                pseudocosts.record(
                    Origin {
                        j,
                        up,
                        distance: if up {
                            x[j].ceil() - x[j]
                        } else {
                            x[j] - x[j].floor()
                        },
                        parent_objective: objective,
                    },
                    value,
                );
            } else {
                complete = false;
            }
            // Restore bounds and basis even after a failed or limited probe.
            // Only independent bounds and verified rays enter the proof array.
            lp.set_bound(j, bounds.lower[j], bounds.upper[j])?;
            lp.restore(&basis);
            // Numerical probe failures do not fail the main search.
            let _ = status;
        }
        if sides.iter().any(Option::is_some) {
            proofs.push((j, sides));
        }
        if complete {
            let score = gains[0].max(1e-6) * gains[1].max(1e-6);
            if score > best_score {
                best_score = score;
                best = Some(j);
            }
        }
    }
    if reliable {
        Ok(branching_variable(model, bounds, x, options, pseudocosts, budget.settings).or(best))
    } else {
        Ok(best)
    }
}

fn branching_score(
    j: usize,
    value: f64,
    fraction: f64,
    pseudocosts: &Pseudocosts,
    settings: &NativeOptions,
) -> f64 {
    let down = value - value.floor();
    let a = (pseudocosts.estimate(j, false) * down).max(1e-6);
    let b = (pseudocosts.estimate(j, true) * (1.0 - down)).max(1e-6);
    let score = if settings.branching_score == "product" {
        a.sqrt() * b.sqrt()
    } else if settings.branching_score == "highs" {
        pseudocosts.highs_score(j, a, b)
    } else {
        0.8 * a.min(b) + 0.2 * a.max(b)
    };
    score + 1e-12 * fraction
}

/// Branching variable among the fractional integer variables: best
/// balanced pseudocost score once any history exists, else most fractional.
/// If rounding an integral-looking LP point does not certify, any integer
/// variable with a nonzero fraction that can still be split inside its box.
fn branching_variable(
    model: &Model,
    bounds: &Bounds,
    x: &[f64],
    options: &Options,
    pseudocosts: &Pseudocosts,
    settings: &NativeOptions,
) -> Option<usize> {
    let fraction = |j: usize| (j, (x[j] - x[j].round()).abs());
    let most = |a: &(usize, f64), b: &(usize, f64)| a.1.total_cmp(&b.1);
    let integral = (0..model.n()).filter(|&j| model.kinds()[j].is_integral());
    let fractional = integral
        .clone()
        .map(fraction)
        .filter(|&(_, f)| f > options.tolerances.integrality);
    let chosen = if pseudocosts.known() {
        fractional
            .map(|(j, f)| (j, branching_score(j, x[j], f, pseudocosts, settings)))
            .max_by(most)
    } else {
        fractional.max_by(most)
    };
    if let Some((j, _)) = chosen {
        return Some(j);
    }
    let mut rounded = x.to_vec();
    for j in integral.clone() {
        rounded[j] = rounded[j].round();
    }
    if incumbent::upper_with_bounds(model, bounds, &rounded).is_some() {
        return None;
    }
    integral
        .filter(|&j| x[j].floor() >= bounds.lower[j] && x[j].ceil() <= bounds.upper[j])
        .map(fraction)
        .filter(|&(_, f)| f > 0.0)
        .max_by(most)
        .map(|(j, _)| j)
}

fn controls(model: &Model, options: &Options, settings: &NativeOptions) -> lp::Controls {
    lp::Controls {
        threads: options.threads,
        pivot_tolerance: settings.pivot_tolerance,
        refactor_interval: settings.refactor_interval,
        basis_restore_update_limit: settings.basis_restore_update_limit,
        adaptive_refactor: settings.adaptive_refactor,
        basis_update: settings.basis_update,
        factor_pivot_search: settings.factor_pivot_search,
        factor_ordering: settings.factor_ordering,
        max_factor_entries: settings.max_factor_entries,
        factor_replay: settings.factor_replay,
        adaptive_pricing: settings.adaptive_pricing,
        seeded_ftran_limit: settings.seeded_ftran_limit,
        seeded_update_solve_limit: settings.seeded_update_solve_limit,
        cold_start_perturbation: settings.cold_start_perturbation,
        devex: settings.devex,
        steepest_edge: settings.steepest_edge,
        feasibility: options.tolerances.feasibility,
        dual: settings.dual_tolerance * objective_scale(model),
    }
}

fn effective_options(s: &NativeOptions) -> Vec<(String, String)> {
    let mut options: Vec<(String, String)> = [
        (
            "algorithm",
            "dual_simplex+best_bound_diving_branch_and_bound".to_string(),
        ),
        (
            "linear_kernel",
            "bounded_dual_revised_simplex+markowitz_lu".into(),
        ),
        ("incumbent_policy", s.incumbent_policy.as_str().into()),
        ("max_factor_entries", s.max_factor_entries.to_string()),
        ("packing_root", s.packing_root.to_string()),
        (
            "packing_root_iterations",
            s.packing_root_iterations.to_string(),
        ),
        ("packing_root_work", s.packing_root_work.to_string()),
        ("packing_neighborhoods", s.packing_neighborhoods.to_string()),
        (
            "packing_neighborhood_size",
            s.packing_neighborhood_size.to_string(),
        ),
        ("packing_workers", s.packing_workers.to_string()),
        (
            "packing_neighborhood_nodes",
            s.packing_neighborhood_nodes.to_string(),
        ),
        ("packing_cuts", s.packing_cuts.to_string()),
        ("packing_cut_work", s.packing_cut_work.to_string()),
        (
            "packing_combine_repairs",
            s.packing_combine_repairs.to_string(),
        ),
        ("packing_rounds", s.packing_rounds.to_string()),
        (
            "packing_neighborhood_growth",
            s.packing_neighborhood_growth.to_string(),
        ),
        ("packing_seed_strategy", s.packing_seed_strategy.to_string()),
        (
            "packing_residual_cliques",
            s.packing_residual_cliques.to_string(),
        ),
        ("packing_clique_work", s.packing_clique_work.to_string()),
        (
            "packing_price_diagnostics",
            s.packing_price_diagnostics.to_string(),
        ),
        (
            "packing_repair_seconds",
            format!("{:?}", s.packing_repair_seconds),
        ),
        (
            "packing_proof_seconds",
            format!("{:?}", s.packing_proof_seconds),
        ),
        ("partial_dual_bounds", s.partial_dual_bounds.to_string()),
        ("scalable_branching", s.scalable_branching.to_string()),
        (
            "branch_probe_candidates",
            s.branch_probe_candidates.to_string(),
        ),
        ("branch_probe_pivots", s.branch_probe_pivots.to_string()),
        ("branch_probe_work", s.branch_probe_work.to_string()),
        ("tree_threads", s.tree_threads.to_string()),
        ("tree_split_depth", s.tree_split_depth.to_string()),
        ("refactor_interval", s.refactor_interval.to_string()),
        (
            "basis_restore_update_limit",
            s.basis_restore_update_limit.to_string(),
        ),
        ("adaptive_refactor", s.adaptive_refactor.to_string()),
        ("basis_update", s.basis_update.as_str().to_string()),
        ("factor_pivot_search", s.factor_pivot_search.to_string()),
        ("factor_ordering", s.factor_ordering.as_str().to_string()),
        ("steepest_edge", s.steepest_edge.to_string()),
        ("root_cuts", s.root_cuts.to_string()),
        ("root_separation", s.root_separation.to_string()),
        ("mip_presolve", s.mip_presolve.to_string()),
        ("adaptive_root", s.adaptive_root.to_string()),
        (
            "integer_equality_presolve",
            s.integer_equality_presolve.to_string(),
        ),
        (
            "coefficient_tightening",
            s.coefficient_tightening.to_string(),
        ),
        ("dual_presolve", s.dual_presolve.to_string()),
        (
            "dominated_column_presolve",
            s.dominated_column_presolve.to_string(),
        ),
        ("mip_presolve_rounds", s.mip_presolve_rounds.to_string()),
        (
            "postsolve_reduction_limit",
            s.postsolve_reduction_limit.to_string(),
        ),
        ("gmi_cuts", s.gmi_cuts.to_string()),
        ("mir_cuts", s.mir_cuts.to_string()),
        ("mir_integer_divisors", s.mir_integer_divisors.to_string()),
        ("flow_cover_cuts", s.flow_cover_cuts.to_string()),
        (
            "mixed_integer_cover_cuts",
            s.mixed_integer_cover_cuts.to_string(),
        ),
        ("root_cut_family_quota", s.root_cut_family_quota.to_string()),
        ("root_cut_reoptimize", s.root_cut_reoptimize.to_string()),
        ("root_cut_propagation", s.root_cut_propagation.to_string()),
        (
            "root_reduced_cost_submip",
            s.root_reduced_cost_submip.to_string(),
        ),
        ("lot_sizing_cut_rounds", s.lot_sizing_cut_rounds.to_string()),
        ("lot_sizing_cut_limit", s.lot_sizing_cut_limit.to_string()),
        (
            "lot_sizing_zero_dual_limit",
            s.lot_sizing_zero_dual_limit
                .map_or_else(|| "none".into(), |limit| limit.to_string()),
        ),
        (
            "one_sided_shrink_first",
            s.one_sided_shrink_first.to_string(),
        ),
        (
            "one_sided_farkas_repair",
            s.one_sided_farkas_repair.to_string(),
        ),
        ("block_symmetry_bits", s.block_symmetry_bits.to_string()),
        ("one_sided_mip", s.one_sided_mip.to_string()),
        ("mip_cut_rounds", s.mip_cut_rounds.to_string()),
        ("mip_cut_limit", s.mip_cut_limit.to_string()),
        ("cut_exact_work", s.cut_exact_work.to_string()),
        ("root_heuristics", s.root_heuristics.to_string()),
        ("grouped_heuristics", s.grouped_heuristics.to_string()),
        ("ordered_group_cuts", s.ordered_group_cuts.to_string()),
        ("group_conflict_cuts", s.group_conflict_cuts.to_string()),
        ("group_conflict_rounds", s.group_conflict_rounds.to_string()),
        ("group_conflict_limit", s.group_conflict_limit.to_string()),
        ("choice_mass_rounds", s.choice_mass_rounds.to_string()),
        ("choice_route_passes", s.choice_route_passes.to_string()),
        ("choice_route_restarts", s.choice_route_restarts.to_string()),
        ("heuristic_lp_calls", s.heuristic_lp_calls.to_string()),
        ("branching_score", s.branching_score.to_string()),
        ("clique_cuts", s.clique_cuts.to_string()),
        ("path_cuts", s.path_cuts.to_string()),
        ("restart_fixing_rate", s.restart_fixing_rate.to_string()),
        ("rins_interval", s.rins_interval.to_string()),
        ("node_selection", s.node_selection.to_string()),
        ("plunge_limit", s.plunge_limit.to_string()),
        ("pseudocost_min_step", s.pseudocost_min_step.to_string()),
        ("branch_trace_limit", s.branch_trace_limit.to_string()),
        ("root_cut_rounds", s.root_cut_rounds.to_string()),
        ("cover_lifting", s.cover_lifting.to_string()),
        ("root_propagation", s.root_propagation.to_string()),
        ("mixed_propagation", s.mixed_propagation.to_string()),
        ("singleton_presolve", s.singleton_presolve.to_string()),
        (
            "avoid_dominant_components",
            s.avoid_dominant_components.to_string(),
        ),
        ("devex", s.devex.to_string()),
        ("adaptive_pricing", s.adaptive_pricing.to_string()),
        ("seeded_ftran_limit", s.seeded_ftran_limit.to_string()),
        (
            "seeded_update_solve_limit",
            s.seeded_update_solve_limit.to_string(),
        ),
        ("factor_replay", s.factor_replay.to_string()),
        ("mip_diagnostics", s.mip_diagnostics.to_string()),
        ("mip_trace_limit", s.mip_trace_limit.to_string()),
        ("component_threads", s.component_threads.to_string()),
        (
            "component_parallel_min_entries",
            s.component_parallel_min_entries.to_string(),
        ),
        ("decompose", s.decompose.to_string()),
        (
            "decomposition_min_variables",
            s.decomposition_min_variables.to_string(),
        ),
        ("time_limit_seconds", format!("{:?}", s.time_limit_seconds)),
        ("node_limit", format!("{:?}", s.node_limit)),
        ("iteration_limit", format!("{:?}", s.iteration_limit)),
        ("pivot_tolerance", s.pivot_tolerance.to_string()),
        ("dual_tolerance", s.dual_tolerance.to_string()),
        ("presolve", s.presolve.to_string()),
        ("redundant_rows", s.redundant_rows.to_string()),
        (
            "redundant_row_min_ratio",
            s.redundant_row_min_ratio.to_string(),
        ),
        ("node_reoptimization", s.node_reoptimization.to_string()),
        ("strong_branching", s.strong_branching.to_string()),
        ("reliability_branching", s.reliability_branching.to_string()),
        ("stage5_branching", s.stage5_branching.to_string()),
        (
            "stage6_primal_portfolio",
            s.stage6_primal_portfolio.to_string(),
        ),
        ("early_mip_feasibility", s.early_mip_feasibility.to_string()),
        ("boolean_feasibility", s.boolean_feasibility.to_string()),
        (
            "stage6_endpoint_learning",
            s.stage6_endpoint_learning.to_string(),
        ),
        ("reliability_threshold", s.reliability_threshold.to_string()),
        (
            "reliability_max_probes",
            s.reliability_max_probes.to_string(),
        ),
        ("reduced_cost_fixing", s.reduced_cost_fixing.to_string()),
        ("mixed_fix_trials", s.mixed_fix_trials.to_string()),
        ("proof_conflict_limit", s.proof_conflict_limit.to_string()),
        (
            "choice_tree_cut_interval",
            s.choice_tree_cut_interval.to_string(),
        ),
        ("choice_tree_cut_limit", s.choice_tree_cut_limit.to_string()),
        ("branch_probe_score", s.branch_probe_score.to_string()),
        ("branch_probe_proofs", s.branch_probe_proofs.to_string()),
        ("root_probe_limit", s.root_probe_limit.to_string()),
        ("dive_node_limit", s.dive_node_limit.to_string()),
        ("estimated_diving", s.estimated_diving.to_string()),
        (
            "repair_integral_leaves",
            s.repair_integral_leaves.to_string(),
        ),
        ("dual_cutoff_interval", s.dual_cutoff_interval.to_string()),
        ("root_cut_delay", s.root_cut_delay.to_string()),
        ("root_cut_gap", s.root_cut_gap.to_string()),
        ("root_cut_progress", s.root_cut_progress.to_string()),
        ("cutoff_pseudocosts", s.cutoff_pseudocosts.to_string()),
        (
            "branch_probe_pivot_share",
            s.branch_probe_pivot_share.to_string(),
        ),
        (
            "branch_probe_actual_work",
            s.branch_probe_actual_work.to_string(),
        ),
        ("mixed_fix_depth", s.mixed_fix_depth.to_string()),
        ("mixed_root_rounds", s.mixed_root_rounds.to_string()),
        ("root_refit_sweeps", s.root_refit_sweeps.to_string()),
        ("retained_root_fixing", s.retained_root_fixing.to_string()),
        ("root_refit_fraction", s.root_refit_fraction.to_string()),
        ("choice_route_depth", s.choice_route_depth.to_string()),
        ("choice_pair_depth", s.choice_pair_depth.to_string()),
        ("choice_local_depth", s.choice_local_depth.to_string()),
        ("choice_local_rounds", s.choice_local_rounds.to_string()),
        ("safe_node_pruning", s.safe_node_pruning.to_string()),
        ("choice_order_presolve", s.choice_order_presolve.to_string()),
        ("incumbent_heuristic", s.incumbent_heuristic.to_string()),
        (
            "rational_certification",
            s.rational_certification.to_string(),
        ),
        (
            "certified_active_face_repair",
            s.certified_active_face_repair.to_string(),
        ),
        (
            "large_rational_witness",
            s.large_rational_witness.to_string(),
        ),
        ("feasibility_jump", s.feasibility_jump.to_string()),
        (
            "feasibility_jump_steps",
            s.feasibility_jump_steps.to_string(),
        ),
        ("objective_lattice", s.objective_lattice.to_string()),
        ("weighted_stock_search", s.weighted_stock_search.to_string()),
    ]
    .into_iter()
    .map(|(k, v)| (k.to_string(), v))
    .collect();
    if s.balance_chain_cuts != BalanceChainCuts::Off {
        options.push((
            "balance_chain_cuts".into(),
            s.balance_chain_cuts.as_str().into(),
        ));
    }
    if s.balance_chain_heuristic {
        options.push(("balance_chain_heuristic".into(), "true".into()));
    }
    if s.integral_slack_reduction {
        options.push(("integral_slack_reduction".into(), "true".into()));
    }
    if s.component_progress != ComponentProgress::Off {
        options.push((
            "component_progress".into(),
            s.component_progress.as_str().into(),
        ));
    }
    if s.cold_start_perturbation {
        options.push(("cold_start_perturbation".into(), "true".into()));
    }
    if s.mixed_lattice_pruning {
        options.push(("mixed_lattice_pruning".into(), "true".into()));
    }
    if s.objective_cutoff_bounds {
        options.push(("objective_cutoff_bounds".into(), "true".into()));
    }
    if let Some(value) = s.mip_relative_gap {
        options.push(("mip_relative_gap".into(), value.to_string()));
    }
    if let Some(value) = s.mip_absolute_gap {
        options.push(("mip_absolute_gap".into(), value.to_string()));
    }
    if s.root_only {
        options.push(("root_only".into(), "true".into()));
    }
    if s.preroot_jump_effort > 0 {
        options.push((
            "preroot_jump_effort".into(),
            s.preroot_jump_effort.to_string(),
        ));
    }
    if s.feasibility_jump_sweep {
        options.push(("feasibility_jump_sweep".into(), "true".into()));
    }
    if s.preroot_trivial_points {
        options.push(("preroot_trivial_points".into(), "true".into()));
    }
    if s.root_random_rounds != 0 {
        options.push((
            "root_random_rounds".into(),
            s.root_random_rounds.to_string(),
        ));
    }
    if s.sweep_neighborhood_repair {
        options.push(("sweep_neighborhood_repair".into(), "true".into()));
    }
    if s.root_incumbent_improvement {
        options.push(("root_incumbent_improvement".into(), "true".into()));
    }
    if s.fix_propagate_effort > 0 {
        options.extend([
            (
                "fix_propagate_effort".into(),
                s.fix_propagate_effort.to_string(),
            ),
            (
                "fix_propagate_backtracks".into(),
                s.fix_propagate_backtracks.to_string(),
            ),
        ]);
    }
    if s.root_cut_smooth_progress {
        options.push(("root_cut_smooth_progress".into(), "true".into()));
    }
    if s.root_cut_time_share > 0. {
        options.push((
            "root_cut_time_share".into(),
            s.root_cut_time_share.to_string(),
        ));
    }
    if s.mip_probe_patience > 0 || s.mip_probe_terms > 0 || s.mip_probe_time_share > 0. {
        options.extend([
            (
                "mip_probe_patience".into(),
                s.mip_probe_patience.to_string(),
            ),
            ("mip_probe_terms".into(), s.mip_probe_terms.to_string()),
            (
                "mip_probe_time_share".into(),
                s.mip_probe_time_share.to_string(),
            ),
        ]);
    }
    if s.mip_probe_cliques {
        options.push(("mip_probe_cliques".into(), "true".into()));
    }
    if s.full_heuristic_submip {
        options.push(("full_heuristic_submip".into(), "true".into()));
    }
    if s.mip_compact_free_rows {
        options.push(("mip_compact_free_rows".into(), "true".into()));
    }
    if s.mip_fold_fixed_singletons {
        options.push(("mip_fold_fixed_singletons".into(), "true".into()));
    }
    if let Some(value) = s.mip_plateau_tolerance {
        options.push(("mip_plateau_tolerance".into(), value.to_string()));
    }
    if s.node_separation || s.node_cut_rounds != 1 {
        options.push(("node_separation".into(), s.node_separation.to_string()));
        options.push(("node_cut_source".into(), s.node_cut_source.clone()));
        options.push(("node_cut_aging".into(), s.node_cut_aging.to_string()));
        options.push((
            "node_cut_propagation".into(),
            s.node_cut_propagation.to_string(),
        ));
        options.push(("node_cut_rounds".into(), s.node_cut_rounds.to_string()));
    }
    if s.path_cuts || s.path_cut_strategy != "classic" {
        options.push(("path_cut_strategy".into(), s.path_cut_strategy.clone()));
    }
    for (name, enabled) in [
        ("source_binary_cover_cuts", s.source_binary_cover_cuts),
        ("aggregated_cover_cuts", s.aggregated_cover_cuts),
    ] {
        if enabled {
            options.push((
                name.into(),
                (s.presolve && presolve::supported_arithmetic()).to_string(),
            ));
        }
    }
    if s.single_row_cover_cuts {
        options.push(("single_row_cover_cuts".into(), "true".into()));
    }
    if s.gmi_affine_bounds {
        options.push(("gmi_affine_bounds".into(), "true".into()));
    }
    if s.zero_half_cuts {
        options.push(("zero_half_cuts".into(), "true".into()));
    }
    if s.path_cut_range_recovery {
        options.push(("path_cut_range_recovery".into(), "true".into()));
    }
    if s.path_cover_cuts {
        options.push(("path_cover_cuts".into(), "true".into()));
    }
    if s.gmi_support_recovery {
        options.push(("gmi_support_recovery".into(), "true".into()));
    }
    if s.root_incumbent_rounds > 0 {
        options.extend([
            (
                "root_incumbent_rounds".into(),
                s.root_incumbent_rounds.to_string(),
            ),
            (
                "root_incumbent_fixing".into(),
                s.root_incumbent_fixing.to_string(),
            ),
            (
                "root_incumbent_restart".into(),
                s.root_incumbent_restart.to_string(),
            ),
            (
                "root_incumbent_presolve_rule".into(),
                s.root_incumbent_presolve_rule.to_string(),
            ),
            (
                "root_reduced_cost_conflicts".into(),
                s.root_reduced_cost_conflicts.to_string(),
            ),
        ]);
    }
    if s.one_sided_root_fixing {
        options.push(("one_sided_root_fixing".into(), "true".into()));
    }
    if s.component_root_loop {
        options.push(("component_root_loop".into(), "true".into()));
    }
    if s.probing_affine_bounds {
        options.push(("probing_affine_bounds".into(), "true".into()));
        options.push((
            "probing_affine_patience".into(),
            s.probing_affine_patience.to_string(),
        ));
    }
    if s.tree_restart_progress {
        options.push(("tree_restart_progress".into(), "true".into()));
    }
    if s.tree_restart_fixing_rate > 0. || s.tree_restart_min_nodes != 32 {
        options.push((
            "tree_restart_fixing_rate".into(),
            s.tree_restart_fixing_rate.to_string(),
        ));
        options.push((
            "tree_restart_min_nodes".into(),
            s.tree_restart_min_nodes.to_string(),
        ));
    }
    if s.adaptive_branching {
        options.push(("adaptive_branching".into(), "true".into()));
    }
    if s.root_solution_diving {
        options.push(("root_solution_diving".into(), "true".into()));
    }
    if let Some(limit) = s.root_heuristic_pivot_limit {
        options.push(("root_heuristic_pivot_limit".into(), limit.to_string()));
    }
    if s.root_reduced_cost_submip_nodes != DEFAULT_ROOT_REDUCED_COST_SUBMIP_NODES {
        options.push((
            "root_reduced_cost_submip_nodes".into(),
            s.root_reduced_cost_submip_nodes.to_string(),
        ));
    }
    if s.heuristic_effort > 0. {
        options.push(("heuristic_effort".into(), s.heuristic_effort.to_string()));
    }
    if s.heuristic_shared_work {
        options.push(("heuristic_shared_work".into(), "true".into()));
    }
    if s.submip_backoff {
        options.push(("submip_backoff".into(), "true".into()));
    }
    if s.propagation_conflict_limit > 0 {
        options.push((
            "propagation_conflict_limit".into(),
            s.propagation_conflict_limit.to_string(),
        ));
    }
    if s.stage3_presolve != Stage3Presolve::Off {
        let profile = s.effective_stage3_presolve();
        options.push(("stage3_presolve".into(), profile.as_str().into()));
    }
    if s.implied_integer_presolve {
        options.push(("implied_integer_presolve".into(), "true".into()));
    }
    if s.small_binary_enumeration {
        options.push(("small_binary_enumeration".into(), "true".into()));
    }
    if s.propagated_row_enumeration {
        options.push(("propagated_row_enumeration".into(), "true".into()));
    }
    if s.fixed_column_row_folding {
        options.push(("fixed_column_row_folding".into(), "true".into()));
    }
    if s.root_binary_pump {
        options.push(("root_binary_pump".into(), "true".into()));
    }
    if s.parallel_row_presolve {
        options.push(("parallel_row_presolve".into(), "true".into()));
    }
    if s.monotone_dual_fixing {
        options.push(("monotone_dual_fixing".into(), "true".into()));
    }
    if s.mip_implications || s.implied_bound_cuts {
        options.push(("mip_implications".into(), s.mip_implications.to_string()));
        options.push((
            "implied_bound_cuts".into(),
            s.implied_bound_cuts.to_string(),
        ));
    }
    options.push((
        "checked_start_root_proof".into(),
        s.checked_start_root_proof.to_string(),
    ));
    if s.local_mip_effort != 0 {
        options.push(("local_mip_effort".into(), s.local_mip_effort.to_string()));
        options.push(("local_mip_seed".into(), s.local_mip_seed.to_string()));
    }
    options
}

impl LpIpSolver for NativeSolver {
    fn solve(
        &mut self,
        model: &Model,
        options: &Options,
        start: Option<&WarmStart>,
        cancel: &CancellationToken,
    ) -> Result<SolveResult> {
        #[cfg(feature = "highs-layers")]
        if self.settings.early_mip_feasibility && start.is_none() {
            if let Some(result) =
                early_feasibility::try_solve(&self.settings, model, options, cancel)?
            {
                return Ok(result);
            }
        }
        if let Some(start) = start.filter(|_| self.settings.serial_root_eligible(model, options)) {
            if let Some(result) = self.try_serial_root(model, options, start, cancel)? {
                return Ok(result);
            }
        }
        if start.is_none()
            && self.settings.presolve
            && self.settings.stage6_primal_portfolio
            && self.settings.objective_lattice
            && options.threads == 1
            && self.settings.tree_threads == 1
            && !self.settings.root_only
            && !self.settings.has_gap_limit()
            && self.settings.node_limit != Some(0)
            && self.settings.incumbent_policy == IncumbentPolicy::Certified
            && !cancel.is_cancelled()
        {
            if let Some(trial) = objective_feasibility::Trial::eligible(model) {
                options.validate()?;
                self.settings.validate()?;
                if trial.has_many_costs() {
                    return trial.solve_original(self, model, options, cancel);
                }
                if trial.has_linked_carrier(model) || trial.has_linked_activations(model) {
                    return trial.solve_staged(self, model, options, cancel);
                }
            }
        }
        self.solve_with_column_postsolve(model, options, start, cancel, true)
    }
}

impl NativeSolver {
    fn try_serial_root(
        &mut self,
        model: &Model,
        options: &Options,
        start: &WarmStart,
        cancel: &CancellationToken,
    ) -> Result<Option<SolveResult>> {
        options.validate()?;
        self.settings.validate()?;
        let began = Instant::now();
        let mut trial = self.settings.clone();
        let pivot_cap = trial.iteration_limit.unwrap_or(u64::MAX).min(10_000);
        trial.iteration_limit = Some(pivot_cap);
        trial.time_limit_seconds = trial
            .time_limit_seconds
            .map(|seconds| (seconds / 3.).min(5.))
            .or(Some(5.));
        let mut budget = Budget {
            start: began,
            settings: &trial,
            cancel,
            pivots: 0,
        };
        if budget.stop().is_some() {
            return Ok(None);
        }
        let proof = serial_root::root_proof_with_budget(model, &start.primal, options, &mut budget);
        // An inconclusive restricted LP supplies no claim. Its pivots and
        // wall time still debit the ordinary solve.
        let mut closed = None;
        let mut diagnostics = Vec::new();
        let outcome = if let Ok(proof) = proof {
            diagnostics.push(("serial_root_fixed_rows", proof.fixed_rows.to_string()));
            for (key, step) in [
                ("serial_root_first_lp", proof.first_lp.as_ref()),
                ("serial_root_restart_lp", proof.restart_lp.as_ref()),
            ] {
                if let Some(step) = step {
                    diagnostics.push((key, format!("{:?}", step.status)));
                }
            }
            if let Some(margin) = proof
                .restart_lp
                .as_ref()
                .or(proof.first_lp.as_ref())
                .and_then(|step| step.farkas_margin)
            {
                diagnostics.push(("serial_root_farkas_margin", margin.to_string()));
            }
            if let (Some(bound), Some(point)) =
                (proof.verified_original_bound, proof.setup.certified_point)
            {
                if !cancel.is_cancelled() {
                    let evaluation = check::evaluate(model, &point, &options.tolerances)?;
                    if evaluation.feasible_candidate {
                        let mut report = BackendReport::new("native");
                        report.version = Some(env!("CARGO_PKG_VERSION").into());
                        report.start_status = StartStatus::Evaluated;
                        report.effective_options = effective_options(&self.settings);
                        let mut result = SolveResult::empty(
                            Status::Optimal,
                            "Checked original incumbent and improving-region proof",
                            report,
                        );
                        result.candidate = Some(point);
                        result.evaluation = Some(evaluation);
                        result.best_bound = Some(bound);
                        closed = Some(result);
                    }
                }
            }
            match proof.setup.eligibility {
                "eligible" => "unresolved",
                other => other,
            }
        } else {
            "trial_error"
        };
        let (mut result, closed_at_root) = if let Some(result) = closed {
            (result, true)
        } else {
            let mut ordinary = self.settings.clone();
            let spent = began.elapsed().as_secs_f64();
            ordinary.time_limit_seconds = ordinary.time_limit_seconds.map(|t| (t - spent).max(0.));
            ordinary.iteration_limit = ordinary
                .iteration_limit
                .map(|n| n.saturating_sub(budget.pivots));
            (
                NativeSolver::new(ordinary).solve_with_column_postsolve(
                    model,
                    options,
                    Some(start),
                    cancel,
                    true,
                )?,
                false,
            )
        };
        result.iterations += budget.pivots;
        result.backend.total_seconds = began.elapsed().as_secs_f64();
        result.backend.time_budget_exceeded = self
            .settings
            .time_limit_seconds
            .is_some_and(|t| result.backend.total_seconds > t);
        diagnostics.extend([
            (
                "serial_root_outcome",
                if closed_at_root { "verified" } else { outcome }.into(),
            ),
            ("serial_root_pivots", budget.pivots.to_string()),
        ]);
        for (key, value) in diagnostics {
            result
                .backend
                .effective_options
                .push((format!("diagnostics.{key}"), value));
        }
        Ok(Some(result))
    }

    pub(crate) fn solve_with_column_postsolve(
        &mut self,
        model: &Model,
        options: &Options,
        start: Option<&WarmStart>,
        cancel: &CancellationToken,
        allow_column_postsolve: bool,
    ) -> Result<SolveResult> {
        let began = Instant::now();
        options.validate()?;
        self.settings.validate()?;
        if model.is_mip() && self.settings.one_sided_mip_fallback && !self.settings.one_sided_mip {
            let mut attempt = self.settings.clone();
            attempt.one_sided_mip_fallback = false;
            let mut result = match Self::new(attempt.clone()).solve_with_column_postsolve(
                model,
                options,
                start,
                cancel,
                allow_column_postsolve,
            ) {
                Err(Error::Unsupported(message)) if message == one_sided::FINITE_BOX_REQUIRED => {
                    let spent = began.elapsed().as_secs_f64();
                    attempt.one_sided_mip = true;
                    attempt.time_limit_seconds =
                        attempt.time_limit_seconds.map(|t| (t - spent).max(0.));
                    let mut result = Self::new(attempt).solve_with_column_postsolve(
                        model,
                        options,
                        start,
                        cancel,
                        allow_column_postsolve,
                    )?;
                    result.backend.conversion_seconds += spent;
                    result.backend.total_seconds = began.elapsed().as_secs_f64();
                    result.backend.time_budget_exceeded = self
                        .settings
                        .time_limit_seconds
                        .is_some_and(|t| result.backend.total_seconds > t);
                    result.backend.effective_options.push((
                        "diagnostics.one_sided_admission_fallback".into(),
                        "true".into(),
                    ));
                    Ok(result)
                }
                result => result,
            }?;
            result
                .backend
                .effective_options
                .push(("one_sided_mip_fallback".into(), "true".into()));
            return Ok(result);
        }
        if model.is_mip()
            && self.settings.root_only
            && (self.settings.tree_threads > 1
                || self.settings.packing_root
                || self.settings.packing_neighborhoods > 0
                || self.settings.packing_cuts
                || self.settings.weighted_stock_search)
        {
            let mut serial = self.settings.clone();
            serial.tree_threads = 1;
            serial.packing_root = false;
            serial.packing_neighborhoods = 0;
            serial.packing_cuts = false;
            serial.weighted_stock_search = false;
            return Self::new(serial).solve_with_column_postsolve(
                model,
                options,
                start,
                cancel,
                allow_column_postsolve,
            );
        }
        if model.is_mip()
            && self.settings.has_gap_limit()
            && (self.settings.tree_threads > 1
                || self.settings.packing_root
                || self.settings.packing_neighborhoods > 0
                || self.settings.packing_cuts)
        {
            return Err(Error::Unsupported("MIP gap limits require the general serial search; tree splitting and specialized packing do not implement a global gap stop".into()));
        }

        if model.is_mip()
            && self.settings.incumbent_policy == IncumbentPolicy::Numerical
            && (self.settings.tree_threads > 1
                || self.settings.packing_root
                || self.settings.packing_neighborhoods > 0
                || self.settings.packing_cuts
                || self.settings.weighted_stock_search)
        {
            let mut strict = self.settings.clone();
            strict.incumbent_policy = IncumbentPolicy::Certified;
            strict.time_limit_seconds = strict
                .time_limit_seconds
                .map(|limit| (limit - began.elapsed().as_secs_f64()).max(0.0));
            let mut result = NativeSolver::new(strict).solve_with_column_postsolve(
                model,
                options,
                start,
                cancel,
                allow_column_postsolve,
            )?;
            result.backend.effective_options.push((
                "diagnostics.incumbent.requested_policy".into(),
                "numerical".into(),
            ));
            result.backend.effective_options.push((
                "diagnostics.incumbent.policy_fallback".into(),
                "specialized_search".into(),
            ));
            return Ok(result);
        }

        if let Some(s) = start {
            if s.primal.len() != model.n() || s.primal.iter().any(|v| !v.is_finite()) {
                return Err(Error::InvalidInput(
                    "start must contain n finite values".into(),
                ));
            }
        }
        if allow_column_postsolve
            && model.is_mip()
            && self.settings.presolve
            && (self.settings.doubleton_presolve
                || self.settings.boolean_feasibility
                || self.settings.equality_aggregation
                || self.settings.parallel_column_presolve
                || self.settings.scaled_parallel_columns
                || (self.settings.effective_stage3_presolve().fold()
                    && self.settings.node_limit != Some(0)))
            && presolve::supported_arithmetic()
        {
            return postsolve::solve(self, model, options, start, cancel, began);
        }
        if options.threads == 1 {
            let mut result = (|| {
                if self.settings.packing_root
                    || self.settings.packing_neighborhoods > 0
                    || self.settings.packing_cuts
                {
                    if let Some(r) = packing::solve(self, model, options, start, cancel)? {
                        return Ok(r);
                    }
                }
                if self.settings.tree_threads > 1 {
                    if let Some(r) = tree::solve(self, model, options, start, cancel, None, None)? {
                        return Ok(r);
                    }
                }
                if self.settings.weighted_stock_search {
                    if let Some(r) =
                        weighted_stock::solve(model, options, start, &self.settings, cancel, began)?
                    {
                        return Ok(r);
                    }
                }
                root::solve(self, model, options, start, cancel)
            })()?;
            result
                .backend
                .effective_options
                .retain(|(k, _)| k != "numeric_threads");
            result
                .backend
                .effective_options
                .push(("numeric_threads".into(), "1".into()));
            return Ok(result);
        }
        let eligible = options.threads > 1
            && model.nnz() >= 65_536
            && !(self.settings.packing_root
                && self.settings.packing_proof_seconds == Some(0.)
                && model.nnz() < 131_072)
            && !cancel.is_cancelled()
            && !self
                .settings
                .time_limit_seconds
                .is_some_and(|t| began.elapsed().as_secs_f64() >= t)
            && self.settings.node_limit != Some(0)
            && self.settings.iteration_limit != Some(0);
        let _execution = if eligible {
            parallel::Execution::new(options.threads).map_err(Error::Backend)?
        } else {
            parallel::Execution::default()
        };
        let mut settings = self.settings.clone();
        if options.threads > 1 {
            settings.component_threads = 1;
            settings.packing_workers = 1;
            settings.tree_threads = 1;
        }
        settings.time_limit_seconds = settings
            .time_limit_seconds
            .map(|t| (t - began.elapsed().as_secs_f64()).max(0.));
        let mut solver = NativeSolver::new(settings);
        let mut result = (|| {
            if solver.settings.packing_root
                || solver.settings.packing_neighborhoods > 0
                || solver.settings.packing_cuts
            {
                if let Some(result) = packing::solve(&mut solver, model, options, start, cancel)? {
                    return Ok(result);
                }
            }
            if solver.settings.tree_threads > 1 {
                if let Some(result) =
                    tree::solve(&mut solver, model, options, start, cancel, None, None)?
                {
                    return Ok(result);
                }
            }
            root::solve(&mut solver, model, options, start, cancel)
        })()?;
        result
            .backend
            .effective_options
            .retain(|(k, _)| k != "numeric_threads");
        result
            .backend
            .effective_options
            .push(("numeric_threads".into(), options.threads.to_string()));
        Ok(result)
    }
}

#[cfg(test)]
mod option_validation_tests {
    use super::*;
    #[test]
    fn invalid_packing_controls_name_the_field() {
        let cases: Vec<(NativeOptions, &str)> = vec![
            (
                NativeOptions {
                    packing_rounds: 0,
                    ..Default::default()
                },
                "packing_rounds",
            ),
            (
                NativeOptions {
                    packing_neighborhoods: 4096,
                    packing_rounds: 2,
                    ..Default::default()
                },
                "packing_neighborhoods * packing_rounds",
            ),
            (
                NativeOptions {
                    packing_neighborhood_growth: 1025,
                    ..Default::default()
                },
                "packing_neighborhood_growth",
            ),
            (
                NativeOptions {
                    packing_clique_work: 1_000_001,
                    ..Default::default()
                },
                "packing_clique_work",
            ),
            (
                NativeOptions {
                    packing_seed_strategy: "best".into(),
                    ..Default::default()
                },
                "packing_seed_strategy",
            ),
            (
                NativeOptions {
                    packing_repair_seconds: Some(f64::NAN),
                    ..Default::default()
                },
                "packing_repair_seconds",
            ),
            (
                NativeOptions {
                    packing_proof_seconds: Some(-1.),
                    ..Default::default()
                },
                "packing_proof_seconds",
            ),
            (
                NativeOptions {
                    packing_root_iterations: 100_001,
                    ..Default::default()
                },
                "packing_root_iterations",
            ),
            (
                NativeOptions {
                    packing_neighborhood_size: 3,
                    ..Default::default()
                },
                "packing_neighborhood_size",
            ),
            (
                NativeOptions {
                    packing_workers: 17,
                    ..Default::default()
                },
                "packing_workers",
            ),
            (
                NativeOptions {
                    branch_probe_candidates: 0,
                    ..Default::default()
                },
                "branch_probe_candidates",
            ),
            (
                NativeOptions {
                    tree_threads: 0,
                    ..Default::default()
                },
                "tree_threads",
            ),
            (
                NativeOptions {
                    tree_split_depth: 9,
                    ..Default::default()
                },
                "tree_split_depth",
            ),
        ];
        for (settings, field) in cases {
            match settings.validate() {
                Err(Error::InvalidInput(message)) => {
                    assert!(message.starts_with(field), "{message} should name {field}")
                }
                other => panic!("{field}: expected InvalidInput, got {other:?}"),
            }
        }
        assert!(
            NativeOptions {
                packing_neighborhoods: 4096,
                packing_rounds: 1,
                packing_repair_seconds: Some(0.),
                packing_proof_seconds: Some(0.),
                ..Default::default()
            }
            .validate()
            .is_ok()
        );
    }
}

#[cfg(test)]
mod branching_policy_tests {
    use super::*;
    use lp_ip_craft::{CsrMatrix, ModelData, VariableKind};
    #[test]
    fn product_and_weighted_sum_choose_distinct_planted_candidates() {
        let m = Model::new(ModelData {
            objective: vec![1.; 2],
            objective_offset: 0.,
            sense: Sense::Minimize,
            variables: Bounds::new(vec![0.; 2], vec![2.; 2]),
            kinds: vec![VariableKind::Integer; 2],
            matrix: CsrMatrix::from_dense(0, 2, &[]).unwrap(),
            rows: Bounds::free(0),
        })
        .unwrap();
        let mut p = Pseudocosts::new(2);
        p.sum = vec![[200., 20000.], [3000., 3000.]];
        p.count = vec![[1000, 1000]; 2];
        p.total = [3200., 23000.];
        p.total_count = [2000, 2000];
        for (score, expected) in [("weighted_sum", 0), ("product", 1)] {
            let s = NativeOptions {
                branching_score: score.into(),
                ..Default::default()
            };
            assert_eq!(
                branching_variable(&m, m.variables(), &[0.5, 0.5], &Options::default(), &p, &s),
                Some(expected)
            );
        }
    }
    #[test]
    fn stage5_reserves_a_one_probe_budget_for_the_unreliable_direction() {
        // The parent's optimum is (x,y)=(0.5,0) and either branch has y=1.
        let model = Model::new(ModelData {
            objective: vec![0., 1.],
            objective_offset: 0.,
            sense: Sense::Minimize,
            variables: Bounds::new(vec![0., 0.], vec![1., 2.]),
            kinds: vec![VariableKind::Binary, VariableKind::Continuous],
            matrix: CsrMatrix::from_dense(2, 2, &[-2., 1., 2., 1.]).unwrap(),
            rows: Bounds::new(vec![-1., 1.], vec![f64::INFINITY; 2]),
        })
        .unwrap();
        let options = Options::default();
        for stage5_branching in [false, true] {
            let settings = NativeOptions {
                stage5_branching,
                reliability_branching: !stage5_branching,
                reliability_max_probes: 1,
                branch_probe_proofs: true,
                ..Default::default()
            };
            let cancel = CancellationToken::default();
            let mut budget = Budget {
                start: Instant::now(),
                settings: &settings,
                cancel: &cancel,
                pivots: 0,
            };
            let mut lp = Lp::new(
                &model,
                &[true; 2],
                &[true; 2],
                controls(&model, &options, &settings),
            )
            .unwrap();
            assert_eq!(lp.solve(&mut budget, true).unwrap(), Status::Optimal);
            let parent = lp.point();
            assert_eq!(parent, [0.5, 0.]);
            let mut pseudo = Pseudocosts::new(2);
            let down = Origin {
                j: 0,
                up: false,
                distance: 0.5,
                parent_objective: 0.,
            };
            for _ in 0..settings.reliability_threshold {
                pseudo.record(down, 1.);
            }
            let mut counters = Counters::default();
            let mut nodes = 0;
            let mut proofs = Vec::new();
            assert_eq!(
                strong_branch(
                    &model,
                    model.variables(),
                    &parent,
                    0.,
                    &options,
                    &mut lp,
                    &mut pseudo,
                    &mut budget,
                    &mut nodes,
                    &mut counters,
                    None,
                    &mut proofs,
                    None,
                    1.,
                )
                .unwrap(),
                Some(0)
            );
            assert_eq!(nodes, 1);
            assert_eq!(counters.strong_probes, 1);
            assert_eq!(
                counters.reliable_probe_directions_skipped,
                u64::from(stage5_branching)
            );
            assert_eq!(pseudo.count[0][1], u32::from(stage5_branching));
            assert_eq!(proofs.len(), 1);
            let side = usize::from(stage5_branching);
            assert!(proofs[0].1[side].is_some_and(|bound| (bound - 1.).abs() < 1e-8));
            assert_eq!(proofs[0].1[1 - side], None);
            assert_eq!(lp.solve(&mut budget, false).unwrap(), Status::Optimal);
            assert_eq!(lp.point(), parent);
        }
    }

    #[test]
    fn pseudocost_step_floor_is_opt_in_and_does_not_inflate_tiny_steps() {
        let origin = Origin {
            j: 0,
            up: false,
            distance: 1e-8,
            parent_objective: 0.,
        };
        let mut raw = Pseudocosts::new(1);
        raw.record(origin, 1.);
        let mut clamped = Pseudocosts::new(1);
        clamped.min_step = 0.01;
        clamped.record(origin, 1.);
        assert_eq!(raw.sum[0][0], 1e8);
        assert_eq!(clamped.sum[0][0], 100.);
    }
}

#[cfg(test)]
mod leaf_repair_tests {
    use super::*;
    use lp_ip_craft::{CsrMatrix, ModelData, VariableKind};

    #[test]
    fn path_leaf_reoptimizes_the_original_continuous_slice() {
        let original = Model::new(ModelData {
            objective: vec![0., 1.],
            objective_offset: 0.,
            sense: Sense::Maximize,
            variables: Bounds::new(vec![0.; 2], vec![1.; 2]),
            kinds: vec![VariableKind::Binary, VariableKind::Continuous],
            matrix: CsrMatrix::from_dense(1, 2, &[0., 7.]).unwrap(),
            rows: Bounds::new(vec![f64::NEG_INFINITY], vec![0.65625]),
        })
        .unwrap();
        let mut data = original.data().clone();
        data.matrix.values[0] = 1.;
        data.rows.upper[0] = 0.093750125;
        let reduced = Model::new(data).unwrap();
        let settings = NativeOptions {
            path_cut_strategy: "transformed".into(),
            path_cover_cuts: true,
            rational_certification: false,
            ..Default::default()
        };
        let mut budget = Budget {
            start: Instant::now(),
            settings: &settings,
            cancel: &CancellationToken::default(),
            pivots: 0,
        };
        let options = Options::default();
        let point = repair_leaf(
            &reduced,
            &original,
            reduced.variables(),
            &[1., 0.093750125],
            &[true],
            &options,
            &mut budget,
        )
        .unwrap()
        .expect("the same integer assignment has an original-model feasible slice");
        assert_eq!(point, [1., 0.09375]);
    }

    #[test]
    fn plateau_requires_a_finite_positive_gap_inside_the_absolute_tolerance() {
        assert!(plateau_gap(100.25, 100.5, 0.25));
        assert!(plateau_gap(-100.5, -100.25, 0.25));
        assert!(!plateau_gap(100.25, 100.51, 0.25));
        assert!(!plateau_gap(100.5, 100.25, 0.25));
        assert!(!plateau_gap(100.5, 100.5, 0.25));
        assert!(!plateau_gap(f64::NEG_INFINITY, 100.5, 0.25));
        assert!(!plateau_gap(100.25, f64::INFINITY, 0.25));
        assert!(!plateau_gap(100.25, 100.5, 0.));
    }

    /// z integer in [0, 3], y continuous in [0, 1], z + y = 2.5.
    fn model() -> Model {
        Model::new(ModelData {
            objective: vec![1., -1.],
            objective_offset: 0.,
            sense: Sense::Minimize,
            variables: Bounds::new(vec![0.; 2], vec![3., 1.]),
            kinds: vec![VariableKind::Integer, VariableKind::Continuous],
            matrix: CsrMatrix::from_dense(1, 2, &[1., 1.]).unwrap(),
            rows: Bounds::new(vec![2.5], vec![2.5]),
        })
        .unwrap()
    }

    #[test]
    fn node_box_intersects_current_root_and_restores_siblings() {
        let model = model();
        let settings = NativeOptions::default();
        let options = Options::default();
        let mut lp = Lp::new(
            &model,
            &[true],
            &[true; 2],
            controls(&model, &options, &settings),
        )
        .unwrap();
        let mut root = domain::Global::new(model.variables());
        for (root_lower, root_upper) in [(0., 3.), (1., 3.), (1., 2.)] {
            root.replace(
                Bounds::new(vec![root_lower, 0.], vec![root_upper, 1.]),
                domain::Reason::Cutoff(10. - root_lower - (3. - root_upper)),
            );
            lp.set_bounds(&root.lower, &root.upper).unwrap();
            let mut active = NodeBox {
                bounds: (*root).clone(),
                changed: Vec::new(),
                path: Vec::new(),
                previous: Vec::new(),
            };
            for upper in 0..=3 {
                let parent = Some(Arc::new(Branch {
                    parent: None,
                    j: 0,
                    lower: 0.,
                    upper: f64::from(upper),
                }));
                for lower in (0..=3).rev() {
                    let child = Some(Arc::new(Branch {
                        parent: parent.clone(),
                        j: 0,
                        lower: f64::from(lower),
                        upper: 3.,
                    }));
                    let expected_lower = root_lower.max(f64::from(lower));
                    let expected_upper = root_upper.min(f64::from(upper));
                    assert_eq!(
                        active.enter(&root, &child, &mut lp).unwrap(),
                        expected_lower <= expected_upper,
                    );
                    assert_eq!(active.bounds.lower, [expected_lower, 0.]);
                    assert_eq!(active.bounds.upper, [expected_upper, 1.]);
                }
            }
            assert!(active.enter(&root, &None, &mut lp).unwrap());
            assert_eq!(active.bounds.lower, root.lower);
            assert_eq!(active.bounds.upper, root.upper);
        }
        assert_eq!(root.epoch, 2);
    }

    #[test]
    fn stopped_sibling_does_not_pollute_the_parent_basis_or_the_other_child() {
        let model = Model::new(ModelData {
            objective: vec![0., 1.],
            objective_offset: 7.,
            sense: Sense::Minimize,
            variables: Bounds::new(vec![0.; 2], vec![3., f64::INFINITY]),
            kinds: vec![VariableKind::Integer, VariableKind::Continuous],
            matrix: CsrMatrix::from_dense(3, 2, &[2., 1., -2., 1., 1., 1.]).unwrap(),
            rows: Bounds::new(vec![3., -3., f64::NEG_INFINITY], vec![f64::INFINITY; 3]),
        })
        .unwrap();
        let settings = NativeOptions::default();
        let options = Options::default();
        let controls = controls(&model, &options, &settings);
        let mut lp = Lp::new(&model, &[true, true, false], &[true; 2], controls).unwrap();
        let root = model.variables();
        let mut active = NodeBox {
            bounds: root.clone(),
            changed: Vec::new(),
            path: Vec::new(),
            previous: Vec::new(),
        };
        let cancel = CancellationToken::default();
        let mut budget = Budget {
            start: Instant::now(),
            settings: &settings,
            cancel: &cancel,
            pivots: 0,
        };
        assert_eq!(lp.solve(&mut budget, true).unwrap(), Status::Optimal);
        assert_eq!(lp.point(), [1.5, 0.]);
        let parent_basis = lp.snapshot();

        // Append one globally valid row and preserve the original row positions.
        let mut data = model.data().clone();
        data.matrix = CsrMatrix::from_dense(4, 2, &[2., 1., -2., 1., 1., 1., 0., 1.]).unwrap();
        data.rows.lower.push(0.);
        data.rows.upper.push(f64::INFINITY);
        let extended = Model::new(data).unwrap();
        let mut lp = lp.extend_rows(&extended, model.m()).unwrap();
        let down = Some(Arc::new(Branch {
            parent: None,
            j: 0,
            lower: 0.,
            upper: 1.,
        }));
        assert!(active.enter(root, &down, &mut lp).unwrap());
        // Simulate a local bound pushed to the LP just before the shared
        // solve budget stops. The opposite sibling does not inherit it.
        active.bounds.lower[1] = 2.;
        active.changed.push(1);
        lp.set_bound(1, 2., f64::INFINITY).unwrap();
        let limited = NativeOptions {
            iteration_limit: Some(budget.pivots),
            ..settings.clone()
        };
        let mut limited_budget = Budget {
            settings: &limited,
            ..budget
        };
        assert_eq!(
            lp.solve(&mut limited_budget, false).unwrap(),
            Status::IterationLimit,
        );
        assert_eq!(limited_budget.pivots, budget.pivots);

        let up = Some(Arc::new(Branch {
            parent: None,
            j: 0,
            lower: 2.,
            upper: 3.,
        }));
        for (path, expected_point, objective) in [
            (up, [2., 1.], 8.),
            (down, [1., 1.], 8.),
            (None, [1.5, 0.], 7.),
        ] {
            assert!(active.enter(root, &path, &mut lp).unwrap());
            lp.restore(&parent_basis);
            assert_eq!(lp.solve(&mut budget, false).unwrap(), Status::Optimal);
            let point = lp.point();
            assert_eq!(point, expected_point);
            let duals = lp.duals(&extended);
            let residuals =
                check::lp_residuals_with_bounds(&extended, &active.bounds, &point, &duals).unwrap();
            assert!(residuals.max() < 1e-10);
            let bound = safe_dual_bound_with_bounds(&extended, &active.bounds, &duals.row_duals)
                .unwrap()
                .bound
                .unwrap();
            assert!((objective - 1e-10..=objective).contains(&bound));
        }
    }

    #[test]
    fn a_rejected_leaf_is_repaired_only_with_a_checked_point() {
        let m = model();
        let cancel = CancellationToken::default();
        for exact in [true, false] {
            let settings = NativeOptions {
                rational_certification: exact,
                ..Default::default()
            };
            let mut budget = Budget {
                start: Instant::now(),
                settings: &settings,
                cancel: &cancel,
                pivots: 0,
            };
            // The rounded assignment keeps z = 2; y must be recomputed.
            let repaired = repair_leaf(
                &m,
                &m,
                m.variables(),
                &[2., 0.49],
                &[true],
                &Options::default(),
                &mut budget,
            )
            .unwrap()
            .expect("z = 2 admits y = 0.5");
            assert_eq!(repaired[0], 2.);
            assert!((repaired[1] - 0.5).abs() <= 1e-9, "{repaired:?}");
            // z = 0 needs y = 2.5, outside its box: no point is invented.
            assert!(
                repair_leaf(
                    &m,
                    &m,
                    m.variables(),
                    &[0., 1.],
                    &[true],
                    &Options::default(),
                    &mut budget,
                )
                .unwrap()
                .is_none()
            );
        }
    }

    #[test]
    fn leaf_resplits_partition_the_integer_domain() {
        let m = model();
        let b = m.variables();
        // At the upper end the leaf value goes to the up child.
        assert_eq!(integral_resplit(&m, b, &[3., 0.]), Some((0, 2.)));
        assert_eq!(integral_resplit(&m, b, &[1., 0.]), Some((0, 1.)));
        assert_eq!(integral_resplit(&m, b, &[0., 0.]), Some((0, 0.)));
        // Fixed integer columns and continuous columns are never split.
        let fixed = Bounds::new(vec![2., 0.], vec![2., 1.]);
        assert_eq!(integral_resplit(&m, &fixed, &[2., 0.5]), None);
    }

    #[test]
    fn a_rejected_lp_split_keeps_the_parent_bound_in_both_children() {
        let m = model();
        let parent = Node {
            bound: Some(-7.),
            branch: None,
            depth: 4,
            basis: None,
            origin: None,
            estimate: Some(1.),
        };
        let (down, up) = split_integral_box(&parent, m.variables(), 0, 1., parent.bound);
        assert_eq!((down.bound, up.bound), (Some(-7.), Some(-7.)));
        assert_eq!((down.depth, up.depth), (5, 5));
        let (down, up) = (down.branch.unwrap(), up.branch.unwrap());
        assert_eq!((down.j, down.lower, down.upper), (0, 0., 1.));
        assert_eq!((up.j, up.lower, up.upper), (0, 2., 3.));
    }
}

#[cfg(test)]
mod known_bound_tests {
    use super::*;
    use lp_ip_craft::{CsrMatrix, ModelData, VariableKind};

    /// min sum y subject to sum w y >= 40: no two weights reach 40, so the
    /// optimum is 3, while the LP bound is 2 + 12/13. Without lattice
    /// rounding the stock tree branches (7 nodes); the known bound prunes
    /// the open nodes once the root incumbent attains it (1 node).
    fn cover() -> Model {
        let w = [3., 5., 7., 9., 11., 13., 15., 13., 11., 9.];
        Model::new(ModelData {
            objective: vec![1.; w.len()],
            objective_offset: 0.,
            sense: Sense::Minimize,
            variables: Bounds::new(vec![0.; w.len()], vec![1.; w.len()]),
            kinds: vec![VariableKind::Binary; w.len()],
            matrix: CsrMatrix::from_dense(1, w.len(), &w).unwrap(),
            rows: Bounds::new(vec![40.], vec![f64::INFINITY]),
        })
        .unwrap()
    }

    #[test]
    fn a_known_bound_closes_the_tree_once_an_incumbent_attains_it() {
        let m = cover();
        let settings = NativeOptions {
            objective_lattice: false,
            decomposition_min_variables: 1,
            ..Default::default()
        };
        let cancel = CancellationToken::default();
        let run = |known| {
            NativeSolver::new(settings.clone())
                .solve_bounded(
                    &m,
                    &Options::default(),
                    None,
                    &cancel,
                    &m,
                    None,
                    known,
                    None,
                    submip::WorkCredit::default(),
                    cutpool::Pool::default(),
                )
                .unwrap()
        };
        let stock = run(None);
        let bounded = run(Some(3.));
        for r in [&stock, &bounded] {
            assert_eq!(r.status, Status::Optimal);
            assert_eq!(r.evaluation.as_ref().unwrap().objective, 3.);
        }
        assert!(
            bounded.nodes < stock.nodes,
            "{} {}",
            bounded.nodes,
            stock.nodes
        );
        assert!(bounded.best_bound.unwrap() >= 3. - 1e-9);
        assert!(stock.best_bound.unwrap() <= 3. + 1e-9);
        // A whole-model bound disables the split, and says so.
        assert!(
            bounded
                .backend
                .effective_options
                .iter()
                .any(|(k, v)| k == "decompose" && v == "false")
        );
    }

    #[test]
    fn checked_root_lattice_bound_skips_the_duplicate_relaxation() {
        let model = cover();
        let start = WarmStart::from_primal(vec![0., 0., 0., 0., 0., 1., 1., 1., 0., 0.]);
        let settings = NativeOptions {
            objective_lattice: true,
            mir_cuts: true,
            mip_cut_rounds: 1,
            mip_diagnostics: true,
            root_incumbent_rounds: 4,
            ..Default::default()
        };
        let result = NativeSolver::new(settings)
            .solve(
                &model,
                &Options::default(),
                Some(&start),
                &CancellationToken::default(),
            )
            .unwrap();
        assert_eq!(result.status, Status::Optimal);
        assert_eq!(result.best_bound, Some(3.));
        assert_eq!(result.evaluation.unwrap().objective, 3.);
        assert_eq!(result.nodes, 1);
        let diagnostics = result.backend.effective_options;
        assert!(diagnostics.iter().any(|(k, v)| {
            k == "diagnostics.root_cut_stop" && v == "certified_lattice_at_root"
        }));
        assert!(
            diagnostics
                .iter()
                .all(|(k, v)| k != "diagnostics.root_incumbent_solves" || v == "0")
        );
    }
}

#[cfg(test)]
mod tree_restart_tests {
    use super::*;
    use lp_ip_craft::{CsrMatrix, ModelData, VariableKind};

    #[test]
    fn root_cutoff_restart_rebuilds_the_frontier_without_losing_the_bound() {
        let model = Model::new(ModelData {
            sense: Sense::Maximize,
            objective: vec![3., 4., -100.],
            objective_offset: 0.,
            variables: Bounds::new(vec![0.; 3], vec![1.; 3]),
            kinds: vec![VariableKind::Binary; 3],
            matrix: CsrMatrix::new(1, 3, vec![0, 2], vec![0, 1], vec![2., 3.]),
            rows: Bounds::new(vec![f64::NEG_INFINITY], vec![3.]),
        })
        .unwrap();
        let options = Options::default();
        let cancel = CancellationToken::default();
        let start = WarmStart::from_primal(vec![0.; 3]);
        for limit in [None, Some(3)] {
            let settings = NativeOptions {
                presolve: false,
                decompose: false,
                incumbent_heuristic: false,
                reduced_cost_fixing: false,
                // Exercise the restart before retained bounds can shrink the domain.
                retained_root_fixing: false,
                tree_restart_fixing_rate: 0.1,
                tree_restart_min_nodes: 1,
                node_limit: limit,
                ..Default::default()
            };
            let r = NativeSolver::new(settings)
                .solve(&model, &options, Some(&start), &cancel)
                .unwrap();
            assert_eq!(
                r.evaluation.unwrap().objective,
                if limit.is_some() { 3. } else { 4. }
            );
            assert!(r.best_bound.is_some_and(|b| b >= 4.));
            assert!(
                r.backend
                    .effective_options
                    .contains(&("diagnostics.tree_restarts".into(), "1".into()))
            );
            if let Some(limit) = limit {
                assert_eq!(r.status, Status::NodeLimit);
                assert_eq!(r.nodes, limit);
            } else {
                assert_eq!(r.status, Status::Optimal);
            }
        }
    }
}
