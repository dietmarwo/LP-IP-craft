//! Outward-rounded mixed-row propagation. No rounded activity proves infeasibility.
//!
//! Integer bounds are rounded with the caller's feasibility tolerance. The
//! coefficients are doubles, so a decimal row such as `15x - 1.4y = -77.8`
//! holds at its intended integer point only up to rounding of the data. The
//! exact quotient for `y` is `1.999...98`; a plain floor would remove the
//! point that the result check accepts. A row may be missed by the tolerance,
//! which moves a bound derived through coefficient `c` by `tolerance / |c|`.
//! Continuous bounds stay exact: widening them would turn fixings into
//! intervals and loosen the relaxation for no gain.
use crate::{Budget, incumbent, root};
use lp_ip_craft::{Bounds, Model};
use std::collections::VecDeque;
#[derive(Default)]
pub(crate) struct Stats {
    pub rows: u64,
    pub visits: u64,
    pub terms: u64,
    pub changes: u64,
    pub infeasible: u64,
    pub limits: u64,
}
#[derive(Clone, Debug)]
pub(crate) struct Reason {
    pub row: usize,
    pub column: usize,
    pub old: (f64, f64),
    pub new: (f64, f64),
}
pub(crate) struct Domain {
    rows: Vec<usize>,
    incident: Vec<Vec<usize>>,
    last: Vec<usize>,
    first: bool,
    /// Accepted row violation, used when rounding integer bounds.
    slack: f64,
    pub stats: Stats,
    pub reasons: Vec<Reason>,
    scratch: Scratch,
}
/// Buffers reused across rows and nodes; apply() runs at every node.
#[derive(Default)]
struct Scratch {
    queue: VecDeque<usize>,
    queued: Vec<bool>,
    entries: Vec<(usize, f64)>,
    terms: Vec<(f64, f64)>,
    pmin: Vec<f64>,
    pmax: Vec<f64>,
    smin: Vec<f64>,
    smax: Vec<f64>,
}
/// Terms between clock reads inside one row; the row loop also checks.
const POLL: usize = 256;
fn add(a: f64, b: f64, lower: bool) -> Option<f64> {
    incumbent::add(a, b).map(|v| if lower { v.0 } else { v.1 })
}
impl Domain {
    pub fn new(model: &Model, enabled: bool, feasibility: f64) -> Self {
        let mut rows = Vec::new();
        let mut incident = vec![Vec::new(); model.n()];
        let a = model.matrix();
        if enabled && model.is_mip() {
            for i in 0..model.m() {
                let range = a.pattern.indptr[i]..a.pattern.indptr[i + 1];
                let exact = range.clone().all(|k| {
                    let (j, c) = (a.pattern.indices[k], a.values[k]);
                    c == 0.
                        || (model.kinds()[j].is_integral()
                            && c.fract() == 0.
                            && c.abs() <= 2147483648.
                            && model.variables().lower[j].abs() <= 2147483648.
                            && model.variables().upper[j].abs() <= 2147483648.)
                }) && [model.rows().lower[i].ceil(), model.rows().upper[i].floor()]
                    .iter()
                    .any(|v| v.is_finite() && v.abs() <= 1125899906842624.);
                if exact
                    || !range.clone().all(|k| {
                        let j = a.pattern.indices[k];
                        model.variables().lower[j].is_finite()
                            && model.variables().upper[j].is_finite()
                    })
                {
                    continue;
                }
                let r = rows.len();
                rows.push(i);
                for k in range {
                    if a.values[k] != 0. {
                        incident[a.pattern.indices[k]].push(r);
                    }
                }
            }
        }
        let stats = Stats {
            rows: rows.len() as u64,
            ..Default::default()
        };
        let scratch = Scratch {
            queued: vec![false; rows.len()],
            ..Default::default()
        };
        Self {
            rows,
            incident,
            last: Vec::new(),
            first: true,
            slack: feasibility,
            stats,
            reasons: Vec::new(),
            scratch,
        }
    }
    pub fn apply(
        &mut self,
        model: &Model,
        bounds: &mut Bounds,
        changed: &mut Vec<usize>,
        budget: &Budget<'_>,
    ) -> bool {
        self.reasons.clear();
        if self.rows.is_empty() {
            return true;
        }
        let Scratch {
            queue,
            queued,
            entries,
            terms,
            pmin,
            pmax,
            smin,
            smax,
        } = &mut self.scratch;
        // An earlier call may have stopped at a limit with rows still queued.
        for r in queue.drain(..) {
            queued[r] = false;
        }
        let enqueue = |r: usize, q: &mut VecDeque<usize>, flags: &mut [bool]| {
            if !flags[r] {
                flags[r] = true;
                q.push_back(r);
            }
        };
        if self.first {
            for r in 0..self.rows.len() {
                enqueue(r, queue, queued);
            }
            self.first = false;
        } else {
            for &j in self.last.iter().chain(changed.iter()) {
                for &r in &self.incident[j] {
                    enqueue(r, queue, queued);
                }
            }
        }
        self.last.clear();
        self.last.extend_from_slice(changed);
        let a = model.matrix();
        let cap = model
            .nnz()
            .saturating_mul(8)
            .saturating_add(model.m() * 32)
            .clamp(4096, 200000);
        let mut work = 0;
        while let Some(r) = queue.pop_front() {
            queued[r] = false;
            if work >= cap || budget.stop().is_some() {
                self.stats.limits += u64::from(work >= cap);
                break;
            }
            let i = self.rows[r];
            self.stats.visits += 1;
            let range = a.pattern.indptr[i]..a.pattern.indptr[i + 1];
            #[cfg(feature = "work-budget")]
            if !crate::work_budget::charge(crate::WorkKind::Propagation, 1 + range.len() as u64) {
                break;
            }
            entries.clear();
            entries.extend(
                range
                    .filter(|&k| a.values[k] != 0.)
                    .map(|k| (a.pattern.indices[k], a.values[k])),
            );
            work += entries.len();
            self.stats.terms += entries.len() as u64;
            if work >= cap {
                self.stats.limits += 1;
                break;
            }
            let n = entries.len();
            for v in [&mut *pmin, &mut *pmax, &mut *smin, &mut *smax] {
                v.clear();
                v.resize(n + 1, 0.);
            }
            terms.clear();
            let mut valid = true;
            for &(j, c) in entries.iter() {
                let (l, u) = if c > 0. {
                    (bounds.lower[j], bounds.upper[j])
                } else {
                    (bounds.upper[j], bounds.lower[j])
                };
                if let Some((mn, mx)) = incumbent::product(c, l).zip(incumbent::product(c, u)) {
                    terms.push((mn.0, mx.1));
                } else {
                    valid = false;
                    break;
                }
            }
            if !valid {
                continue;
            }
            for k in 0..n {
                if let Some((mn, mx)) =
                    add(pmin[k], terms[k].0, true).zip(add(pmax[k], terms[k].1, false))
                {
                    pmin[k + 1] = mn;
                    pmax[k + 1] = mx;
                } else {
                    valid = false;
                    break;
                }
            }
            if !valid {
                continue;
            }
            for k in (0..n).rev() {
                if let Some((mn, mx)) =
                    add(smin[k + 1], terms[k].0, true).zip(add(smax[k + 1], terms[k].1, false))
                {
                    smin[k] = mn;
                    smax[k] = mx;
                } else {
                    valid = false;
                    break;
                }
            }
            if !valid {
                continue;
            }
            if pmin[n] > model.rows().upper[i] + self.slack
                || pmax[n] < model.rows().lower[i] - self.slack
            {
                self.stats.infeasible += 1;
                return false;
            }
            for (k, &(j, c)) in entries.iter().enumerate() {
                if work >= cap || (k % POLL == POLL - 1 && budget.stop().is_some()) {
                    self.stats.limits += u64::from(work >= cap);
                    return true;
                }
                #[cfg(feature = "work-budget")]
                if !crate::work_budget::charge(crate::WorkKind::Propagation, 1) {
                    return true;
                }
                work += 1;
                self.stats.terms += 1;
                let Some((mn, mx)) =
                    add(pmin[k], smin[k + 1], true).zip(add(pmax[k], smax[k + 1], false))
                else {
                    continue;
                };
                let old = (bounds.lower[j], bounds.upper[j]);
                let (mut lo, mut hi) = old;
                if model.rows().upper[i].is_finite() {
                    if let Some(rhs) = add(model.rows().upper[i], -mn, false) {
                        if let Some(v) = root::quotient(c, rhs, c < 0.) {
                            if c > 0. {
                                hi = hi.min(v);
                            } else {
                                lo = lo.max(v);
                            }
                        }
                    }
                }
                if model.rows().lower[i].is_finite() {
                    if let Some(rhs) = add(model.rows().lower[i], -mx, true) {
                        if let Some(v) = root::quotient(c, rhs, c > 0.) {
                            if c > 0. {
                                lo = lo.max(v);
                            } else {
                                hi = hi.min(v);
                            }
                        }
                    }
                }
                if model.kinds()[j].is_integral() {
                    let slack = self.slack / c.abs();
                    lo = old.0.max((lo - slack).ceil());
                    hi = old.1.min((hi + slack).floor());
                }
                if lo > hi {
                    self.stats.infeasible += 1;
                    return false;
                }
                // Ignore tiny continuous progress; keeping a wider box is always sound.
                if !model.kinds()[j].is_integral() {
                    if lo - old.0 <= 1e-12 * (1. + old.0.abs()) {
                        lo = old.0;
                    }
                    if old.1 - hi <= 1e-12 * (1. + old.1.abs()) {
                        hi = old.1;
                    }
                }
                if (lo, hi) != old {
                    bounds.lower[j] = lo;
                    bounds.upper[j] = hi;
                    changed.push(j);
                    self.last.push(j);
                    self.reasons.push(Reason {
                        row: i,
                        column: j,
                        old,
                        new: (lo, hi),
                    });
                    debug_assert!(self.reasons.last().is_some_and(|r| r.row < model.m()
                        && r.column < model.n()
                        && r.new.0 >= r.old.0
                        && r.new.1 <= r.old.1));
                    self.stats.changes += 1;
                    for &rr in &self.incident[j] {
                        enqueue(rr, queue, queued);
                    }
                }
            }
        }
        true
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use crate::NativeOptions;
    use lp_ip_craft::*;
    fn decimal(rows: Bounds, kinds: Vec<VariableKind>, bounds: Bounds, a: &[f64]) -> Model {
        Model::new(ModelData {
            sense: Sense::Minimize,
            objective: vec![0.; 2],
            objective_offset: 0.,
            variables: bounds,
            kinds,
            matrix: CsrMatrix::from_dense(1, 2, a).unwrap(),
            rows,
        })
        .unwrap()
    }
    #[test]
    fn integer_bounds_are_rounded_with_the_feasibility_tolerance() {
        let settings = NativeOptions::default();
        let cancel = CancellationToken::default();
        let budget = Budget {
            start: std::time::Instant::now(),
            settings: &settings,
            cancel: &cancel,
            pivots: 0,
        };
        // 15x - 1.4y = -77.8 holds at (-5, 2) up to rounding of 1.4 and 77.8.
        let model = decimal(
            Bounds::new(vec![-77.8], vec![-77.8]),
            vec![VariableKind::Integer; 2],
            Bounds::new(vec![-6., 0.], vec![-5., 4.]),
            &[15., -1.4],
        );
        let mut b = model.variables().clone();
        assert!(Domain::new(&model, true, 1e-7).apply(&model, &mut b, &mut Vec::new(), &budget));
        assert_eq!(
            (b.lower.clone(), b.upper.clone()),
            (vec![-5., 2.], vec![-5., 2.])
        );
        // Read exactly, the doubles admit no integer point.
        let mut exact = model.variables().clone();
        assert!(!Domain::new(&model, true, 0.).apply(&model, &mut exact, &mut Vec::new(), &budget));
        // A bound just inside an integer is still rounded away.
        let model = decimal(
            Bounds::new(vec![f64::NEG_INFINITY], vec![2.999]),
            vec![VariableKind::Integer; 2],
            Bounds::new(vec![0., 0.], vec![9., 0.]),
            &[1., 0.5],
        );
        let mut b = model.variables().clone();
        assert!(Domain::new(&model, true, 1e-7).apply(&model, &mut b, &mut Vec::new(), &budget));
        assert_eq!(b.upper[0], 2.);
        // Continuous bounds stay exact.
        let model = decimal(
            Bounds::new(vec![f64::NEG_INFINITY], vec![2.5]),
            vec![VariableKind::Integer, VariableKind::Continuous],
            Bounds::new(vec![0., 0.], vec![3., 10.]),
            &[1., 0.5],
        );
        let mut b = model.variables().clone();
        assert!(Domain::new(&model, true, 1e-7).apply(&model, &mut b, &mut Vec::new(), &budget));
        assert_eq!((b.upper[0], b.upper[1]), (2., 5.));
    }
    #[test]
    fn mixed_dyadic_feasible_grid_and_sibling_restoration() {
        let settings = NativeOptions::default();
        let cancel = CancellationToken::default();
        let budget = Budget {
            start: std::time::Instant::now(),
            settings: &settings,
            cancel: &cancel,
            pivots: 0,
        };
        for trial in 0..30 {
            let c = 0.5 + (trial % 3) as f64 * 0.25;
            let model = Model::new(ModelData {
                sense: Sense::Minimize,
                objective: vec![0.; 3],
                objective_offset: 0.,
                variables: Bounds::new(vec![0.; 3], vec![2.; 3]),
                kinds: vec![
                    VariableKind::Integer,
                    VariableKind::Continuous,
                    VariableKind::Continuous,
                ],
                matrix: CsrMatrix::from_dense(2, 3, &[1., c, -0.5, -1., 0.5, c]).unwrap(),
                rows: Bounds::new(vec![-0.25, -0.75], vec![1.5, 1.25]),
            })
            .unwrap();
            let mut d = Domain::new(&model, true, 1e-7);
            for value in [0., 2., 1., 0.] {
                let mut b = model.variables().clone();
                b.lower[0] = value;
                b.upper[0] = value;
                let before = b.clone();
                let mut changed = vec![0];
                let ok = d.apply(&model, &mut b, &mut changed, &budget);
                for y in 0..=8 {
                    for z in 0..=8 {
                        let x = [value, y as f64 / 4., z as f64 / 4.];
                        if check::evaluate(&model, &x, &Tolerances::default())
                            .unwrap()
                            .feasible_candidate
                        {
                            assert!(ok);
                            assert!((0..3).all(|j| x[j] >= b.lower[j] && x[j] <= b.upper[j]));
                        }
                    }
                }
                for reason in &d.reasons {
                    assert!(
                        reason.row < 2
                            && reason.column < 3
                            && reason.new.0 >= reason.old.0
                            && reason.new.1 <= reason.old.1
                    );
                }
                assert_eq!(before.lower[0], b.lower[0]);
            }
        }
    }
    #[test]
    fn rows_left_queued_by_an_infeasible_return_are_requeued_next_time() {
        let settings = NativeOptions::default();
        let cancel = CancellationToken::default();
        let budget = Budget {
            start: std::time::Instant::now(),
            settings: &settings,
            cancel: &cancel,
            pivots: 0,
        };
        // Row 0: x + y <= 1. Row 1: x - y <= 10. x integer, y continuous.
        let model = Model::new(ModelData {
            sense: Sense::Minimize,
            objective: vec![0.; 2],
            objective_offset: 0.,
            variables: Bounds::new(vec![0., 0.], vec![5., 1.]),
            kinds: vec![VariableKind::Integer, VariableKind::Continuous],
            matrix: CsrMatrix::from_dense(2, 2, &[1., 1., 1., -1.]).unwrap(),
            rows: Bounds::new(vec![f64::NEG_INFINITY; 2], vec![1., 10.]),
        })
        .unwrap();
        let mut d = Domain::new(&model, true, 1e-7);
        let fixed = |v: f64| {
            let mut b = model.variables().clone();
            b.lower[0] = v;
            b.upper[0] = v;
            b
        };
        // Row 0 fails first, so row 1 is still queued when apply returns.
        assert!(!d.apply(&model, &mut fixed(3.), &mut vec![0], &budget));
        assert_eq!(d.stats.visits, 1);
        let mut b = fixed(0.);
        assert!(d.apply(&model, &mut b, &mut vec![0], &budget));
        // Both rows touch x, so both are visited again; neither tightens y.
        assert_eq!(d.stats.visits, 3);
        assert_eq!((b.lower[1], b.upper[1]), (0., 1.));
    }
}
