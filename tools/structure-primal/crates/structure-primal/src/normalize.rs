use crate::arithmetic::{exact_divide, exact_product, exact_sum};
use crate::budget::CHECK_INTERVAL;
use crate::model::{allocate, copy_with_budget};
use crate::{Budget, InputError, Kind, Model, Row};
use std::collections::BTreeMap;

/// A row view has activity equal to the original activity minus its constant
/// shift, divided by its positive scale and optionally reversed in sign.
/// Fixed substitutions and complemented literals keep their original indices.
#[derive(Clone, Debug)]
pub struct NormalizedRow {
    pub row_id: usize,
    pub lo: f64,
    pub hi: f64,
    pub terms: Vec<(usize, f64)>,
    pub fixed: Vec<(usize, f64)>,
    pub complemented: Vec<usize>,
    pub constant_shift: f64,
    pub scale: f64,
    pub reversed: bool,
}

#[derive(Clone, Copy, Debug)]
pub struct RowNormalization {
    pub scale: f64,
    pub reverse: bool,
    pub complement_negative_binaries: bool,
}

impl Default for RowNormalization {
    fn default() -> Self {
        Self {
            scale: 1.0,
            reverse: false,
            complement_negative_binaries: false,
        }
    }
}

/// Produce an exactly equivalent row, returning `None` if a transformation
/// would round a coefficient, shift or finite row endpoint.
pub fn normalize_row(
    model: &Model,
    row_id: usize,
    options: RowNormalization,
    budget: &mut Budget<'_>,
) -> Result<Option<NormalizedRow>, InputError> {
    if !options.scale.is_finite() || options.scale <= 0.0 {
        return Err(InputError::Invalid(
            "normalization requires a finite positive scale".into(),
        ));
    }
    model.validate(budget)?;
    if row_id >= model.rows.len() {
        return Err(InputError::Invalid(
            "invalid normalization row index".into(),
        ));
    }
    normalize_validated(model, row_id, options, None, budget)
}

pub(crate) fn normalized_model(
    model: &Model,
    fixed_state_capacity: Option<f64>,
    budget: &mut Budget<'_>,
) -> Result<Option<Model>, InputError> {
    let mut rows = allocate(model.rows.len(), budget)?;
    for row_id in 0..model.rows.len() {
        let Some(row) = normalize_validated(
            model,
            row_id,
            RowNormalization::default(),
            fixed_state_capacity,
            budget,
        )?
        else {
            return Ok(None);
        };
        // The strict detector must account for each row. A row eliminated by
        // substituting a fixed column can be proved here from that substitution.
        if row.terms.is_empty() && (row.fixed.is_empty() || row.lo > 0.0 || row.hi < 0.0) {
            return Ok(None);
        }
        rows.push(Row {
            lo: row.lo,
            hi: row.hi,
            terms: row.terms,
        });
    }
    Ok(Some(Model {
        kinds: copy_with_budget(&model.kinds, budget)?,
        lower: copy_with_budget(&model.lower, budget)?,
        upper: copy_with_budget(&model.upper, budget)?,
        costs: copy_with_budget(&model.costs, budget)?,
        rows,
        maximize: model.maximize,
        offset: model.offset,
    }))
}

pub(crate) fn normalize_validated(
    model: &Model,
    row_id: usize,
    options: RowNormalization,
    fixed_state_capacity: Option<f64>,
    budget: &mut Budget<'_>,
) -> Result<Option<NormalizedRow>, InputError> {
    budget.charge(1)?;
    let row = &model.rows[row_id];
    let Some(mut terms) = merge_duplicates(&row.terms, budget)? else {
        return Ok(None);
    };
    let mut fixed = Vec::new();
    let mut complemented = Vec::new();
    let mut shift = 0.0;
    let mut used = 0;
    for start in (0..terms.len()).step_by(CHECK_INTERVAL) {
        let end = start.saturating_add(CHECK_INTERVAL).min(terms.len());
        budget.charge((end - start) as u64)?;
        for read in start..end {
            let (column, coefficient) = terms[read];
            let preserved_state = model.kinds[column] == Kind::Continuous
                && fixed_state_capacity == Some(model.upper[column]);
            if model.lower[column] == model.upper[column] && !preserved_state {
                let value = model.lower[column];
                let Some(next_shift) = exact_product(coefficient, value)
                    .and_then(|constant| exact_sum(shift, constant))
                else {
                    return Ok(None);
                };
                shift = next_shift;
                push_checked(&mut fixed, (column, value), budget)?;
                continue;
            }

            let signed = if options.reverse {
                -coefficient
            } else {
                coefficient
            };
            let Some(mut scaled) = exact_divide(signed, options.scale) else {
                return Ok(None);
            };
            if options.complement_negative_binaries
                && scaled < 0.0
                && model.kinds[column] == Kind::Binary
            {
                let Some(next_shift) = exact_sum(shift, coefficient) else {
                    return Ok(None);
                };
                shift = next_shift;
                push_checked(&mut complemented, column, budget)?;
                scaled = -scaled;
            }
            terms[used] = (column, scaled);
            used += 1;
        }
    }
    terms.truncate(used);
    let convert_bound = |bound: f64| {
        if bound.is_infinite() {
            return Some(if options.reverse { -bound } else { bound });
        }
        let shifted = exact_sum(bound, -shift)?;
        exact_divide(
            if options.reverse { -shifted } else { shifted },
            options.scale,
        )
    };
    let (lo, hi) = if options.reverse {
        (row.hi, row.lo)
    } else {
        (row.lo, row.hi)
    };
    let (Some(lo), Some(hi)) = (convert_bound(lo), convert_bound(hi)) else {
        return Ok(None);
    };
    Ok(Some(NormalizedRow {
        row_id,
        lo,
        hi,
        terms,
        fixed,
        complemented,
        constant_shift: shift,
        scale: options.scale,
        reversed: options.reverse,
    }))
}

fn push_checked<T>(buffer: &mut Vec<T>, value: T, budget: &Budget<'_>) -> Result<(), InputError> {
    if buffer.len() == buffer.capacity() {
        budget.check()?;
        buffer.try_reserve(1).map_err(|_| InputError::Allocation)?;
    }
    buffer.push(value);
    Ok(())
}

pub(crate) fn merge_duplicates(
    terms: &[(usize, f64)],
    budget: &mut Budget<'_>,
) -> Result<Option<Vec<(usize, f64)>>, InputError> {
    // At most one cancellation interval goes to the library sort. Larger
    // rows use an incremental ordered map to keep polling during indexing.
    if terms.len() > CHECK_INTERVAL {
        let mut merged = BTreeMap::new();
        for chunk in terms.chunks(CHECK_INTERVAL) {
            let levels = usize::BITS - terms.len().leading_zeros();
            budget.charge((chunk.len() as u64).saturating_mul(levels.into()))?;
            for &(column, coefficient) in chunk {
                if coefficient == 0.0 {
                    continue;
                }
                let sum = merged.entry(column).or_insert(0.0);
                let Some(total) = exact_sum(*sum, coefficient) else {
                    return Ok(None);
                };
                *sum = total;
            }
        }
        let mut result = allocate(merged.len(), budget)?;
        for (index, (column, coefficient)) in merged.into_iter().enumerate() {
            if index % CHECK_INTERVAL == 0 {
                budget.check()?;
            }
            if coefficient != 0.0 {
                result.push((column, coefficient));
            }
        }
        return Ok(Some(result));
    }

    budget.charge(terms.len() as u64)?;
    let mut merged = allocate(terms.len(), budget)?;
    merged.extend(terms.iter().copied().filter(|term| term.1 != 0.0));
    if merged.windows(2).any(|pair| pair[0].0 > pair[1].0) {
        budget.charge_sort(merged.len())?;
        // Stable ordering retains the original order of repeated entries.
        merged.sort_by_key(|term| term.0);
    }
    let mut used = 0;
    for read in 0..merged.len() {
        let (column, coefficient) = merged[read];
        if used > 0 && merged[used - 1].0 == column {
            let Some(sum) = exact_sum(merged[used - 1].1, coefficient) else {
                return Ok(None);
            };
            merged[used - 1].1 = sum;
        } else {
            merged[used] = (column, coefficient);
            used += 1;
        }
    }
    merged.truncate(used);
    merged.retain(|term| term.1 != 0.0);
    Ok(Some(merged))
}
