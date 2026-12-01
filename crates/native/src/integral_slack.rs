//! Exact reduction for bounded, local integer slacks coupled by a common sum.
use crate::{Budget, incumbent};
use lp_ip_craft::{Model, Sense, VariableKind};
use std::collections::BTreeMap;

const MAX_SCALAR: f64 = 1_000_000_000.;
const MAX_TOTAL_SLACK: i64 = 20_000;
const MAX_LOCAL_LEVELS: usize = 10_000;
const MAX_WORK: usize = 10_000_000;

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
struct Choice {
    cost: i128,
    binary: i64,
    slack: i64,
}

struct LocalRow {
    rhs: i64,
    binary: usize,
    slack: usize,
    unit: i64,
    smallest_level: i64,
    choices: Vec<Choice>,
}

impl LocalRow {
    fn at(&self, numerator: i64) -> Option<Choice> {
        let index = usize::try_from(ceil_div(numerator, self.unit) - self.smallest_level).ok()?;
        self.choices.get(index).copied()
    }

    fn penalty(&self, shift: usize) -> Option<i128> {
        self.choices
            .iter()
            .zip(self.choices.get(shift..)?)
            .map(|(before, after)| after.cost - before.cost)
            .min()
    }
}

pub(crate) struct Proof {
    pub point: Vec<f64>,
    pub value: f64,
    pub local_rows: usize,
    pub fixed_integers: usize,
    pub aggregate_values: usize,
}

fn integer(value: f64) -> Option<i64> {
    let integer = value as i64;
    (value.abs() <= MAX_SCALAR && value == integer as f64).then_some(integer)
}

fn ceil_div(numerator: i64, denominator: i64) -> i64 {
    -(-numerator).div_euclid(denominator)
}

fn charge(work: &mut usize, visits: usize) -> Option<()> {
    *work = work.checked_sub(visits)?;
    Some(())
}

/// Returns an original-coordinate optimum only after proving every shared
/// discrete column can be set to zero. If a condition fails, the caller
/// retains the original model for the general search.
pub(crate) fn prove(model: &Model, budget: &Budget<'_>) -> Option<Proof> {
    if !model.is_mip()
        || model.sense() != Sense::Minimize
        || model.n() > 4096
        || model.m() > 4096
        || model.nnz() > 150_000
        || model.variables().lower.iter().any(|&v| v != 0.)
        || budget.stop().is_some()
    {
        return None;
    }
    let offset = i128::from(integer(model.objective_offset())?);
    let prices: Vec<_> = model
        .objective()
        .iter()
        .map(|&v| integer(v).map(i128::from))
        .collect::<Option<_>>()?;
    let mut caps: Vec<_> = model
        .variables()
        .upper
        .iter()
        .map(|&v| {
            if v == f64::INFINITY {
                Some(None)
            } else {
                integer(v).map(Some)
            }
        })
        .collect::<Option<_>>()?;
    let matrix = model.matrix();
    let mut incidence = vec![0usize; model.n()];
    let mut primary = Vec::new();
    for row in 0..model.m() {
        if model.rows().lower[row] != f64::NEG_INFINITY || budget.stop().is_some() {
            return None;
        }
        let rhs = integer(model.rows().upper[row])?;
        let range = matrix.pattern.indptr[row]..matrix.pattern.indptr[row + 1];
        let terms: Vec<_> = range
            .map(|k| Some((matrix.pattern.indices[k], integer(matrix.values[k])?)))
            .collect::<Option<_>>()?;
        match terms.as_slice() {
            &[(col, 1)] => caps[col] = Some(caps[col].map_or(rhs, |hi| hi.min(rhs))),
            [] | [_] => return None,
            _ => {
                for &(col, _) in &terms {
                    incidence[col] += 1;
                }
                primary.push((rhs, terms));
            }
        }
    }
    let caps: Vec<i64> = caps.into_iter().collect::<Option<_>>()?;
    if caps.iter().any(|&cap| cap < 0) {
        return None;
    }
    let mut continuous: Vec<_> = model
        .kinds()
        .iter()
        .enumerate()
        .filter_map(|(col, kind)| (*kind == VariableKind::Continuous).then_some(col))
        .collect();
    if primary.is_empty()
        || continuous.is_empty()
        || continuous
            .iter()
            .any(|&col| prices[col] < 0 || incidence[col] != primary.len())
        || incidence.contains(&0)
    {
        return None;
    }
    let total_cap: i64 = continuous.iter().map(|&col| caps[col]).sum();
    if total_cap > MAX_TOTAL_SLACK {
        return None;
    }

    let mut work = MAX_WORK;
    let mut local_rows = Vec::with_capacity(primary.len());
    let mut marginal = prices.clone();
    let mut always_zero = vec![false; model.n()];
    let mut shared = vec![false; model.n()];
    for (rhs, terms) in primary {
        if budget.stop().is_some() {
            return None;
        }
        let mut binary = None;
        let mut slack = None;
        let mut shared_terms = Vec::new();
        for (col, a) in terms {
            if model.kinds()[col] == VariableKind::Continuous {
                if a != -1 {
                    return None;
                }
            } else if incidence[col] == 1 {
                if a > 0 && caps[col] == 1 && binary.is_none() {
                    binary = Some((col, a));
                } else if a < 0 && prices[col] >= 0 && slack.is_none() {
                    slack = Some((col, -a));
                } else {
                    return None;
                }
            } else if a > 0 {
                shared_terms.push((col, a));
                shared[col] = true;
            } else {
                return None;
            }
        }
        let (binary, binary_coefficient) = binary?;
        let (slack, unit) = slack?;
        if binary_coefficient % unit != 0 {
            return None;
        }
        let k = binary_coefficient / unit;
        let smallest_level = ceil_div(-rhs - total_cap, unit);
        let levels = usize::try_from(caps[slack] - smallest_level + 1).ok()?;
        if levels == 0 || levels > MAX_LOCAL_LEVELS {
            return None;
        }
        charge(&mut work, levels)?;
        let choices: Vec<_> = (smallest_level..=caps[slack])
            .map(|level| {
                let t0 = level.max(0);
                let t1 = (level + k).max(0);
                let zero = Choice {
                    cost: i128::from(t0) * prices[slack],
                    binary: 0,
                    slack: t0,
                };
                if t1 <= caps[slack] {
                    zero.min(Choice {
                        cost: prices[binary] + i128::from(t1) * prices[slack],
                        binary: 1,
                        slack: t1,
                    })
                } else {
                    zero
                }
            })
            .collect();
        // Feasible local completions form a nested sequence as the required
        // level rises, so their minimum cost is nondecreasing.
        let row = LocalRow {
            rhs,
            binary,
            slack,
            unit,
            smallest_level,
            choices,
        };
        let mut penalties = BTreeMap::new();
        for (col, coefficient) in shared_terms {
            let shift = usize::try_from(coefficient / unit).ok()?;
            if shift == 0 || caps[col] == 0 {
                continue;
            }
            let penalty = match penalties.entry(shift) {
                std::collections::btree_map::Entry::Occupied(entry) => *entry.get(),
                std::collections::btree_map::Entry::Vacant(entry) => {
                    charge(&mut work, levels.saturating_sub(shift))?;
                    if budget.stop().is_some() {
                        return None;
                    }
                    *entry.insert(row.penalty(shift))
                }
            };
            if let Some(penalty) = penalty {
                marginal[col] += penalty;
            } else {
                always_zero[col] = true;
            }
        }
        local_rows.push(row);
    }
    let mut fixed_integers = 0;
    for (col, &is_shared) in shared.iter().enumerate() {
        if is_shared {
            if marginal[col] < 0 && !always_zero[col] && caps[col] > 0 {
                return None;
            }
            fixed_integers += 1;
        }
    }

    // Only its sum enters the rows. The least cost for a given sum is the
    // bounded continuous block filled in ascending price order. Each local
    // row choice is constant on [s, s+1) for integer s, and the shared price
    // is nonnegative, so only the integer endpoints are required.
    let aggregate_values = total_cap as usize + 1;
    charge(&mut work, aggregate_values * local_rows.len())?;
    continuous.sort_unstable_by_key(|&col| (prices[col], col));
    let increments = continuous
        .iter()
        .flat_map(|&col| std::iter::repeat_n(prices[col], caps[col] as usize));
    let costs = std::iter::once(0).chain(increments.scan(0, |sum, price| {
        *sum += price;
        Some(*sum)
    }));
    let mut best: Option<(i128, i64)> = None;
    for (total, cost) in costs.enumerate() {
        if budget.stop().is_some() {
            return None;
        }
        let total = total as i64;
        let local = local_rows.iter().try_fold(0, |sum, row| {
            row.at(-row.rhs - total).map(|choice| sum + choice.cost)
        });
        if let Some(local) = local {
            let value = offset + cost + local;
            if best.is_none_or(|(old, _)| value < old) {
                best = Some((value, total));
            }
        }
    }
    let (value, total) = best?;
    if value.abs() >= (1_i128 << 53) {
        return None;
    }
    let value = value as f64;
    let mut point = vec![0.; model.n()];
    for row in &local_rows {
        let choice = row.at(-row.rhs - total)?;
        point[row.binary] = choice.binary as f64;
        point[row.slack] = choice.slack as f64;
    }
    let mut remaining = total;
    for col in continuous {
        let amount = caps[col].min(remaining);
        point[col] = amount as f64;
        remaining -= amount;
    }
    if budget.stop().is_some() || incumbent::upper(model, &point) != Some(value) {
        return None;
    }
    Some(Proof {
        point,
        value,
        local_rows: local_rows.len(),
        fixed_integers,
        aggregate_values,
    })
}

#[cfg(test)]
mod tests {
    use crate::NativeSolver;
    use lp_ip_craft::{
        Bounds, CancellationToken, CsrMatrix, LpIpSolver, Model, ModelData, Options, Sense, Status,
        VariableKind,
    };

    fn example(common_cost: f64, second_coefficient: f64) -> Model {
        use VariableKind::{Binary, Continuous, Integer};
        Model::new(ModelData {
            sense: Sense::Minimize,
            // The two continuous columns are interchangeable in the rows and
            // have distinct prices. Column 2 is the shared integer.
            objective: vec![1., 2., common_cost, -2., 2., -3., 2.],
            objective_offset: 10.,
            kinds: vec![
                Continuous, Continuous, Integer, Binary, Integer, Binary, Integer,
            ],
            variables: Bounds::new(vec![0.; 7], vec![1., f64::INFINITY, 2., 1., 4., 1., 4.]),
            rows: Bounds::new(vec![f64::NEG_INFINITY; 3], vec![3., 3., 1.]),
            matrix: CsrMatrix::new(
                3,
                7,
                vec![0, 5, 10, 11],
                vec![0, 1, 2, 3, 4, 0, 1, 2, 5, 6, 1],
                vec![
                    -1.,
                    -1.,
                    9.,
                    4.,
                    -2.,
                    -1.,
                    second_coefficient,
                    9.,
                    4.,
                    -2.,
                    1.,
                ],
            ),
        })
        .unwrap()
    }

    #[test]
    fn proves_checked_optimum_and_restores_original_columns() {
        let model = example(-1., -1.);
        let cancel = CancellationToken::default();
        let mut solver = NativeSolver::new(crate::NativeOptions {
            integral_slack_reduction: true,
            ..Default::default()
        });
        let result = solver
            .solve(&model, &Options::default(), None, &cancel)
            .unwrap();
        assert_eq!(result.status, Status::Optimal);
        assert_eq!(result.best_bound, Some(6.));
        assert_eq!(result.candidate, Some(vec![1., 0., 0., 1., 0., 1., 0.]));
        assert_eq!(result.nodes, 0);
        assert!(
            result
                .backend
                .effective_options
                .iter()
                .any(|(name, value)| name == "algorithm"
                    && value == "native_integral_slack_reduction")
        );
    }

    #[test]
    fn rejects_insufficient_dominance_and_noncommon_continuous_coefficients() {
        let cancel = CancellationToken::default();
        let mut candidate = NativeSolver::new(crate::NativeOptions {
            integral_slack_reduction: true,
            ..Default::default()
        });
        let mut control = NativeSolver::new(crate::NativeOptions::default());
        for model in [example(-20., -1.), example(-1., -0.5)] {
            let result = candidate
                .solve(&model, &Options::default(), None, &cancel)
                .unwrap();
            let base = control
                .solve(&model, &Options::default(), None, &cancel)
                .unwrap();
            assert_eq!(result.status, Status::Optimal);
            assert_eq!(result.best_bound, base.best_bound);
            assert_eq!(
                result.evaluation.unwrap().objective,
                base.evaluation.unwrap().objective
            );
            assert!(
                !result
                    .backend
                    .effective_options
                    .iter()
                    .any(|(name, value)| name == "algorithm"
                        && value == "native_integral_slack_reduction")
            );
        }
    }
}
