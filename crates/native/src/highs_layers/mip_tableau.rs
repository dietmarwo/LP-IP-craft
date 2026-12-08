//! Tableau row selection and aggregation from HiGHS 1.16.0. See LICENSE-HiGHS.
use super::compensated::Compensated;
use super::highs_hash::tie_hash;
use super::{
    DomainRow, HiGhsLp, ModelDomain, SerialCutPool, SerialPhase2, SweepOptions, unit_vector,
};

/// Row order and integrality of the active relaxation, with a separate
/// reference to the global column domain used to derive cuts.
pub struct SeparationModel<'a> {
    pub(super) domain: &'a ModelDomain,
    pub(super) rows: Vec<DomainRow>,
    pub(super) integral: Vec<bool>,
}

impl<'a> SeparationModel<'a> {
    pub fn new(
        domain: &'a ModelDomain,
        pool: &SerialCutPool,
        active_cuts: &[usize],
        epsilon: f64,
    ) -> Self {
        let mut rows = domain.rows().to_vec();
        let mut integral: Vec<_> = rows
            .iter()
            .map(|row| {
                row.entries
                    .iter()
                    .all(|&(j, a)| domain.columns[j].integral && (a - a.round()).abs() <= epsilon)
            })
            .collect();
        for &id in active_cuts {
            let cut = pool.cut(id).expect("active cut retained");
            rows.push(DomainRow {
                lower: f64::NEG_INFINITY,
                upper: cut.rhs,
                entries: cut.entries.clone(),
            });
            integral.push(pool.integral(id));
        }
        Self {
            domain,
            rows,
            integral,
        }
    }
}

pub struct TableauCandidate {
    pub basis_position: usize,
    pub basic_variable: usize,
    pub fractionality: f64,
}

pub struct TableauRow {
    pub candidate: TableauCandidate,
    pub score: f64,
    pub weights: Vec<(usize, f64)>,
}

/// Select and score the fractional basis rows before cut generation.
pub fn rank_tableau_rows(
    model: &SeparationModel<'_>,
    scaled: &HiGhsLp,
    engine: &SerialPhase2,
    prior_tries: usize,
    remaining_tries: usize,
    options: SweepOptions,
    mut selected: impl FnMut(&TableauCandidate),
) -> Vec<TableauRow> {
    let domain = model.domain;
    let n = domain.columns.len();
    let m = model.rows.len();
    let (column_scale, row_scale) = scaled.scaling();
    let scale = |values: &[f64], i| values.get(i).copied().unwrap_or(1.);
    let row_max: Vec<_> = model
        .rows
        .iter()
        .map(|row| row.entries.iter().map(|&(_, a)| a.abs()).fold(0., f64::max))
        .collect();
    let mut candidates = Vec::new();
    for (basis_position, (&basic_variable, &value)) in engine
        .state
        .basic
        .iter()
        .zip(&engine.state.basic_value)
        .enumerate()
    {
        let original = if basic_variable < n {
            if !domain.columns[basic_variable].integral {
                continue;
            }
            value * scale(column_scale, basic_variable)
        } else {
            let row = basic_variable - n;
            if !model.integral[row] {
                continue;
            }
            -value / scale(row_scale, row)
        };
        let fractionality = (original - original.round()).abs();
        if fractionality >= 1000. * options.primal_tolerance {
            candidates.push(TableauCandidate {
                basis_position,
                basic_variable,
                fractionality,
            });
        }
    }
    let integers = domain
        .columns
        .iter()
        .filter(|column| column.integral)
        .count();
    let cap = remaining_tries.min(200 + m.min(integers) / 10);
    if candidates.len() > cap {
        let score = |row: &TableauCandidate| {
            row.fractionality * (1. - row.fractionality) / engine.state.weight[row.basis_position]
        };
        candidates.sort_unstable_by(|a, b| {
            score(b).total_cmp(&score(a)).then_with(|| {
                tie_hash(0, prior_tries + b.basis_position)
                    .cmp(&tie_hash(0, prior_tries + a.basis_position))
            })
        });
        candidates.truncate(cap);
    }

    for candidate in &candidates {
        selected(candidate);
    }
    let mut rows = Vec::new();
    for candidate in candidates {
        let mut ep = unit_vector(m, candidate.basis_position, true);
        let basic = candidate.basic_variable;
        ep.values[candidate.basis_position] *= if basic < n {
            scale(column_scale, basic)
        } else {
            1. / scale(row_scale, basic - n)
        };
        engine.factor.btran(&mut ep, engine.state.density.row);
        if ep.index.len() <= 1 {
            continue;
        }
        let mut weights = Vec::new();
        let mut norm = 0.;
        let mut min = f64::INFINITY;
        let mut max: f64 = 0.;
        for row in ep.index {
            let weight = ep.values[row] * scale(row_scale, row);
            let normalized = row_max[row] * weight.abs();
            if normalized > options.primal_tolerance {
                min = min.min(normalized);
                max = max.max(normalized);
                norm += normalized * normalized;
                weights.push((row, weight));
            }
        }
        if weights.len() > 1 && max / min <= 1e4 {
            let f = candidate.fractionality;
            let score = f * (1. - f) / norm;
            if score > options.primal_tolerance {
                rows.push(TableauRow {
                    candidate,
                    score,
                    weights,
                });
            }
        }
    }
    let mut order: Vec<_> = (0..rows.len()).collect();
    super::pdq_order::sort_indices(&mut order, |a, b| rows[a].score > rows[b].score);
    let mut slots: Vec<_> = rows.into_iter().map(Some).collect();
    order
        .into_iter()
        .map(|i| slots[i].take().unwrap())
        .collect()
}

pub fn aggregate_tableau_row(
    model: &SeparationModel<'_>,
    weights: &[(usize, f64)],
    epsilon: f64,
) -> Vec<(usize, f64)> {
    let n = model.domain.columns.len();
    let mut sums = vec![Compensated::new(0.); n + model.rows.len()];
    let mut marked = vec![false; sums.len()];
    let mut touched = Vec::new();
    for &(row, weight) in weights {
        for (column, value) in model.rows[row]
            .entries
            .iter()
            .map(|&(j, a)| (j, weight * a))
            .chain([(n + row, -weight)])
        {
            if !std::mem::replace(&mut marked[column], true) {
                touched.push(column);
            }
            sums[column].add(value);
        }
    }
    for i in (0..touched.len()).rev() {
        let column = touched[i];
        let value = sums[column].value().abs();
        if column < n {
            let bounds = model.domain.columns[column];
            if value <= f64::MIN_POSITIVE
                || (value <= epsilon
                    && value * bounds.lower.abs().max(bounds.upper.abs()) <= epsilon)
            {
                touched.swap_remove(i);
            }
        }
    }
    touched.into_iter().map(|j| (j, sums[j].value())).collect()
}

/// Starting rows for the single-row path separator on an integral model.
pub fn single_row_paths(
    model: &SeparationModel<'_>,
    scaled: &HiGhsLp,
    engine: &SerialPhase2,
    row_prices: &[f64],
    options: SweepOptions,
) -> Vec<(usize, f64)> {
    if model.domain.columns.iter().any(|column| !column.integral) {
        return Vec::new();
    }
    let values = engine.values();
    let n = model.domain.columns.len();
    let (_, row_scale) = scaled.scaling();
    model
        .rows
        .iter()
        .enumerate()
        .filter_map(|(i, row)| {
            let activity = -values[n + i] / row_scale.get(i).copied().unwrap_or(1.);
            let lower_slack = activity - row.lower;
            let upper_slack = row.upper - activity;
            let scale = if row.lower == row.upper {
                if row_prices[i] <= options.small_matrix_value {
                    1.
                } else {
                    -1.
                }
            } else if lower_slack > options.primal_tolerance
                && upper_slack > options.primal_tolerance
            {
                return None;
            } else if lower_slack < upper_slack {
                -1.
            } else {
                1.
            };
            Some((i, scale))
        })
        .collect()
}
