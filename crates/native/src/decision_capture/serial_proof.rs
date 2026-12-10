//! Frozen-driver transitions for the pinned serial reference.
//! See the crate's LICENSE-HiGHS for the translated control flow.

use crate::{Budget, Lp, NativeOptions, controls, serial_root};
use lp_ip_craft::{
    Bounds, CancellationToken, Error, Model, Options, Result, Status, safe_dual_bound_with_bounds,
};
use std::time::Instant;

pub use crate::serial_root::{LpStep, RootProof, RootSetup};

fn local_budget<'a>(settings: &'a NativeOptions, cancel: &'a CancellationToken) -> Budget<'a> {
    Budget {
        start: Instant::now(),
        settings,
        cancel,
        pivots: 0,
    }
}

/// Certificate checks use the original model and exactly one active domain.
pub fn dual_bound(model: &Model, bounds: &Bounds, multipliers: &[f64]) -> Result<Option<f64>> {
    Ok(safe_dual_bound_with_bounds(model, bounds, multipliers)?.bound)
}

/// Recheck a numerical proposal with the same repair used in the live tree.
pub fn repaired_dual_bound(
    model: &Model,
    bounds: &Bounds,
    multipliers: Vec<f64>,
) -> Result<Option<f64>> {
    Ok(serial_root::verified_dual(model, bounds, multipliers)?.1)
}

/// An infeasible LP closes the improving region only after a positive margin.
pub fn farkas(model: &Model, bounds: &Bounds, prices: &[f64]) -> Result<Option<f64>> {
    serial_root::farkas(model, bounds, prices)
}

#[derive(Clone, Copy)]
pub enum Operation {
    Root,
    Down(usize, f64),
    Up(usize, f64),
    Restore,
}

impl Operation {
    /// Apply a split or restore the original parent box verbatim.
    pub fn domain(self, parent: &Bounds) -> Result<Bounds> {
        let mut bounds = parent.clone();
        match self {
            Self::Down(col, value) | Self::Up(col, value) => {
                if col >= bounds.lower.len() || !value.is_finite() || value.fract() != 0. {
                    return Err(Error::InvalidInput("invalid frozen split".into()));
                }
                match self {
                    Self::Down(..) => bounds.upper[col] = bounds.upper[col].min(value),
                    _ => bounds.lower[col] = bounds.lower[col].max(value),
                }
            }
            Self::Root | Self::Restore => (),
        }
        bounds.validate(parent.lower.len(), "serial proof domain")?;
        Ok(bounds)
    }
}

/// Run the exact same ordered branch and backtrack relaxations with native
/// LP responses. The optional reference statuses are installed at the root.
pub fn tree(
    model: &Model,
    operations: &[Operation],
    imported_basis: Option<&[usize]>,
    pricing: Option<(&[usize], &[f64])>,
    settings: &NativeOptions,
    cancel: &CancellationToken,
) -> Result<Vec<LpStep>> {
    let mut budget = local_budget(settings, cancel);
    let mut lp = Lp::new(
        model,
        &vec![true; model.m()],
        &vec![true; model.n()],
        controls(model, &Options::default(), settings),
    )?;
    if let Some(statuses) = imported_basis {
        lp.decision_import_basis(statuses, pricing)?;
    }
    let mut trace = Vec::new();
    let mut parents = Vec::new();
    let mut domain = model.variables().clone();
    for (i, &op) in operations.iter().enumerate() {
        match op {
            Operation::Root if i == 0 => (),
            Operation::Root => return Err(Error::InvalidInput("second root".into())),
            Operation::Restore => {
                let (parent, basis) = parents
                    .pop()
                    .ok_or_else(|| Error::InvalidInput("restore without parent".into()))?;
                domain = parent;
                lp.set_bounds(&domain.lower, &domain.upper)?;
                lp.restore(&basis);
            }
            Operation::Down(..) | Operation::Up(..) => {
                let child = op.domain(&domain)?;
                parents.push((domain, lp.snapshot()));
                domain = child;
                lp.set_bounds(&domain.lower, &domain.upper)?;
            }
        }
        let step = serial_root::solve_lp(&mut lp, model, &domain, &mut budget)?;
        let stopped = step.status != Status::Optimal;
        trace.push(step);
        if stopped {
            break;
        }
    }
    Ok(trace)
}

#[cfg(feature = "simplex-ab")]
pub(crate) fn node_requests(
    model: &Model,
    nodes: &[crate::simplex_ab::ReplayNode],
    settings: &NativeOptions,
    cancel: &CancellationToken,
) -> Result<Vec<crate::simplex_ab::ReplayStep>> {
    let mut budget = local_budget(settings, cancel);
    let mut lp = Lp::new(
        model,
        &vec![true; model.m()],
        &vec![true; model.n()],
        controls(model, &Options::default(), settings),
    )?;
    let mut trace = Vec::with_capacity(nodes.len());
    for node in nodes {
        let prepare = Instant::now();
        lp.set_bounds(&node.bounds.lower, &node.bounds.upper)?;
        lp.decision_import_basis(&node.basis, Some((&node.order, &node.weights)))?;
        let preparation_seconds = prepare.elapsed().as_secs_f64();
        let lp = serial_root::solve_lp(&mut lp, model, &node.bounds, &mut budget)?;
        trace.push(crate::simplex_ab::ReplayStep {
            lp,
            preparation_seconds,
        });
    }
    Ok(trace)
}

pub fn setup(
    model: &Model,
    start: &[f64],
    options: &Options,
    settings: &NativeOptions,
    cancel: &CancellationToken,
) -> Result<RootSetup> {
    serial_root::setup_with_budget(model, start, options, &local_budget(settings, cancel))
}

pub fn root_lp(
    model: &Model,
    domain: &Bounds,
    restart: bool,
    settings: &NativeOptions,
    cancel: &CancellationToken,
) -> Result<(LpStep, u64)> {
    serial_root::root_lp_with_budget(model, domain, restart, &mut local_budget(settings, cancel))
}

pub fn root_proof(
    model: &Model,
    start: &[f64],
    settings: &NativeOptions,
    cancel: &CancellationToken,
) -> Result<RootProof> {
    serial_root::root_proof_with_budget(
        model,
        start,
        &Options::default(),
        &mut local_budget(settings, cancel),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use lp_ip_craft::{CsrMatrix, ModelData, Sense, VariableKind};

    #[test]
    fn signed_warm_root_certificates_preserve_original_offset_and_scope() {
        for (sense, sign, optimum) in [(Sense::Minimize, 1., 9.25), (Sense::Maximize, -1., 5.25)] {
            let model = Model::new(ModelData {
                sense,
                objective: vec![1., 0.],
                objective_offset: 7.25,
                variables: Bounds::new(vec![f64::NEG_INFINITY, 0.], vec![f64::INFINITY, 1.]),
                kinds: vec![VariableKind::Continuous, VariableKind::Binary],
                rows: Bounds::new(vec![2.], vec![f64::INFINITY]),
                matrix: CsrMatrix::new(1, 2, vec![0, 2], vec![0, 1], vec![sign, -3.]),
            })
            .unwrap();
            let cancel = CancellationToken::default();
            let settings = NativeOptions::default();
            let proof = root_proof(&model, &[2. * sign, 0.], &settings, &cancel).unwrap();
            assert_eq!(proof.verified_original_bound, Some(optimum));
            assert_eq!(proof.setup.certified_point, Some(vec![2. * sign, 0.]));
            assert_eq!(model.variables().upper[0], f64::INFINITY);
            let bad = root_proof(&model, &[sign, 0.], &settings, &cancel).unwrap();
            assert_eq!(bad.setup.eligibility, "rejected_start");
            assert!(bad.verified_original_bound.is_none());
            assert_eq!(bad.pivots, 0);
        }
    }
}
