use crate::budget::CHECK_INTERVAL;
use crate::{Budget, StopReason};
use std::fmt;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Kind {
    Binary,
    Integer,
    Continuous,
}

#[derive(Clone, Debug)]
pub struct Row {
    pub lo: f64,
    pub hi: f64,
    pub terms: Vec<(usize, f64)>,
}

#[derive(Clone, Debug)]
pub struct Model {
    pub kinds: Vec<Kind>,
    pub lower: Vec<f64>,
    pub upper: Vec<f64>,
    pub costs: Vec<f64>,
    pub rows: Vec<Row>,
    pub maximize: bool,
    pub offset: f64,
}

/// Compressed sparse input in original order. Each major index has a range in
/// `offsets`. The two endpoints of an unbounded interval use IEEE infinities.
/// Explicit zeros and repeated indices are preserved for verification.
#[derive(Clone, Copy, Debug)]
pub struct SparseInput<'a, I = usize> {
    pub kinds: &'a [Kind],
    pub lower: &'a [f64],
    pub upper: &'a [f64],
    pub costs: &'a [f64],
    pub row_lower: &'a [f64],
    pub row_upper: &'a [f64],
    pub offsets: &'a [I],
    pub indices: &'a [I],
    pub values: &'a [f64],
    pub maximize: bool,
    pub offset: f64,
}

#[derive(Debug)]
pub enum InputError {
    Invalid(String),
    Allocation,
    Interrupted(StopReason),
}

impl fmt::Display for InputError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Invalid(message) => formatter.write_str(message),
            Self::Allocation => formatter.write_str("sparse allocation exceeds available capacity"),
            Self::Interrupted(reason) => reason.fmt(formatter),
        }
    }
}

impl std::error::Error for InputError {}

impl From<StopReason> for InputError {
    fn from(reason: StopReason) -> Self {
        Self::Interrupted(reason)
    }
}

impl Model {
    pub fn from_csr<I: Copy + TryInto<usize>>(
        input: SparseInput<'_, I>,
        budget: &mut Budget<'_>,
    ) -> Result<Self, InputError> {
        from_sparse(input, Layout::Csr, budget)
    }

    pub fn from_csc<I: Copy + TryInto<usize>>(
        input: SparseInput<'_, I>,
        budget: &mut Budget<'_>,
    ) -> Result<Self, InputError> {
        from_sparse(input, Layout::Csc, budget)
    }

    pub(crate) fn validate(&self, budget: &mut Budget<'_>) -> Result<(), InputError> {
        budget.check()?;
        let columns = self.kinds.len();
        validate_columns(
            columns,
            &self.lower,
            &self.upper,
            &self.costs,
            self.offset,
            budget,
        )?;
        let mut nonzeros = 0usize;
        for (row_id, row) in self.rows.iter().enumerate() {
            budget.charge(1)?;
            if !valid_bounds(row.lo, row.hi) {
                return invalid(format!("row {row_id} has invalid bounds"));
            }
            nonzeros = nonzeros
                .checked_add(row.terms.len())
                .ok_or(InputError::Allocation)?;
            for chunk in row.terms.chunks(CHECK_INTERVAL) {
                budget.charge(chunk.len() as u64)?;
                if chunk
                    .iter()
                    .any(|&(column, value)| column >= columns || !value.is_finite())
                {
                    return invalid(format!("row {row_id} has an invalid coefficient or column"));
                }
            }
        }
        validate_term_size(nonzeros)
    }
}

pub(crate) fn copy_with_budget<T: Copy>(
    data: &[T],
    budget: &mut Budget<'_>,
) -> Result<Vec<T>, InputError> {
    let mut result = allocate(data.len(), budget)?;
    for chunk in data.chunks(CHECK_INTERVAL) {
        budget.charge(chunk.len() as u64)?;
        result.extend_from_slice(chunk);
    }
    Ok(result)
}

pub(crate) fn allocate<T>(length: usize, budget: &Budget<'_>) -> Result<Vec<T>, InputError> {
    budget.require(length as u64)?;
    let mut result = Vec::new();
    result
        .try_reserve_exact(length)
        .map_err(|_| InputError::Allocation)?;
    Ok(result)
}

fn invalid<T>(message: impl Into<String>) -> Result<T, InputError> {
    Err(InputError::Invalid(message.into()))
}

fn valid_bounds(lower: f64, upper: f64) -> bool {
    lower <= upper && lower != f64::INFINITY && upper != f64::NEG_INFINITY
}

fn validate_columns(
    columns: usize,
    lower: &[f64],
    upper: &[f64],
    costs: &[f64],
    offset: f64,
    budget: &mut Budget<'_>,
) -> Result<(), InputError> {
    if columns != lower.len() || columns != upper.len() || columns != costs.len() {
        return invalid("inconsistent column dimensions");
    }
    if !offset.is_finite() {
        return invalid("nonfinite objective offset");
    }
    for start in (0..columns).step_by(CHECK_INTERVAL) {
        let end = start.saturating_add(CHECK_INTERVAL).min(columns);
        budget.charge((end - start) as u64)?;
        for column in start..end {
            if !valid_bounds(lower[column], upper[column]) || !costs[column].is_finite() {
                return invalid(format!("column {column} has invalid bounds or cost"));
            }
        }
    }
    Ok(())
}

#[derive(Clone, Copy)]
enum Layout {
    Csr,
    Csc,
}

fn sparse_index<I: Copy + TryInto<usize>>(index: I) -> Result<usize, InputError> {
    index
        .try_into()
        .map_err(|_| InputError::Invalid("invalid sparse index".into()))
}

fn validate_term_size(length: usize) -> Result<(), InputError> {
    if length > (isize::MAX as usize) / std::mem::size_of::<(usize, f64)>() {
        return Err(InputError::Allocation);
    }
    Ok(())
}

fn from_sparse<I: Copy + TryInto<usize>>(
    input: SparseInput<'_, I>,
    layout: Layout,
    budget: &mut Budget<'_>,
) -> Result<Model, InputError> {
    budget.check()?;
    let columns = input.kinds.len();
    let row_count = input.row_lower.len();
    let nonzeros = input.values.len();
    validate_columns(
        columns,
        input.lower,
        input.upper,
        input.costs,
        input.offset,
        budget,
    )?;
    validate_term_size(nonzeros)?;
    if row_count != input.row_upper.len() || nonzeros != input.indices.len() {
        return invalid("inconsistent sparse dimensions");
    }
    let (major, minor) = match layout {
        Layout::Csr => (row_count, columns),
        Layout::Csc => (columns, row_count),
    };
    if major.checked_add(1) != Some(input.offsets.len())
        || sparse_index(input.offsets[0])? != 0
        || sparse_index(input.offsets[major])? != nonzeros
    {
        return invalid("invalid sparse offsets or terminal count");
    }
    let mut offsets = allocate(input.offsets.len(), budget)?;
    let mut previous = 0;
    for chunk in input.offsets.chunks(CHECK_INTERVAL) {
        budget.charge(chunk.len() as u64)?;
        for &offset in chunk {
            let offset = sparse_index(offset)?;
            if offset < previous || offset > nonzeros {
                return invalid("sparse offsets must be monotone and within the entry count");
            }
            offsets.push(offset);
            previous = offset;
        }
    }

    let mut rows = allocate(row_count, budget)?;
    match layout {
        Layout::Csr => {
            for (row, range) in offsets.windows(2).enumerate() {
                budget.charge(1)?;
                let (lo, hi) = row_bounds(&input, row)?;
                let mut terms = allocate(range[1] - range[0], budget)?;
                read_entries(&input, range[0], range[1], minor, budget, |index, value| {
                    terms.push((index, value));
                    Ok(())
                })?;
                rows.push(Row { lo, hi, terms });
            }
        }
        Layout::Csc => {
            let mut degrees = allocate(row_count, budget)?;
            for start in (0..row_count).step_by(CHECK_INTERVAL) {
                let length = CHECK_INTERVAL.min(row_count - start);
                budget.charge(length as u64)?;
                degrees.resize(start + length, 0usize);
            }
            read_entries(&input, 0, nonzeros, minor, budget, |row, _| {
                degrees[row] = degrees[row].checked_add(1).ok_or(InputError::Allocation)?;
                Ok(())
            })?;
            for (row, degree) in degrees.into_iter().enumerate() {
                budget.charge(1)?;
                let (lo, hi) = row_bounds(&input, row)?;
                rows.push(Row {
                    lo,
                    hi,
                    terms: allocate(degree, budget)?,
                });
            }
            for (column, range) in offsets.windows(2).enumerate() {
                budget.charge(1)?;
                for start in (range[0]..range[1]).step_by(CHECK_INTERVAL) {
                    let end = start.saturating_add(CHECK_INTERVAL).min(range[1]);
                    budget.charge((end - start) as u64)?;
                    for entry in start..end {
                        let row = sparse_index(input.indices[entry])?;
                        rows[row].terms.push((column, input.values[entry]));
                    }
                }
            }
        }
    }
    Ok(Model {
        kinds: copy_with_budget(input.kinds, budget)?,
        lower: copy_with_budget(input.lower, budget)?,
        upper: copy_with_budget(input.upper, budget)?,
        costs: copy_with_budget(input.costs, budget)?,
        rows,
        maximize: input.maximize,
        offset: input.offset,
    })
}

fn row_bounds<I>(input: &SparseInput<'_, I>, row: usize) -> Result<(f64, f64), InputError> {
    let lo = input.row_lower[row];
    let hi = input.row_upper[row];
    if !valid_bounds(lo, hi) {
        return invalid(format!("row {row} has invalid bounds"));
    }
    Ok((lo, hi))
}

fn read_entries<I: Copy + TryInto<usize>>(
    input: &SparseInput<'_, I>,
    start: usize,
    end: usize,
    minor: usize,
    budget: &mut Budget<'_>,
    mut visit: impl FnMut(usize, f64) -> Result<(), InputError>,
) -> Result<(), InputError> {
    for chunk_start in (start..end).step_by(CHECK_INTERVAL) {
        let chunk_end = chunk_start.saturating_add(CHECK_INTERVAL).min(end);
        budget.charge((chunk_end - chunk_start) as u64)?;
        for entry in chunk_start..chunk_end {
            let index = sparse_index(input.indices[entry])?;
            let value = input.values[entry];
            if index >= minor || !value.is_finite() {
                return invalid(format!("invalid sparse entry {entry}"));
            }
            visit(index, value)?;
        }
    }
    Ok(())
}
