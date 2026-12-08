//! Two-row specialization of the HiGHS path-separation witness. Positive
//! row multipliers cancel a continuous column at the LP point. On the
//! resulting covering inequality we use the coefficient cap at the demand,
//! the same coefficients as the lifted mixed-integer cuts in the witnesses.

use crate::{
    Budget,
    certified_cuts::{Cut, Yield, efficacy},
    dyadic::Dy,
    rational,
    transform::{self, Accumulator, BoundChoices, SimpleBound},
};
use lp_ip_craft::Model;
use std::{cmp::Ordering, collections::BTreeSet};

#[derive(Clone, Copy)]
struct Side {
    row: usize,
    sign: f64,
    rhs: f64,
}

struct Arc {
    side: usize,
    coefficient: f64,
}

struct Separator<'a> {
    model: &'a Model,
    feasibility: f64,
    links: Option<BoundChoices>,
    work: Accumulator,
    measured: Yield,
}

fn expanded_sides(lower: f64, upper: f64, feasibility: f64) -> (f64, f64) {
    (
        if lower.is_finite() {
            crate::root::down(lower - feasibility)
        } else {
            lower
        },
        if upper.is_finite() {
            crate::root::up(upper + feasibility)
        } else {
            upper
        },
    )
}

fn expanded_integer_sides(lower: f64, upper: f64, feasibility: f64) -> (f64, f64) {
    let (lo, hi) = expanded_sides(lower, upper, feasibility);
    (lo.ceil(), hi.floor())
}

/// A pair can only yield a capped mixed-integer cover if its transformed
/// support contains an integer with more than two reachable values.
pub(crate) fn aggregate_eligible(model: &Model, feasibility: f64) -> bool {
    if feasibility >= crate::cut_effort::STAGE4_FEASIBILITY_LIMIT {
        return false;
    }
    let bounds = model.variables();
    model.kinds().iter().enumerate().any(|(j, kind)| {
        if !kind.is_integral() {
            return false;
        }
        let (lo, hi) = expanded_integer_sides(bounds.lower[j], bounds.upper[j], feasibility);
        (lo.is_finite() || hi.is_finite()) && hi - lo > 1.
    })
}

impl Separator<'_> {
    fn aggregate(&mut self, pair: [Side; 2], weights: [f64; 2]) -> Option<(Vec<(usize, Dy)>, Dy)> {
        let a = self.model.matrix();
        let margin = Dy::from_f64(self.feasibility)?;
        let mut rhs = Dy::zero();
        self.work.clear();
        for (side, weight) in pair.into_iter().zip(weights) {
            let weight = Dy::from_f64(weight)?;
            rhs = rhs.add(&Dy::from_f64(side.rhs)?.add(&margin)?.mul(&weight)?)?;
            for k in a.pattern.indptr[side.row]..a.pattern.indptr[side.row + 1] {
                let coefficient = Dy::from_f64(side.sign * a.values[k])?.mul(&weight)?;
                self.work.add(a.pattern.indices[k], &coefficient)?;
            }
        }
        Some((self.work.drain(), rhs))
    }

    fn project_and_cap(&mut self, terms: &[(usize, Dy)], side: Dy, affine: bool) -> Option<Cut> {
        let image = transform::substitute_columns_by(
            terms,
            side,
            |j, c| {
                let links = self.links.as_ref().filter(|_| affine)?;
                let mut link = if c.is_positive() {
                    links.lower[j]
                } else {
                    links.upper[j]
                }?;
                // The source affine row can itself use the feasibility
                // tolerance. Preserve its residual before dropping the slack.
                link.offset = crate::root::up(link.offset + self.feasibility);
                link.offset.is_finite().then_some(link)
            },
            None,
            &mut self.work,
        )?;
        if image.slacks.iter().any(|(c, _)| c.is_negative()) {
            return None;
        }
        let mut side = image.side;
        let mut integer = Vec::new();
        let mut general = false;
        let bounds = self.model.variables();
        for (j, c) in image.columns {
            let integral = self.model.kinds()[j].is_integral();
            let (lo, hi) = if integral {
                expanded_integer_sides(bounds.lower[j], bounds.upper[j], self.feasibility)
            } else {
                expanded_sides(bounds.lower[j], bounds.upper[j], self.feasibility)
            };
            if lo > hi {
                return None;
            }
            // Integral terms are put in covering coordinates; for continuous
            // terms take the bound that permits projecting them from the row.
            let at_lower = c.is_negative() == integral;
            let anchor = if at_lower {
                SimpleBound::lower(lo)?
            } else {
                SimpleBound::upper(hi)?
            };
            let (coefficient, offset) = anchor.substitute(c)?;
            side = side.sub(&offset)?;
            if integral && lo < hi {
                integer.push((j, coefficient, anchor));
                general |= hi - lo > 1.;
            }
        }
        if !general {
            return None;
        }

        // The integer activity lies on a dyadic lattice. Relax each source
        // row first, then round the aggregate side to this lattice.
        let exponent = integer.iter().map(|(_, c, _)| c.exponent()).min()?;
        let rounded = side.scale2(-exponent).upper()?.floor();
        side = Dy::from_f64(rounded)?.scale2(exponent);
        if !side.is_negative() {
            return None;
        }

        // With 0 <= z_j integral and sum(w_j z_j) >= demand > 0, each
        // weight above demand can be replaced by demand. If any clipped
        // variable is active, it contributes at least demand by itself.
        let mut clipped = false;
        let mut rhs = side.clone();
        let mut coefficients = Vec::with_capacity(integer.len());
        for (j, coefficient, anchor) in integer {
            let coefficient = if coefficient.cmp(&side)? == Ordering::Less {
                clipped = true;
                side.clone()
            } else {
                coefficient
            };
            let (value, offset) = anchor.expand(coefficient)?;
            coefficients.push((j, value));
            rhs = rhs.sub(&offset)?;
        }
        if !clipped {
            return None;
        }
        self.measured.enclose_with_bound_margin(
            self.model,
            coefficients,
            &rhs,
            "aggregated_cover",
            self.feasibility,
        )
    }
}

pub(crate) fn separate_aggregation(
    model: &Model,
    point: &[f64],
    budget: &Budget<'_>,
    cap: u64,
    feasibility: f64,
    output: &mut Vec<Cut>,
) -> Yield {
    if !aggregate_eligible(model, feasibility) {
        return Yield::default();
    }
    let mut sep = Separator {
        model,
        feasibility,
        links: None,
        work: Accumulator::new(model.n()),
        measured: Yield::default(),
    };
    let a = model.matrix();
    let mut sides = Vec::new();
    let mut arcs: Vec<Vec<Arc>> = (0..model.n()).map(|_| Vec::new()).collect();
    let mut fractional = Vec::new();
    for row in 0..model.m() {
        let range = a.pattern.indptr[row]..a.pattern.indptr[row + 1];
        if range.is_empty() || range.len() > 1024 {
            continue;
        }
        if budget.stop().is_some() || rational::work() >= cap {
            return sep.measured;
        }
        rational::charge(range.len());
        let activity: f64 = range
            .clone()
            .map(|k| a.values[k] * point[a.pattern.indices[k]])
            .sum();
        let has_fractional = range.clone().any(|k| {
            let j = a.pattern.indices[k];
            model.kinds()[j].is_integral() && (point[j] - point[j].round()).abs() > 1e-6
        });
        for (sign, rhs) in [
            (1., model.rows().upper[row]),
            (-1., -model.rows().lower[row]),
        ] {
            if !rhs.is_finite() || (sign * activity - rhs).abs() > feasibility.max(1e-6) {
                continue;
            }
            let side = sides.len();
            sides.push(Side { row, sign, rhs });
            fractional.push(has_fractional);
            for k in range.clone() {
                let j = a.pattern.indices[k];
                let value = a.values[k] * sign;
                let x = point[j];
                if value != 0.
                    && !model.kinds()[j].is_integral()
                    && x > model.variables().lower[j] + feasibility
                    && x < model.variables().upper[j] - feasibility
                {
                    arcs[j].push(Arc {
                        side,
                        coefficient: value,
                    });
                }
            }
        }
    }

    sep.links = transform::closest_bound_sides(model, point, budget, cap, &[]);
    let mut seen = BTreeSet::new();
    'columns: for list in &arcs {
        for (i, lhs) in list.iter().enumerate() {
            for rhs in &list[i + 1..] {
                if budget.stop().is_some() || rational::work() >= cap {
                    sep.measured.work_limit_hits += u64::from(rational::work() >= cap);
                    break 'columns;
                }
                rational::charge(1);
                let pair = [sides[lhs.side], sides[rhs.side]];
                if pair[0].row == pair[1].row
                    || lhs.coefficient.is_sign_positive() == rhs.coefficient.is_sign_positive()
                    || !(fractional[lhs.side] || fractional[rhs.side])
                {
                    continue;
                }

                // Cross-multiplication cancels the chosen column exactly.
                // A common power of two conditions the aggregate without
                // changing the exact coefficient ratio.
                let left = rhs.coefficient.abs();
                let right = lhs.coefficient.abs();
                let shift = f64::from_bits(left.max(right).to_bits() & (0x7ff_u64 << 52));
                if shift == 0. {
                    continue;
                }
                let weights = [left / shift, right / shift];
                if weights[0].min(weights[1]) < 1e-6
                    || !seen.insert((
                        lhs.side,
                        rhs.side,
                        weights[0].to_bits(),
                        weights[1].to_bits(),
                    ))
                {
                    continue;
                }
                let row_length = |r| a.pattern.indptr[r + 1] - a.pattern.indptr[r];
                rational::charge(row_length(pair[0].row) + row_length(pair[1].row));
                let Some((terms, side)) = sep.aggregate(pair, weights) else {
                    continue;
                };
                sep.measured.attempts += 1;
                let simple = sep.project_and_cap(&terms, side.clone(), false);
                let use_affine = sep.links.as_ref().is_some_and(|links| {
                    terms.iter().any(|(j, c)| {
                        if c.is_positive() {
                            links.lower[*j].is_some()
                        } else {
                            links.upper[*j].is_some()
                        }
                    })
                });
                let affine = if use_affine && rational::work() < cap {
                    sep.project_and_cap(&terms, side, true)
                } else {
                    None
                };
                if let Some(cut) = [simple, affine]
                    .into_iter()
                    .flatten()
                    .max_by(|l, r| efficacy(l, point).total_cmp(&efficacy(r, point)))
                    .filter(|cut| efficacy(cut, point) > 1e-6)
                {
                    sep.measured.offered += 1;
                    #[cfg(feature = "decision-capture")]
                    crate::decision_capture::stage4_source(
                        &[
                            (pair[0].row, pair[0].sign, weights[0]),
                            (pair[1].row, pair[1].sign, weights[1]),
                        ],
                        &cut,
                    );
                    output.push(cut);
                }
            }
        }
    }
    sep.measured
}

#[cfg(test)]
mod tests {
    use super::*;
    use lp_ip_craft::{Bounds, CancellationToken, CsrMatrix, ModelData, Sense, VariableKind};
    use std::time::Instant;

    fn fixture(values: Vec<f64>, rhs: Vec<f64>) -> Model {
        Model::new(ModelData {
            objective: vec![1., 1., 0.],
            objective_offset: 0.,
            sense: Sense::Minimize,
            variables: Bounds::new(vec![0.; 3], vec![3.; 3]),
            kinds: vec![
                VariableKind::Integer,
                VariableKind::Integer,
                VariableKind::Continuous,
            ],
            matrix: CsrMatrix::new(2, 3, vec![0, 2, 4], vec![0, 2, 1, 2], values),
            rows: Bounds::new(vec![f64::NEG_INFINITY; 2], rhs),
        })
        .unwrap()
    }

    #[test]
    fn wide_domain_test_uses_the_same_relaxed_endpoints_as_projection() {
        let base = fixture(vec![-9., 2., -5., -1.], vec![-2., -1.]);
        let cases = [
            (0., 1., 1e-7, false),
            (4., 4., 1e-7, false),
            (4., 5., 1e-7, false),
            (2., 4., 1e-7, true),
            (0.000_000_05, 1.999_999_95, 0., false),
            (0.000_000_05, 1.999_999_95, 1e-7, true),
            (0., f64::INFINITY, 1e-7, true),
            (f64::NEG_INFINITY, 0., 1e-7, true),
            (f64::NEG_INFINITY, f64::INFINITY, 1e-7, false),
        ];
        for (lo, hi, feasibility, expected) in cases {
            let mut data = base.data().clone();
            data.variables.lower[0] = lo;
            data.variables.upper[0] = hi;
            data.variables.upper[1] = 1.;
            let model = Model::new(data).unwrap();
            assert_eq!(
                aggregate_eligible(&model, feasibility),
                expected,
                "{lo}..={hi}"
            );
        }
    }

    #[test]
    fn one_sided_cover_keeps_an_integral_term_at_its_finite_anchor() {
        let mut data = fixture(vec![-9., 2., -5., -1.], vec![-2., -1.])
            .data()
            .clone();
        data.variables.upper[0] = f64::INFINITY;
        let model = Model::new(data).unwrap();
        let mut separator = Separator {
            model: &model,
            feasibility: 1e-7,
            links: None,
            work: Accumulator::new(model.n()),
            measured: Yield::default(),
        };
        // Cancelling the continuous coordinate gives -9 x - 10 z <= -4.
        // With the finite lower anchor on x the cap retains both terms.
        let terms = [
            (0, Dy::from_f64(-9.).unwrap()),
            (1, Dy::from_f64(-10.).unwrap()),
        ];
        let row = separator
            .project_and_cap(&terms, Dy::from_f64(-4.).unwrap(), false)
            .unwrap();
        for point in [[1., 0., 1.], [2., 0., 1.], [1., 1., 2.]] {
            assert!(
                lp_ip_craft::check::evaluate(&model, &point, &lp_ip_craft::Tolerances::default())
                    .unwrap()
                    .feasible_candidate
            );
            assert!(efficacy(&row, &point) <= 1e-12);
        }
        assert!(row.terms.iter().any(|&(column, _)| column == 0));
    }

    #[test]
    fn active_pair_projects_and_caps_bounded_integers() {
        let model = fixture(vec![-9., 2., -5., -1.], vec![-2., -1.]);
        let point = [0.4, 0.04, 0.8];
        let settings = crate::NativeOptions::default();
        let cancel = CancellationToken::default();
        let budget = Budget {
            settings: &settings,
            start: Instant::now(),
            cancel: &cancel,
            pivots: 0,
        };
        rational::reset_work();
        let mut cuts = Vec::new();
        let measured = separate_aggregation(&model, &point, &budget, 100_000, 1e-7, &mut cuts);
        assert_eq!(measured.offered, 1);
        assert_eq!(cuts.len(), 1);
        let cut = &cuts[0];
        assert!(efficacy(cut, &point) > 0.);
        // For every integer assignment, solve the two original continuous
        // inequalities as an interval. The endpoints cover its whole domain.
        let mut feasible = 0;
        for x in 0..=3 {
            for z in 0..=3 {
                let lo = f64::from(1 - 5 * z).max(0.);
                let hi = (f64::from(9 * x - 2) / 2.).min(3.);
                if lo <= hi {
                    feasible += 1;
                    assert!(efficacy(cut, &[f64::from(x), f64::from(z), lo]) <= 1e-12);
                    assert!(efficacy(cut, &[f64::from(x), f64::from(z), hi]) <= 1e-12);
                }
            }
        }
        assert_eq!(feasible, 12);
    }

    #[test]
    fn each_input_side_is_relaxed_before_large_multiplier_amplifies_residual() {
        let model = fixture(vec![-1., 1., -4096., -1024.], vec![0., -1025.]);
        let candidate = [1., 0., 1. + 1. / 1024.];
        let pair = [
            Side {
                row: 0,
                sign: 1.,
                rhs: 0.,
            },
            Side {
                row: 1,
                sign: 1.,
                rhs: -1025.,
            },
        ];
        let derive = |feasibility| {
            let mut separator = Separator {
                model: &model,
                feasibility,
                links: None,
                work: Accumulator::new(3),
                measured: Yield::default(),
            };
            let (terms, side) = separator.aggregate(pair, [1024., 1.]).unwrap();
            separator.project_and_cap(&terms, side, false)
        };
        let relaxed = derive(0.001).unwrap();
        assert!(efficacy(&relaxed, &candidate) <= 1e-12);
        // The missing-margin mutation derives demand 2048 and cuts off x = 1.
        let unrelaxed = derive(0.).unwrap();
        assert!(efficacy(&unrelaxed, &candidate) > 0.);
        assert!(candidate[2] - candidate[0] <= 0.001);
        assert!(-1024. * candidate[2] <= -1025.);
    }

    #[test]
    fn affine_projection_and_integer_complements_preserve_original_feasible_points() {
        // Two rows eliminate y. The third gives the bound t >= 2b.
        let model = Model::new(ModelData {
            objective: vec![0.; 5],
            objective_offset: 0.,
            sense: Sense::Minimize,
            variables: Bounds::new(vec![0.; 5], vec![3., 3., 1., 3., 3.]),
            kinds: vec![
                VariableKind::Integer,
                VariableKind::Integer,
                VariableKind::Integer,
                VariableKind::Continuous,
                VariableKind::Continuous,
            ],
            matrix: CsrMatrix::new(
                3,
                5,
                vec![0, 3, 5, 7],
                vec![0, 3, 4, 1, 3, 2, 4],
                vec![9., 2., 1., -5., -1., 2., -1.],
            ),
            rows: Bounds::new(vec![f64::NEG_INFINITY; 3], vec![25., -1., 0.]),
        })
        .unwrap();
        let point = [22. / 9., 0., 0.5, 1., 1.];
        let settings = crate::NativeOptions::default();
        let cancel = CancellationToken::default();
        let budget = Budget {
            settings: &settings,
            start: Instant::now(),
            cancel: &cancel,
            pivots: 0,
        };
        rational::reset_work();
        let pair = [
            Side {
                row: 0,
                sign: 1.,
                rhs: 25.,
            },
            Side {
                row: 1,
                sign: 1.,
                rhs: -1.,
            },
        ];
        let mut sep = Separator {
            model: &model,
            feasibility: 1e-7,
            links: transform::closest_bound_sides(&model, &point, &budget, 100_000, &[]),
            work: Accumulator::new(5),
            measured: Yield::default(),
        };
        let (terms, side) = sep.aggregate(pair, [1., 2.]).unwrap();
        let cut = sep.project_and_cap(&terms, side, true).unwrap();
        // 6x - 6z + 2b <= 14 after undoing the complements.
        let scale = cut.rhs / 14.;
        assert_eq!(
            cut.terms,
            vec![(0, 6. * scale), (1, -6. * scale), (2, 2. * scale)]
        );
        for x in 0..=3 {
            for z in 0..=3 {
                for b in 0..=1 {
                    let t = f64::from(2 * b);
                    let y = f64::from(1 - 5 * z).max(0.);
                    // These simultaneous minima test existence for the two
                    // continuous coordinates and suffice for the integer cut.
                    if 9. * f64::from(x) + 2. * y + t <= 25. {
                        let candidate = [f64::from(x), f64::from(z), f64::from(b), y, t];
                        assert!(efficacy(&cut, &candidate) <= 1e-12);
                    }
                }
            }
        }
    }
}
