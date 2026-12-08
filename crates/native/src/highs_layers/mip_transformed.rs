//! Tableau inequality transformation from HiGHS 1.16.0. See LICENSE-HiGHS.
use std::collections::BTreeMap;

use super::compensated::Compensated;
use super::domain::{BoundSide, DomainBox, row_activity};
use super::{
    HiGhsLp, LayerCut, MipRowPrefix, ModelDomain, SeparationModel, SerialPhase2, SweepOptions,
};

#[derive(Clone, Copy)]
struct VariableBound {
    binary: usize,
    offset: f64,
    slope: f64,
}

#[derive(Clone, Copy)]
struct Substitution {
    upper: bool,
    variable: Option<VariableBound>,
}

#[derive(Clone, Copy)]
struct Variable {
    bounds: DomainBox,
    lower_distance: f64,
    upper_distance: f64,
    variable_lower: Option<(VariableBound, f64)>,
    variable_upper: Option<(VariableBound, f64)>,
}

pub struct TableauTransform {
    variables: Vec<Variable>,
    columns: usize,
    options: SweepOptions,
}

#[derive(Clone, Copy, Debug)]
pub enum TableauTransformFailure {
    LongInequality,
    Rejected,
}

#[derive(Clone, Copy)]
pub struct TableauTerm {
    pub index: usize,
    pub coefficient: f64,
    pub upper: f64,
    pub point: f64,
    pub integral: bool,
    pub complemented: bool,
    substitution: Substitution,
}

#[derive(Clone)]
pub struct TableauInequality {
    pub terms: Vec<TableauTerm>,
    pub rhs: f64,
    pub(super) precise_rhs: Compensated,
    pub(super) initial_scale: f64,
    pub(super) integral_coefficients: bool,
    pub integers_positive: bool,
    pub unbounded_integers: bool,
    pub general_integers: bool,
    pub continuous: bool,
}

impl Variable {
    fn new(bounds: DomainBox, value: f64, tolerance: f64) -> Self {
        let distance = |d| if d <= tolerance { 0. } else { d };
        let lower_distance = distance(value - bounds.lower);
        let upper_distance = distance(bounds.upper - value);
        Self {
            bounds,
            lower_distance,
            upper_distance,
            variable_lower: None,
            variable_upper: None,
        }
    }

    fn substitution(self, coefficient: f64, tolerance: f64, prefer_variable: bool) -> Substitution {
        let lower = self.distance(false);
        let upper = self.distance(true);
        let simple = |upper| Substitution {
            upper,
            variable: None,
        };
        let bound = |upper| Substitution {
            upper,
            variable: if upper {
                self.variable_upper
            } else {
                self.variable_lower
            }
            .map(|(bound, _)| bound),
        };
        if self.bounds.integral {
            if self.bounds.upper - self.bounds.lower <= 1.5
                || lower.min(upper) != 0.
                || self.lower_distance == 0.
                || self.upper_distance == 0.
            {
                return simple(if self.lower_distance < self.upper_distance - tolerance {
                    false
                } else if self.upper_distance < self.lower_distance - tolerance {
                    true
                } else {
                    coefficient < 0.
                });
            }
            return bound(
                if self.variable_lower.is_none() || upper < lower - tolerance {
                    true
                } else if self.variable_upper.is_none() || lower < upper - tolerance {
                    false
                } else {
                    coefficient > 0.
                },
            );
        }
        if lower < upper - tolerance {
            if prefer_variable || coefficient > 0. || self.lower_distance > lower + tolerance {
                bound(false)
            } else {
                simple(false)
            }
        } else if upper < lower - tolerance {
            if prefer_variable || coefficient < 0. || self.upper_distance > upper + tolerance {
                bound(true)
            } else {
                simple(true)
            }
        } else {
            let upper = coefficient < 0.;
            if prefer_variable
                && bound(upper).variable.is_none()
                && bound(!upper).variable.is_some()
            {
                bound(!upper)
            } else {
                bound(upper)
            }
        }
    }

    fn distance(self, upper: bool) -> f64 {
        if upper {
            self.variable_upper.map_or(self.upper_distance, |(_, d)| d)
        } else {
            self.variable_lower.map_or(self.lower_distance, |(_, d)| d)
        }
    }
}

impl TableauTransform {
    pub fn new(
        prefix: &MipRowPrefix,
        model: &SeparationModel<'_>,
        scaled: &HiGhsLp,
        engine: &SerialPhase2,
        reduced_cost: &[f64],
        options: SweepOptions,
    ) -> Self {
        let domain = model.domain;
        let values = engine.values();
        let columns = domain.columns.len();
        let (column_scale, row_scale) = scaled.scaling();
        let tolerance = options.primal_tolerance;
        let mut variables = Vec::with_capacity(values.len());
        let point: Vec<_> = values[..columns]
            .iter()
            .enumerate()
            .map(|(j, value)| value * column_scale.get(j).copied().unwrap_or(1.))
            .collect();
        variables.extend(
            domain
                .columns
                .iter()
                .zip(&point)
                .map(|(&bounds, &value)| Variable::new(bounds, value, tolerance)),
        );
        add_variable_bounds(
            prefix,
            domain,
            &point,
            reduced_cost,
            &mut variables,
            tolerance,
        );
        variables.extend(model.rows.iter().enumerate().map(|(row, data)| {
            let activity_bound = |bound: f64, minimum| {
                if bound.is_finite() {
                    return bound;
                }
                let (sum, infinite) = row_activity(&domain.columns, &data.entries, minimum);
                if infinite == 0 { sum.value() } else { bound }
            };
            let bounds = DomainBox {
                lower: activity_bound(data.lower, true),
                upper: activity_bound(data.upper, false),
                integral: model.integral[row],
            };
            let activity = -values[columns + row] / row_scale.get(row).copied().unwrap_or(1.);
            Variable::new(bounds, activity, tolerance)
        }));
        Self {
            variables,
            columns,
            options,
        }
    }

    /// Transform one signed row using simple bounds and the current LP point.
    pub fn transform(
        &self,
        entries: &[(usize, f64)],
        sign: f64,
    ) -> Result<TableauInequality, TableauTransformFailure> {
        self.transform_row(entries, sign, 0., true)
    }

    pub(super) fn transform_row(
        &self,
        entries: &[(usize, f64)],
        sign: f64,
        initial_rhs: f64,
        positive: bool,
    ) -> Result<TableauInequality, TableauTransformFailure> {
        let mut entries: Vec<_> = entries.iter().map(|&(j, a)| (j, sign * a)).collect();
        let mut rhs = Compensated::new(initial_rhs);
        let tolerance = self.options.primal_tolerance;
        let epsilon = self.options.small_matrix_value;
        let mut substitutions = BTreeMap::new();
        let mut additions = Vec::new();
        let mut position = 0;
        while position < entries.len() {
            let (j, a) = entries[position];
            let var = self.variables[j];
            let bounds = var.bounds;
            if bounds.upper - bounds.lower < epsilon {
                rhs.add(-bounds.lower.min(bounds.upper) * a);
                entries.swap_remove(position);
                continue;
            }
            if bounds.lower == f64::NEG_INFINITY && bounds.upper == f64::INFINITY {
                return Err(TableauTransformFailure::Rejected);
            }
            let substitution = var.substitution(a, tolerance, !positive);
            if let Some(bound) = substitution.variable {
                rhs.add(-a * bound.offset);
                additions.push((bound.binary, a * bound.slope));
                if substitution.upper {
                    entries[position].1 = -a;
                }
                if entries[position].1 > 0. {
                    entries.swap_remove(position);
                    continue;
                }
            } else if !bounds.integral && (a < 0.) == substitution.upper {
                let bound = if substitution.upper {
                    bounds.upper
                } else {
                    bounds.lower
                };
                rhs.add(-a * bound);
                entries.swap_remove(position);
                continue;
            }
            substitutions.insert(j, substitution);
            position += 1;
        }
        if !additions.is_empty() {
            let mut sums = vec![Compensated::new(0.); self.variables.len()];
            let mut marked = vec![false; self.variables.len()];
            let mut touched = Vec::new();
            for (j, a) in additions
                .into_iter()
                .chain(entries)
                .filter(|&(_, a)| a != 0.)
            {
                if !std::mem::replace(&mut marked[j], true) {
                    touched.push(j);
                }
                sums[j].add(a);
            }
            for i in (0..touched.len()).rev() {
                let j = touched[i];
                let a = sums[j].value().abs();
                let bounds = self.variables[j].bounds;
                if a <= f64::MIN_POSITIVE
                    || (a <= epsilon && a * bounds.lower.abs().max(bounds.upper.abs()) <= epsilon)
                {
                    touched.swap_remove(i);
                }
            }
            entries = touched.into_iter().map(|j| (j, sums[j].value())).collect();
        }
        let mut integers_positive = positive;
        let terms = entries
            .into_iter()
            .map(|(index, a)| {
                let var = self.variables[index];
                let bounds = var.bounds;
                let mut substitution = substitutions.get(&index).copied().unwrap_or(Substitution {
                    upper: a < 0.,
                    variable: None,
                });
                if bounds.integral && substitution.variable.is_none() {
                    substitution.upper = if positive {
                        (a <= 0. || !bounds.lower.is_finite()) && bounds.upper.is_finite()
                    } else {
                        var.distance(false) >= var.distance(true)
                    };
                }
                let coefficient = match substitution {
                    Substitution {
                        upper: false,
                        variable: Some(_),
                    } => a,
                    Substitution {
                        upper: true,
                        variable: Some(_),
                    } => a,
                    Substitution {
                        upper: false,
                        variable: None,
                    } => {
                        rhs.add(-a * bounds.lower);
                        a
                    }
                    Substitution {
                        upper: true,
                        variable: None,
                    } => {
                        rhs.add(-a * bounds.upper);
                        -a
                    }
                };
                integers_positive &= !bounds.integral || coefficient > 0.;
                TableauTerm {
                    index,
                    coefficient,
                    upper: bounds.upper - bounds.lower,
                    point: var.distance(substitution.upper),
                    integral: bounds.integral,
                    complemented: false,
                    substitution,
                }
            })
            .collect::<Vec<_>>();
        let rhs = rhs.value();
        if terms.is_empty() && rhs >= -tolerance {
            return Err(TableauTransformFailure::Rejected);
        }
        Ok(TableauInequality {
            terms,
            rhs,
            precise_rhs: Compensated::new(rhs),
            initial_scale: 1.,
            integral_coefficients: false,
            integers_positive,
            unbounded_integers: false,
            general_integers: false,
            continuous: false,
        })
    }

    pub(super) fn integral_slack(&self, row: usize) -> bool {
        self.slack_bounds(row).integral
    }

    pub fn slack_bounds(&self, row: usize) -> DomainBox {
        self.variables[self.columns + row].bounds
    }

    pub(super) fn away_from_bounds(&self, column: usize) -> bool {
        let var = self.variables[column];
        var.distance(false).min(var.distance(true)) != 0.
    }

    pub fn preprocess(
        &self,
        mut inequality: TableauInequality,
    ) -> Result<TableauInequality, TableauTransformFailure> {
        let terms = &mut inequality.terms;
        let tolerance = self.options.primal_tolerance;
        let maximum = terms.iter().map(|t| t.coefficient.abs()).fold(0., f64::max);
        let scale = cut_scale(maximum);
        inequality.initial_scale = scale;
        let mut rhs = Compensated::new(inequality.rhs * scale);
        let mut max_activity = -tolerance;
        for term in terms.iter_mut() {
            term.coefficient *= scale;
            term.integral &= term.coefficient.abs() > 10. * tolerance;
            if !term.integral {
                if term.upper < 2. * term.point {
                    flip(term, &mut rhs);
                }
                if term.coefficient > 0. || term.coefficient.abs() * term.upper <= 10. * tolerance {
                    if term.coefficient < 0. {
                        rhs.add(-term.coefficient * term.upper);
                    }
                    term.coefficient = 0.;
                } else {
                    inequality.continuous = true;
                }
                continue;
            }
            if term.upper.is_finite() && (term.coefficient * term.upper).abs() > 1. / f64::EPSILON {
                return Err(TableauTransformFailure::Rejected);
            }
            inequality.unbounded_integers |= term.upper >= f64::from(i32::MAX);
            inequality.general_integers |= term.upper != 1.;
            if term.coefficient > 0. {
                max_activity += term.coefficient * term.upper;
            }
        }
        for i in (0..terms.len()).rev() {
            if terms[i].coefficient == 0. {
                terms.swap_remove(i);
            }
        }
        if terms.len() > (100. + 0.15 * self.columns as f64) as usize {
            return Err(TableauTransformFailure::LongInequality);
        }
        if max_activity <= rhs.value() {
            return Err(TableauTransformFailure::Rejected);
        }
        if !inequality.unbounded_integers && !inequality.integers_positive {
            for term in terms
                .iter_mut()
                .filter(|t| t.integral && t.coefficient < 0.)
            {
                flip(term, &mut rhs);
            }
        }
        inequality.rhs = rhs.value();
        inequality.precise_rhs = rhs;
        Ok(inequality)
    }

    /// Restore simple bounds and substitute slack rows into the lifted cut.
    pub fn restore_cut(
        &self,
        model: &SeparationModel<'_>,
        mut cut: TableauInequality,
        point: &[f64],
    ) -> Option<(LayerCut, bool)> {
        let domain = model.domain;
        let epsilon = self.options.small_matrix_value;
        let tolerance = self.options.primal_tolerance;
        let mut rhs = cut.precise_rhs;
        for term in cut.terms.iter_mut().filter(|term| term.complemented) {
            flip(term, &mut rhs);
        }
        for i in (0..cut.terms.len()).rev() {
            if cut.terms[i].coefficient == 0. {
                cut.terms.swap_remove(i);
            }
        }
        rhs = Compensated::new(rhs.value());
        let mut sums = vec![Compensated::new(0.); self.columns];
        let mut marked = vec![false; self.columns];
        let mut touched = Vec::new();
        let mut add = |j: usize, a: f64| {
            if !std::mem::replace(&mut marked[j], true) {
                touched.push(j);
            }
            sums[j].add(a);
        };
        for term in cut.terms {
            let j = term.index;
            let bounds = self.variables[j].bounds;
            let a = if term.substitution.upper {
                -term.coefficient
            } else {
                term.coefficient
            };
            if let Some(bound) = term.substitution.variable {
                rhs.add(a * bound.offset);
                add(bound.binary, -a * bound.slope);
            } else {
                rhs.add(
                    a * if term.substitution.upper {
                        bounds.upper
                    } else {
                        bounds.lower
                    },
                );
            }
            if j < self.columns {
                add(j, a);
            } else {
                for &(column, coefficient) in &model.rows[j - self.columns].entries {
                    add(column, a * coefficient);
                }
            }
        }
        for i in (0..touched.len()).rev() {
            let column = touched[i];
            let a = sums[column].value();
            let bounds = domain.columns[column];
            if a.abs() <= f64::MIN_POSITIVE
                || (a.abs() <= epsilon
                    && a.abs() * bounds.lower.abs().max(bounds.upper.abs()) <= epsilon)
            {
                touched.swap_remove(i);
            } else if a.abs() <= tolerance {
                relax_coefficient(&mut rhs, bounds, a)?;
                touched.swap_remove(i);
            }
        }
        let mut entries: Vec<_> = touched.into_iter().map(|j| (j, sums[j].value())).collect();
        rhs = Compensated::new(rhs.value());
        if rhs.value() < 0. && rhs.value() > -epsilon {
            rhs = Compensated::new(0.);
        }
        let maximum = entries.iter().map(|&(_, a)| a.abs()).fold(0., f64::max);
        let minimum_coefficient = 100. * tolerance * maximum.max(1e-3);
        for i in (0..entries.len()).rev() {
            let (j, a) = entries[i];
            if a.abs() <= minimum_coefficient {
                relax_coefficient(&mut rhs, domain.columns[j], a)?;
                entries.swap_remove(i);
            }
        }
        if entries.is_empty() {
            return None;
        }
        let integral = entries.iter().all(|&(j, _)| domain.columns[j].integral);
        let mut integral_row = cut.integral_coefficients && integral;
        let mut scale = cut_scale(maximum - epsilon);
        if integral_row {
            scale = 1.;
        } else if integral {
            let reversed: Vec<_> = entries.iter().rev().copied().collect();
            let integer_scale = super::mip_presolve::lattice_scale(&reversed, tolerance, epsilon)
                .filter(|&value| value * maximum.max(1.) <= (1_u64 << 52) as f64);
            if let Some(integer_scale) = integer_scale {
                rhs = rhs.multiply(integer_scale);
                for (j, a) in &mut entries {
                    let mut value = Compensated::product(*a, integer_scale);
                    *a = (value.value() + 0.5).floor();
                    value.add(-*a);
                    relax_coefficient(&mut rhs, domain.columns[*j], value.value())?;
                }
                rhs = Compensated::new((rhs.value() + tolerance).floor());
            }
            let minimum = entries
                .iter()
                .map(|&(_, a)| a.abs())
                .fold(f64::INFINITY, f64::min);
            scale = cut_scale(minimum - epsilon);
            if let Some(integer_scale) = integer_scale
                && integer_scale * (maximum * integer_scale + 0.5).floor() * tolerance < 0.5
            {
                scale = 1.;
                integral_row = true;
            }
        }
        let mut rhs = rhs.multiply(scale).value();
        let mut violation = Compensated::new(-rhs);
        for (j, a) in &mut entries {
            *a *= scale;
            violation.add(point[*j] * *a);
        }
        if violation.value() <= 10. * tolerance {
            return None;
        }
        tighten_coefficients(&mut entries, &mut rhs, domain, tolerance);
        Some((LayerCut { entries, rhs }, integral_row))
    }
}

fn cut_scale(value: f64) -> f64 {
    let exponent = ((value.to_bits() >> 52) as i32 & 0x7ff) - 1023;
    2_f64.powi((-exponent - 1).min(10))
}

fn add_variable_bounds(
    prefix: &MipRowPrefix,
    domain: &ModelDomain,
    point: &[f64],
    reduced_cost: &[f64],
    variables: &mut [Variable],
    tolerance: f64,
) {
    let mut bounds = BTreeMap::new();
    let mut insert = |j: usize, binary: usize, upper: bool, zero: f64, one: f64| {
        if !domain.binary(binary) || !zero.is_finite() || !one.is_finite() {
            return;
        }
        let global = if upper {
            domain.columns[j].upper
        } else {
            domain.columns[j].lower
        };
        let clip = |value: f64| {
            if upper {
                value.min(global)
            } else {
                value.max(global)
            }
        };
        let (zero, one) = (clip(zero), clip(one));
        let endpoint = |b: VariableBound| {
            let other = b.offset + b.slope;
            if upper {
                b.offset.min(other)
            } else {
                -b.offset.max(other)
            }
        };
        let proposed = VariableBound {
            binary,
            offset: zero,
            slope: one - zero,
        };
        if proposed.slope != 0. {
            bounds
                .entry((j, upper, binary))
                .and_modify(|old| {
                    if endpoint(proposed) < endpoint(*old) - tolerance {
                        *old = proposed;
                    }
                })
                .or_insert(proposed);
        }
    };
    for (j, binary, upper, zero, slope) in prefix.retained_variable_bounds() {
        insert(j, binary, upper, zero, zero + slope);
    }
    for (binary, value, change) in domain.conditional_bounds() {
        let j = change.column;
        if domain.binary(j) {
            continue;
        }
        let upper = change.side == BoundSide::Upper;
        let global = if upper {
            domain.columns[j].upper
        } else {
            domain.columns[j].lower
        };
        let (zero, one) = if value {
            (global, change.value)
        } else {
            (change.value, global)
        };
        insert(j, binary, upper, zero, one);
    }
    let mut bounds: Vec<_> = bounds.into_iter().collect();
    bounds.sort_unstable_by_key(|&((column, upper, binary), _)| {
        (
            column,
            upper,
            std::cmp::Reverse(super::highs_hash::tie_hash(0, binary)),
        )
    });
    for ((j, upper, _), bound) in bounds {
        let var = &mut variables[j];
        let simple = var.lower_distance.min(var.upper_distance);
        let width = var.bounds.upper - var.bounds.lower;
        if width == 0.
            || (var.bounds.integral
                && (width <= 1.5
                    || simple == 0.
                    || (point[j] - point[j].round()).abs() >= tolerance))
        {
            continue;
        }
        let direction = if upper { 1. } else { -1. };
        let value = point[bound.binary] * bound.slope + bound.offset;
        let distance = (direction * (value - point[j])).max(0.);
        let y = point[bound.binary];
        let binary_distance = tolerance
            + if direction * bound.slope > 0. {
                1. - y
            } else {
                y
            };
        if distance * distance
            > binary_distance * binary_distance * (1. + bound.slope * bound.slope)
        {
            continue;
        }
        let scale = if width.is_finite() { 1. / width } else { 1. };
        let key = |b: VariableBound| {
            let zero = direction * b.offset;
            let one = direction * (b.offset + b.slope);
            (zero.min(one), direction * reduced_cost[b.binary] / b.slope)
        };
        let slot = if upper {
            &mut var.variable_upper
        } else {
            &mut var.variable_lower
        };
        let improves = slot.is_none_or(|(old, old_distance)| {
            let scaled = distance * scale;
            let old_scaled = old_distance * scale;
            let (value, dual) = key(bound);
            let (old_value, old_dual) = key(old);
            scaled < old_scaled - tolerance
                || (scaled <= old_scaled + tolerance
                    && (value < old_value - tolerance
                        || (value <= old_value + tolerance && dual > old_dual + tolerance)))
        });
        if improves {
            *slot = Some((bound, distance));
        }
    }
    for var in variables.iter_mut() {
        for slot in [&mut var.variable_upper, &mut var.variable_lower] {
            if let Some((_, distance)) = slot.as_mut()
                && *distance <= tolerance
            {
                *distance = 0.;
            }
        }
        let lower = var
            .variable_lower
            .map_or(var.lower_distance, |(_, distance)| distance);
        let upper = var
            .variable_upper
            .map_or(var.upper_distance, |(_, distance)| distance);
        if var.bounds.integral
            && lower.min(upper) > var.lower_distance.min(var.upper_distance) + tolerance
        {
            var.variable_lower = None;
            var.variable_upper = None;
        }
    }
}

fn relax_coefficient(rhs: &mut Compensated, bounds: DomainBox, a: f64) -> Option<()> {
    let bound = if a < 0. { bounds.upper } else { bounds.lower };
    if !bound.is_finite() {
        return None;
    }
    rhs.add(-bound * a);
    Some(())
}

fn tighten_coefficients(
    entries: &mut [(usize, f64)],
    rhs: &mut f64,
    domain: &ModelDomain,
    tolerance: f64,
) {
    let mut activity = Compensated::new(0.);
    for &(j, a) in entries.iter() {
        let bounds = domain.columns[j];
        let bound = if a > 0. { bounds.upper } else { bounds.lower };
        if !bound.is_finite() {
            return;
        }
        activity.add_product(a, bound);
    }
    activity.add(-*rhs);
    let limit = activity.value();
    if limit <= tolerance {
        return;
    }
    let mut relaxed = Compensated::new(*rhs);
    for (j, a) in entries {
        let bounds = domain.columns[*j];
        if !bounds.integral {
            continue;
        }
        if *a > limit || *a < -limit {
            let (bound, next) = if *a > limit {
                (bounds.upper, limit)
            } else {
                (bounds.lower, -limit)
            };
            let mut delta = activity;
            if *a < -limit {
                delta.hi = -delta.hi;
                delta.lo = -delta.lo;
            }
            delta.add(-*a);
            let product = delta.multiply(bound);
            relaxed.add(product.hi);
            relaxed.lo += product.lo;
            *a = next;
        }
    }
    *rhs = relaxed.value();
}

pub(super) fn flip(term: &mut TableauTerm, rhs: &mut Compensated) {
    term.complemented = !term.complemented;
    term.point = term.upper - term.point;
    rhs.add(-term.upper * term.coefficient);
    term.coefficient = -term.coefficient;
}
