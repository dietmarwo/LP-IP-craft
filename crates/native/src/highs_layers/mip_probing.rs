//! Serial two-sided presolve probing from HiGHS 1.16.0. See LICENSE-HiGHS.
use super::compensated::Compensated;
use super::mip_cliques::CliqueEdge;
use super::{
    BoundChange, BoundSide, DomainBox, DomainReason, DomainRecord, DomainRow, HighsRandom,
    LayerCut, MipRowPrefix, ModelDomain, PropagationOptions, SweepOptions,
};
use std::collections::BTreeMap;

mod enumeration;
pub use enumeration::BinaryRowEnumeration;

#[derive(Debug)]
pub struct MipProbeSide {
    pub value: bool,
    pub infeasible: bool,
    pub records: Vec<DomainRecord>,
    pub safe_end: Option<usize>,
}

#[derive(Clone, Copy, Debug)]
pub(super) struct ProbeWork {
    pub contingent: usize,
    pub probes: usize,
    pub deleted: usize,
}

impl Default for ProbeWork {
    fn default() -> Self {
        Self {
            contingent: 1000,
            probes: 0,
            deleted: 0,
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub struct MipProbeStop {
    pub probes: usize,
    pub contingent: usize,
    pub reductions: usize,
    pub early: bool,
    pub queries: i64,
    pub query_limit: i64,
    pub failures: i64,
    pub candidates: usize,
}

#[derive(Debug)]
pub struct MipProbingDecision {
    pub column: usize,
    pub sides: Vec<MipProbeSide>,
    pub global_changes: Vec<BoundChange>,
}

pub struct MipProbing {
    domain: ModelDomain,
    general_substitutions: Vec<ProbeSubstitution>,
    clique_substitutions: Vec<ProbeSubstitution>,
    general_substituted: Vec<bool>,
    probed: Vec<usize>,
    work: ProbeWork,
    queries: i64,
    stop: Option<MipProbeStop>,
    enumeration_rows: Vec<usize>,
}

/// Parent inferences in the child input's column coordinates.
#[derive(Default)]
pub struct ChildInferences {
    pub edges: Vec<[(usize, bool); 2]>,
    pub implications: Vec<(usize, bool, BoundChange)>,
}

#[derive(Clone, Copy)]
pub(super) struct ProbeSubstitution {
    pub column: usize,
    pub related: usize,
    pub scale: f64,
    pub constant: f64,
}

impl MipRowPrefix {
    pub fn model_domain(&self, integral: &[bool], options: SweepOptions) -> ModelDomain {
        self.model_domain_with_inferences(integral, options, &ChildInferences::default(), true)
    }

    fn model_domain_with_inferences(
        &self,
        integral: &[bool],
        options: SweepOptions,
        inherited: &ChildInferences,
        extract_edges: bool,
    ) -> ModelDomain {
        let model = &self.state;
        let lp = model.reduced.as_ref().expect("active MIP");
        let columns = model
            .columns
            .iter()
            .enumerate()
            .map(|(j, &original)| DomainBox {
                lower: lp.column_lower[j],
                upper: lp.column_upper[j],
                integral: integral[original],
            })
            .collect();
        let mut entries = vec![Vec::new(); lp.matrix.rows];
        for j in 0..lp.matrix.columns {
            for p in lp.matrix.start[j]..lp.matrix.start[j + 1] {
                entries[lp.matrix.index[p]].push((j, lp.matrix.value[p]));
            }
        }
        let rows = entries
            .into_iter()
            .enumerate()
            .map(|(i, entries)| DomainRow {
                lower: lp.row_lower[i],
                upper: lp.row_upper[i],
                entries,
            })
            .collect();
        let mut domain = ModelDomain::new(
            columns,
            rows,
            PropagationOptions {
                feasibility: options.primal_tolerance,
                epsilon: options.small_matrix_value,
            },
        );
        domain.configure_probing(&lp.matrix);
        if !inherited.edges.is_empty() || !inherited.implications.is_empty() {
            let transformed: std::collections::BTreeSet<_> = model
                .reductions
                .iter()
                .filter_map(|edit| {
                    if let super::SweepReduction::LinearTransform { column, .. } = edit {
                        Some(*column)
                    } else {
                        None
                    }
                })
                .collect();
            let map_column = |original| {
                if transformed.contains(&original) {
                    None
                } else {
                    model.columns.binary_search(&original).ok()
                }
            };
            for &[(left, lv), (right, rv)] in &inherited.edges {
                if let (Some(left), Some(right)) = (map_column(left), map_column(right)) {
                    if domain.binary(left) && domain.binary(right) {
                        domain.add_binary_edge((left, lv), (right, rv));
                    }
                }
            }
            for &(from, value, mut change) in &inherited.implications {
                if let (Some(from), Some(to)) = (map_column(from), map_column(change.column)) {
                    if domain.binary(from) {
                        change.column = to;
                        domain.add_conditional_bound(from, value, change);
                    }
                }
            }
        }
        if extract_edges {
            for [a, b] in self.initial_clique_edges(integral, options) {
                if inherited.edges.is_empty() || !domain.has_binary_edge(a, b) {
                    domain.add_binary_edge(a, b);
                }
            }
        }
        for (from, value, change) in self.probed_bounds() {
            if domain.binary(from) {
                domain.add_conditional_bound(from, value, change);
            }
        }
        domain.propagate();
        domain
    }
}

impl MipProbing {
    pub fn new(prefix: &MipRowPrefix, integral: &[bool], options: SweepOptions) -> Self {
        let mut probing = Self::for_search(prefix, integral, options);
        let lp = prefix.state.reduced.as_ref().expect("active MIP");
        probing.domain.enable_dual_fix_probing(&lp.cost);
        probing
    }

    pub fn for_search(prefix: &MipRowPrefix, integral: &[bool], options: SweepOptions) -> Self {
        Self::for_child(prefix, integral, options, &ChildInferences::default())
    }

    pub fn for_child(
        prefix: &MipRowPrefix,
        integral: &[bool],
        options: SweepOptions,
        inherited: &ChildInferences,
    ) -> Self {
        let domain = prefix.model_domain_with_inferences(integral, options, inherited, true);
        Self::from_domain(prefix, domain)
    }

    fn from_domain(prefix: &MipRowPrefix, domain: ModelDomain) -> Self {
        let columns = domain.columns.len();
        Self {
            domain,
            general_substitutions: Vec::new(),
            clique_substitutions: Vec::new(),
            general_substituted: vec![false; columns],
            probed: Vec::new(),
            work: prefix.probe_work,
            queries: 0,
            stop: None,
            enumeration_rows: Vec::new(),
        }
    }

    pub fn order(&self, prefix: &MipRowPrefix, seed: u32) -> Vec<(usize, usize, usize, u32)> {
        let mut random = HighsRandom::seed(seed);
        let mut order = Vec::new();
        for (column, &original) in prefix.state.columns.iter().enumerate() {
            if self.domain.binary(column) {
                let down = self.domain.binary_degree(column, false);
                let up = self.domain.binary_degree(column, true);
                order.push((
                    original,
                    down.saturating_mul(up).min(5000) / (1 + prefix.past_probes(original)),
                    (down + up).min(100),
                    random.integer(),
                ));
            }
        }
        order.sort_unstable_by_key(|&(column, product, count, draw)| {
            (
                std::cmp::Reverse(product),
                std::cmp::Reverse(count),
                draw,
                column,
            )
        });
        order
    }

    pub fn run(
        self,
        seed: u32,
        prefix: &MipRowPrefix,
        options: SweepOptions,
        observe: impl FnMut(&MipProbingDecision) -> bool,
    ) -> Self {
        self.run_with_budget(seed, prefix, options, false, observe)
    }

    pub fn run_child(self, seed: u32, prefix: &MipRowPrefix, options: SweepOptions) -> Self {
        self.run_with_budget(seed, prefix, options, true, |_| true)
    }

    fn run_with_budget(
        mut self,
        seed: u32,
        prefix: &MipRowPrefix,
        options: SweepOptions,
        child: bool,
        mut observe: impl FnMut(&MipProbingDecision) -> bool,
    ) -> Self {
        let candidates = self.order(prefix, seed);
        let lp = prefix.state.reduced.as_ref().expect("active MIP");
        let nonzeros = lp.matrix.value.len();
        let start_cliques = self.domain.clique_count();
        let start_implications = self.domain.conditional_count();
        let mut changed_columns = self.domain.changed_columns.len();
        let mut deleted = self
            .domain
            .changed_columns
            .iter()
            .filter(|&&column| {
                let bound = self.domain.columns[column];
                bound.lower == bound.upper
            })
            .count();
        let deleted_start = self.work.deleted + deleted;
        let shape_limit = (lp.matrix.rows + lp.matrix.columns) / 20;
        let new_entries = 1_000_000.max(2 * nonzeros);
        let query_floor = if child { 0 } else { 100_000 };
        let mut splay = self.queries + query_floor.max(10 * nonzeros as i64);
        let mut failures = 0;
        let mut reductions = 0;
        let mut early = false;
        for &(original, _, _, _) in &candidates {
            if self.domain.conflict.is_some() {
                break;
            }
            let column = prefix
                .state
                .columns
                .binary_search(&original)
                .expect("active column");
            let bound = self.domain.columns[column];
            if bound.lower == bound.upper || self.domain.resolve_binary((column, true)).0 != column
            {
                continue;
            }
            let limit_tightened = self.probed.len() >= 2500;
            let reduction_limit = if limit_tightened {
                1000.min(shape_limit)
            } else {
                1000.max(shape_limit)
            };
            early = reductions > reduction_limit;
            let cliques = self.domain.clique_count();
            if early
                || 2 * cliques >= 2_000_000 + 10 * nonzeros
                || cliques.saturating_sub(start_cliques) > new_entries
                || self
                    .domain
                    .conditional_count()
                    .saturating_sub(start_implications)
                    > new_entries
                || self.queries > splay
                || self.work.probes > self.work.contingent
            {
                break;
            }
            self.probed.push(column);
            self.work.probes += 1;
            let (decision, bound_changes) =
                self.probe_candidate(column, original, options.primal_tolerance, true);
            self.work.contingent += bound_changes;
            deleted += self.domain.changed_columns[changed_columns..]
                .iter()
                .filter(|&&column| {
                    let bound = self.domain.columns[column];
                    bound.lower == bound.upper
                })
                .count();
            changed_columns = self.domain.changed_columns.len();
            let new_reductions = self.work.deleted + deleted - deleted_start
                + self.general_substitutions.len()
                + self.clique_substitutions.len();
            let new_cliques = self.domain.clique_count().saturating_sub(cliques) as i64;
            if new_reductions > reductions {
                self.work.contingent += reductions;
                if !child {
                    splay += 100 * (new_reductions + deleted_start) as i64 + 1000 * new_cliques;
                }
                reductions = new_reductions;
                failures = 0;
            } else if child || new_cliques == 0 {
                splay -= if limit_tightened { 250 } else { 100 } * failures;
                failures += 1;
            } else {
                splay += 1000 * new_cliques;
                failures = 0;
            }
            if !observe(&decision) {
                break;
            }
        }
        self.work.deleted += deleted;
        self.stop = Some(MipProbeStop {
            probes: self.probed.len(),
            contingent: self.work.contingent,
            reductions,
            early,
            queries: self.queries,
            query_limit: splay,
            failures,
            candidates: candidates.len(),
        });
        self
    }

    fn probe_candidate(
        &mut self,
        column: usize,
        original: usize,
        tolerance: f64,
        dual_fix: bool,
    ) -> (MipProbingDecision, usize) {
        let start = self.domain.changes.len();
        let mut sides = Vec::new();
        let mut implications = Vec::new();
        let mut tentative = Vec::new();
        let mut reductions = 0;
        for value in [true, false] {
            self.domain.propagate();
            if self.domain.conflict.is_some() || !self.domain.binary(column) {
                break;
            }
            let (infeasible, records, safe_end) = self.domain.probe_binary(column, value);
            if infeasible {
                self.exclude_literal((column, value));
            } else {
                if dual_fix {
                    tentative.push(
                        records
                            .iter()
                            .filter_map(|record| {
                                let change = record.change;
                                self.domain
                                    .binary(change.column)
                                    .then_some((change.column, change.side == BoundSide::Lower))
                            })
                            .collect::<Vec<_>>(),
                    );
                }
                implications.push(self.learn_side(
                    column,
                    value,
                    &records,
                    safe_end.unwrap_or(records.len()),
                ));
            }
            sides.push(MipProbeSide {
                value,
                infeasible,
                records,
                safe_end,
            });
            if infeasible
                || self.domain.conflict.is_some()
                || !self.domain.binary(column)
                || self.domain.resolve_binary((column, value)).0 != column
            {
                break;
            }
        }
        if let [up, down] = implications.as_slice() {
            if self.domain.resolve_binary((column, true)).0 == column {
                if dual_fix {
                    self.merge_tentative(column, &tentative[0], &tentative[1]);
                }
                reductions = self.merge_sides(column, up, down, tolerance);
            }
        }
        let decision = MipProbingDecision {
            column: original,
            sides,
            global_changes: self.domain.changes[start..]
                .iter()
                .map(|record| record.change)
                .collect(),
        };
        (decision, reductions)
    }

    pub fn domain(&self) -> &ModelDomain {
        &self.domain
    }

    pub fn domain_mut(&mut self) -> &mut ModelDomain {
        &mut self.domain
    }

    /// Separate the conditional bounds discovered by live fractional probing.
    pub fn separate_implied_bounds(
        &mut self,
        prefix: &MipRowPrefix,
        fractional: &[(usize, f64)],
        point: &[f64],
        options: SweepOptions,
        mut observe: impl FnMut(&MipProbingDecision),
    ) -> Vec<LayerCut> {
        let tolerance = options.primal_tolerance;
        let queries = self.queries;
        for &(column, _) in fractional {
            if self.domain.conflict.is_some() {
                return Vec::new();
            }
            if self.domain.binary(column)
                && self.domain.resolve_binary((column, true)).0 == column
                && !self.probed.contains(&column)
            {
                self.probed.push(column);
                let (decision, _) =
                    self.probe_candidate(column, prefix.state.columns[column], tolerance, false);
                observe(&decision);
            }
        }
        self.queries = queries;

        let mut cuts = Vec::new();
        for &(from, _) in fractional {
            if !self.domain.binary(from) {
                continue;
            }
            for active in [false, true] {
                let changes = self.domain.conditional_side(from, active);
                // The implication tree stores upper and lower information
                // together. Separation visits the upper inequality first.
                for group in changes.chunk_by(|a, b| a.column == b.column) {
                    for &change in group.iter().rev() {
                        let target = change.column;
                        let bounds = self.domain.columns[target];
                        let (sign, weak) = match change.side {
                            BoundSide::Upper => (1., bounds.upper),
                            BoundSide::Lower => (-1., bounds.lower),
                        };
                        let gain = sign * (weak - change.value);
                        if gain <= tolerance || !gain.is_finite() {
                            continue;
                        }
                        let (coefficient, rhs) = if active {
                            (gain, sign * weak)
                        } else {
                            (-gain, sign * change.value)
                        };
                        if sign * point[target] + coefficient * point[from] - rhs > tolerance {
                            cuts.push(LayerCut {
                                entries: vec![(target, sign), (from, coefficient)],
                                rhs,
                            });
                        }
                    }
                }
            }
        }
        cuts
    }

    pub fn stop(&self) -> MipProbeStop {
        self.stop.expect("completed pass")
    }

    pub fn neighbourhood_queries(&self) -> usize {
        self.queries as usize
    }

    pub fn record_clique_search_work(&mut self, queries: usize) {
        self.queries += queries as i64;
    }

    /// Derive binary cliques from an accepted global separator cut.
    pub fn extract_cut_cliques(&mut self, cut: &LayerCut, tolerance: f64) {
        if cut.entries.len() > 100 {
            return;
        }
        let mut minimum = Compensated::new(0.);
        let mut binaries = Vec::new();
        for (i, &(j, a)) in cut.entries.iter().enumerate() {
            let bounds = self.domain.columns[j];
            let bound = if a > 0. { bounds.lower } else { bounds.upper };
            if !bound.is_finite() {
                return;
            }
            minimum.add_product(a, bound);
            if self.domain.binary(j) {
                binaries.push((a.abs(), i, (j, a > 0.)));
            }
        }
        if binaries.len() < 2 {
            return;
        }
        let minimum = minimum.value().min(cut.rhs);
        binaries.sort_unstable_by(|a, b| b.0.total_cmp(&a.0).then_with(|| b.1.cmp(&a.1)));
        if binaries[0].0 + binaries[1].0 <= cut.rhs - minimum + tolerance {
            return;
        }
        for k in (1..binaries.len()).rev() {
            let threshold = cut.rhs - minimum - binaries[k].0 + tolerance;
            let end = binaries[..k].partition_point(|&(a, _, _)| a > threshold);
            if end == 0 {
                continue;
            }
            let clique: Vec<_> = binaries[..end]
                .iter()
                .chain(&binaries[k..=k])
                .map(|&(_, _, literal)| self.domain.resolve_binary(literal))
                .collect();
            self.learn_cut_clique(&clique);
            if end == k || self.domain.conflict.is_some() {
                break;
            }
        }
    }

    fn learn_cut_clique(&mut self, clique: &[(usize, bool)]) {
        if let Some(&(fixed, value)) = clique.iter().find(|&&(j, value)| {
            let bound = self.domain.columns[j];
            bound.lower == bound.upper && bound.lower == f64::from(u8::from(value))
        }) {
            for &literal in clique {
                if literal != (fixed, value) {
                    self.exclude_literal(literal);
                }
            }
            return;
        }
        let mut new_edges = Vec::new();
        for (i, &a) in clique.iter().enumerate() {
            if !self.domain.binary(a.0) {
                continue;
            }
            let unlinked = self.domain.binary_degree(a.0, a.1) == 0
                && self.domain.binary_degree(a.0, !a.1) == 0;
            for &b in &clique[i + 1..] {
                if self.domain.binary(b.0) && (unlinked || !self.common_edge(a, b)) {
                    if !unlinked && self.process_new_edge(a, b) {
                        for (j, &literal) in clique.iter().enumerate() {
                            if i != j && literal != b {
                                self.exclude_literal(literal);
                            }
                        }
                        return;
                    }
                    new_edges.push((a, b));
                }
            }
        }
        for (a, b) in new_edges {
            if self.domain.binary(a.0) && self.domain.binary(b.0) && a.0 != b.0 {
                self.domain.add_binary_edge(a, b);
            }
        }
    }

    pub(super) fn work(&self) -> ProbeWork {
        self.work
    }

    pub(super) fn probed(&self) -> impl Iterator<Item = usize> + '_ {
        self.probed.iter().copied()
    }

    pub(super) fn conditional_bounds(
        &self,
    ) -> impl Iterator<Item = (usize, bool, BoundChange)> + '_ {
        self.domain.conditional_bounds()
    }

    pub(super) fn boxes(&self) -> &[DomainBox] {
        &self.domain.columns
    }

    pub(super) fn infeasible(&self) -> bool {
        self.domain.conflict.is_some()
    }

    pub(super) fn substitutions(&self) -> impl Iterator<Item = ProbeSubstitution> + '_ {
        self.general_substitutions
            .iter()
            .chain(&self.clique_substitutions)
            .copied()
    }

    pub fn inherited_clique_substitutions(
        &self,
    ) -> impl Iterator<Item = (usize, usize, f64, f64)> + '_ {
        self.clique_substitutions
            .iter()
            .map(|entry| (entry.column, entry.related, entry.scale, entry.constant))
    }

    /// Limit the inherited pair table to variables still binary in the child
    /// input box. The child's presolver maps the surviving columns again.
    pub fn child_inferences(&self, child: &ModelDomain) -> ChildInferences {
        ChildInferences {
            edges: self
                .edges()
                .filter(|[a, b]| child.binary(a.0) && child.binary(b.0))
                .collect(),
            implications: self
                .conditional_bounds()
                .filter(|&(from, _, _)| child.binary(from))
                .collect(),
        }
    }

    pub(super) fn edges(&self) -> impl Iterator<Item = CliqueEdge> + '_ {
        self.domain.clique_edges()
    }

    fn exclude_literal(&mut self, (column, value): (usize, bool)) {
        self.domain.change_bound(
            BoundChange {
                column,
                side: if value {
                    BoundSide::Upper
                } else {
                    BoundSide::Lower
                },
                value: f64::from(u8::from(!value)),
            },
            DomainReason::Unspecified,
        );
        if self.domain.conflict.is_none() {
            self.domain.detach_binary_column(column, !value);
            let changed = self.domain.changes.len();
            self.domain.propagate();
            let fixed: Vec<_> = self.domain.changes[changed..]
                .iter()
                .filter_map(|record| {
                    let column = record.change.column;
                    let bound = self.domain.columns[column];
                    (bound.lower == bound.upper && (bound.lower == 0. || bound.lower == 1.))
                        .then_some((column, bound.lower == 1.))
                })
                .collect();
            for (column, value) in fixed {
                self.domain.detach_binary_column(column, value);
            }
        }
    }

    fn learn_side(
        &mut self,
        column: usize,
        value: bool,
        records: &[DomainRecord],
        safe_end: usize,
    ) -> Vec<BoundChange> {
        let mut bounds: Vec<_> = records[..safe_end]
            .iter()
            .filter_map(|record| {
                (record.reason != DomainReason::Clique(column, value)).then_some(record.change)
            })
            .collect();
        let mut first = 0;
        let mut last = bounds.len();
        while first < last {
            if !self.domain.binary(bounds[first].column) {
                first += 1;
                continue;
            }
            last -= 1;
            if !self.domain.binary(bounds[last].column) {
                bounds.swap(first, last);
                first += 1;
            }
        }
        let (general, binary) = bounds.split_at(first);
        for &change in binary {
            self.learn_edge(
                (column, value),
                (change.column, change.side == BoundSide::Upper),
            );
            if self.domain.conflict.is_some() || !self.domain.binary(column) {
                return Vec::new();
            }
        }
        for &change in general {
            self.domain.add_conditional_bound(column, value, change);
        }
        bounds.truncate(first);
        bounds.extend(records[safe_end..].iter().filter_map(|record| {
            let change = record.change;
            (!self.domain.binary(change.column)
                && record.reason != DomainReason::Clique(column, value))
            .then_some(change)
        }));
        bounds
    }

    fn learn_edge(&mut self, a: (usize, bool), b: (usize, bool)) {
        let a = self.domain.resolve_binary(a);
        let b = self.domain.resolve_binary(b);
        if a.0 == b.0 {
            if a.1 == b.1 {
                self.exclude_literal(a);
            }
        } else if !self.domain.binary(a.0) {
            if self.domain.columns[a.0].lower == f64::from(u8::from(a.1)) {
                self.exclude_literal(b);
            }
        } else if !self.domain.binary(b.0) {
            if self.domain.columns[b.0].lower == f64::from(u8::from(b.1)) {
                self.exclude_literal(a);
            }
        } else {
            let unlinked = self.domain.binary_degree(a.0, a.1) == 0
                && self.domain.binary_degree(a.0, !a.1) == 0;
            if (unlinked || (!self.common_edge(a, b) && !self.process_new_edge(a, b)))
                && self.domain.binary(a.0)
                && self.domain.binary(b.0)
            {
                self.domain.add_binary_edge(a, b);
            }
        }
    }

    fn process_new_edge(&mut self, a: (usize, bool), b: (usize, bool)) -> bool {
        if a.0 == b.0 {
            if a.1 == b.1 {
                self.exclude_literal(a);
            }
            return a.1 != b.1;
        }
        let not_a = (a.0, !a.1);
        let not_b = (b.0, !b.1);
        if self.common_edge(not_a, b) {
            self.exclude_literal(b);
        } else if self.common_edge(a, not_b) {
            self.exclude_literal(a);
        } else if self.common_edge(not_a, not_b) {
            self.queries += 1 + self.domain.detach_binary_edge(not_a, not_b) as i64;
            let column = a.0.max(b.0);
            let related = a.0.min(b.0);
            let invert = a.1 == b.1;
            self.domain.alias_binary(column, related, invert);
            let (scale, constant) = if invert { (-1., 1.) } else { (1., 0.) };
            self.clique_substitutions.push(ProbeSubstitution {
                column,
                related,
                scale,
                constant,
            });
            return true;
        }
        false
    }

    fn common_edge(&mut self, a: (usize, bool), b: (usize, bool)) -> bool {
        if a.0 == b.0 {
            return false;
        }
        self.queries += 1;
        self.domain.has_binary_edge(a, b)
    }

    fn merge_tentative(&mut self, probed: usize, up: &[(usize, bool)], down: &[(usize, bool)]) {
        let down: BTreeMap<_, _> = down.iter().rev().copied().collect();
        for &(column, up_value) in up {
            let Some(&down_value) = down.get(&column) else {
                continue;
            };
            if !self.domain.binary(column) || self.general_substituted[column] {
                continue;
            }
            if up_value == down_value {
                self.domain.change_bound(
                    BoundChange {
                        column,
                        side: if up_value {
                            BoundSide::Lower
                        } else {
                            BoundSide::Upper
                        },
                        value: f64::from(u8::from(up_value)),
                    },
                    DomainReason::Unspecified,
                );
            } else {
                self.learn_edge((probed, true), (column, !up_value));
                self.learn_edge((probed, false), (column, !down_value));
            }
            if self.domain.conflict.is_some() {
                break;
            }
        }
    }

    fn merge_sides(
        &mut self,
        related: usize,
        up: &[BoundChange],
        down: &[BoundChange],
        tolerance: f64,
    ) -> usize {
        let mut reductions = 0;
        let bounds = |changes: &[BoundChange]| {
            let mut bounds = BTreeMap::new();
            for change in changes {
                let domain = self.domain.columns[change.column];
                let [lower, upper] = bounds
                    .entry(change.column)
                    .or_insert([domain.lower, domain.upper]);
                match change.side {
                    BoundSide::Lower => *lower = lower.max(change.value),
                    BoundSide::Upper => *upper = upper.min(change.value),
                }
            }
            bounds
        };
        let up = bounds(up);
        let down = bounds(down);
        for (column, [up_lower, up_upper]) in up {
            let domain = self.domain.columns[column];
            if self.general_substituted[column] || domain.lower == domain.upper {
                continue;
            }
            let Some(&[down_lower, down_upper]) = down.get(&column) else {
                continue;
            };
            if up_lower == up_upper
                && down_lower == down_upper
                && (up_lower - down_lower).abs() > tolerance
            {
                self.general_substitutions.push(ProbeSubstitution {
                    column,
                    related,
                    scale: up_lower - down_lower,
                    constant: down_lower,
                });
                self.general_substituted[column] = true;
                reductions += 1;
                continue;
            }
            for (side, value, tightened) in [
                (
                    BoundSide::Lower,
                    up_lower.min(down_lower),
                    up_lower.min(down_lower) > domain.lower,
                ),
                (
                    BoundSide::Upper,
                    up_upper.max(down_upper),
                    up_upper.max(down_upper) < domain.upper,
                ),
            ] {
                if tightened {
                    reductions += 1;
                    self.domain.change_bound(
                        BoundChange {
                            column,
                            side,
                            value,
                        },
                        DomainReason::Unspecified,
                    );
                    if self.domain.conflict.is_some() {
                        return reductions;
                    }
                }
            }
        }
        reductions
    }
}
