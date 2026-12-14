use std::collections::{HashMap, HashSet, VecDeque};

use crate::heuristic_program::Capability;

use super::{
    Budget, PartitionDiagnostics, PartitionError, PartitionFeatures, PartitionSnapshot, Run,
    invalid,
};

pub(super) type Ids = HashMap<u64, usize>;

pub(super) fn check_dimensions(
    rows: usize,
    columns: usize,
    entries: usize,
) -> Result<(), PartitionError> {
    if rows > 100_000 || columns > 500_000 || entries > 4_000_000 {
        return Err(invalid("partition dimensions exceed the host cap"));
    }
    Ok(())
}

pub(super) fn validate(snapshot: &PartitionSnapshot) -> Result<Ids, PartitionError> {
    let rows = snapshot.row_ids.len();
    let columns = snapshot.column_ids.len();
    let entries = snapshot.indices.len();
    check_dimensions(rows, columns, entries)?;
    if snapshot.model_id.is_empty() || snapshot.model_id.len() > 4096 {
        return Err(invalid("model_id must contain 1 to 4096 bytes"));
    }
    if snapshot.costs.len() != columns
        || snapshot.indptr.len() != columns + 1
        || snapshot.indptr.first() != Some(&0)
        || snapshot.indptr.last() != Some(&entries)
    {
        return Err(invalid(
            "CSC pointers and costs must match the snapshot dimensions",
        ));
    }
    if snapshot
        .row_ids
        .iter()
        .copied()
        .collect::<HashSet<_>>()
        .len()
        != rows
    {
        return Err(invalid("row IDs must be unique"));
    }
    let mut ids = Ids::with_capacity(columns);
    for (column, &id) in snapshot.column_ids.iter().enumerate() {
        if ids.insert(id, column).is_some() {
            return Err(invalid(format!("duplicate column ID {id}")));
        }
        if !snapshot.costs[column].is_finite() {
            return Err(invalid(format!("cost of column {id} must be finite")));
        }
        let rows_in_column = snapshot
            .indices
            .get(snapshot.indptr[column]..snapshot.indptr[column + 1])
            .ok_or_else(|| invalid(format!("invalid CSC pointer at column {id}")))?;
        if rows_in_column.is_empty()
            || rows_in_column.last().is_some_and(|&row| row >= rows)
            || rows_in_column.windows(2).any(|pair| pair[0] >= pair[1])
        {
            return Err(invalid(format!(
                "column {id} must contain sorted, unique, in-range rows"
            )));
        }
    }
    Ok(ids)
}

pub(super) fn validate_features(
    snapshot: &PartitionSnapshot,
    features: Option<&PartitionFeatures>,
) -> Result<Vec<Capability>, PartitionError> {
    let mut capabilities = Vec::new();
    if let Some(features) = features {
        if features.model_id != snapshot.model_id
            || features.revision != snapshot.revision
            || features.row_ids != snapshot.row_ids
            || features.column_ids != snapshot.column_ids
        {
            return Err(invalid(
                "LP feature binding must match model ID, revision and original row and column order",
            ));
        }
        if let Some(duals) = &features.row_duals {
            if duals.len() != snapshot.row_ids.len() || duals.iter().any(|v| !v.is_finite()) {
                return Err(invalid(
                    "row_duals must be a finite vector in original row order",
                ));
            }
            capabilities.push(Capability::RowDuals);
        }
        if let Some(primal) = &features.lp_primal {
            const TOLERANCE: f64 = 1e-7;
            if primal.len() != snapshot.column_ids.len()
                || primal
                    .iter()
                    .any(|v| !v.is_finite() || *v < -TOLERANCE || *v > 1.0 + TOLERANCE)
            {
                return Err(invalid(
                    "lp_primal must be a finite vector within the LP bounds",
                ));
            }
            let mut activities = vec![0.0; snapshot.row_ids.len()];
            for (column, &value) in primal.iter().enumerate() {
                for &row in support(snapshot, column) {
                    activities[row] += value;
                }
            }
            if activities
                .iter()
                .any(|activity| (activity - 1.0).abs() > TOLERANCE)
            {
                return Err(invalid(
                    "lp_primal must satisfy the original row equalities within 1e-7",
                ));
            }
            capabilities.push(Capability::LpPrimal);
        }
    }
    let mut singletons = vec![false; snapshot.row_ids.len()];
    for column in 0..snapshot.column_ids.len() {
        if let &[row] = support(snapshot, column) {
            singletons[row] = true;
        }
    }
    if singletons.iter().all(|&has_singleton| has_singleton) {
        capabilities.push(Capability::SingletonSavings);
    }
    Ok(capabilities)
}

pub(super) fn support(snapshot: &PartitionSnapshot, column: usize) -> &[usize] {
    &snapshot.indices[snapshot.indptr[column]..snapshot.indptr[column + 1]]
}

#[derive(Clone)]
pub(super) struct CheckedCover {
    pub(super) columns: Vec<usize>,
    pub(super) objective: f64,
}

/// Recompute a full cover against original, unpruned CSC. Canonical stable-ID
/// order makes summation and output independent of the path through search.
pub(super) fn check_cover(
    snapshot: &PartitionSnapshot,
    mut columns: Vec<usize>,
    mut tick: impl FnMut(u64) -> Run<()>,
) -> Run<Option<CheckedCover>> {
    if columns.len() > snapshot.row_ids.len() {
        return Ok(None);
    }
    tick((columns.len() + snapshot.row_ids.len()) as u64)?;
    columns.sort_unstable_by_key(|&column| snapshot.column_ids[column]);
    let mut covered = vec![false; snapshot.row_ids.len()];
    let mut total = 0.0_f64;
    let mut correction = 0.0_f64;
    for &column in &columns {
        let rows = support(snapshot, column);
        tick(rows.len() as u64)?;
        for &row in rows {
            if std::mem::replace(&mut covered[row], true) {
                return Ok(None);
            }
        }
        let cost = snapshot.costs[column];
        let next = total + cost;
        correction += if total.abs() >= cost.abs() {
            (total - next) + cost
        } else {
            (cost - next) + total
        };
        total = next;
    }
    let objective = total + correction;
    Ok((objective.is_finite() && covered.iter().all(|&row| row))
        .then_some(CheckedCover { columns, objective }))
}

pub(super) struct View<'a> {
    pub(super) snapshot: &'a PartitionSnapshot,
    pub(super) features: Option<&'a PartitionFeatures>,
    pub(super) adjacency: Vec<Vec<usize>>,
    pub(super) representative: Vec<usize>,
    pub(super) active: Vec<bool>,
    pub(super) forced: Vec<usize>,
    pub(super) components: Vec<Component>,
    pub(super) singleton: Vec<Option<usize>>,
    pub(super) uncovered: bool,
}

pub(super) struct Component {
    pub(super) rows: Vec<usize>,
    pub(super) columns: Vec<usize>,
}

impl<'a> View<'a> {
    pub(super) fn prepare(
        snapshot: &'a PartitionSnapshot,
        features: Option<&'a PartitionFeatures>,
        budget: &mut Budget<'_>,
        diagnostics: &mut PartitionDiagnostics,
    ) -> Run<Self> {
        let rows = snapshot.row_ids.len();
        let columns = snapshot.column_ids.len();
        budget.tick((rows + columns) as u64)?;
        let cheaper = |a: usize, b: usize| {
            snapshot.costs[a]
                .total_cmp(&snapshot.costs[b])
                .then_with(|| snapshot.column_ids[a].cmp(&snapshot.column_ids[b]))
                .is_lt()
        };
        let mut unique = HashMap::with_capacity(columns);
        for column in 0..columns {
            let rows = support(snapshot, column);
            budget.tick(rows.len() as u64)?;
            let representative = unique.entry(rows).or_insert(column);
            if cheaper(column, *representative) {
                *representative = column;
            }
        }
        let mut adjacency = vec![Vec::new(); rows];
        let mut singleton = vec![None; rows];
        let mut representatives = Vec::with_capacity(columns);
        let mut active = vec![false; columns];
        for (column, is_active) in active.iter_mut().enumerate() {
            let rows = support(snapshot, column);
            budget.tick(rows.len() as u64)?;
            let representative = unique[rows];
            representatives.push(representative);
            if representative == column {
                *is_active = true;
                for &row in rows {
                    adjacency[row].push(column);
                }
                if let &[row] = rows {
                    singleton[row] = Some(column);
                }
            }
        }
        diagnostics.duplicate_columns = columns - unique.len();
        let mut view = Self {
            snapshot,
            features,
            adjacency,
            representative: representatives,
            active,
            forced: Vec::new(),
            components: Vec::new(),
            singleton,
            uncovered: false,
        };
        let covered = view.propagate(budget, diagnostics)?;
        if !view.uncovered {
            view.split(covered, budget)?;
            diagnostics.components = view.components.len();
        }
        Ok(view)
    }

    fn propagate(
        &mut self,
        budget: &mut Budget<'_>,
        diagnostics: &mut PartitionDiagnostics,
    ) -> Run<Vec<bool>> {
        let mut covered = vec![false; self.adjacency.len()];
        let mut counts: Vec<_> = self.adjacency.iter().map(Vec::len).collect();
        let mut queue: VecDeque<_> = (0..counts.len()).filter(|&row| counts[row] <= 1).collect();
        while let Some(row) = queue.pop_front() {
            budget.tick(1)?;
            if covered[row] {
                continue;
            }
            if counts[row] == 0 {
                self.uncovered = true;
                diagnostics.uncovered_row = Some(self.snapshot.row_ids[row]);
                break;
            }
            budget.tick(self.adjacency[row].len() as u64)?;
            let column = self.adjacency[row]
                .iter()
                .copied()
                .find(|&column| self.active[column])
                .expect("positive support count");
            self.forced.push(column);
            diagnostics.forced_columns += 1;
            for &row in self.rows(column) {
                covered[row] = true;
            }
            for &row in support(self.snapshot, column) {
                budget.tick(self.adjacency[row].len() as u64)?;
                for &other in &self.adjacency[row] {
                    if !std::mem::replace(&mut self.active[other], false) {
                        continue;
                    }
                    let rows = support(self.snapshot, other);
                    budget.tick(rows.len() as u64)?;
                    for &affected in rows {
                        counts[affected] -= 1;
                        if counts[affected] <= 1 && !covered[affected] {
                            queue.push_back(affected);
                        }
                    }
                }
            }
        }
        Ok(covered)
    }

    fn split(&mut self, mut visited: Vec<bool>, budget: &mut Budget<'_>) -> Run<()> {
        let mut columns_visited = vec![false; self.active.len()];
        for start in 0..visited.len() {
            if std::mem::replace(&mut visited[start], true) {
                continue;
            }
            let mut component = Component {
                rows: vec![start],
                columns: Vec::new(),
            };
            let mut next = 0;
            while next < component.rows.len() {
                let row = component.rows[next];
                next += 1;
                budget.tick(self.adjacency[row].len() as u64)?;
                for &column in &self.adjacency[row] {
                    if !self.active[column] || std::mem::replace(&mut columns_visited[column], true)
                    {
                        continue;
                    }
                    component.columns.push(column);
                    let rows = self.rows(column);
                    budget.tick(rows.len() as u64)?;
                    for &next_row in rows {
                        if !std::mem::replace(&mut visited[next_row], true) {
                            component.rows.push(next_row);
                        }
                    }
                }
            }
            component
                .columns
                .sort_unstable_by_key(|&column| self.id(column));
            self.components.push(component);
        }
        Ok(())
    }

    pub(super) fn rows(&self, column: usize) -> &[usize] {
        support(self.snapshot, column)
    }

    pub(super) fn cost(&self, column: usize) -> f64 {
        self.snapshot.costs[column]
    }

    pub(super) fn id(&self, column: usize) -> u64 {
        self.snapshot.column_ids[column]
    }

    pub(super) fn savings(&self, column: usize) -> Option<f64> {
        let mut singleton_cost = 0.0;
        for &row in self.rows(column) {
            singleton_cost += self.cost(self.singleton[row]?);
        }
        Some(singleton_cost - self.cost(column))
    }
}
