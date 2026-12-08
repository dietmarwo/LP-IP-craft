//! Simultaneous superadditive lifting for mixed-binary knapsacks, following
//! the mathematical rule used in HiGHS `separateLiftedMixedBinaryCover`.
//! Unlike selecting one outside binary, the lifting function applies to all
//! outside binaries together. Derivation and cleanup stay on the exact path.
use super::{
    Accumulator, Cut, Dy, Model, Ordering, Row, Substitution, Yield, transformed_cover_row,
};
use crate::rational;

struct Profile {
    excess: Dy,
    prefixes: Vec<Dy>,
}

impl Profile {
    /// If `S_i` denotes the prefix of descending cover weights greater than
    /// lambda, lift weight a by i*lambda + max(0, a - (S_{i+1} - lambda)),
    /// with i the number of complete prefixes. Beyond the last prefix the
    /// function continues with slope one.
    fn lift(&self, weight: &Dy) -> Option<Dy> {
        let (mut low, mut high) = (0, self.prefixes.len());
        while low < high {
            let i = low + (high - low) / 2;
            if self.prefixes[i].cmp(weight)? == Ordering::Less {
                low = i + 1;
            } else {
                high = i;
            }
        }
        let mut coefficient = self.excess.mul(&Dy::from_f64(low as f64)?)?;
        let growth = if let Some(end) = self.prefixes.get(low) {
            weight.add(&self.excess)?.sub(end)?
        } else {
            weight.sub(self.prefixes.last()?)?
        };
        if growth.is_positive() {
            coefficient = coefficient.add(&growth)?;
        }
        Some(coefficient)
    }
}

fn choose_cover(row: &Row, feasibility: f64) -> Option<(Vec<bool>, Profile)> {
    if !row.available.is_positive() || row.slack.is_empty() {
        return None;
    }
    if row.items.iter().any(|item| item.width != 1) {
        return None;
    }
    rational::charge(row.items.len());
    let mut order: Vec<_> = row
        .items
        .iter()
        .enumerate()
        .filter(|(_, item)| item.point > feasibility)
        .collect();
    let at_upper = |point| point >= 1. - feasibility;
    order.sort_unstable_by(|(i, a), (j, b)| {
        at_upper(b.point)
            .cmp(&at_upper(a.point))
            .then_with(|| (b.point * b.weight_estimate).total_cmp(&(a.point * a.weight_estimate)))
            .then_with(|| b.weight_estimate.total_cmp(&a.weight_estimate))
            .then(i.cmp(j))
    });
    // Ignore tiny excesses for candidate selection. The actual lambda is
    // computed from the already relaxed row with no tolerance comparison.
    let mut excess = row.available.neg();
    let min_excess = Dy::from_f64((row.available.upper()? * feasibility).max(10. * feasibility))?;
    let mut cover = Vec::new();
    for (index, item) in order {
        if !at_upper(item.point) && excess.cmp(&min_excess)? == Ordering::Greater {
            break;
        }
        excess = excess.add(&item.weight)?;
        cover.push((index, item));
    }
    if excess.cmp(&min_excess)? != Ordering::Greater {
        return None;
    }
    cover.sort_unstable_by(|(_, a), (_, b)| b.weight_estimate.total_cmp(&a.weight_estimate));
    if cover.windows(2).any(|pair| {
        !matches!(
            pair[0].1.weight.cmp(&pair[1].1.weight),
            Some(Ordering::Greater | Ordering::Equal)
        )
    }) {
        return None;
    }
    let mut member = vec![false; row.items.len()];
    let mut prefixes = Vec::new();
    let mut sum = Dy::zero();
    for (index, item) in cover {
        member[index] = true;
        if item.weight.cmp(&excess)? == Ordering::Greater {
            sum = sum.add(&item.weight)?;
            prefixes.push(sum.clone());
        }
    }
    (!prefixes.is_empty()).then_some((member, Profile { excess, prefixes }))
}

fn lifted_row(row: &Row, member: &[bool], profile: &Profile, acc: &mut Accumulator) -> Option<Dy> {
    acc.clear();
    let mut rhs = profile.excess.neg();
    for (item, &inside) in row.items.iter().zip(member) {
        let coefficient = if inside {
            let coefficient = if item.weight.cmp(&profile.excess)? == Ordering::Less {
                item.weight.clone()
            } else {
                profile.excess.clone()
            };
            rhs = rhs.add(&coefficient)?;
            coefficient
        } else {
            profile.lift(&item.weight)?
        };
        let (coefficient, constant) = item.anchor.expand(coefficient)?;
        acc.add(item.column, &coefficient)?;
        rhs = rhs.sub(&constant)?;
    }
    for (j, coefficient, constant) in &row.slack {
        acc.add(*j, coefficient)?;
        rhs = rhs.sub(constant)?;
    }
    Some(rhs)
}

pub(crate) fn source_binary_cover(
    model: &Model,
    point: &[f64],
    image: &Substitution,
    feasibility: f64,
    acc: &mut Accumulator,
    measured: &mut Yield,
) -> Option<Cut> {
    if feasibility >= crate::cut_effort::STAGE4_FEASIBILITY_LIMIT {
        return None;
    }
    let row = transformed_cover_row(model, point, image, false, Some(feasibility))?;
    let (cover, profile) = choose_cover(&row, feasibility)?;
    let rhs = lifted_row(&row, &cover, &profile, acc)?;
    measured.enclose_with_bound_margin(model, acc.drain(), &rhs, "source_binary_cover", feasibility)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{dyadic::Int, transform::substitute_columns_by};
    use lp_ip_craft::{Bounds, CsrMatrix, ModelData, Sense, Tolerances, VariableKind, check};

    fn model(coefficients: &[f64], rhs: f64) -> Model {
        Model::new(ModelData {
            objective: vec![0.; 6],
            objective_offset: 0.,
            sense: Sense::Minimize,
            variables: Bounds::new(vec![0.; 6], vec![1., 1., 1., 1., 30., 2.]),
            kinds: vec![
                VariableKind::Binary,
                VariableKind::Binary,
                VariableKind::Binary,
                VariableKind::Binary,
                VariableKind::Continuous,
                VariableKind::Continuous,
            ],
            matrix: CsrMatrix::from_dense(1, 6, coefficients).unwrap(),
            rows: Bounds::new(vec![f64::NEG_INFINITY], vec![rhs]),
        })
        .unwrap()
    }

    fn exact_activity(coefficients: &[(usize, f64)], point: &[f64]) -> Dy {
        coefficients.iter().fold(Dy::zero(), |sum, &(j, a)| {
            sum.add(
                &Dy::from_f64(a)
                    .unwrap()
                    .mul(&Dy::from_f64(point[j]).unwrap())
                    .unwrap(),
            )
            .unwrap()
        })
    }

    #[test]
    fn simultaneous_lift_preserves_original_assignments_and_amplified_box_residuals() {
        let weights = [7., -6., 5., 8., -4., 1_048_576.];
        let model = model(&weights, 3.);
        let feasibility = 2f64.powi(-20);
        let tolerances = Tolerances {
            feasibility,
            ..Tolerances::default()
        };
        let point = [1., 0.2, 0.15, 0.15, 1.5, 0.];
        let terms: Vec<_> = weights
            .iter()
            .enumerate()
            .map(|(j, &a)| (j, Dy::from_f64(a).unwrap()))
            .collect();
        let side = Dy::from_f64(3. + feasibility).unwrap();
        let mut acc = Accumulator::new(6);
        let image = substitute_columns_by(&terms, side, |_, _| None, None, &mut acc).unwrap();
        let cut = source_binary_cover(
            &model,
            &point,
            &image,
            feasibility,
            &mut acc,
            &mut Yield::default(),
        )
        .unwrap();
        // Two outside binaries receive a strictly positive lift in the same
        // cut. The negative source binary was complemented and expanded back.
        assert!(cut.terms.iter().any(|&(j, a)| j == 2 && a > 0.));
        assert!(cut.terms.iter().any(|&(j, a)| j == 3 && a > 0.));
        assert!(cut.terms.iter().any(|&(j, a)| j == 1 && a < 0.));

        for mask in 0..16 {
            let mut witness = [0.; 6];
            for (j, value) in witness[..4].iter_mut().enumerate() {
                *value = f64::from((mask >> j) & 1);
            }
            let binary: f64 = weights[..4].iter().zip(witness).map(|(&a, x)| a * x).sum();
            for endpoint in [0., -feasibility] {
                witness[5] = endpoint;
                witness[4] = ((binary + weights[5] * endpoint - 3.) / 4.).max(0.);
                assert!(
                    check::evaluate(&model, &witness, &tolerances)
                        .unwrap()
                        .feasible_candidate
                );
                assert_ne!(
                    exact_activity(&cut.terms, &witness).cmp(&Dy::from_f64(cut.rhs).unwrap()),
                    Some(Ordering::Greater),
                    "assignment {mask:04b}, point {witness:?}, cut {cut:?}"
                );
            }
        }
    }

    #[test]
    fn dropping_a_tiny_term_compensates_at_the_expanded_endpoint() {
        let model = model(&[1., 0., 0., 0., 0., 0.], 1.);
        let coefficients = vec![
            (0, Dy::from_int(Int::from_u64(1))),
            (5, Dy::from_f64(2f64.powi(-40)).unwrap()),
        ];
        let rhs = Dy::from_f64(1. - 2f64.powi(-42)).unwrap();
        let mut measured = Yield::default();
        let nominal = measured
            .enclose(&model, coefficients.clone(), &rhs, "test")
            .unwrap();
        let widened = measured
            .enclose_with_bound_margin(&model, coefficients, &rhs, "test", 0.25)
            .unwrap();
        let witness = [1., 0., 0., 0., 0., -0.25];
        assert_eq!(widened.terms, vec![(0, 1.)]);
        assert!(nominal.rhs < 1.);
        assert_ne!(
            exact_activity(&widened.terms, &witness).cmp(&Dy::from_f64(widened.rhs).unwrap()),
            Some(Ordering::Greater)
        );
    }
}
