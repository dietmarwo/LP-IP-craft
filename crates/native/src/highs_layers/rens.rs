//! One RENS interval-tightening pass from HiGHS 1.16.0. See LICENSE-HiGHS.
use super::{BoundChange, BoundSide, DomainReason, ModelDomain};
use crate::{Budget, NativeOptions, stage6_primal::EndpointProbe};
use lp_ip_craft::{Bounds, CancellationToken, CsrMatrix, Model, ModelData, Sense, VariableKind};
use std::collections::HashSet;
use std::time::Instant;

pub struct RensInterval<'a> {
    pub order: &'a [usize],
    pub point: &'a [f64],
    pub feasibility: f64,
    pub target: f64,
}

/// Bounded independent replay of an endpoint clause in the captured LP box.
/// The resulting clause belongs to the private domain of that capture.
struct RensEndpointProof<'a> {
    model: &'a Model,
    bounds: Bounds,
    probe: EndpointProbe,
    budget: Budget<'a>,
}

impl<'a> RensEndpointProof<'a> {
    fn new(
        model: &'a Model,
        feasibility: f64,
        settings: &'a NativeOptions,
        cancel: &'a CancellationToken,
    ) -> Self {
        Self {
            model,
            bounds: model.variables().clone(),
            probe: EndpointProbe::new(model, feasibility),
            budget: Budget {
                start: Instant::now(),
                settings,
                cancel,
                pivots: 0,
            },
        }
    }

    fn update_bounds(&mut self, domain: &ModelDomain) {
        for (j, bounds) in domain.columns.iter().enumerate() {
            self.bounds.lower[j] = bounds.lower;
            self.bounds.upper[j] = bounds.upper;
        }
    }

    fn add_endpoint_clause(&mut self, domain: &mut ModelDomain, column: usize, value: f64) {
        self.update_bounds(domain);
        if let Some((anchor, fixed)) =
            self.probe
                .excludes_upper(self.model, &self.bounds, column, value, &self.budget)
        {
            domain.add_conflict(vec![
                BoundChange {
                    column,
                    side: BoundSide::Upper,
                    value,
                },
                BoundChange {
                    column: anchor,
                    side: BoundSide::Lower,
                    value: fixed,
                },
                BoundChange {
                    column: anchor,
                    side: BoundSide::Upper,
                    value: fixed,
                },
                BoundChange {
                    column,
                    side: BoundSide::Lower,
                    value,
                },
            ]);
        }
    }
}

fn proof_model(domain: &ModelDomain) -> Option<Model> {
    let n = domain.columns.len();
    let rows = domain.rows();
    let mut start = vec![0];
    let mut indices = Vec::new();
    let mut values = Vec::new();
    for row in rows {
        // The proof engine requires strictly ordered CSR. Keep the
        // propagation domain's original order intact.
        let mut entries = row.entries.clone();
        entries.sort_unstable_by_key(|&(j, _)| j);
        for (j, coefficient) in entries {
            indices.push(j);
            values.push(coefficient);
        }
        start.push(indices.len());
    }
    Model::new(ModelData {
        sense: Sense::Minimize,
        objective: vec![0.; n],
        objective_offset: 0.,
        variables: Bounds::new(
            domain.columns.iter().map(|col| col.lower).collect(),
            domain.columns.iter().map(|col| col.upper).collect(),
        ),
        kinds: domain
            .columns
            .iter()
            .map(|col| {
                if col.integral {
                    VariableKind::Integer
                } else {
                    VariableKind::Continuous
                }
            })
            .collect(),
        matrix: CsrMatrix::new(rows.len(), n, start, indices, values),
        rows: Bounds::new(
            rows.iter().map(|row| row.lower).collect(),
            rows.iter().map(|row| row.upper).collect(),
        ),
    })
    .ok()
}

/// First pass on an unchanged relaxation point. The caller owns
/// reoptimization, backtracking, and child-MIP launch. The optional proof
/// probe has the supplied budget and stays within the starting box.
pub fn rens_interval_pass(
    domain: &mut ModelDomain,
    interval: RensInterval<'_>,
    probe_budget: Option<(&NativeOptions, &CancellationToken)>,
    mut observe: impl FnMut(BoundChange, &ModelDomain),
) -> u64 {
    let RensInterval {
        order,
        point,
        feasibility,
        target,
    } = interval;
    if domain.conflict.is_some() {
        return 0;
    }
    let total = domain
        .columns
        .iter()
        .filter(|col| col.integral && col.lower != col.upper)
        .count();
    if total == 0 || target <= 0. {
        return 0;
    }
    let stop_rate = (1. - 0.9_f64).min(target);
    let mut fixed = HashSet::new();
    let mut checked = domain.changes.len();
    let model = probe_budget.and_then(|_| proof_model(domain));
    let mut proof = probe_budget
        .zip(model.as_ref())
        .map(|((settings, cancel), model)| {
            RensEndpointProof::new(model, feasibility, settings, cancel)
        });
    for &column in order {
        let bounds = domain.columns[column];
        if bounds.lower == bounds.upper {
            continue;
        }
        let down = (point[column] + feasibility).floor().min(bounds.upper);
        let up = (point[column] - feasibility).ceil().max(bounds.lower);
        for (side, value) in [(BoundSide::Lower, down), (BoundSide::Upper, up)] {
            let bounds = domain.columns[column];
            let tightens = match side {
                BoundSide::Lower => value > bounds.lower,
                BoundSide::Upper => value < bounds.upper,
            };
            if tightens {
                let change = BoundChange {
                    column,
                    side,
                    value,
                };
                if let (BoundSide::Upper, Some(proof)) = (side, proof.as_mut()) {
                    proof.add_endpoint_clause(domain, column, value);
                }
                domain.change_bound(change, DomainReason::Branch);
                domain.propagate();
                observe(change, domain);
                if domain.conflict.is_some() {
                    return proof.map_or(0, |proof| proof.probe.proofs);
                }
            }
        }
        if let Some(proof) = proof.as_mut() {
            proof.update_bounds(domain);
            proof.probe.remember(proof.model, &proof.bounds, column);
        }
        for record in &domain.changes[checked..] {
            let j = record.change.column;
            let bounds = domain.columns[j];
            if bounds.integral && bounds.lower == bounds.upper {
                fixed.insert(j);
            }
        }
        checked = domain.changes.len();
        if fixed.len() as f64 / total as f64 >= stop_rate {
            break;
        }
    }
    proof.map_or(0, |proof| proof.probe.proofs)
}
