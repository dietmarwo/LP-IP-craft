//! Fix literals that conflict with both values of another binary variable.
use crate::*;
#[cfg(feature = "decision-capture")]
use std::io::Write;

pub(crate) fn fix(
    model: &mut Model,
    rows: &[usize],
    feasibility: f64,
    budget: &Budget<'_>,
) -> Result<u64> {
    #[cfg(feature = "decision-capture")]
    let trace = std::env::var_os("LPIP_STAGE3_ROW_CLIQUE_FILE");
    #[cfg(not(feature = "decision-capture"))]
    let trace: Option<std::ffi::OsString> = None;
    #[cfg(not(feature = "decision-capture"))]
    let _ = rows;
    let mut origins = Vec::new();
    let mut proofs = Vec::new();
    let mut guards = Vec::new();
    let table = cliques::Table::extract_rows(
        model,
        feasibility,
        budget,
        true,
        trace.as_ref().map(|_| &mut origins),
    );
    let Some(mut bounds) = table.fix_common_conflicts(
        model.variables(),
        budget,
        trace.as_ref().map(|_| &mut proofs),
    ) else {
        // Leave contradictory proposals to the ordinary infeasibility checks.
        return Ok(0);
    };
    if probing_cliques::fix_guarded_rows(
        model,
        &table,
        feasibility,
        &mut bounds,
        budget,
        trace.as_ref().map(|_| &mut guards),
    )
    .is_none()
    {
        return Ok(0);
    }
    let fixed = (0..model.n())
        .filter(|&col| {
            bounds.lower[col] != model.variables().lower[col]
                || bounds.upper[col] != model.variables().upper[col]
        })
        .count();
    if fixed > 0 {
        let mut data = model.data().clone();
        data.variables = bounds;
        *model = Model::new(data)?;
        #[cfg(feature = "decision-capture")]
        if let Some(file) = trace.as_ref().and_then(|path| {
            std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(path)
                .ok()
        }) {
            let mut out = std::io::BufWriter::new(file);
            for (target, pivot, positive, negative) in proofs {
                let (positive_row, positive_upper) = origins[positive as usize];
                let (negative_row, negative_upper) = origins[negative as usize];
                let (Some(positive_row), Some(negative_row)) = (
                    rows.get(positive_row).filter(|&&row| row != usize::MAX),
                    rows.get(negative_row).filter(|&&row| row != usize::MAX),
                ) else {
                    // Rows created by an optional transformation have no original ID.
                    continue;
                };
                let _ = writeln!(
                    out,
                    "{},{},{},{},{},{},{}",
                    target / 2,
                    target % 2,
                    pivot / 2,
                    positive_row,
                    positive_upper,
                    negative_row,
                    negative_upper,
                );
            }
        }
        #[cfg(feature = "decision-capture")]
        if let Some(file) = trace.and_then(|path| {
            let mut path = path;
            path.push(".guards");
            std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(path)
                .ok()
        }) {
            let mut out = std::io::BufWriter::new(file);
            for proof in guards {
                let Some(&source) = rows.get(proof.row).filter(|&&row| row != usize::MAX) else {
                    continue;
                };
                for (support, clique) in proof.supporting {
                    let (row, upper) = origins[clique as usize];
                    let Some(&row) = rows.get(row).filter(|&&row| row != usize::MAX) else {
                        continue;
                    };
                    let _ = writeln!(
                        out,
                        "{},{},{},{},{},{},{},{}",
                        proof.target / 2,
                        proof.target % 2,
                        source,
                        proof.upper,
                        support / 2,
                        1 - support % 2,
                        row,
                        upper,
                    );
                }
            }
        }
    }
    Ok(fixed as u64)
}

#[cfg(test)]
mod tests {
    use super::*;
    use lp_ip_craft::{CsrMatrix, ModelData, VariableKind};

    #[test]
    fn opposite_pivot_literals_fix_a_binary_in_either_direction() {
        let budget = Budget {
            start: Instant::now(),
            settings: &NativeOptions::default(),
            cancel: &CancellationToken::default(),
            pivots: 0,
        };
        for fixed in [0., 1.] {
            // The upper row forbids target=1,pivot=1 and the lower row
            // forbids target=1,pivot=0. Invert the target to test the other fix.
            let sign = 1. - 2. * fixed;
            let mut model = Model::new(ModelData {
                sense: Sense::Minimize,
                objective: vec![1., 0., 0.],
                objective_offset: 0.,
                variables: Bounds::new(vec![0.; 3], vec![1., 1., 2.]),
                kinds: vec![
                    VariableKind::Binary,
                    VariableKind::Binary,
                    VariableKind::Continuous,
                ],
                matrix: CsrMatrix::from_dense(2, 3, &[sign, 1., 1., -sign, 1., -1.]).unwrap(),
                rows: Bounds::new(
                    vec![f64::NEG_INFINITY, fixed],
                    vec![1. - fixed, f64::INFINITY],
                ),
            })
            .unwrap();
            let original = model.clone();
            assert_eq!(fix(&mut model, &[0, 1], 1e-7, &budget).unwrap(), 1);
            assert_eq!(model.variables().lower, [fixed, 0., 0.]);
            assert_eq!(model.variables().upper, [fixed, 1., 2.]);
            for target in [0., 1.] {
                for pivot in [0., 1.] {
                    let x = [target, pivot, 0.];
                    let check_point = |m| {
                        check::evaluate(m, &x, &Options::default().tolerances)
                            .unwrap()
                            .feasible_candidate
                    };
                    assert_eq!(check_point(&original), check_point(&model));
                }
            }
        }
    }
}
