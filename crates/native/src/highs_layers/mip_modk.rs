//! Modular cut separation from HiGHS 1.16.0. See LICENSE-HiGHS.
use std::collections::BTreeSet;

use super::mip_cmir::select_cut;
use super::mip_gfk;
use super::mip_presolve::lattice_scale;
use super::{
    HiGhsLp, HighsRandom, LayerCut, SeparationModel, SerialCutPool, SerialPhase2, SweepOptions,
    TableauTransform, aggregate_tableau_row,
};

pub enum ModkEvent<'a> {
    Equation(usize, f64, &'a [(usize, i64)]),
    Weights(u32, &'a [(usize, u32)]),
    Cut(u32, i32, usize, &'a LayerCut),
}

pub fn separate_modk(
    model: &SeparationModel<'_>,
    relaxation: (&HiGhsLp, &SerialPhase2, &[f64]),
    transform: &TableauTransform,
    pool: &mut SerialCutPool,
    rng: &mut HighsRandom,
    options: SweepOptions,
    mut observe: impl FnMut(ModkEvent<'_>),
) {
    let (scaled, engine, point) = relaxation;
    let domain = model.domain;
    let cols = domain.columns.len();
    let values = engine.values();
    let (_, row_scale) = scaled.scaling();
    let tolerance = options.primal_tolerance;
    let epsilon = options.small_matrix_value;
    let mut equations = Vec::new();
    let mut sources = Vec::new();
    for (i, row) in model.rows.iter().enumerate() {
        if row
            .entries
            .iter()
            .any(|&(j, _)| !domain.columns[j].integral && transform.away_from_bounds(j))
        {
            continue;
        }
        let activity = -values[cols + i] / row_scale.get(i).copied().unwrap_or(1.);
        let (sign, rhs) = if row.upper - activity <= tolerance {
            (1., row.upper)
        } else if activity - row.lower <= tolerance {
            (-1., -row.lower)
        } else {
            continue;
        };
        let Ok(row) = transform.transform_row(&row.entries, sign, rhs, false) else {
            continue;
        };
        let integral = transform.integral_slack(i);
        let active = |term: &&super::mip_transformed::TableauTerm| {
            term.point > tolerance && (integral || domain.columns[term.index].integral)
        };
        let mut terms: Vec<_> = row
            .terms
            .iter()
            .filter(active)
            .map(|term| (term.index, term.coefficient))
            .collect();
        let len_limit = (1000. + 0.1 * cols as f64) as usize;
        if row.terms.len() > len_limit
            && (terms.len() > len_limit || (terms.is_empty() && row.rhs.abs() <= epsilon))
        {
            continue;
        }
        let scale = if integral {
            1.
        } else {
            let mut scale_values = Vec::new();
            if row.rhs.abs() > epsilon {
                scale_values.push((cols, -row.rhs));
            }
            scale_values.extend(terms.iter().rev().copied());
            let Some(scale) =
                lattice_scale(&scale_values, tolerance, epsilon).filter(|&s| s <= 1e6)
            else {
                continue;
            };
            scale
        };
        terms.push((cols, row.rhs));
        let equation = terms
            .into_iter()
            .map(|(j, a)| {
                let value = a * scale;
                (j, (value + 0.5_f64.copysign(value)) as i64)
            })
            .collect::<Vec<_>>();
        observe(ModkEvent::Equation(i, scale, &equation));
        equations.push(equation);
        sources.push((i, scale));
    }
    if equations
        .iter()
        .all(|equation| equation.last().is_none_or(|&(_, rhs)| rhs == 0))
    {
        return;
    }
    for k in [2, 3, 5, 7] {
        let initial = pool.counts().0;
        let mut seen = BTreeSet::new();
        mip_gfk::solve(&equations, cols, k, |mut solution| {
            solution.sort_unstable();
            if solution.is_empty() || !seen.insert(solution.clone()) {
                return;
            }
            let weights: Vec<_> = solution
                .iter()
                .map(|&(j, weight)| (sources[j].0, weight))
                .collect();
            observe(ModkEvent::Weights(k, &weights));
            for sign in [1_i32, -1] {
                let weights: Vec<_> = solution
                    .iter()
                    .map(|&(j, weight)| {
                        let (row, scale) = sources[j];
                        let numerator = if sign > 0 {
                            (weight * (k - 1)) % k
                        } else {
                            weight
                        };
                        (row, scale * (f64::from(numerator) / f64::from(k)))
                    })
                    .collect();
                let entries = aggregate_tableau_row(model, &weights, epsilon);
                let Ok(base) = transform.transform(&entries, f64::from(sign)) else {
                    continue;
                };
                let Ok(base) = transform.preprocess(base) else {
                    continue;
                };
                let Some(cut) = select_cut(&base, rng, tolerance, epsilon, true) else {
                    continue;
                };
                let Some((mut cut, integral)) = transform.restore_cut(model, cut, point) else {
                    continue;
                };
                cut.entries.sort_unstable_by_key(|&(j, _)| j);
                if let Some(id) = pool.insert_with_integrality(cut.clone(), integral) {
                    observe(ModkEvent::Cut(k, sign, id, &cut));
                }
            }
        });
        if pool.counts().0 > initial {
            break;
        }
    }
}
