use super::{Lp, State};
use crate::Budget;
use crate::simplex_ab::{self, BoundEdit, Limits, Matrix, Request, Side};
use lp_ip_craft::{Error, Model, Result, Status};

impl From<State> for Side {
    fn from(state: State) -> Self {
        match state {
            State::Lower => Self::Lower,
            State::Basic => Self::Basic,
            State::Upper => Self::Upper,
            State::Zero => Self::Zero,
        }
    }
}

impl From<Side> for State {
    fn from(side: Side) -> Self {
        match side {
            Side::Lower => Self::Lower,
            Side::Basic => Self::Basic,
            Side::Upper => Self::Upper,
            Side::Zero => Self::Zero,
        }
    }
}

impl Lp {
    #[cfg(feature = "decision-capture")]
    pub(crate) fn record_node_replay(&self) {
        use crate::decision_capture::{floats, write_to};
        write_to("LPIP_SIMPLEX_AB_NODE_FILE", || {
            let Matrix {
                cols,
                rows,
                starts,
                indices,
                values,
            } = self.reference_matrix();
            let scales = self
                .col_scale
                .iter()
                .copied()
                .chain(self.row_scale.iter().map(|s| 1. / s));
            let original_bounds = |scaled: &[f64]| {
                scaled
                    .iter()
                    .zip(scales.clone())
                    .map(|(v, s)| v * s)
                    .collect::<Vec<_>>()
            };
            let cost: Vec<_> = self.cost0[..self.n]
                .iter()
                .zip(&self.col_scale)
                .map(|(c, s)| c * self.cost_scale / s)
                .collect();
            let sides: Vec<_> = self
                .state
                .iter()
                .map(|s| match s {
                    State::Lower => 0,
                    State::Basic => 1,
                    State::Upper => 2,
                    State::Zero => 3,
                })
                .collect();
            format!(
                r#"{{"cols":{cols},"rows":{rows},"start":{starts:?},"index":{indices:?},"value":{},"cost":{},"lower":{},"upper":{},"basis":{sides:?},"order":{:?},"weights":{}}}"#,
                floats(&values),
                floats(&cost),
                floats(&original_bounds(&self.lower)),
                floats(&original_bounds(&self.upper)),
                self.basic,
                floats(&self.weight)
            )
        });
    }

    fn reference_matrix(&self) -> Matrix {
        let values = (0..self.n)
            .flat_map(|j| (self.col_start[j]..self.col_start[j + 1]).map(move |e| (j, e)))
            .map(|(j, e)| {
                self.col_value[e] / (self.col_scale[j] * self.row_scale[self.col_index[e]])
            })
            .collect();
        Matrix {
            cols: self.n,
            rows: self.m,
            starts: self.col_start.clone(),
            indices: self.col_index.clone(),
            values,
        }
    }

    pub(super) fn solve_reference(
        &mut self,
        factory: simplex_ab::Factory,
        budget: &mut Budget<'_>,
    ) -> Result<Status> {
        if self.reference.is_none() {
            self.reference = Some(factory(self.reference_matrix())?);
            simplex_ab::loaded();
        }
        let scales = self
            .col_scale
            .iter()
            .copied()
            .chain(self.row_scale.iter().map(|s| 1. / s));
        let bounds = |scaled: &[f64]| {
            scaled
                .iter()
                .zip(scales.clone())
                .map(|(v, s)| v * s)
                .collect()
        };
        let (remaining, seconds) = crate::work_budget::reference_allowance();
        let iterations = budget
            .settings
            .iteration_limit
            .map_or(remaining, |limit| {
                remaining.min(limit.saturating_sub(budget.pivots))
            })
            .min(self.iteration_guard);
        if seconds == Some(0.) {
            return Ok(Status::TimeLimit);
        }
        if iterations == 0 {
            return Ok(Status::IterationLimit);
        }
        let tolerance_ratio = if self.reference_polish { 0.001 } else { 0.1 };
        let limits = Limits {
            seconds,
            iterations,
            primal_tolerance: (tolerance_ratio * self.controls.feasibility).clamp(1e-10, 1e-7),
            dual_tolerance: (tolerance_ratio * self.controls.dual).clamp(1e-10, 1e-7),
            unweighted: !self.controls.steepest_edge,
        };
        let basis: Vec<_> = self.state.iter().copied().map(Side::from).collect();
        let engine = self.reference.as_mut().unwrap();
        let updated = self.reference_changes.as_mut().and_then(|changes| {
            changes.sort_unstable();
            changes.dedup();
            let edits: Vec<_> = changes
                .iter()
                .map(|&index| {
                    let scale = if index < self.n {
                        self.col_scale[index]
                    } else {
                        1. / self.row_scale[index - self.n]
                    };
                    BoundEdit {
                        index,
                        lower: self.lower[index] * scale,
                        upper: self.upper[index] * scale,
                    }
                })
                .collect();
            engine.solve_bound_edits(&edits, &basis, limits, budget.cancel)
        });
        let answer = match updated {
            Some(answer) => answer?,
            None => engine.solve(
                Request {
                    lower: bounds(&self.lower),
                    upper: bounds(&self.upper),
                    costs: self.cost0[..self.n]
                        .iter()
                        .zip(&self.col_scale)
                        .map(|(c, s)| c * self.cost_scale / s)
                        .collect(),
                    basis,
                    seconds: limits.seconds,
                    iterations: limits.iterations,
                    primal_tolerance: limits.primal_tolerance,
                    dual_tolerance: limits.dual_tolerance,
                    unweighted: limits.unweighted,
                },
                budget.cancel,
            )?,
        };
        // A budget stop may have occurred before the backend applied edits.
        self.reference_changes = if matches!(
            answer.status,
            Status::Cancelled | Status::TimeLimit | Status::IterationLimit
        ) {
            None
        } else {
            let mut changes = self.reference_changes.take().unwrap_or_default();
            changes.clear();
            Some(changes)
        };
        simplex_ab::reference(answer.reused);
        if answer.iterations > iterations {
            return Err(Error::Backend(
                "reference LP exceeded its pivot allotment".into(),
            ));
        }
        crate::work_budget::reference_pivots(answer.iterations);
        budget.pivots += answer.iterations;
        if matches!(
            answer.status,
            Status::TimeLimit | Status::Cancelled | Status::IterationLimit
        ) {
            return Ok(budget.stop().unwrap_or(answer.status));
        }
        if answer.basis.len() == self.n + self.m
            && answer.basic.len() == self.m
            && answer
                .basic
                .iter()
                .all(|&j| j < self.n + self.m && answer.basis[j] == Side::Basic)
        {
            self.basic = answer.basic;
            for (state, side) in self.state.iter_mut().zip(answer.basis) {
                *state = side.into();
            }
        } else if answer.status == Status::Optimal {
            return Ok(Status::NumericalFailure);
        }
        self.lu = None;
        self.primal_stale = true;
        self.dual_stale = true;
        if answer.status == Status::Optimal {
            if answer.values.len() != self.x.len()
                || answer.reduced_costs.len() != self.x.len()
                || answer.row_duals.len() != self.m
            {
                return Ok(Status::NumericalFailure);
            }
            for (j, s) in scales.enumerate() {
                self.x[j] = answer.values[j] / s;
                self.d[j] = answer.reduced_costs[j] * s / self.cost_scale;
            }
            for (k, &price) in answer.row_duals.iter().enumerate() {
                self.pi[k] = price / (self.cost_scale * self.row_scale[k]);
            }
        }
        if let Some(ray) = answer.dual_ray.filter(|v| v.len() == self.m) {
            self.ray = Some(
                ray.iter()
                    .zip(&self.row_scale)
                    .map(|(v, s)| v / s)
                    .collect(),
            );
        }
        if let Some(ray) = answer.primal_ray.filter(|v| v.len() == self.n) {
            let mut out = vec![0.; self.col_of.len()];
            for (&c, v) in self.cols.iter().zip(ray) {
                out[c] = v;
            }
            self.recession = Some(out);
        }
        Ok(answer.status)
    }

    pub(super) fn reference_weights(&mut self, model: &Model, row: usize) -> Option<Vec<f64>> {
        let mut rho = vec![0.; self.m];
        if !self.reference.as_mut()?.tableau_row(row, &mut rho) {
            return None;
        }
        let mut weights = vec![0.; model.m()];
        for (&original, weight) in self.rows.iter().zip(rho) {
            weights[original] = weight;
        }
        weights.iter().all(|w| w.is_finite()).then_some(weights)
    }
}
