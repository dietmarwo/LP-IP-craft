use highs_rust::lp_data::hconst::{HighsVarType, MatrixFormat, ObjSense};
use highs_rust::lp_data::highs_lp::HighsLp;
use highs_rust::util::highs_int::HighsInt;
use highs_rust::util::highs_sparse_matrix::HighsSparseMatrix;
use lp_ip_craft::{Error, Model, Result, Sense, VariableKind};

pub(crate) fn index(value: usize) -> Result<HighsInt> {
    HighsInt::try_from(value).map_err(|_| {
        Error::InvalidInput(format!("highs-rust: sparse index {value} exceeds HighsInt"))
    })
}

pub(crate) fn indices(values: &[usize]) -> Result<Vec<HighsInt>> {
    values.iter().copied().map(index).collect()
}

pub(crate) fn to_highs_lp(model: &Model) -> Result<HighsLp> {
    let num_col = index(model.n())?;
    let num_row = index(model.m())?;
    index(model.nnz())?;
    let csr = model.matrix();
    let integrality = if model.is_mip() {
        model
            .kinds()
            .iter()
            .map(|kind| match kind {
                VariableKind::Continuous => HighsVarType::Continuous,
                VariableKind::Integer | VariableKind::Binary => HighsVarType::Integer,
            })
            .collect()
    } else {
        Vec::new()
    };
    Ok(HighsLp {
        num_col_: num_col,
        num_row_: num_row,
        col_cost_: model.objective().to_vec(),
        col_lower_: model.variables().lower.clone(),
        col_upper_: model.variables().upper.clone(),
        row_lower_: model.rows().lower.clone(),
        row_upper_: model.rows().upper.clone(),
        sense_: match model.sense() {
            Sense::Minimize => ObjSense::Minimize,
            Sense::Maximize => ObjSense::Maximize,
        },
        offset_: model.objective_offset(),
        integrality_: integrality,
        a_matrix_: HighsSparseMatrix {
            format_: MatrixFormat::Rowwise,
            num_col_: num_col,
            num_row_: num_row,
            start_: indices(&csr.pattern.indptr)?,
            index_: indices(&csr.pattern.indices)?,
            value_: csr.values.clone(),
            ..HighsSparseMatrix::default()
        },
        ..HighsLp::default()
    })
}
