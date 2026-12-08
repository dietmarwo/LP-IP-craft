//! Global binary implications from exact integer probing, following HiGHS's
//! HighsImplications and HighsCliqueTable (MIT, 68b9b17).
use crate::{
    Budget,
    certified_cuts::{self, Cut},
    dyadic::Dy,
    transform::VariableBound,
};
use lp_ip_craft::{Bounds, Model};
use std::collections::BTreeMap;

pub(crate) const PROBES: usize = 128;
const MAX_IMPLICATIONS: usize = 16_384;
const MAX_BOUND_CUTS: usize = 2_048;
const MAX_PROPAGATION_WORK: usize = 32_768;
type Endpoints = [(f64, f64); 2];

#[derive(Clone, Copy)]
struct Change {
    column: usize,
    lower: f64,
    upper: f64,
}

pub(crate) struct Store {
    by_literal: Vec<Vec<Change>>,
    global: Vec<Change>,
    bound_cuts: Vec<Cut>,
    entries: usize,
    pub probes: u64,
    pub propagated: u64,
    pub conflicts: u64,
}

impl Store {
    pub fn new(n: usize) -> Self {
        Self {
            by_literal: vec![Vec::new(); 2 * n],
            global: Vec::new(),
            bound_cuts: Vec::new(),
            entries: 0,
            probes: 0,
            propagated: 0,
            conflicts: 0,
        }
    }

    pub fn count(&self) -> usize {
        self.entries
    }

    pub fn add_fixed(&mut self, changes: Vec<(usize, f64)>) {
        self.global
            .extend(changes.into_iter().map(|(column, value)| Change {
                column,
                lower: value,
                upper: value,
            }));
    }

    pub fn set_global(&mut self, domain: &Bounds, tightened: &Bounds) {
        for (j, (&l, &u)) in tightened.lower.iter().zip(&tightened.upper).enumerate() {
            if l > domain.lower[j] || u < domain.upper[j] {
                self.global.push(Change {
                    column: j,
                    lower: l,
                    upper: u,
                });
            }
        }
    }

    pub fn record(&mut self, binary: usize, trials: [&[(usize, f64, f64)]; 2], domain: &Bounds) {
        for (side, trial) in trials.into_iter().enumerate() {
            if self.entries >= MAX_IMPLICATIONS {
                break;
            }
            // The trial can tighten the same column repeatedly. Its final
            // bounds are identical in those trail entries.
            let mut changes = BTreeMap::new();
            for &(column, lower, upper) in trial {
                if column != binary
                    && (lower > domain.lower[column] || upper < domain.upper[column])
                {
                    changes.insert(
                        column,
                        Change {
                            column,
                            lower,
                            upper,
                        },
                    );
                }
            }
            let keep = (MAX_IMPLICATIONS - self.entries).min(changes.len());
            self.by_literal[2 * binary + side].extend(changes.into_values().take(keep));
            self.entries += keep;
        }
    }

    pub fn prepare_cuts(&mut self, model: &Model, budget: &Budget<'_>) {
        let bounds = model.variables();
        for binary in 0..model.n() {
            if budget.stop().is_some() || self.bound_cuts.len() >= MAX_BOUND_CUTS {
                break;
            }
            for (column, [(l0, u0), (l1, u1)]) in self.endpoints(binary, bounds) {
                for (sign, bound0, bound1) in [(1., u0, u1), (-1., l0, l1)] {
                    if bound0 != bound1 && self.bound_cuts.len() < MAX_BOUND_CUTS {
                        if let Some(cut) = bound_cut(model, column, binary, sign, bound0, bound1) {
                            self.bound_cuts.push(cut);
                        }
                    }
                }
            }
        }
    }

    fn endpoints(&self, binary: usize, bounds: &Bounds) -> BTreeMap<usize, Endpoints> {
        let mut sides = BTreeMap::new();
        for side in 0..2 {
            for change in &self.by_literal[2 * binary + side] {
                let column = change.column;
                let endpoints = sides
                    .entry(column)
                    .or_insert([(bounds.lower[column], bounds.upper[column]); 2]);
                endpoints[side] = (change.lower, change.upper);
            }
        }
        sides
    }

    /// Legality of the controller follows from its original integral [0,1]
    /// domain. Each finite endpoint holds in its corresponding probe box.
    pub fn affine_bounds_for<'a>(
        &'a self,
        model: &'a Model,
        binary: usize,
    ) -> impl Iterator<Item = (usize, VariableBound)> + 'a {
        self.endpoints(binary, model.variables())
            .into_iter()
            .filter(move |(j, _)| !model.kinds()[*j].is_integral())
            .flat_map(move |(column, [(l0, u0), (l1, u1)])| {
                [(1., u0, u1), (-1., l0, l1)].into_iter().filter_map(
                    move |(sign, endpoint0, endpoint1)| {
                        let offset = sign * endpoint0;
                        let slope = Dy::from_f64(sign * endpoint1)?
                            .sub(&Dy::from_f64(offset)?)?
                            .upper()?;
                        // Rounding the slope upward protects the second
                        // endpoint, and leaves the first endpoint exact.
                        (slope.is_finite() && slope != 0.).then_some((
                            column,
                            VariableBound {
                                binary,
                                coefficient: sign,
                                slope,
                                offset,
                                from_probe: true,
                            },
                        ))
                    },
                )
            })
    }

    pub fn affine_bounds(&self, model: &Model, budget: &Budget<'_>) -> Vec<(usize, VariableBound)> {
        let bounds = model.variables();
        let mut links = Vec::new();
        for binary in 0..model.n() {
            let remaining = MAX_BOUND_CUTS - links.len();
            if budget.stop().is_some() || remaining == 0 {
                break;
            }
            if !model.kinds()[binary].is_integral()
                || bounds.lower[binary] != 0.
                || bounds.upper[binary] != 1.
            {
                continue;
            }
            links.extend(self.affine_bounds_for(model, binary).take(remaining));
        }
        links
    }

    pub fn separate(&self, model: &Model, x: &[f64]) -> Vec<Cut> {
        certified_cuts::select(model, self.bound_cuts.clone(), x, 8, 2)
    }

    pub fn binary_conflicts(&self, model: &Model, budget: &Budget<'_>) -> Vec<(usize, usize)> {
        let binary = |j: usize| {
            model.kinds()[j].is_integral()
                && model.variables().lower[j] == 0.
                && model.variables().upper[j] == 1.
        };
        let mut pairs = Vec::new();
        for (premise, changes) in self.by_literal.iter().enumerate() {
            if budget.stop().is_some() {
                break;
            }
            if !binary(premise / 2) {
                continue;
            }
            for change in changes {
                if binary(change.column)
                    && change.lower == change.upper
                    && (change.lower == 0. || change.lower == 1.)
                {
                    // The clique cannot contain the active premise together
                    // with the literal opposite to the implied fixing.
                    pairs.push((premise ^ 1, 2 * change.column + change.lower as usize));
                }
            }
        }
        pairs
    }

    /// A fixed literal is the premise. Each implication holds over the
    /// probe's global domain, so the current branch may use it directly.
    pub fn apply(
        &mut self,
        bounds: &mut Bounds,
        changed: &mut Vec<usize>,
        budget: &Budget<'_>,
    ) -> bool {
        let before = changed.len();
        let result = self.apply_inner(bounds, changed, budget);
        self.propagated += (changed.len() - before) as u64;
        self.conflicts += u64::from(!result);
        result
    }

    fn apply_inner(
        &self,
        bounds: &mut Bounds,
        changed: &mut Vec<usize>,
        budget: &Budget<'_>,
    ) -> bool {
        for &change in &self.global {
            if !apply_change(change, bounds, changed) {
                return false;
            }
        }
        let mut cursor = 0;
        let mut work = 0;
        while cursor < changed.len() {
            if work >= MAX_PROPAGATION_WORK || budget.stop().is_some() {
                break;
            }
            let j = changed[cursor];
            cursor += 1;
            if let Some(literal) = fixed_literal(bounds, j) {
                for &change in &self.by_literal[literal] {
                    work += 1;
                    if !apply_change(change, bounds, changed) {
                        return false;
                    }
                }
            }
        }
        true
    }
}

pub(crate) fn fixed_literal(bounds: &Bounds, j: usize) -> Option<usize> {
    match (bounds.lower[j], bounds.upper[j]) {
        (0., 0.) => Some(2 * j),
        (1., 1.) => Some(2 * j + 1),
        _ => None,
    }
}

fn apply_change(change: Change, bounds: &mut Bounds, changed: &mut Vec<usize>) -> bool {
    let j = change.column;
    let l = bounds.lower[j].max(change.lower);
    let u = bounds.upper[j].min(change.upper);
    if l > u {
        return false;
    }
    if l != bounds.lower[j] || u != bounds.upper[j] {
        bounds.lower[j] = l;
        bounds.upper[j] = u;
        changed.push(j);
    }
    true
}

fn bound_cut(
    model: &Model,
    column: usize,
    binary: usize,
    sign: f64,
    v0: f64,
    v1: f64,
) -> Option<Cut> {
    // sign * x + sign * (v0 - v1) * y <= sign * v0.
    // The LP point never selects the underlying bounds of this row.
    let rhs = Dy::from_f64(sign * v0)?;
    let slope = rhs.sub(&Dy::from_f64(sign * v1)?)?;
    let mut terms = vec![(column, Dy::from_f64(sign)?), (binary, slope)];
    terms.sort_unstable_by_key(|(j, _)| *j);
    certified_cuts::enclose(model, terms, &rhs, "implied_bound")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Instant, NativeOptions, Options, Sense};
    use lp_ip_craft::{CancellationToken, CsrMatrix, ModelData, VariableKind};

    #[test]
    fn binaries_enable_exact_interpolation_and_conditional_bounds() {
        let model = Model::new(ModelData {
            sense: Sense::Minimize,
            objective: vec![1., 1., 1.],
            objective_offset: 0.,
            variables: Bounds::new(vec![0.; 3], vec![1., 5., 1.]),
            kinds: vec![
                VariableKind::Binary,
                VariableKind::Integer,
                VariableKind::Binary,
            ],
            matrix: CsrMatrix::from_dense(1, 3, &[-4., 1., 0.]).unwrap(),
            rows: Bounds::new(vec![f64::NEG_INFINITY], vec![2.]),
        })
        .unwrap();
        let settings = NativeOptions {
            implied_bound_cuts: true,
            ..Default::default()
        };
        let tolerance = Options::default().tolerances.feasibility;
        let cancel = CancellationToken::default();
        let budget = Budget {
            start: Instant::now(),
            settings: &settings,
            cancel: &cancel,
            pivots: 0,
        };
        let mut store = crate::mip_presolve::implications(&model, tolerance, &budget);
        let mut local = model.variables().clone();
        local.upper[0] = 0.;
        let mut changed = vec![0];
        assert!(store.apply(&mut local, &mut changed, &budget));
        assert_eq!(local.upper[1], 2.);
        let cuts = store.separate(&model, &[0.5, 4., 0.]);
        assert!(cuts.iter().any(|c| c.family == "implied_bound"));
        for y in [0., 1.] {
            for x in 0..=(5_i32).min((2. + 4. * y) as i32) {
                let point = [y, f64::from(x), 0.];
                assert!(
                    cuts.iter()
                        .all(|c| certified_cuts::efficacy(c, &point) <= 0.)
                );
            }
        }
    }
}
