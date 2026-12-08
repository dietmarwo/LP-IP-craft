//! Local serial RENS transitions, exercised independently of the main tree.
//!
//! Side ordering follows HighsPrimalHeuristics::RENS at f3f113d. The copied
//! behavior is covered by ../../LICENSE-HiGHS. Native row propagation is a
//! conservative substitute for the reference's domain and inference stores.
use crate::{
    Budget, NativeOptions, diagnostics::PropagationStats, mixed, proof_conflicts, propagate,
};
use lp_ip_craft::{Bounds, CancellationToken, Error, Model, Result, Tolerances};

#[derive(Clone, Copy)]
enum Side {
    Lower,
    Upper,
}

impl Side {
    fn label(self) -> &'static str {
        match self {
            Self::Lower => "lower",
            Self::Upper => "upper",
        }
    }

    fn restrict(self, bounds: &mut Bounds, col: usize, value: f64) {
        match self {
            Self::Lower => bounds.lower[col] = bounds.lower[col].max(value),
            Self::Upper => bounds.upper[col] = bounds.upper[col].min(value),
        }
    }

    fn sibling(self, value: f64) -> (Self, f64) {
        match self {
            Self::Lower => (Self::Upper, value - 1.),
            Self::Upper => (Self::Lower, value + 1.),
        }
    }
}

/// A phase limit keeps the tested side open.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Disposition {
    Live,
    Conflict,
    Stopped,
}

impl Disposition {
    /// Stable replay label.
    pub fn label(self) -> &'static str {
        match self {
            Self::Live => "live",
            Self::Conflict => "conflict",
            Self::Stopped => "stopped",
        }
    }
}

/// Only a witnessed local contradiction may close a side. A live box records
/// the deductions obtained within the native propagation engine's work caps.
pub struct Trial {
    side: Side,
    pub col: usize,
    pub value: f64,
    pub bounds: Bounds,
    pub changed: Vec<usize>,
    pub outcome: Disposition,
    pub exact_rows: u64,
    pub exact_terms: u64,
    pub mixed_rows: u64,
    pub mixed_terms: u64,
    pub propagation_limited: bool,
    pub discovered_endpoint: Option<(usize, f64)>,
}

impl Trial {
    /// Side of the column restriction.
    pub fn side(&self) -> &'static str {
        self.side.label()
    }
}

struct Local<'a> {
    model: &'a Model,
    tolerances: Tolerances,
    budget: Budget<'a>,
    replay_conflict: Vec<proof_conflicts::Literal>,
}

impl Local<'_> {
    fn trial(&self, parent: &Bounds, col: usize, side: Side, value: f64, use_mixed: bool) -> Trial {
        let mut bounds = parent.clone();
        let mut changed = Vec::new();
        let mut exact = propagate::Domain::new(self.model, true, self.tolerances.feasibility);
        let mut mixed = mixed::Domain::new(self.model, use_mixed, self.tolerances.feasibility);
        exact.enable_statistics();
        let stats = |stats: Option<PropagationStats>| {
            let stats = stats.unwrap_or_default();
            (stats.rows_dequeued, stats.terms_examined)
        };
        let outcome = if self.budget.stop().is_some() {
            Disposition::Stopped
        } else {
            side.restrict(&mut bounds, col, value);
            changed.push(col);
            changed.extend((0..self.model.n()).filter(|&j| {
                j != col
                    && (parent.lower[j] != self.model.variables().lower[j]
                        || parent.upper[j] != self.model.variables().upper[j])
            }));
            let mut replay_pool = proof_conflicts::Pool::default();
            if !self.replay_conflict.is_empty() {
                replay_pool.add_primal(self.replay_conflict.clone());
            }
            let mut discarded_bound = f64::INFINITY;
            if bounds.lower[col] > bounds.upper[col]
                || !replay_pool.apply(&mut bounds, &mut changed, &mut discarded_bound)
                || !exact.apply(&mut bounds, &mut changed, &self.budget)
                || !mixed.apply(self.model, &mut bounds, &mut changed, &self.budget)
                || (use_mixed && !exact.apply(&mut bounds, &mut changed, &self.budget))
            {
                Disposition::Conflict
            } else if self.budget.stop().is_some() {
                Disposition::Stopped
            } else {
                Disposition::Live
            }
        };
        let (exact_rows, exact_terms) = stats(exact.statistics());
        let (mixed_rows, mixed_terms) = (mixed.stats.visits, mixed.stats.terms);
        let propagation_limited =
            exact.statistics().unwrap_or_default().work_limit_exits > 0 || mixed.stats.limits > 0;
        let mut visited = vec![false; self.model.n()];
        changed.retain(|&j| {
            !std::mem::replace(&mut visited[j], true)
                && (bounds.lower[j] != parent.lower[j] || bounds.upper[j] != parent.upper[j])
        });
        Trial {
            side,
            col,
            value,
            bounds,
            changed,
            outcome,
            exact_rows,
            exact_terms,
            mixed_rows,
            mixed_terms,
            propagation_limited,
            discovered_endpoint: None,
        }
    }
}

/// Input from one common LP response. A recorded conflict can be injected
/// for causal diagnosis in this box only. Its validity is external to the
/// replay, and it can never enter a live solve or a certificate.
pub struct Batch<'a> {
    pub point: &'a [f64],
    pub order: &'a [usize],
    pub max_sides: usize,
    pub conflict: &'a [(usize, bool, i64)],
    pub learn_endpoints: bool,
}

/// Replay the first sides in the frozen RENS batch from a common LP response.
/// On conflict the next event tries the sibling from the pre-side box.
pub fn box_prefix(
    model: &Model,
    batch: Batch<'_>,
    tolerances: Tolerances,
    settings: &NativeOptions,
    cancel: &CancellationToken,
) -> Result<Vec<Trial>> {
    let Batch {
        point,
        order,
        max_sides,
        conflict,
        learn_endpoints,
    } = batch;
    tolerances.validate()?;
    if point.len() != model.n()
        || point.iter().any(|value| !value.is_finite())
        || order
            .iter()
            .any(|&col| col >= model.n() || !model.kinds()[col].is_integral())
    {
        return Err(Error::InvalidInput(
            "invalid RENS point or column order".into(),
        ));
    }
    let replay_conflict = conflict
        .iter()
        .map(|&(col, upper, value)| {
            if col >= model.n()
                || !model.kinds()[col].is_integral()
                || value.unsigned_abs() >= 1 << 52
            {
                return Err(Error::InvalidInput(
                    "invalid replay conflict literal".into(),
                ));
            }
            Ok(if upper {
                proof_conflicts::Literal::Upper(col, value)
            } else {
                proof_conflicts::Literal::Lower(col, value)
            })
        })
        .collect::<Result<Vec<_>>>()?;
    let local = Local {
        model,
        tolerances,
        replay_conflict,
        budget: Budget {
            start: std::time::Instant::now(),
            settings,
            cancel,
            pivots: 0,
        },
    };
    let mut bounds = model.variables().clone();
    let open: Vec<_> = (0..model.n())
        .filter(|&col| model.kinds()[col].is_integral() && bounds.lower[col] < bounds.upper[col])
        .collect();
    // On the first evaluated LP the initial fixing rate is zero. HiGHS
    // consumes 10% of the remaining open integers in this batch.
    let batch_rate = 1. - 0.9;
    let mut steps = Vec::new();
    let mut probe = learn_endpoints
        .then(|| crate::stage6_primal::EndpointProbe::new(model, tolerances.feasibility));
    for &col in order {
        if bounds.lower[col] == bounds.upper[col] {
            continue;
        }
        let lower = (point[col] + tolerances.feasibility)
            .floor()
            .min(bounds.upper[col]);
        let upper = (point[col] - tolerances.feasibility)
            .ceil()
            .max(bounds.lower[col]);
        for (side, value) in [(Side::Lower, lower), (Side::Upper, upper)] {
            if steps.len() >= max_sides {
                return Ok(steps);
            }
            let redundant = match side {
                Side::Lower => bounds.lower[col] >= value,
                Side::Upper => bounds.upper[col] <= value,
            };
            if redundant {
                continue;
            }
            let witness = match side {
                Side::Upper => probe.as_mut().and_then(|probe| {
                    probe.excludes_upper(model, &bounds, col, value, &local.budget)
                }),
                Side::Lower => None,
            };
            let tested = if witness.is_some() { value - 1. } else { value };
            let mut trial = local.trial(&bounds, col, side, tested, true);
            trial.value = value;
            trial.discovered_endpoint = witness;
            let outcome = trial.outcome;
            if outcome == Disposition::Live {
                bounds.clone_from(&trial.bounds);
            }
            steps.push(trial);
            if outcome == Disposition::Conflict && steps.len() < max_sides {
                let (sibling, target) = side.sibling(value);
                steps.push(local.trial(&bounds, col, sibling, target, true));
            }
            if outcome != Disposition::Live {
                return Ok(steps);
            }
        }
        if let Some(probe) = &mut probe {
            probe.remember(model, &bounds, col);
        }
        let fixed = open
            .iter()
            .filter(|&&col| bounds.lower[col] == bounds.upper[col])
            .count();
        if !open.is_empty() && fixed as f64 / open.len() as f64 >= batch_rate {
            break;
        }
    }
    Ok(steps)
}

/// Try both sides from the same private box. A single conflict leaves the
/// other side open. The result carries no bound or global certificate.
pub fn binary_sides(
    model: &Model,
    col: usize,
    tolerances: Tolerances,
    settings: &NativeOptions,
    cancel: &CancellationToken,
) -> Result<[Trial; 2]> {
    tolerances.validate()?;
    if col >= model.n()
        || !model.kinds()[col].is_integral()
        || model.variables().lower[col] != 0.
        || model.variables().upper[col] != 1.
    {
        return Err(Error::InvalidInput("expected an open binary split".into()));
    }
    let local = Local {
        model,
        tolerances,
        replay_conflict: Vec::new(),
        budget: Budget {
            start: std::time::Instant::now(),
            settings,
            cancel,
            pivots: 0,
        },
    };
    let parent = model.variables();
    Ok([
        local.trial(parent, col, Side::Upper, 0., false),
        local.trial(parent, col, Side::Lower, 1., false),
    ])
}

/// Try to refute the full assumption box by exact integer row propagation.
pub fn check_box(
    model: &Model,
    tolerances: Tolerances,
    settings: &NativeOptions,
    cancel: &CancellationToken,
) -> Result<Trial> {
    tolerances.validate()?;
    let local = Local {
        model,
        tolerances,
        replay_conflict: Vec::new(),
        budget: Budget {
            start: std::time::Instant::now(),
            settings,
            cancel,
            pivots: 0,
        },
    };
    let bounds = model.variables();
    Ok(local.trial(bounds, 0, Side::Lower, bounds.lower[0], false))
}

/// First live-controller column under the Stage 6 lock ordering.
pub fn stage6_first_box_column(
    model: &Model,
    point: &[f64],
    tolerances: Tolerances,
) -> Option<usize> {
    if point.len() != model.n() {
        return None;
    }
    let defaults = NativeOptions::default();
    let cancel = CancellationToken::default();
    let budget = Budget {
        start: std::time::Instant::now(),
        settings: &defaults,
        cancel: &cancel,
        pivots: 0,
    };
    let bounds = model.variables();
    crate::stage6_primal::open_integers(model, bounds, &budget)
        .into_iter()
        .find(|&col| {
            (point[col] + tolerances.integrality).floor() > bounds.lower[col]
                || (point[col] - tolerances.integrality).ceil() < bounds.upper[col]
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use lp_ip_craft::{CsrMatrix, ModelData, Sense, VariableKind};

    fn disjoint_intervals() -> Model {
        Model::new(ModelData {
            sense: Sense::Minimize,
            objective: vec![0., 0.],
            objective_offset: 0.,
            variables: Bounds::new(vec![3., 0.], vec![7., 1.]),
            kinds: vec![VariableKind::Integer, VariableKind::Binary],
            matrix: CsrMatrix::new(1, 2, vec![0, 2], vec![0, 1], vec![1., -3.]),
            rows: Bounds::new(vec![3.], vec![4.]),
        })
        .unwrap()
    }

    #[test]
    fn stale_upper_restriction_reopens_its_sibling_with_the_lower_deductions() {
        let model = disjoint_intervals();
        let trace = box_prefix(
            &model,
            Batch {
                point: &[5., 0.5],
                order: &[0],
                max_sides: 3,
                conflict: &[],
                learn_endpoints: false,
            },
            Tolerances::default(),
            &NativeOptions::default(),
            &CancellationToken::default(),
        )
        .unwrap();
        assert_eq!(
            trace.iter().map(|t| t.outcome).collect::<Vec<_>>(),
            [Disposition::Live, Disposition::Conflict, Disposition::Live]
        );
        assert_eq!(trace[0].bounds.lower, vec![6., 1.]);
        assert_eq!(trace[1].bounds.upper, vec![5., 1.]);
        assert_eq!(trace[2].bounds, trace[0].bounds);
        assert_eq!(model.variables().lower, vec![3., 0.]);
    }

    #[test]
    fn a_stopped_probe_does_not_close_either_private_side() {
        let cancel = CancellationToken::default();
        cancel.cancel();
        let model = disjoint_intervals();
        let splits = binary_sides(
            &model,
            1,
            Tolerances::default(),
            &NativeOptions::default(),
            &cancel,
        )
        .unwrap();
        for side in splits {
            assert_eq!(side.outcome, Disposition::Stopped);
            assert_eq!(side.bounds, *model.variables());
            assert_eq!(side.exact_rows, 0);
        }
    }
}
