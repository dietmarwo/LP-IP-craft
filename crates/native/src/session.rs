//! Single-owner continuous LP sessions and independent ordered edit streams.

use crate::{Budget, NativeOptions, controls, lp::Lp, objective_scale, one_sided};
use lp_ip_craft::check::{LpResiduals, lp_residuals};
use lp_ip_craft::{
    BackendReport, Bounds, CancellationToken, CsrMatrix, Error, Model, ModelData, Options, Result,
    SolveResult, Status, VariableKind, evaluate, safe_dual_bound,
};
use rayon::prelude::*;
use std::collections::HashMap;
use std::time::Instant;

// The A/B LP can hold a thread-affine comparison engine. Select bindings
// using the native crate's feature state, including Cargo feature unification.
#[cfg(not(feature = "simplex-ab"))]
#[doc(hidden)]
#[macro_export]
macro_rules! select_lp_session_binding {
    (sendable { $($sendable:item)* } thread_affine { $($thread_affine:item)* }) => {
        $($sendable)*
    };
}

#[cfg(feature = "simplex-ab")]
#[doc(hidden)]
#[macro_export]
macro_rules! select_lp_session_binding {
    (sendable { $($sendable:item)* } thread_affine { $($thread_affine:item)* }) => {
        $($thread_affine)*
    };
}

/// A column appended at a nonbasic value of zero.
#[derive(Clone, Debug, PartialEq)]
pub struct SessionColumn {
    /// Stable ID, previously unused in this session.
    pub id: u64,
    /// Strictly increasing zero-based original row indices.
    pub rows: Vec<usize>,
    /// Finite coefficients in the corresponding rows.
    pub values: Vec<f64>,
    /// Original-sense objective coefficient.
    pub cost: f64,
    /// Nonnegative upper bound. Positive infinity is permitted.
    pub upper: f64,
}

/// A row appended to the session, `lower <= sum values[k] x[columns[k]] <= upper`.
#[derive(Clone, Debug, PartialEq)]
pub struct SessionRow {
    /// New stable row ID; original rows have IDs equal to their positions.
    pub id: u64,
    /// Stable IDs of active columns.
    pub columns: Vec<u64>,
    /// Finite coefficients.
    pub values: Vec<f64>,
    /// Lower endpoint, possibly negative infinity.
    pub lower: f64,
    /// Upper endpoint, possibly positive infinity.
    pub upper: f64,
}

/// One edit in an atomic revision. Edits are applied in their supplied order.
#[derive(Clone, Debug, PartialEq)]
pub enum SessionEdit {
    /// Interval of an original row. Use equal finite endpoints to set an RHS.
    RowBounds {
        /// Zero-based original row.
        row: usize,
        /// Lower endpoint.
        lower: f64,
        /// Upper endpoint.
        upper: f64,
    },
    /// Interval of an active original or appended column.
    VariableBounds {
        /// Stable column ID.
        id: u64,
        /// Lower endpoint.
        lower: f64,
        /// Upper endpoint.
        upper: f64,
    },
    /// Original-sense objective cost of a column.
    Objective {
        /// Stable column ID.
        id: u64,
        /// New finite objective coefficient.
        cost: f64,
    },
    /// Replace the objective's finite constant.
    ObjectiveOffset(f64),
    /// Extend the matrix with one or more columns.
    Append(Vec<SessionColumn>),
    /// Permanently retire a column by fixing it at zero.
    Disable(u64),
    /// Extend the matrix with rows, such as cuts. The next solve starts from
    /// the retained basis with the new rows' slacks basic.
    AppendRows(Vec<SessionRow>),
    /// Permanently retire a row by relaxing it to a free row.
    DisableRow(u64),
}

/// Optional per-call limits. Each limit can tighten the settings supplied at construction.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct SessionLimits {
    /// Cooperative wall-clock limit in seconds, covering recovery and checks.
    pub time_limit_seconds: Option<f64>,
    /// Total simplex pivots, including auxiliary work and recovery.
    pub iteration_limit: Option<u64>,
}

impl SessionLimits {
    fn validate(&self) -> Result<()> {
        if self
            .time_limit_seconds
            .is_some_and(|t| !t.is_finite() || t < 0.0)
        {
            return Err(Error::InvalidInput(
                "time_limit_seconds must be finite and nonnegative".into(),
            ));
        }
        Ok(())
    }
}

/// Factor reuse observed during one solve.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum BasisReuse {
    /// Stopped before using a factorization.
    #[default]
    None,
    /// Started from retained factors and performed no refactorization.
    Factors,
    /// Started from the retained LP and refactorized during the solve.
    Refactorized,
    /// Constructed a fresh working LP.
    Rebuilt,
    /// Constructed a fresh LP after appended rows and started it from the
    /// retained basis, with the new rows' slacks basic.
    Basis,
}

impl BasisReuse {
    /// Lowercase name for this category.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::Factors => "factors",
            Self::Refactorized => "refactorized",
            Self::Rebuilt => "rebuilt",
            Self::Basis => "basis",
        }
    }
}

/// Lifetime counters, including work on stopped solves and recoveries.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SessionStats {
    /// Solve calls after option validation.
    pub solves: u64,
    /// Fresh working LP constructions attempted.
    pub rebuilds: u64,
    /// Successful LU factorizations.
    pub refactors: u64,
    /// All simplex pivots.
    pub pivots: u64,
    /// Pivots in attempts starting with a retained LP.
    pub warm_pivots: u64,
    /// Additional fresh attempts after the first attempt failed.
    pub recoveries: u64,
    /// Solves using retained factors with no refactorization.
    pub factor_reuses: u64,
}

/// A checked solve outcome associated with its exact model revision.
#[derive(Clone, Debug, PartialEq)]
pub struct SessionResult {
    /// Revision on which this solve ran.
    pub revision: u64,
    /// Checked result and timings in original coordinates.
    pub result: SolveResult,
    /// Observed factor reuse.
    pub reuse: BasisReuse,
    /// Original-coordinate residuals for the returned optimal pair.
    pub residuals: Option<LpResiduals>,
    /// Infeasible LP: row prices `y` in dense row order whose Farkas margin,
    /// the minimum of `y^T (s - A x)` over the variable bounds and the row
    /// bounds on `s`, was verified positive.
    pub dual_ray: Option<Vec<f64>>,
    /// The verified positive Farkas margin of `dual_ray`.
    pub farkas_margin: Option<f64>,
    /// Unbounded LP: a verified improving recession direction in dense
    /// column order.
    pub primal_ray: Option<Vec<f64>>,
    /// Lifetime statistics at the end of this call.
    pub stats: SessionStats,
}

/// The change in dense column order after a compaction.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Compaction {
    /// Revision after compaction.
    pub revision: u64,
    /// Old dense index to new dense index. Retired columns map to `None`.
    pub old_to_new: Vec<Option<usize>>,
    /// Old row position to new row position. Retired rows map to `None`.
    pub row_old_to_new: Vec<Option<usize>>,
}

/// A mutable continuous LP with stable row order and stable column IDs.
///
/// Structural presolve is bypassed so bounds can be relaxed and appended
/// columns can enter without invalidating the original row map. Dense solver
/// indices are the positions in `column_ids()`.
pub struct LpSession {
    model: Model,
    options: Options,
    settings: NativeOptions,
    revision: u64,
    ids: Vec<u64>,
    positions: HashMap<u64, Option<usize>>,
    disabled: Vec<bool>,
    lp: Option<Lp>,
    pending: bool,
    objective_changed: bool,
    stats: SessionStats,
    row_ids: Vec<u64>,
    row_positions: HashMap<u64, Option<usize>>,
    disabled_rows: Vec<bool>,
    /// Basis of the last working LP, carried over appended rows.
    carried: Option<crate::lp::Basis>,
}

impl LpSession {
    /// Bring a validated continuous model into a new session at revision zero.
    /// Initial column IDs are their zero-based column indices.
    pub fn new(model: Model, options: Options, settings: NativeOptions) -> Result<Self> {
        options.validate()?;
        settings.validate()?;
        Self::from_validated(model, options, settings)
    }

    fn from_validated(model: Model, options: Options, mut settings: NativeOptions) -> Result<Self> {
        if model.is_mip() {
            return Err(Error::Unsupported(
                "LP sessions require continuous variables".into(),
            ));
        }
        settings.presolve = false;
        settings.one_sided_mip = true; // retain a recession direction for independent verification
        let ids: Vec<_> = (0..model.n() as u64).collect();
        let row_ids: Vec<u64> = (0..model.m() as u64).collect();
        Ok(Self {
            row_positions: row_ids
                .iter()
                .enumerate()
                .map(|(i, &id)| (id, Some(i)))
                .collect(),
            disabled_rows: vec![false; model.m()],
            row_ids,
            carried: None,
            positions: ids
                .iter()
                .enumerate()
                .map(|(j, &id)| (id, Some(j)))
                .collect(),
            disabled: vec![false; model.n()],
            model,
            options,
            settings,
            revision: 0,
            ids,
            lp: None,
            pending: false,
            objective_changed: false,
            stats: SessionStats::default(),
        })
    }

    /// Current canonical LP in dense original-coordinate order.
    pub fn model(&self) -> &Model {
        &self.model
    }

    /// Current stable IDs in dense column order.
    pub fn column_ids(&self) -> &[u64] {
        &self.ids
    }

    /// Current stable row IDs in dense row order.
    pub fn row_ids(&self) -> &[u64] {
        &self.row_ids
    }

    /// Current edit revision.
    pub fn revision(&self) -> u64 {
        self.revision
    }

    /// Lifetime counters at the time of the call.
    pub fn stats(&self) -> SessionStats {
        self.stats
    }

    /// Discards numerical state. The current model, revision and counters are retained.
    pub fn reset(&mut self) {
        self.lp = None;
        self.carried = None;
    }

    fn next_revision(&self, expected: u64) -> Result<u64> {
        if expected != self.revision {
            return Err(Error::InvalidInput(format!(
                "stale LP revision {expected}; current revision is {}",
                self.revision,
            )));
        }
        self.revision
            .checked_add(1)
            .ok_or_else(|| Error::Backend("LP session revision overflow".into()))
    }

    /// Applies a batch of edits atomically and advances the revision.
    pub fn apply(&mut self, edits: &[SessionEdit], expected_revision: u64) -> Result<u64> {
        let next = self.next_revision(expected_revision)?;
        if edits.is_empty() {
            self.revision = next;
            return Ok(next);
        }
        let mut variables = self.model.variables().clone();
        let mut rows = self.model.rows().clone();
        let mut objective = self.model.objective().to_vec();
        let mut offset = self.model.objective_offset();
        let mut disabled = self.disabled.clone();
        let mut disabled_rows = self.disabled_rows.clone();
        let mut appended = Vec::new();
        let mut new_positions = HashMap::new();
        let mut new_rows: Vec<PendingRow> = Vec::new();
        let mut new_row_ids: HashMap<u64, usize> = HashMap::new();

        for edit in edits {
            match edit {
                SessionEdit::RowBounds { row, lower, upper } => {
                    if disabled_rows.get(*row).copied().unwrap_or(false) {
                        return Err(Error::InvalidInput(format!("row {row} is retired")));
                    }
                    if *row >= rows.len() {
                        let k = row - rows.len();
                        let Some(entry) = new_rows.get_mut(k) else {
                            return Err(Error::InvalidInput(format!(
                                "row bounds: index {row} out of range"
                            )));
                        };
                        let mut bounds = Bounds::new(vec![entry.2], vec![entry.3]);
                        set_interval(&mut bounds, 0, *lower, *upper, "row bounds")?;
                        (entry.2, entry.3) = (bounds.lower[0], bounds.upper[0]);
                    } else {
                        set_interval(&mut rows, *row, *lower, *upper, "row bounds")?;
                    }
                }
                SessionEdit::AppendRows(list) => {
                    for row in list {
                        if self.row_positions.contains_key(&row.id)
                            || new_row_ids.insert(row.id, new_rows.len()).is_some()
                        {
                            return Err(Error::InvalidInput(format!(
                                "row ID {} has already been assigned",
                                row.id
                            )));
                        }
                        if row.columns.len() != row.values.len()
                            || row.values.iter().any(|v| !v.is_finite())
                        {
                            return Err(Error::InvalidInput(format!(
                                "invalid sparse row {}",
                                row.id
                            )));
                        }
                        let mut bounds = Bounds::new(vec![0.0], vec![0.0]);
                        set_interval(&mut bounds, 0, row.lower, row.upper, "appended row")?;
                        let mut entries = Vec::with_capacity(row.columns.len());
                        for (&id, &value) in row.columns.iter().zip(&row.values) {
                            let j = column_position(id, &self.positions, &new_positions)?;
                            if disabled[j] {
                                return Err(Error::InvalidInput(format!(
                                    "column ID {id} is retired"
                                )));
                            }
                            if value != 0.0 {
                                entries.push((j, value));
                            }
                        }
                        entries.sort_unstable_by_key(|e| e.0);
                        if entries.windows(2).any(|w| w[0].0 == w[1].0) {
                            return Err(Error::InvalidInput(format!(
                                "row {} repeats a column",
                                row.id
                            )));
                        }
                        new_rows.push((row.id, entries, bounds.lower[0], bounds.upper[0]));
                    }
                }
                SessionEdit::DisableRow(id) => {
                    let position = self
                        .row_positions
                        .get(id)
                        .copied()
                        .flatten()
                        .map(Some)
                        .or_else(|| new_row_ids.get(id).map(|&k| Some(rows.len() + k)))
                        .flatten()
                        .ok_or_else(|| {
                            Error::InvalidInput(format!("unknown or compacted row ID {id}"))
                        })?;
                    if position < rows.len() {
                        rows.lower[position] = f64::NEG_INFINITY;
                        rows.upper[position] = f64::INFINITY;
                        disabled_rows[position] = true;
                    } else {
                        let entry = &mut new_rows[position - rows.len()];
                        (entry.2, entry.3) = (f64::NEG_INFINITY, f64::INFINITY);
                    }
                }
                SessionEdit::VariableBounds { id, lower, upper } => {
                    let j = column_position(*id, &self.positions, &new_positions)?;
                    if disabled[j] {
                        return Err(Error::InvalidInput(format!("column ID {id} is retired")));
                    }
                    set_interval(&mut variables, j, *lower, *upper, "variable bounds")?;
                }
                SessionEdit::Objective { id, cost } => {
                    let j = column_position(*id, &self.positions, &new_positions)?;
                    finite(*cost, "objective coefficient")?;
                    objective[j] = *cost;
                }
                SessionEdit::ObjectiveOffset(value) => {
                    finite(*value, "objective offset")?;
                    offset = *value;
                }
                SessionEdit::Append(columns) => {
                    for column in columns {
                        validate_column(column, self.model.m())?;
                        if self.positions.contains_key(&column.id)
                            || new_positions.insert(column.id, objective.len()).is_some()
                        {
                            return Err(Error::InvalidInput(format!(
                                "column ID {} has already been assigned",
                                column.id,
                            )));
                        }
                        objective.push(column.cost);
                        variables.lower.push(0.0);
                        variables.upper.push(column.upper);
                        disabled.push(false);
                        appended.push(column);
                    }
                }
                SessionEdit::Disable(id) => {
                    let j = column_position(*id, &self.positions, &new_positions)?;
                    variables.lower[j] = 0.0;
                    variables.upper[j] = 0.0;
                    disabled[j] = true;
                }
            }
        }

        let old_n = self.model.n();
        let old_m = self.model.m();
        let changed = objective != self.model.objective();
        if !new_rows.is_empty() {
            let mut matrix = if appended.is_empty() {
                self.model.matrix().clone()
            } else {
                append_matrix(self.model.matrix(), &appended)
            };
            let mut rows = rows;
            for (_, entries, lower, upper) in &new_rows {
                matrix = append_row(&matrix, entries);
                rows.lower.push(*lower);
                rows.upper.push(*upper);
                disabled_rows.push(lower.is_infinite() && upper.is_infinite() && *lower < 0.0);
            }
            let model = Model::new(ModelData {
                sense: self.model.sense(),
                objective,
                objective_offset: offset,
                variables,
                kinds: vec![VariableKind::Continuous; matrix.cols()],
                matrix,
                rows,
            })?;
            // Carry the basis only when the columns did not change; the
            // appended rows enter with their slacks basic.
            self.carried = match self.lp.as_mut() {
                Some(working) if appended.is_empty() && working.dimensions() == (old_n, old_m) => {
                    Some(working.snapshot())
                }
                _ => None,
            };
            self.lp = None;
            self.model = model;
        } else if appended.is_empty() {
            self.model
                .replace_lp_data(objective, offset, variables, rows)?;
        } else {
            let matrix = append_matrix(self.model.matrix(), &appended);
            self.model = Model::new(ModelData {
                sense: self.model.sense(),
                objective,
                objective_offset: offset,
                variables,
                kinds: vec![VariableKind::Continuous; matrix.cols()],
                matrix,
                rows,
            })?;
        }
        for (j, column) in (old_n..).zip(appended) {
            self.positions.insert(column.id, Some(j));
            self.ids.push(column.id);
        }
        for (i, (id, ..)) in (old_m..).zip(&new_rows) {
            self.row_positions.insert(*id, Some(i));
            self.row_ids.push(*id);
        }
        self.disabled_rows = disabled_rows;
        self.disabled = disabled;
        self.pending = true;
        self.objective_changed |= changed;
        self.revision = next;
        Ok(next)
    }

    /// Removes retired columns, keeping row order and the remaining IDs.
    /// A changed model advances the revision and clears the working LP.
    pub fn compact(&mut self, expected_revision: u64) -> Result<Compaction> {
        let next = self.next_revision(expected_revision)?;
        let mut keep = Vec::new();
        let mut old_to_new = vec![None; self.ids.len()];
        for (j, &disabled) in self.disabled.iter().enumerate() {
            if !disabled {
                old_to_new[j] = Some(keep.len());
                keep.push(j);
            }
        }
        let mut keep_rows = Vec::new();
        let mut row_old_to_new = vec![None; self.row_ids.len()];
        for (i, &disabled) in self.disabled_rows.iter().enumerate() {
            if !disabled {
                row_old_to_new[i] = Some(keep_rows.len());
                keep_rows.push(i);
            }
        }
        if keep.len() == self.ids.len() && keep_rows.len() == self.row_ids.len() {
            return Ok(Compaction {
                revision: self.revision,
                old_to_new,
                row_old_to_new,
            });
        }
        if keep.is_empty() {
            return Err(Error::InvalidInput(
                "compaction requires at least one active column".into(),
            ));
        }
        let a = self.model.matrix();
        let mut indptr = vec![0];
        let mut indices = Vec::new();
        let mut values = Vec::new();
        for &i in &keep_rows {
            for e in a.pattern.indptr[i]..a.pattern.indptr[i + 1] {
                if let Some(j) = old_to_new[a.pattern.indices[e]] {
                    indices.push(j);
                    values.push(a.values[e]);
                }
            }
            indptr.push(indices.len());
        }
        let select = |xs: &[f64]| keep.iter().map(|&j| xs[j]).collect();
        let select_rows = |xs: &[f64]| keep_rows.iter().map(|&i| xs[i]).collect();
        let matrix = CsrMatrix::new(keep_rows.len(), keep.len(), indptr, indices, values);
        let bounds = self.model.variables();
        let rows = self.model.rows();
        self.model = Model::new(ModelData {
            sense: self.model.sense(),
            objective: select(self.model.objective()),
            objective_offset: self.model.objective_offset(),
            variables: Bounds::new(select(&bounds.lower), select(&bounds.upper)),
            kinds: vec![VariableKind::Continuous; keep.len()],
            matrix,
            rows: Bounds::new(select_rows(&rows.lower), select_rows(&rows.upper)),
        })?;
        for (&id, &position) in self.ids.iter().zip(&old_to_new) {
            self.positions.insert(id, position);
        }
        for (&id, &position) in self.row_ids.iter().zip(&row_old_to_new) {
            self.row_positions.insert(id, position);
        }
        self.ids = keep.iter().map(|&j| self.ids[j]).collect();
        self.row_ids = keep_rows.iter().map(|&i| self.row_ids[i]).collect();
        self.disabled = vec![false; keep.len()];
        self.disabled_rows = vec![false; keep_rows.len()];
        self.reset();
        self.revision = next;
        Ok(Compaction {
            revision: next,
            old_to_new,
            row_old_to_new,
        })
    }

    /// Solves the current revision with a shared budget covering all attempts.
    pub fn solve(
        &mut self,
        limits: &SessionLimits,
        cancel: &CancellationToken,
    ) -> Result<SessionResult> {
        limits.validate()?;
        #[cfg(feature = "simplex-ab")]
        if crate::simplex_ab::factory().is_some() {
            return Err(Error::Unsupported(
                "LP sessions require the native simplex engine".into(),
            ));
        }
        let mut settings = self.settings.clone();
        settings.time_limit_seconds =
            tighter(settings.time_limit_seconds, limits.time_limit_seconds);
        settings.iteration_limit = tighter(settings.iteration_limit, limits.iteration_limit);
        let mut budget = Budget {
            start: Instant::now(),
            settings: &settings,
            cancel,
            pivots: 0,
        };
        self.stats.solves += 1;

        let mut report = BackendReport::new("native");
        report.version = Some(env!("CARGO_PKG_VERSION").into());
        report.effective_options = vec![
            ("algorithm".into(), "persistent_dual_simplex".into()),
            ("presolve".into(), "false".into()),
            ("threads".into(), self.options.threads.to_string()),
            (
                "time_limit_seconds".into(),
                format!("{:?}", settings.time_limit_seconds),
            ),
            (
                "iteration_limit".into(),
                format!("{:?}", settings.iteration_limit),
            ),
            (
                "max_factor_entries".into(),
                settings.max_factor_entries.to_string(),
            ),
        ];
        let mut result = SolveResult::empty(Status::Unknown, "", report);
        let mut residuals = None;
        let mut rays = Rays::default();
        let mut reuse = BasisReuse::None;
        if let Some(status) = budget.stop() {
            result.status = status;
        } else {
            let mut lp = self.lp.take();
            let mut recovery = false;
            let mut carried_start = false;
            loop {
                if let Some(status) = budget.stop() {
                    result.status = status;
                    break;
                }
                let setup = Instant::now();
                let warm = lp.is_some();
                if let Some(working) = &mut lp {
                    let changed = if !working.session_basis_valid() {
                        Err(Error::Unsupported(
                            "invalid retained LP basis mapping".into(),
                        ))
                    } else if self.pending {
                        let dual = settings.dual_tolerance * objective_scale(&self.model);
                        working.sync_session_model(&self.model, dual, self.objective_changed)
                    } else {
                        Ok(())
                    };
                    if let Err(error) = changed {
                        if !matches!(error, Error::Unsupported(_)) {
                            return Err(error);
                        }
                        result.backend.conversion_seconds += setup.elapsed().as_secs_f64();
                        if let Some(status) = budget.stop() {
                            result.status = status;
                            break;
                        }
                        self.stats.recoveries += 1;
                        recovery = true;
                        lp = None;
                        continue;
                    }
                } else {
                    self.stats.rebuilds += 1;
                    reuse = BasisReuse::Rebuilt;
                    let built = Lp::new(
                        &self.model,
                        &vec![true; self.model.m()],
                        &vec![true; self.model.n()],
                        controls(&self.model, &self.options, &settings),
                    );
                    if let Some(status) = budget.stop() {
                        result.backend.conversion_seconds += setup.elapsed().as_secs_f64();
                        result.status = status;
                        break;
                    }
                    let mut built = built?;
                    if let Some(basis) = self.carried.take().filter(|_| !recovery) {
                        built.restore(&basis);
                        reuse = BasisReuse::Basis;
                        carried_start = true;
                    }
                    lp = Some(built);
                }
                result.backend.conversion_seconds += setup.elapsed().as_secs_f64();
                if let Some(status) = budget.stop() {
                    result.status = status;
                    break;
                }
                self.pending = false;
                self.objective_changed = false;
                let working = lp.as_mut().expect("working LP");
                let previous_refactors = working.stats.refactors;
                let previous_pivots = budget.pivots;
                let solve = Instant::now();
                let raw = if recovery {
                    working.polish_residuals(&mut budget)
                } else {
                    working.solve(&mut budget, !warm && !carried_start)
                };
                carried_start = false;
                result.backend.solve_seconds += solve.elapsed().as_secs_f64();
                let refactors = working.stats.refactors - previous_refactors;
                self.stats.refactors += refactors;
                let pivots = budget.pivots - previous_pivots;
                self.stats.pivots += pivots;
                if warm {
                    self.stats.warm_pivots += pivots;
                    reuse = if refactors > 0 {
                        BasisReuse::Refactorized
                    } else {
                        BasisReuse::Factors
                    };
                }
                result.backend.raw_status = raw.as_ref().ok().map(|s| s.as_str().into());
                let status = match budget.stop() {
                    Some(status) => status,
                    None => raw?,
                };
                result.status = status;
                let check = Instant::now();
                rays = Rays::default();
                residuals = self.check_result(working, &mut result, &budget, &mut rays);
                result.backend.check_seconds += check.elapsed().as_secs_f64();
                if let Some(status) = budget.stop() {
                    result.status = status;
                    result.candidate = None;
                    result.evaluation = None;
                    result.duals = None;
                    result.best_bound = None;
                    residuals = None;
                    rays = Rays::default();
                }
                if result.status != Status::NumericalFailure || recovery {
                    break;
                }
                self.stats.recoveries += 1;
                recovery = true;
                // The same deadline and pivot budget apply to the new LP.
                // The old LP may have stopped inside a numerical repair.
                lp = None;
            }
            if matches!(
                result.status,
                Status::Optimal | Status::Infeasible | Status::Unbounded
            ) {
                self.lp = lp;
            }
        }
        if reuse == BasisReuse::Factors {
            self.stats.factor_reuses += 1;
        }
        result.iterations = budget.pivots;
        result.message = match result.status {
            Status::Optimal => "Original-coordinate LP checks passed",
            Status::Infeasible => "Original-coordinate infeasibility margin verified",
            Status::Unbounded => "Feasible point and improving recession direction checked",
            Status::NumericalFailure => {
                "LP numerical failure or original-coordinate check rejected the result"
            }
            _ => "LP session stopped",
        }
        .into();
        result.backend.total_seconds = budget.start.elapsed().as_secs_f64();
        result.backend.time_budget_exceeded = settings
            .time_limit_seconds
            .is_some_and(|t| result.backend.total_seconds > t);
        if !matches!(result.status, Status::Infeasible | Status::Unbounded) {
            rays = Rays::default();
        }
        Ok(SessionResult {
            revision: self.revision,
            result,
            reuse,
            residuals,
            dual_ray: rays.dual,
            farkas_margin: rays.margin,
            primal_ray: rays.primal,
            stats: self.stats,
        })
    }

    fn check_result(
        &self,
        lp: &Lp,
        result: &mut SolveResult,
        budget: &Budget<'_>,
        rays: &mut Rays,
    ) -> Option<LpResiduals> {
        match result.status {
            Status::Optimal => {
                if let Some(residuals) = self.checked_optimum(lp, result) {
                    return Some(residuals);
                }
                result.status = Status::NumericalFailure;
            }
            Status::Infeasible => {
                let node = one_sided::Node {
                    model: &self.model,
                    bounds: self.model.variables(),
                    depth: 0,
                    #[cfg(feature = "decision-capture")]
                    index: 0,
                };
                match one_sided::verified_farkas(&node, lp, budget) {
                    Ok(Some((prices, margin))) => {
                        rays.dual = Some(prices);
                        rays.margin = Some(margin);
                    }
                    _ => {
                        if !one_sided::infeasible(&node, lp, budget, None).unwrap_or(false) {
                            result.status = Status::NumericalFailure;
                        }
                    }
                }
            }
            Status::Unbounded => {
                let point = lp.point();
                let evaluation = evaluate(&self.model, &point, &self.options.tolerances)
                    .ok()
                    .filter(|e| e.feasible_candidate);
                if let Some(evaluation) = evaluation.filter(|_| {
                    lp.recession().is_some_and(|direction| {
                        one_sided::improving_direction(&self.model, direction, budget)
                    })
                }) {
                    result.candidate = Some(point);
                    result.evaluation = Some(evaluation);
                    rays.primal = lp.recession().map(<[f64]>::to_vec);
                } else {
                    result.status = Status::NumericalFailure;
                }
            }
            _ => {}
        }
        None
    }

    fn checked_optimum(&self, lp: &Lp, result: &mut SolveResult) -> Option<LpResiduals> {
        let point = lp.point();
        let duals = lp.duals(&self.model);
        let residuals = lp_residuals(&self.model, &point, &duals).ok()?;
        let evaluation = evaluate(&self.model, &point, &self.options.tolerances).ok()?;
        let scale = objective_scale(&self.model);
        let objective = (evaluation.objective - self.model.objective_offset()).abs();
        let primal = self.options.tolerances.feasibility;
        let dual = self.settings.dual_tolerance;
        if !evaluation.feasible_candidate
            || residuals.primal > primal
            || residuals.stationarity > dual * scale
            || residuals.dual_sign > dual * scale
            || residuals.duality_gap > dual
            || residuals.complementarity > primal * scale + dual * (1.0 + objective)
        {
            return None;
        }
        result.best_bound = safe_dual_bound(&self.model, &duals.row_duals)
            .ok()
            .and_then(|bound| bound.bound);
        result.candidate = Some(point);
        result.evaluation = Some(evaluation);
        result.duals = Some(duals);
        Some(residuals)
    }
}

/// An appended row: stable ID, (column position, value) entries, bounds.
type PendingRow = (u64, Vec<(usize, f64)>, f64, f64);

#[derive(Default)]
struct Rays {
    dual: Option<Vec<f64>>,
    margin: Option<f64>,
    primal: Option<Vec<f64>>,
}

/// The matrix with one more row of sorted `(column, value)` entries.
fn append_row(old: &CsrMatrix, entries: &[(usize, f64)]) -> CsrMatrix {
    let mut indptr = old.pattern.indptr.clone();
    let mut indices = old.pattern.indices.clone();
    let mut values = old.values.clone();
    for &(j, v) in entries {
        indices.push(j);
        values.push(v);
    }
    indptr.push(indices.len());
    CsrMatrix::new(old.rows() + 1, old.cols(), indptr, indices, values)
}

fn tighter<T: PartialOrd + Copy>(original: Option<T>, limit: Option<T>) -> Option<T> {
    match (original, limit) {
        (Some(a), Some(b)) if a <= b => Some(a),
        (a, b) => b.or(a),
    }
}

fn finite(value: f64, what: &str) -> Result<()> {
    if !value.is_finite() {
        return Err(Error::InvalidInput(format!("{what} must be finite")));
    }
    Ok(())
}

fn column_position(
    id: u64,
    positions: &HashMap<u64, Option<usize>>,
    new_positions: &HashMap<u64, usize>,
) -> Result<usize> {
    positions
        .get(&id)
        .copied()
        .flatten()
        .or_else(|| new_positions.get(&id).copied())
        .ok_or_else(|| Error::InvalidInput(format!("unknown or compacted column ID {id}")))
}

fn set_interval(
    bounds: &mut Bounds,
    index: usize,
    lower: f64,
    upper: f64,
    what: &str,
) -> Result<()> {
    if index >= bounds.len() {
        return Err(Error::InvalidInput(format!(
            "{what}: index {index} out of range"
        )));
    }
    if lower.is_nan()
        || upper.is_nan()
        || lower == f64::INFINITY
        || upper == f64::NEG_INFINITY
        || lower > upper
    {
        return Err(Error::InvalidInput(format!(
            "{what}: invalid interval [{lower}, {upper}]"
        )));
    }
    bounds.lower[index] = lower;
    bounds.upper[index] = upper;
    Ok(())
}

fn validate_column(column: &SessionColumn, m: usize) -> Result<()> {
    finite(column.cost, "appended objective coefficient")?;
    if column.upper.is_nan() || column.upper < 0.0 {
        return Err(Error::InvalidInput(
            "appended upper bound must be nonnegative".into(),
        ));
    }
    if column.rows.len() != column.values.len()
        || column.rows.last().is_some_and(|&i| i >= m)
        || column.rows.windows(2).any(|rows| rows[0] >= rows[1])
        || column.values.iter().any(|v| !v.is_finite())
    {
        return Err(Error::InvalidInput(format!(
            "invalid sparse column {}",
            column.id
        )));
    }
    Ok(())
}

fn append_matrix(old: &CsrMatrix, appended: &[&SessionColumn]) -> CsrMatrix {
    let mut additions = vec![Vec::new(); old.rows()];
    for (j, column) in (old.cols()..).zip(appended) {
        for (&i, &value) in column.rows.iter().zip(&column.values) {
            additions[i].push((j, value));
        }
    }
    let added = appended.iter().map(|col| col.values.len()).sum::<usize>();
    let mut indptr = vec![0];
    let mut indices = Vec::with_capacity(old.nnz() + added);
    let mut values = Vec::with_capacity(old.nnz() + added);
    for (offsets, new) in old.pattern.indptr.windows(2).zip(additions) {
        indices.extend_from_slice(&old.pattern.indices[offsets[0]..offsets[1]]);
        values.extend_from_slice(&old.values[offsets[0]..offsets[1]]);
        for (j, value) in new {
            indices.push(j);
            values.push(value);
        }
        indptr.push(indices.len());
    }
    CsrMatrix::new(
        old.rows(),
        old.cols() + appended.len(),
        indptr,
        indices,
        values,
    )
}

/// Runs independent edit streams in input order. Each stream starts from the
/// supplied model and reuses one session for its consecutive edits. A failed
/// edit leaves that stream on its previous revision. Limits apply per solve.
pub fn solve_streams(
    model: &Model,
    options: &Options,
    settings: &NativeOptions,
    streams: &[Vec<Vec<SessionEdit>>],
    workers: usize,
    limits: &SessionLimits,
    cancel: &CancellationToken,
) -> Result<Vec<Vec<Result<SessionResult>>>> {
    options.validate()?;
    settings.validate()?;
    limits.validate()?;
    if model.is_mip() {
        return Err(Error::Unsupported(
            "LP sessions require continuous variables".into(),
        ));
    }
    if !(1..=16).contains(&workers) {
        return Err(Error::InvalidInput(
            "stream workers must be in 1..=16".into(),
        ));
    }
    let run = |stream: &Vec<Vec<SessionEdit>>| {
        let mut session =
            LpSession::from_validated(model.clone(), options.clone(), settings.clone())
                .expect("validated session input");
        stream
            .iter()
            .map(|edits| {
                session.apply(edits, session.revision())?;
                session.solve(limits, cancel)
            })
            .collect()
    };
    let workers = workers.min(streams.len());
    if workers <= 1 {
        return crate::ordered::inline("LP stream", || streams.iter().map(run).collect());
    }
    if options.threads > 1 && workers.saturating_mul(options.threads) > 8 {
        return Err(Error::InvalidInput(
            "stream workers times numerical threads must not exceed 8".into(),
        ));
    }
    let pool = rayon::ThreadPoolBuilder::new()
        .num_threads(workers)
        .thread_name(|i| format!("lpip-stream-{i}"))
        .build()
        .map_err(|error| Error::Backend(format!("LP stream workers: {error}")))?;
    crate::ordered::inline("LP stream", || {
        pool.install(|| streams.par_iter().map(run).collect())
    })
}

#[cfg(test)]
mod tests;
