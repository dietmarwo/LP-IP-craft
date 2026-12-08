//! Bounded root neighborhoods for disjoint exactly-one binary groups.
use crate::*;

pub(crate) fn groups(model: &Model) -> Vec<Vec<usize>> {
    let a = model.matrix();
    let vars = model.variables();
    let mut memberships = vec![0u8; model.n()];
    let mut found = Vec::new();
    for row in 0..model.m() {
        let rhs = model.rows().lower[row];
        if rhs.abs() != 1. || rhs != model.rows().upper[row] {
            continue;
        }
        let range = a.pattern.indptr[row]..a.pattern.indptr[row + 1];
        let columns = &a.pattern.indices[range.clone()];
        if columns.len() < 2
            || a.values[range].iter().any(|v| *v != rhs)
            || columns.iter().any(|&j| {
                !model.kinds()[j].is_integral() || vars.lower[j] < 0. || vars.upper[j] > 1.
            })
        {
            continue;
        }
        for &j in columns {
            memberships[j] = memberships[j].saturating_add(1);
        }
        found.push(columns.to_vec());
    }
    found.retain(|columns| columns.iter().all(|&j| memberships[j] == 1));
    found
}

/// Also admit fixed-one columns whose singleton equality was presolved.
pub(crate) fn groups_with_fixed(model: &Model) -> Vec<Vec<usize>> {
    let mut result = groups(model);
    let mut member = vec![false; model.n()];
    for &j in result.iter().flatten() {
        member[j] = true;
    }
    for (j, &in_group) in member.iter().enumerate() {
        if !in_group
            && model.kinds()[j].is_integral()
            && model.variables().lower[j] == 1.
            && model.variables().upper[j] == 1.
        {
            result.push(vec![j]);
        }
    }
    result
}

pub(crate) type ValueDefinitions = Vec<Option<(usize, Vec<(usize, f64)>)>>;

/// Read unit-coefficient equalities that define a continuous column from a
/// single exactly-one group.
pub(crate) fn definitions(
    model: &Model,
    groups: &[Vec<usize>],
    budget: &Budget<'_>,
) -> ValueDefinitions {
    let mut membership = vec![None; model.n()];
    for (g, columns) in groups.iter().enumerate() {
        for &j in columns {
            membership[j] = Some(g);
        }
    }

    let a = model.matrix();
    let mut definitions = vec![None; model.n()];
    for row in 0..model.m() {
        if budget.stop().is_some() {
            return vec![None; model.n()];
        }
        if model.rows().lower[row] != 0. || model.rows().upper[row] != 0. {
            continue;
        }
        let range = a.pattern.indptr[row]..a.pattern.indptr[row + 1];
        let columns = &a.pattern.indices[range.clone()];
        let coefficients = &a.values[range];
        let Some(k) = columns
            .iter()
            .position(|&j| !model.kinds()[j].is_integral())
        else {
            continue;
        };
        if columns.len() < 2 || coefficients[k].abs() != 1. {
            continue;
        }
        let first = if k == 0 { 1 } else { 0 };
        let Some(group) = membership[columns[first]] else {
            continue;
        };
        if columns
            .iter()
            .enumerate()
            .any(|(i, &j)| i != k && membership[j] != Some(group))
        {
            continue;
        }

        let mut values = Vec::with_capacity(groups[group].len());
        for &j in &groups[group] {
            let value = columns
                .binary_search(&j)
                .map_or(0., |i| -coefficients[i] * coefficients[k]);
            values.push((j, value));
        }
        definitions[columns[k]] = Some((group, values));
    }

    definitions
}

/// Also follow zero-offset two-column equality aliases.
pub(crate) fn definitions_with_aliases(
    model: &Model,
    groups: &[Vec<usize>],
    budget: &Budget<'_>,
) -> ValueDefinitions {
    let mut dates = grouped::definitions(model, groups, budget);
    let matrix = model.matrix();
    let row = |i: usize| matrix.pattern.indptr[i]..matrix.pattern.indptr[i + 1];
    let terms = |i: usize| row(i).map(|k| (matrix.pattern.indices[k], matrix.values[k]));
    // Follow u = v aliases, including an initial arrival equal to departure.
    // Each copied definition is implied by a checked equality.
    for _ in 0..4 {
        let mut changed = false;
        for i in 0..model.m() {
            if budget.stop().is_some() {
                break;
            }
            if model.rows().lower[i] != 0. || model.rows().upper[i] != 0. || row(i).len() != 2 {
                continue;
            }
            let mut coefficients = terms(i);
            let (u, a) = coefficients.next().unwrap();
            let (v, b) = coefficients.next().unwrap();
            if a.abs() != 1.
                || a != -b
                || model.kinds()[u].is_integral()
                || model.kinds()[v].is_integral()
            {
                continue;
            }
            match (&dates[u], &dates[v]) {
                (Some(d), None) => dates[v] = Some(d.clone()),
                (None, Some(d)) => dates[u] = Some(d.clone()),
                _ => continue,
            }
            changed = true;
        }
        if !changed {
            break;
        }
    }
    dates
}

/// Derive incompatibility cliques for comparisons between two values of
/// disjoint exactly-one groups. Equalities, signs and group membership are
/// checked against the sparse model, so no numerical solution enters validity.
pub(crate) fn ordered_cuts(
    model: &Model,
    feasibility: f64,
    budget: &Budget<'_>,
) -> Vec<certified_cuts::Cut> {
    let groups = groups(model);
    let definitions = definitions(model, &groups, budget);
    let a = model.matrix();
    let mut unique = std::collections::BTreeSet::new();
    let mut cuts = Vec::new();
    for row in 0..model.m() {
        if budget.stop().is_some() {
            break;
        }
        let range = a.pattern.indptr[row]..a.pattern.indptr[row + 1];
        if model.rows().upper[row] != 0. || range.len() != 2 {
            continue;
        }
        let columns = &a.pattern.indices[range.clone()];
        let (left, right) = match &a.values[range] {
            [1., -1.] => (columns[0], columns[1]),
            [-1., 1.] => (columns[1], columns[0]),
            _ => continue,
        };
        let (Some((g, low)), Some((h, high))) = (&definitions[left], &definitions[right]) else {
            continue;
        };
        if g == h || low.len() + high.len() > 128 {
            continue;
        }
        for &(_, t) in high {
            let mut clique = Vec::new();
            clique.extend(
                low.iter()
                    .filter(|(_, value)| *value - t > 4. * feasibility)
                    .map(|&(j, _)| j),
            );
            if clique.is_empty() {
                continue;
            }
            let left_count = clique.len();
            clique.extend(
                high.iter()
                    .filter(|(_, value)| *value <= t)
                    .map(|&(j, _)| j),
            );
            if clique.len() == left_count {
                continue;
            }
            clique.sort_unstable();
            if unique.insert(clique.clone()) {
                cuts.push(certified_cuts::Cut {
                    terms: clique.into_iter().map(|j| (j, 1.)).collect(),
                    rhs: 1.,
                    family: "ordered_group",
                });
            }
            if cuts.len() == 1024 {
                return cuts;
            }
        }
    }
    cuts
}

#[derive(Default)]
pub(crate) struct Stats {
    pub attempts: u64,
    pub nodes: u64,
    pub improvements: u64,
}

fn neighborhood(
    model: &Model,
    groups: &[Vec<usize>],
    lp_solution: &[f64],
    seed: Option<&[f64]>,
    width: usize,
) -> Result<Option<Model>> {
    let mut data = model.data().clone();
    let mut reductions = 0;
    for group in groups {
        if group.iter().any(|&j| data.variables.lower[j] > 0.) {
            continue;
        }
        let mut allowed: Vec<_> = group
            .iter()
            .copied()
            .filter(|&j| data.variables.upper[j] >= 1.)
            .collect();
        if allowed.is_empty() {
            return Ok(None);
        }
        allowed.sort_by(|&a, &b| {
            let selected = |j: usize| seed.is_some_and(|x| x[j] >= 0.5);
            selected(b)
                .cmp(&selected(a))
                .then(lp_solution[b].total_cmp(&lp_solution[a]))
                .then(a.cmp(&b))
        });
        // With LP/incumbent agreement, focus the first subproblem on the
        // groups where the two points differ. Reopen choices on the retry.
        let agree = seed.is_some_and(|x| x[allowed[0]] >= 0.5) && lp_solution[allowed[0]] >= 0.98;
        let keep = if width == 2 && agree { 1 } else { width };
        for &j in allowed.iter().skip(keep) {
            data.variables.upper[j] = 0.;
            reductions += 1;
        }
    }
    if reductions < 8 {
        return Ok(None);
    }
    Model::new(data).map(Some)
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn improve(
    model: &Model,
    x: &[f64],
    options: &Options,
    budget: &mut Budget<'_>,
    began: Instant,
    nodes: &mut u64,
    seed: &mut Option<Vec<f64>>,
) -> Result<Stats> {
    let mut stats = Stats::default();
    let groups = groups(model);
    if groups.len() < 4 || budget.settings.heuristic_lp_calls == 0 {
        return Ok(stats);
    }
    for width in [2, 4] {
        if budget.stop().is_some() {
            break;
        }
        let start = seed.as_deref().and_then(|point| {
            check::evaluate(model, point, &options.tolerances)
                .ok()
                .filter(|e| e.feasible_candidate)
                .map(|_| WarmStart::from_primal(point.to_vec()))
        });
        let Some(sub) = neighborhood(
            model,
            &groups,
            x,
            start.as_ref().map(|s| s.primal.as_slice()),
            width,
        )?
        else {
            continue;
        };
        let parent = budget.settings;
        let mut child = packing::child_settings(parent, began);
        let allowance = parent.time_limit_seconds.map_or(1., |s| (s * 0.08).min(1.));
        child.time_limit_seconds = Some(
            child
                .time_limit_seconds
                .map_or(allowance, |t| t.min(allowance)),
        );
        child.node_limit = Some(
            parent
                .node_limit
                .map_or(1200, |n| n.saturating_sub(*nodes).min(1200)),
        );
        child.iteration_limit = Some(
            parent
                .iteration_limit
                .map_or(16000, |p| p.saturating_sub(budget.pivots).min(16000)),
        );
        if child.node_limit == Some(0) || child.iteration_limit == Some(0) {
            break;
        }
        stats.attempts += 1;
        #[cfg(feature = "work-budget")]
        let _scope = crate::work_budget::heuristic_scope();
        let Ok(out) = NativeSolver::new(child).solve(&sub, options, start.as_ref(), budget.cancel)
        else {
            continue;
        };
        *nodes += out.nodes;
        stats.nodes += out.nodes;
        budget.pivots += out.iterations;
        if let Some(point) = out.candidate {
            stats.improvements += u64::from(primal::candidate(model, point, options, seed, None)?);
        }
    }
    Ok(stats)
}

#[cfg(test)]
mod tests {
    use super::*;
    use lp_ip_craft::{ModelData, VariableKind};

    #[test]
    fn ordered_group_cuts_preserve_ties_and_exclude_fractional_time_mixtures() {
        let model = Model::new(ModelData {
            sense: Sense::Maximize,
            objective: vec![0., 1., 0., 0., 0., 0.],
            objective_offset: 0.,
            variables: Bounds::new(vec![0.; 6], vec![1., 1., 1., 1., 10., 10.]),
            kinds: [
                vec![VariableKind::Binary; 4],
                vec![VariableKind::Continuous; 2],
            ]
            .concat(),
            rows: Bounds::new(
                vec![1., 1., 0., 0., f64::NEG_INFINITY],
                vec![1., 1., 0., 0., 0.],
            ),
            matrix: lp_ip_craft::CsrMatrix::from_dense(
                5,
                6,
                &[
                    1., 1., 0., 0., 0., 0., // exactly one choice each
                    0., 0., 1., 1., 0., 0., 0., -10., 0., 0., 1.,
                    0., // left value is either 0 or 10
                    0., 0., -8., 0., 0., 1., // right value is either 8 or 0
                    0., 0., 0., 0., 1., -1.,
                ],
            )
            .unwrap(),
        })
        .unwrap();
        let cancel = CancellationToken::default();
        let settings = NativeOptions::default();
        let budget = Budget {
            start: Instant::now(),
            settings: &settings,
            cancel: &cancel,
            pivots: 0,
        };
        let cuts = ordered_cuts(&model, Options::default().tolerances.feasibility, &budget);
        assert!(!cuts.is_empty());
        let mut augmented = model.clone();
        certified_cuts::append(&mut augmented, &cuts).unwrap();
        for left in [0., 1.] {
            for right in [0., 1.] {
                let x = [
                    1. - left,
                    left,
                    1. - right,
                    right,
                    10. * left,
                    8. * (1. - right),
                ];
                let evaluate = |m| {
                    check::evaluate(m, &x, &Options::default().tolerances)
                        .unwrap()
                        .feasible_candidate
                };
                assert_eq!(evaluate(&model), evaluate(&augmented));
            }
        }
        let x = [0.2, 0.8, 1., 0., 8., 8.];
        assert!(
            check::evaluate(&model, &x, &Options::default().tolerances)
                .unwrap()
                .integrality_violation
                > 0.
        );
        assert!(
            cuts.iter()
                .any(|c| c.terms.iter().map(|&(j, v)| x[j] * v).sum::<f64>() > c.rhs)
        );
        let r = NativeSolver::new(NativeOptions {
            ordered_group_cuts: true,
            ..settings
        })
        .solve(&model, &Options::default(), None, &cancel)
        .unwrap();
        assert_eq!(r.status, Status::Optimal);
        assert_eq!(r.evaluation.unwrap().objective, 0.);
    }
}
