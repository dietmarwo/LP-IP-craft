//! Bounded checked-start proof in the original coordinate space.

use crate::{
    Budget, Lp, controls,
    dyadic::Dy,
    incumbent, mip_presolve, oriented,
    root_fix::{self, Deduction, RootDeductions},
    root_incumbent::integral_carrier,
};
use lp_ip_craft::{
    Bounds, Model, Options, Result, Status, VariableKind, check, safe_farkas_margin,
};
#[cfg(feature = "decision-capture")]
use std::time::Instant;

/// Result of the reference-order root setup. All bounds inside the box
/// are conditional on the objective cutoff.
#[cfg_attr(not(feature = "decision-capture"), allow(dead_code))]
pub struct RootSetup {
    pub checked_objective: f64,
    pub certified_objective: Option<f64>,
    pub certified_point: Option<Vec<f64>>,
    pub eligibility: &'static str,
    pub carrier: Option<usize>,
    pub oriented_cutoff: Option<f64>,
    pub cap_domain: Option<Bounds>,
    pub deductions: Vec<Deduction>,
    pub complete: bool,
    pub conflict: bool,
    pub projected_domain: Option<Bounds>,
}

/// Check a supplied start in original coordinates, establish the objective
/// representative, install the cap, then propagate before the first LP.
pub(crate) fn setup_with_budget(
    model: &Model,
    start: &[f64],
    options: &Options,
    budget: &Budget<'_>,
) -> Result<RootSetup> {
    let check = check::evaluate(model, start, &options.tolerances)?;
    let mut result = RootSetup {
        checked_objective: check.objective,
        certified_objective: None,
        certified_point: None,
        eligibility: "rejected_start",
        carrier: None,
        oriented_cutoff: None,
        cap_domain: None,
        deductions: Vec::new(),
        complete: false,
        conflict: false,
        projected_domain: None,
    };
    if !check.feasible_candidate {
        return Ok(result);
    }
    result.eligibility = "unsupported_carrier";
    let mut point = start.to_vec();
    let Some(carrier) = integral_carrier(model) else {
        return Ok(result);
    };
    for (j, kind) in model.kinds().iter().enumerate() {
        if kind.is_integral() || j == carrier {
            point[j] = point[j].round();
        }
    }
    result.carrier = Some(carrier);
    result.eligibility = "unverified_start";
    if incumbent::upper(model, &point).is_none() {
        return Ok(result);
    }
    // Feasibility was independently enclosed above. Compute the objective
    // directly in dyadic arithmetic so an outward increment from the
    // generic upper-bound routine cannot change the objective lattice step.
    result.eligibility = "unrepresentable_cutoff";
    let offset = oriented(model, model.objective_offset());
    let carrier_value = oriented(model, model.objective()[carrier] * point[carrier]);
    let Some((lower, upper)) = Dy::from_f64(carrier_value)
        .and_then(|value| value.add(&Dy::from_f64(offset)?))
        .and_then(|value| value.bracket())
    else {
        return Ok(result);
    };
    if lower != upper {
        return Ok(result);
    }
    result.certified_objective = Some(oriented(model, upper));
    result.certified_point = Some(point);
    let mut data = model.data().clone();
    data.kinds[carrier] = VariableKind::Integer;
    let canonical = Model::new(data)?;
    let cutoff = root_fix::improving_cutoff(&canonical, upper, true);
    let mut domain = canonical.variables().clone();
    // The carrier is integral at an optimum. Derive its improving bound
    // directly instead of recovering the integer from an outward LP cutoff.
    // The cutoff itself can be subnormal when the preceding value is zero.
    if carrier_value.abs() >= (1_u64 << 52) as f64 {
        return Ok(result);
    }
    let cap = carrier_value - 1.;
    let last = Dy::from_f64(cap).and_then(|v| v.add(&Dy::from_f64(offset)?));
    let above_last = last
        .and_then(|last| Dy::from_f64(cutoff)?.cmp(&last))
        .is_some_and(|order| order.is_gt());
    if !above_last || cutoff > upper {
        return Ok(result);
    }
    if oriented(model, model.objective()[carrier]) > 0. {
        domain.upper[carrier] = domain.upper[carrier].min(cap)
    } else {
        domain.lower[carrier] = domain.lower[carrier].max(-cap)
    }
    result.eligibility = "eligible";
    result.oriented_cutoff = Some(cutoff);
    result.cap_domain = Some(domain.clone());
    if domain.lower[carrier] > domain.upper[carrier] {
        result.complete = true;
        result.conflict = true;
        return Ok(result);
    }
    let deductions = RootDeductions::default().apply(&canonical, &domain, None, cutoff, budget)?;
    result.deductions = deductions.changes;
    result.complete = deductions.complete;
    result.conflict = deductions.conflict.is_some();
    result.projected_domain = Some(deductions.bounds);
    Ok(result)
}

/// Measured LP response on a single frozen search path.
pub struct LpStep {
    #[cfg(feature = "decision-capture")]
    pub bounds: Bounds,
    pub status: Status,
    #[cfg(feature = "decision-capture")]
    pub point: Option<Vec<f64>>,
    #[cfg(feature = "decision-capture")]
    pub row_duals: Option<Vec<f64>>,
    #[cfg(feature = "decision-capture")]
    pub basis: String,
    #[cfg(feature = "decision-capture")]
    pub objective: Option<f64>,
    #[cfg(feature = "decision-capture")]
    pub safe_bound: Option<f64>,
    pub farkas_margin: Option<f64>,
    #[cfg(feature = "decision-capture")]
    pub pivots: u64,
    #[cfg(feature = "decision-capture")]
    pub lp_seconds: f64,
    #[cfg(feature = "decision-capture")]
    pub verification_seconds: f64,
}

pub(crate) fn solve_lp(
    lp: &mut Lp,
    model: &Model,
    bounds: &Bounds,
    budget: &mut Budget<'_>,
) -> Result<LpStep> {
    #[cfg(feature = "decision-capture")]
    let before = budget.pivots;
    #[cfg(feature = "decision-capture")]
    let clock = Instant::now();
    let status = lp.solve(budget, false)?;
    #[cfg(feature = "decision-capture")]
    let lp_seconds = clock.elapsed().as_secs_f64();
    #[cfg(feature = "decision-capture")]
    let clock = Instant::now();
    #[cfg(feature = "decision-capture")]
    let (point, row_duals, objective, safe_bound, farkas_margin) = match status {
        Status::Optimal => {
            let point = lp.point();
            let evaluation = check::evaluate(model, &point, &Options::default().tolerances)?;
            let row_dual = lp.duals(model).row_duals;
            let (row_dual, bound) = verified_dual(model, bounds, row_dual)?;
            (
                Some(point),
                Some(row_dual),
                Some(evaluation.objective),
                bound,
                None,
            )
        }
        Status::Infeasible => {
            let ray = lp.infeasibility_prices(model);
            let bound = ray
                .as_ref()
                .map(|ray| farkas(model, bounds, ray))
                .transpose()?
                .flatten();
            (None, ray, None, None, bound)
        }
        _ => (None, None, None, None, None),
    };
    #[cfg(not(feature = "decision-capture"))]
    let farkas_margin = if status == Status::Infeasible {
        lp.infeasibility_prices(model)
            .map(|ray| farkas(model, bounds, &ray))
            .transpose()?
            .flatten()
    } else {
        None
    };
    Ok(LpStep {
        #[cfg(feature = "decision-capture")]
        bounds: bounds.clone(),
        status,
        #[cfg(feature = "decision-capture")]
        basis: lp.decision_basis_json(),
        #[cfg(feature = "decision-capture")]
        point,
        #[cfg(feature = "decision-capture")]
        row_duals,
        #[cfg(feature = "decision-capture")]
        objective,
        #[cfg(feature = "decision-capture")]
        safe_bound,
        farkas_margin,
        #[cfg(feature = "decision-capture")]
        pivots: budget.pivots - before,
        #[cfg(feature = "decision-capture")]
        lp_seconds,
        #[cfg(feature = "decision-capture")]
        verification_seconds: clock.elapsed().as_secs_f64(),
    })
}

/// Run a first improving LP and an optional fixed-row restart LP. Proofs
/// are rechecked against the original rows, even on the restarted kernel.
pub(crate) fn root_lp_with_budget(
    model: &Model,
    domain: &Bounds,
    restart: bool,
    budget: &mut Budget<'_>,
) -> Result<(LpStep, u64)> {
    let mut data = model.data().clone();
    data.variables.clone_from(domain);
    let mut restricted = Model::new(data)?;
    let folded = if restart {
        mip_presolve::fold_fixed_rows(&mut restricted, budget)?
    } else {
        0
    };
    let mut lp = Lp::new(
        &restricted,
        &vec![true; model.m()],
        &vec![true; model.n()],
        controls(&restricted, &Options::default(), budget.settings),
    )?;
    Ok((solve_lp(&mut lp, model, domain, budget)?, folded))
}

/// End-to-end proof in the improving region, with a shared time and pivot
/// budget for original start admission, setup, first LP and certified retry.
pub struct RootProof {
    pub setup: RootSetup,
    pub first_lp: Option<LpStep>,
    pub restart_lp: Option<LpStep>,
    pub fixed_rows: u64,
    pub verified_original_bound: Option<f64>,
    pub pivots: u64,
}

pub(crate) fn root_proof_with_budget(
    model: &Model,
    start: &[f64],
    options: &Options,
    budget: &mut Budget<'_>,
) -> Result<RootProof> {
    let initial_pivots = budget.pivots;
    let setup = setup_with_budget(model, start, options, budget)?;
    let mut result = RootProof {
        setup,
        first_lp: None,
        restart_lp: None,
        fixed_rows: 0,
        verified_original_bound: None,
        pivots: 0,
    };
    if !result.setup.complete || budget.stop().is_some() {
        return Ok(result);
    }
    if result.setup.conflict {
        result.verified_original_bound = result.setup.certified_objective;
    } else if let Some(bounds) = result.setup.projected_domain.as_ref() {
        let (first, _) = root_lp_with_budget(model, bounds, false, budget)?;
        let mut certified = first.farkas_margin.is_some();
        let retry = first.status == Status::Infeasible && !certified && budget.stop().is_none();
        result.first_lp = Some(first);
        if retry {
            let (restart, fixed_rows) = root_lp_with_budget(model, bounds, true, budget)?;
            certified = restart.farkas_margin.is_some();
            result.restart_lp = Some(restart);
            result.fixed_rows = fixed_rows;
        }
        if certified {
            result.verified_original_bound = result.setup.certified_objective;
        }
    }
    result.pivots = budget.pivots - initial_pivots;
    Ok(result)
}

/// Strict verification of the supplied row ray in the exact active box.
pub(crate) fn farkas(model: &Model, bounds: &Bounds, prices: &[f64]) -> Result<Option<f64>> {
    Ok(safe_farkas_margin(model, bounds, prices)?
        .bound
        .filter(|x| *x > 0.))
}

#[cfg(feature = "decision-capture")]
pub(crate) fn verified_dual(
    model: &Model,
    bounds: &Bounds,
    prices: Vec<f64>,
) -> Result<(Vec<f64>, Option<f64>)> {
    let checked = lp_ip_craft::safe_dual_bound_with_bounds(model, bounds, &prices)?;
    if checked.status == lp_ip_craft::SafeBoundStatus::UnboundedVariable {
        if let Some((repaired, bound)) = crate::one_sided::grid_dual_bound(model, bounds, &prices)?
        {
            return Ok((repaired, Some(bound)));
        }
    }
    Ok((prices, checked.bound))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{CancellationToken, NativeOptions, NativeSolver, WarmStart};
    use lp_ip_craft::{CsrMatrix, LpIpSolver, ModelData, Sense};

    #[test]
    fn checked_start_proof_closes_or_falls_back_to_the_original_model() {
        let model = Model::new(ModelData {
            sense: Sense::Minimize,
            objective: vec![1., 0.],
            objective_offset: 0.,
            variables: Bounds::new(vec![0., 1.], vec![3., 3.]),
            kinds: vec![VariableKind::Continuous, VariableKind::Integer],
            matrix: CsrMatrix::from_dense(1, 2, &[1., -1.]).unwrap(),
            rows: Bounds::new(vec![0.], vec![f64::INFINITY]),
        })
        .unwrap();
        let options = Options::default();
        let cancel = CancellationToken::default();
        for (value, trial) in [(1., "verified"), (2., "unresolved"), (0., "rejected_start")] {
            let start = WarmStart::from_primal(vec![value, 1.]);
            let result = NativeSolver::new(NativeOptions {
                checked_start_root_proof: true,
                tree_threads: 1,
                ..NativeOptions::default()
            })
            .solve(&model, &options, Some(&start), &cancel)
            .unwrap();
            assert_eq!(result.status, Status::Optimal);
            assert_eq!(result.best_bound, Some(1.));
            assert!(result.evaluation.unwrap().feasible_candidate);
            assert!(
                result.backend.effective_options.iter().any(|(key, value)| {
                    key == "diagnostics.serial_root_outcome" && value == trial
                }),
                "value={value}, expected trial={trial}, trial diagnostics={:?}",
                result
                    .backend
                    .effective_options
                    .iter()
                    .filter(|(key, _)| key.starts_with("diagnostics.serial_root_"))
                    .collect::<Vec<_>>()
            );
        }
        let start = WarmStart::from_primal(vec![1., 1.]);
        let result = NativeSolver::new(NativeOptions {
            checked_start_root_proof: true,
            iteration_limit: Some(0),
            tree_threads: 1,
            ..NativeOptions::default()
        })
        .solve(&model, &options, Some(&start), &cancel)
        .unwrap();
        assert_eq!(result.status, Status::IterationLimit);
        assert_eq!(result.iterations, 0);
    }
}
