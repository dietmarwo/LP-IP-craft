//! Exact mixed covers from one oriented row. Continuous terms with negative
//! coefficients remain as capacity slack. Nonnegative terms can be omitted
//! if their bound contribution has already been moved to the right side.
use crate::{
    Budget,
    certified_cuts::{Cut, efficacy, enclose},
    dyadic::Dy,
    rational,
    transform::{Accumulator, SimpleBound},
};
use lp_ip_craft::Model;
use std::cmp::Ordering;

struct Item {
    column: usize,
    anchor: SimpleBound,
    weight: f64,
    width: u64,
    point: f64,
}

struct Row {
    items: Vec<Item>,
    available: Dy,
    slack: Vec<(usize, Dy, Dy)>,
}

struct Threshold {
    item: usize,
    units: u64,
    deficit_per_weight: f64,
}

fn transform_row(
    model: &Model,
    row: usize,
    sign: f64,
    rhs: f64,
    point: &[f64],
    feasibility: f64,
) -> Option<Row> {
    let a = model.matrix();
    let bounds = model.variables();
    let mut available = Dy::from_f64(rhs)?.add(&Dy::from_f64(feasibility)?)?;
    let mut items = Vec::new();
    let mut slack = Vec::new();
    let mut mixed = false;
    for k in a.pattern.indptr[row]..a.pattern.indptr[row + 1] {
        let j = a.pattern.indices[k];
        let value = sign * a.values[k];
        if value == 0. {
            continue;
        }
        let raw_lower = bounds.lower[j];
        let lower = crate::root::down(raw_lower - feasibility);
        let upper = crate::root::up(bounds.upper[j] + feasibility);
        let coefficient = Dy::from_f64(value)?;
        if model.kinds()[j].is_integral() && upper.is_finite() && lower.is_finite() {
            let (lo, hi) = (lower.ceil(), upper.floor());
            let width = hi - lo;
            // Keep each integer endpoint and difference exact in binary64.
            const MAX_INTEGER: f64 = 4_503_599_627_370_496.;
            if lo.abs().max(hi.abs()) > MAX_INTEGER || !(0. ..=MAX_INTEGER).contains(&width) {
                return None;
            }
            let (anchor, z) = if value > 0. {
                (SimpleBound::lower(lo)?, point[j] - lo)
            } else {
                (SimpleBound::upper(hi)?, hi - point[j])
            };
            let (_, offset) = anchor.substitute(coefficient)?;
            available = available.sub(&offset)?;
            if width > 0. {
                mixed |= width > 1.;
                items.push(Item {
                    column: j,
                    anchor,
                    weight: value.abs(),
                    width: width as u64,
                    point: z,
                });
            }
        } else {
            // A continuous column, or an integer column without a finite
            // interval, can supply capacity, or be dropped as nonnegative.
            mixed = true;
            let anchor = SimpleBound::lower(lower)?;
            let (_, offset) = anchor.substitute(coefficient.clone())?;
            available = available.sub(&offset)?;
            if value < 0. {
                let (coefficient, constant) = anchor.expand(coefficient)?;
                slack.push((j, coefficient, constant));
            }
        }
    }
    (mixed && !items.is_empty()).then_some(Row {
        items,
        available,
        slack,
    })
}

fn contribution(item: &Item, units: u64) -> Option<Dy> {
    Dy::from_f64(item.weight)?.mul(&Dy::from_f64(units as f64)?)
}

fn thresholds(row: &Row, upper_only: bool) -> Vec<Threshold> {
    let mut order: Vec<_> = row
        .items
        .iter()
        .enumerate()
        .map(|(index, item)| {
            let units = if upper_only {
                item.width
            } else {
                (item.point.ceil() as u64).clamp(1, item.width)
            };
            let width = item.width - units + 1;
            let divisor = (1_u64 << width.ilog2()) as f64;
            let deficit = (item.width as f64 - item.point).max(0.) / divisor;
            Threshold {
                item: index,
                units,
                deficit_per_weight: deficit / (item.weight * units as f64),
            }
        })
        .collect();
    order.sort_unstable_by(|a, b| {
        a.deficit_per_weight
            .total_cmp(&b.deficit_per_weight)
            .then(a.item.cmp(&b.item))
    });
    order
}

fn minimum_cover(row: &Row, order: &[Threshold]) -> Option<(Vec<(usize, u64)>, Dy)> {
    let mut excess = row.available.neg();
    let mut cover = Vec::new();
    for &Threshold { item, units, .. } in order {
        excess = excess.add(&contribution(&row.items[item], units)?)?;
        cover.push((item, units));
        if excess.is_positive() {
            break;
        }
    }
    if !excess.is_positive() {
        return None;
    }
    for i in (0..cover.len()).rev() {
        let (item, units) = cover[i];
        let after = excess.sub(&contribution(&row.items[item], units)?)?;
        if after.is_positive() && cover.len() > 1 {
            cover.remove(i);
            excess = after;
        }
    }
    Some((cover, excess))
}

fn lift_binary(row: &Row, cover: &[(usize, u64)], excess: &Dy) -> Option<(usize, Dy)> {
    if cover.iter().any(|&(i, units)| units != row.items[i].width) {
        return None;
    }
    let largest = cover
        .iter()
        .map(|&(i, _)| row.items[i].weight)
        .reduce(f64::max)?;
    let largest = Dy::from_f64(largest)?;
    let mut member = vec![false; row.items.len()];
    for &(i, _) in cover {
        member[i] = true;
    }
    let mut best = None;
    let mut score = 0.;
    for (i, item) in row.items.iter().enumerate() {
        if member[i] || item.width != 1 || item.point <= 0. {
            continue;
        }
        let weight = Dy::from_f64(item.weight)?;
        // For an active outside binary, zero missing units in the cover
        // require lambda + weight of slack. One missing unit can save at
        // most the largest cover weight. Two units already pay 2 lambda.
        let margin = excess.add(&weight)?.sub(&largest)?;
        if !margin.is_positive() {
            continue;
        }
        let mut lifting = margin;
        for cap in [excess, &weight] {
            if cap.cmp(&lifting)? == Ordering::Less {
                lifting = cap.clone();
            }
        }
        let gain = lifting.upper()? * item.point;
        if gain > score {
            score = gain;
            best = Some((i, lifting));
        }
    }
    best
}

fn derive(
    model: &Model,
    row: &Row,
    cover: &[(usize, u64)],
    excess: &Dy,
    acc: &mut Accumulator,
) -> Option<Cut> {
    // All thresholds met require at least lambda units of slack. If one
    // threshold is missed, U_i - z_i >= U_i - t_i + 1 for that integer.
    // An upper enclosure of the reciprocal keeps the inequality safe
    // when an integer misses its threshold. Multiplying it by the excess
    // exactly keeps the final coefficients dyadic.
    acc.clear();
    let mut rhs = excess.neg();
    for &(i, units) in cover {
        let item = &row.items[i];
        let width = item.width - units + 1;
        let coefficient = if width.is_power_of_two() {
            excess.scale2(-i64::from(width.ilog2()))
        } else {
            // Width is an exactly representable positive integer. One
            // successor of the rounded quotient encloses 1 / width above.
            let reciprocal = crate::root::up(1. / width as f64);
            excess.mul(&Dy::from_f64(reciprocal)?)?
        };
        rhs = rhs.add(&coefficient.mul(&Dy::from_f64(item.width as f64)?)?)?;
        let (coefficient, constant) = item.anchor.expand(coefficient)?;
        acc.add(item.column, &coefficient)?;
        rhs = rhs.sub(&constant)?;
    }
    for (j, coefficient, constant) in &row.slack {
        acc.add(*j, coefficient)?;
        rhs = rhs.sub(constant)?;
    }
    if let Some((i, lifting)) = lift_binary(row, cover, excess) {
        let item = &row.items[i];
        let (coefficient, constant) = item.anchor.expand(lifting)?;
        acc.add(item.column, &coefficient)?;
        rhs = rhs.sub(&constant)?;
    }
    enclose(model, acc.drain(), &rhs, "mixed_cover")
}

pub(crate) fn separate(
    model: &Model,
    point: &[f64],
    budget: &Budget<'_>,
    feasibility: f64,
    cap: u64,
    acc: &mut Accumulator,
) -> Vec<Cut> {
    let mut output = Vec::new();
    let a = model.matrix();
    for i in 0..model.m() {
        if budget.stop().is_some() || rational::work() >= cap {
            break;
        }
        let row_width = a.pattern.indptr[i + 1] - a.pattern.indptr[i];
        if !(2..=256).contains(&row_width) {
            continue;
        }
        for (sign, rhs) in [(1., model.rows().upper[i]), (-1., -model.rows().lower[i])] {
            if budget.stop().is_some() || rational::work() >= cap {
                return output;
            }
            let Some(row) = transform_row(model, i, sign, rhs, point, feasibility) else {
                continue;
            };
            let has_general = row.items.iter().any(|item| item.width > 1);
            for upper_only in [true, false] {
                if !upper_only && !has_general {
                    continue;
                }
                let order = thresholds(&row, upper_only);
                if let Some((cover, excess)) = minimum_cover(&row, &order) {
                    if let Some(cut) = derive(model, &row, &cover, &excess, acc) {
                        if efficacy(&cut, point) > 1e-6 {
                            output.push(cut);
                        }
                    }
                }
            }
        }
    }
    output
}

#[cfg(test)]
mod tests {
    use super::*;
    use lp_ip_craft::{Bounds, CsrMatrix, ModelData, Sense, VariableKind};

    fn model(
        contributions: &[f64],
        lo: Vec<f64>,
        hi: Vec<f64>,
        kinds: Vec<VariableKind>,
        rhs: f64,
    ) -> Model {
        Model::new(ModelData {
            sense: Sense::Minimize,
            objective: vec![0.; lo.len()],
            objective_offset: 0.,
            variables: Bounds::new(lo, hi),
            kinds,
            matrix: CsrMatrix::from_dense(1, contributions.len(), contributions).unwrap(),
            rows: Bounds::new(vec![f64::NEG_INFINITY], vec![rhs]),
        })
        .unwrap()
    }

    fn satisfied(cut: &Cut, point: &[f64]) -> bool {
        let activity: f64 = cut.terms.iter().map(|&(i, a)| a * point[i]).sum();
        activity <= cut.rhs + 1e-10
    }

    #[test]
    fn exact_mixed_cover_lifts_an_outside_binary_and_keeps_slack() {
        let m = model(
            &[4., 4., 3., -1.],
            vec![0.; 4],
            vec![1., 1., 1., f64::INFINITY],
            vec![
                VariableKind::Binary,
                VariableKind::Binary,
                VariableKind::Binary,
                VariableKind::Continuous,
            ],
            6.,
        );
        let point = [0.8, 0.55, 0.2, 0.];
        let row = transform_row(&m, 0, 1., 6., &point, 1e-7).unwrap();
        let (cover, excess) = minimum_cover(&row, &thresholds(&row, true)).unwrap();
        assert_eq!(cover, [(0, 1), (1, 1)]);
        let cut = derive(&m, &row, &cover, &excess, &mut Accumulator::new(4)).unwrap();
        assert!(!satisfied(&cut, &point));
        assert!(cut.terms.iter().any(|&(j, a)| j == 2 && a > 0.));
        assert!(cut.terms.iter().any(|&(j, a)| j == 3 && a < 0.));
        for mask in 0..8 {
            let x = f64::from(mask & 1);
            let y = f64::from((mask >> 1) & 1);
            let z = f64::from((mask >> 2) & 1);
            let slack = (4. * x + 4. * y + 3. * z - 6.).max(0.);
            assert!(satisfied(&cut, &[x, y, z, slack]));
        }
    }

    #[test]
    fn threshold_cut_preserves_the_mixed_grid_with_complemented_integers() {
        let m = model(
            &[3., -4., 6., -2.],
            vec![0., -2., 0., 0.],
            vec![3., 2., 1., f64::INFINITY],
            vec![
                VariableKind::Integer,
                VariableKind::Integer,
                VariableKind::Binary,
                VariableKind::Continuous,
            ],
            5.,
        );
        let row = transform_row(&m, 0, 1., 5., &[2.5, -0.5, 0.2, 0.], 1e-7).unwrap();
        for cover in [vec![(0, 2), (1, 3)], vec![(0, 3), (1, 4)]] {
            let sum = cover
                .iter()
                .fold(row.available.neg(), |value, &(i, units)| {
                    value
                        .add(&contribution(&row.items[i], units).unwrap())
                        .unwrap()
                });
            assert!(sum.is_positive());
            let cut = derive(&m, &row, &cover, &sum, &mut Accumulator::new(4)).unwrap();
            for x in 0..=3 {
                for y in -2..=2 {
                    for z in 0..=1 {
                        let lhs = f64::from(3 * x - 4 * y + 6 * z);
                        let slack = ((lhs - 5.) / 2.).max(0.);
                        for extra in [0., 0.125, 1.] {
                            assert!(satisfied(
                                &cut,
                                &[f64::from(x), f64::from(y), f64::from(z), slack + extra]
                            ));
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn a_tolerance_accepted_integer_point_survives_the_cover() {
        let feasibility = 1e-4;
        let m = model(
            &[1., -1.],
            vec![0., 0.],
            vec![1., f64::INFINITY],
            vec![VariableKind::Binary, VariableKind::Continuous],
            1. - 0.5 * feasibility,
        );
        let row = transform_row(&m, 0, 1., m.rows().upper[0], &[1., 0.], feasibility).unwrap();
        let (cover, excess) = minimum_cover(&row, &thresholds(&row, true)).unwrap();
        let cut = derive(&m, &row, &cover, &excess, &mut Accumulator::new(2)).unwrap();
        assert!(satisfied(&cut, &[1., 0.]));
    }

    #[test]
    fn reciprocal_cover_separates_fractional_threshold_point() {
        let m = model(
            &[4., 4., -1.],
            vec![0.; 3],
            vec![3., 1., f64::INFINITY],
            vec![
                VariableKind::Integer,
                VariableKind::Binary,
                VariableKind::Continuous,
            ],
            6.,
        );
        let point = [0.5, 1., 0.];
        let row = transform_row(&m, 0, 1., 6., &point, 1e-7).unwrap();
        let (cover, excess) = minimum_cover(&row, &thresholds(&row, false)).unwrap();
        assert_eq!(cover.len(), 2);
        let cut = derive(&m, &row, &cover, &excess, &mut Accumulator::new(3)).unwrap();
        assert!(!satisfied(&cut, &point));
        for x in 0..=3 {
            for y in 0..=1 {
                let slack = f64::from(4 * x + 4 * y - 6).max(0.);
                assert!(satisfied(&cut, &[f64::from(x), f64::from(y), slack]));
            }
        }
    }
}
