// LP initial sweep and undo records ported from HPresolveInitialSweep,
// HPresolveUtils and HighsPostsolveStack in HiGHS 1.16.0. See LICENSE-HiGHS.
use super::highs_hash::normalized_hash;
use super::mip_presolve::MipRowWorklist;
use super::{HiGhsLp, Orientation, SparseMatrix, compensated::Compensated};
use lp_ip_craft::Sense;
use std::collections::HashMap;

mod row_splay;
use row_splay::RowSplay;

#[derive(Clone, Copy, Debug)]
pub struct SweepOptions {
    pub primal_tolerance: f64,
    pub dual_tolerance: f64,
    pub small_matrix_value: f64,
}

impl Default for SweepOptions {
    fn default() -> Self {
        Self {
            primal_tolerance: 1e-7,
            dual_tolerance: 1e-7,
            small_matrix_value: 1e-9,
        }
    }
}

#[derive(Clone, Debug)]
pub enum SweepReduction {
    LinearTransform {
        column: usize,
        scale: f64,
        constant: f64,
    },
    AffineSubstitution {
        eliminated: usize,
        retained: usize,
        scale: f64,
        constant: f64,
    },
    Fixed {
        column: usize,
        value: f64,
        cost: f64,
        coefficients: Vec<(usize, f64)>,
        status: Option<u8>,
    },
    RedundantRow {
        row: usize,
    },
    Singleton {
        row: usize,
        column: usize,
        coefficient: f64,
        lower: bool,
        upper: bool,
        bounds: [f64; 2],
    },
    ZeroCostSingleton {
        row: usize,
        column: usize,
        coefficient: f64,
        column_bounds: (f64, f64),
        original_sides: (f64, f64),
        projected_sides: (f64, f64),
        row_entries: Vec<(usize, f64)>,
    },
    FreeSingleton {
        row: usize,
        column: usize,
        side: SubstitutionSide,
        rhs: f64,
        coefficient: f64,
        cost: f64,
        row_entries: Vec<(usize, f64)>,
    },
    Doubleton {
        row: usize,
        eliminated: usize,
        retained: usize,
        decision: DoubletonDecision,
        rhs: f64,
        cost: f64,
        column_entries: Vec<(usize, f64)>,
    },
    ImpliedEquation {
        row: usize,
        at_lower: bool,
        row_entries: Vec<(usize, f64)>,
    },
    ParallelRow {
        retained: usize,
        removed: usize,
        scale: f64,
        lower_tightened: bool,
        upper_tightened: bool,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SubstitutionSide {
    Lower,
    Upper,
    Equality,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SweepStatus {
    Complete,
    Infeasible,
    DualInfeasible,
}

#[derive(Clone, Debug)]
pub struct SweepResult {
    pub status: SweepStatus,
    pub reductions: Vec<SweepReduction>,
    pub columns: Vec<usize>,
    pub rows: Vec<usize>,
    pub reduced: Option<HiGhsLp>,
    matrix_order: Option<MatrixOrder>,
    row_splay: Option<RowSplay>,
}

#[derive(Clone, Debug)]
struct MatrixOrder {
    // CSC export scans storage slots, while substitutions visit the column's
    // linked list with the most recent insertion first.
    positions: HashMap<(usize, usize), (usize, usize)>,
    next_insertion: usize,
    free_slots: Vec<usize>,
}

impl MatrixOrder {
    fn new(matrix: &SparseMatrix, rows: &[usize], columns: &[usize]) -> Self {
        let mut positions = HashMap::with_capacity(matrix.index.len());
        for (j, &column) in columns.iter().enumerate() {
            for p in matrix.start[j]..matrix.start[j + 1] {
                positions.insert((rows[matrix.index[p]], column), (p, p));
            }
        }
        Self {
            positions,
            next_insertion: matrix.index.len(),
            free_slots: Vec::new(),
        }
    }
}

#[derive(Debug)]
pub struct SweepSolution {
    pub point: Vec<f64>,
    pub reduced_cost: Vec<f64>,
    pub prices: Vec<f64>,
    pub column_basis: Vec<u8>,
    pub row_basis: Vec<u8>,
}

/// An entry in the HPresolve splay-tree row, in root/child order.
#[derive(Clone, Copy, Debug)]
pub struct DoubletonColumn {
    pub index: usize,
    pub count: usize,
    pub coefficient: f64,
    pub lower: f64,
    pub upper: f64,
}

#[derive(Clone, Copy, Debug)]
pub struct DoubletonDecision {
    pub eliminated: DoubletonColumn,
    pub retained: DoubletonColumn,
    pub lower: f64,
    pub upper: f64,
    pub lower_tightened: bool,
    pub upper_tightened: bool,
    pub constant: f64,
    pub multiplier: f64,
}

/// Select and parameterise a continuous doubleton equation reduction.
pub fn doubleton_decision(
    root: DoubletonColumn,
    child: DoubletonColumn,
    rhs: f64,
    primal_tolerance: f64,
) -> DoubletonDecision {
    let a = root.coefficient.abs();
    let b = child.coefficient.abs();
    let use_root = if root.count == 1 {
        true
    } else if child.count == 1 {
        false
    } else if root.count != child.count && a.max(b) <= 2. * a.min(b) {
        root.count < child.count
    } else {
        a > b
    };
    let (eliminated, retained) = if use_root {
        (root, child)
    } else {
        (child, root)
    };
    doubleton_projection(eliminated, retained, rhs, primal_tolerance)
}

fn doubleton_projection(
    eliminated: DoubletonColumn,
    retained: DoubletonColumn,
    rhs: f64,
    primal_tolerance: f64,
) -> DoubletonDecision {
    let a = eliminated.coefficient;
    let b = retained.coefficient;
    let opposite_sign = a.is_sign_negative() != b.is_sign_negative();
    let (infer_lo, infer_hi) = if opposite_sign {
        (eliminated.lower, eliminated.upper)
    } else {
        (eliminated.upper, eliminated.lower)
    };
    let imply = |bound: f64, infinity: f64| {
        if bound.is_infinite() {
            infinity
        } else {
            let mut numerator = Compensated::new(rhs);
            numerator.add(-(a * bound));
            numerator.divide(b).value()
        }
    };
    let proposed_lower = imply(infer_lo, f64::NEG_INFINITY);
    let proposed_upper = imply(infer_hi, f64::INFINITY);
    let lower_tightened = proposed_lower > retained.lower + primal_tolerance;
    let upper_tightened = proposed_upper < retained.upper - primal_tolerance;
    DoubletonDecision {
        eliminated,
        retained,
        lower: if lower_tightened {
            proposed_lower
        } else {
            retained.lower
        },
        upper: if upper_tightened {
            proposed_upper
        } else {
            retained.upper
        },
        lower_tightened,
        upper_tightened,
        constant: rhs / a,
        multiplier: -b / a,
    }
}

pub fn zero_cost_projection(
    coefficient: f64,
    (lower, upper): (f64, f64),
    (row_lower, row_upper): (f64, f64),
) -> (f64, f64) {
    let a = coefficient * lower;
    let b = coefficient * upper;
    (row_lower - a.max(b), row_upper - a.min(b))
}

const LOWER: u8 = 0;
const BASIC: u8 = 1;
const UPPER: u8 = 2;
const NONBASIC: u8 = 4;

pub(super) fn singleton_bounds(
    value: f64,
    (row_lower, row_upper): (f64, f64),
    (lo, hi): (f64, f64),
    tolerance: f64,
    max_column: f64,
    integral: bool,
) -> Result<Option<(f64, f64, bool, bool)>, SweepStatus> {
    let (activity_lower, activity_upper, row_l, row_u) = if value > 0. {
        (lo * value, hi * value, row_lower, row_upper)
    } else {
        (hi * value, lo * value, row_upper, row_lower)
    };
    if activity_upper <= row_upper + tolerance && activity_lower >= row_lower - tolerance {
        return Ok(None);
    }
    let implied_lower = row_l / value;
    let implied_upper = row_u / value;
    let bound_tol = (tolerance / value.abs().max(1.)).max(f64::EPSILON);
    let mut lower = implied_lower > lo + bound_tol;
    let mut upper = implied_upper < hi - bound_tol;
    let mut lb = if !lower {
        lo
    } else if integral {
        (implied_lower - bound_tol).ceil()
    } else {
        implied_lower
    };
    let mut ub = if !upper {
        hi
    } else if integral {
        (implied_upper + bound_tol).floor()
    } else {
        implied_upper
    };
    if ub <= lb + tolerance {
        if ub < lb - tolerance {
            return Err(SweepStatus::Infeasible);
        }
        if ub < lb || (ub > lb && (ub - lb) * value.abs().max(max_column) <= tolerance) {
            if lower && upper {
                ub = 0.5 * (ub + lb);
                lb = ub;
                lower = lb > lo;
                upper = ub < hi;
            } else if lower {
                lb = ub;
                lower = lb > lo;
            } else {
                ub = lb;
                upper = ub < hi;
            }
        }
    }
    Ok(Some((lb, ub, lower, upper)))
}

fn empty_column(
    mut cost: f64,
    lo: f64,
    hi: f64,
    tolerance: f64,
) -> Result<(f64, f64), SweepStatus> {
    if (cost > 0. && lo == f64::NEG_INFINITY) || (cost < 0. && hi == f64::INFINITY) {
        if cost.abs() > tolerance {
            return Err(SweepStatus::DualInfeasible);
        }
        cost = 0.;
    }
    let fixed = if cost > 0. {
        lo
    } else if cost < 0. || hi.abs() < lo.abs() {
        hi
    } else if lo != f64::NEG_INFINITY {
        lo
    } else {
        0.
    };
    Ok((cost, fixed))
}

fn mip_empty_fix(lp: &HiGhsLp, column: usize, options: SweepOptions) -> Option<(f64, u8)> {
    let lo = lp.column_lower[column];
    let hi = lp.column_upper[column];
    let (cost, value) = empty_column(lp.cost[column], lo, hi, options.dual_tolerance).ok()?;
    let status = if cost < 0. || (cost == 0. && hi.abs() < lo.abs()) {
        UPPER
    } else if lo.is_finite() {
        LOWER
    } else {
        NONBASIC
    };
    Some((value, status))
}

pub fn initial_sweep(lp: &HiGhsLp, options: SweepOptions) -> SweepResult {
    let mut output = SweepResult {
        status: SweepStatus::Complete,
        reductions: Vec::new(),
        columns: Vec::new(),
        rows: Vec::new(),
        reduced: None,
        matrix_order: None,
        row_splay: None,
    };
    if let Err(status) = sweep(lp, options, &mut output) {
        output.status = status;
    }
    output
}

fn sweep(lp: &HiGhsLp, options: SweepOptions, result: &mut SweepResult) -> Result<(), SweepStatus> {
    if lp
        .column_lower
        .iter()
        .zip(&lp.column_upper)
        .any(|(l, u)| l > u)
        || lp.row_lower.iter().zip(&lp.row_upper).any(|(l, u)| l > u)
    {
        return Err(SweepStatus::Infeasible);
    }
    let mut matrix = lp.matrix.clone();
    matrix.set_orientation(Orientation::Columnwise);
    let n = matrix.columns;
    let m = matrix.rows;
    let mut coefficients = vec![Vec::new(); m];
    let mut implied_lower = vec![Compensated::new(0.); m];
    let mut implied_upper = vec![Compensated::new(0.); m];
    let mut lower = lp.column_lower.clone();
    let mut upper = lp.column_upper.clone();
    let mut row_lower = lp.row_lower.clone();
    let mut row_upper = lp.row_upper.clone();
    let (cost, mut offset) = if lp.sense == Sense::Maximize {
        (lp.cost.iter().map(|&x| -x).collect::<Vec<_>>(), -lp.offset)
    } else {
        (lp.cost.clone(), lp.offset)
    };
    let t = options.primal_tolerance;
    let mut max_abs = vec![0_f64; n];
    for j in 0..n {
        let entries = matrix.start[j]..matrix.start[j + 1];
        max_abs[j] = matrix.value[entries.clone()]
            .iter()
            .map(|x| x.abs())
            .fold(0., f64::max);
        let span = upper[j] - lower[j];
        let fixed = span <= t && (span <= options.small_matrix_value || max_abs[j] * span <= t);
        if entries.is_empty() || fixed {
            let (col_cost, value) = if entries.is_empty() {
                empty_column(cost[j], lower[j], upper[j], options.dual_tolerance)?
            } else {
                if !lower[j].is_finite() {
                    return Err(SweepStatus::DualInfeasible);
                }
                (cost[j], lower[j])
            };
            let mut affected = Vec::with_capacity(entries.len());
            for p in entries {
                let r = matrix.index[p];
                let a = matrix.value[p];
                affected.push((r, a));
                if row_lower[r].is_finite() {
                    row_lower[r] -= a * value;
                }
                if row_upper[r].is_finite() {
                    row_upper[r] -= a * value;
                }
            }
            offset += col_cost * value;
            result.reductions.push(SweepReduction::Fixed {
                column: j,
                value,
                cost: col_cost,
                coefficients: affected,
                status: None,
            });
            continue;
        }
        result.columns.push(j);
        for p in entries {
            let r = matrix.index[p];
            let a = matrix.value[p];
            coefficients[r].push((j, a));
            let (l, u) = if a > 0. {
                (lower[j], upper[j])
            } else {
                (upper[j], lower[j])
            };
            if !l.is_finite() {
                implied_lower[r] = Compensated::new(f64::NEG_INFINITY);
            } else if implied_lower[r].value() > f64::NEG_INFINITY {
                implied_lower[r].add_product(a, l);
            }
            if !u.is_finite() {
                implied_upper[r] = Compensated::new(f64::INFINITY);
            } else if implied_upper[r].value() < f64::INFINITY {
                implied_upper[r].add_product(a, u);
            }
        }
    }
    let mut new_rows = vec![None; m];
    let mut removed_multi_row = false;
    for r in 0..m {
        let reduction = match coefficients[r].as_slice() {
            [] => {
                if row_upper[r] < -t || row_lower[r] > t {
                    return Err(SweepStatus::Infeasible);
                }
                Some(SweepReduction::RedundantRow { row: r })
            }
            &[(j, a)] => {
                match singleton_bounds(
                    a,
                    (row_lower[r], row_upper[r]),
                    (lower[j], upper[j]),
                    t,
                    max_abs[j],
                    false,
                )? {
                    Some((lb, ub, lo, hi)) => {
                        lower[j] = lb;
                        upper[j] = ub;
                        Some(SweepReduction::Singleton {
                            row: r,
                            column: j,
                            coefficient: a,
                            lower: lo,
                            upper: hi,
                            bounds: [lb, ub],
                        })
                    }
                    None => Some(SweepReduction::RedundantRow { row: r }),
                }
            }
            _ if implied_lower[r].value() >= row_lower[r] - t
                && implied_upper[r].value() <= row_upper[r] + t =>
            {
                removed_multi_row = true;
                Some(SweepReduction::RedundantRow { row: r })
            }
            _ => None,
        };
        if let Some(reduction) = reduction {
            result.reductions.push(reduction);
        } else {
            new_rows[r] = Some(result.rows.len());
            result.rows.push(r);
        }
    }

    let mut reduced = SparseMatrix {
        rows: result.rows.len(),
        columns: result.columns.len(),
        orientation: Orientation::Columnwise,
        start: vec![0],
        index: Vec::new(),
        value: Vec::new(),
    };
    for &j in &result.columns {
        for p in matrix.start[j]..matrix.start[j + 1] {
            if let Some(r) = new_rows[matrix.index[p]] {
                reduced.index.push(r);
                reduced.value.push(matrix.value[p]);
            }
        }
        reduced.start.push(reduced.index.len());
    }
    if removed_multi_row {
        reduced.set_orientation(Orientation::Rowwise);
        reduced.set_orientation(Orientation::Columnwise);
    }
    let column_values = |values: &[f64]| result.columns.iter().map(|&j| values[j]).collect();
    let row_values = |values: &[f64]| result.rows.iter().map(|&r| values[r]).collect();
    result.reduced = Some(HiGhsLp::new(
        reduced,
        Sense::Minimize,
        offset,
        column_values(&cost),
        [column_values(&lower), column_values(&upper)],
        [row_values(&row_lower), row_values(&row_upper)],
    ));
    Ok(())
}

impl SweepResult {
    pub(super) fn mip_presolve_start(mut lp: HiGhsLp, track_row_traversal: bool) -> Self {
        lp.matrix.set_orientation(Orientation::Columnwise);
        if lp.sense == Sense::Maximize {
            lp.sense = Sense::Minimize;
            lp.offset = -lp.offset;
            for cost in &mut lp.cost {
                *cost = -*cost;
            }
        }
        let rows = (0..lp.matrix.rows).collect();
        let columns = (0..lp.matrix.columns).collect();
        let row_splay = Some(RowSplay::from_csc(&lp.matrix, track_row_traversal));
        Self {
            status: SweepStatus::Complete,
            reductions: Vec::new(),
            columns,
            rows,
            reduced: Some(lp),
            matrix_order: None,
            row_splay,
        }
    }

    pub(super) fn substitute_integer_doubleton(
        &mut self,
        row_index: usize,
        integral: &[bool],
        options: SweepOptions,
        worklist: &mut MipRowWorklist,
    ) -> bool {
        let Some(lp) = &self.reduced else {
            return false;
        };
        let (lower, rhs) = (lp.row_lower[row_index], lp.row_upper[row_index]);
        if lower != rhs || !rhs.is_finite() {
            return false;
        }
        let matrix = &lp.matrix;
        let entries = self.mip_row_entries(row_index);
        let &[(j, a), (k, b)] = entries.as_slice() else {
            return false;
        };
        if !integral[self.columns[j]] || !integral[self.columns[k]] {
            return false;
        }
        let original_row = self.rows[row_index];
        let order = self
            .matrix_order
            .get_or_insert_with(|| MatrixOrder::new(matrix, &self.rows, &self.columns));
        let col = |index: usize, coefficient| DoubletonColumn {
            index,
            count: matrix.start[index + 1] - matrix.start[index],
            coefficient,
            lower: lp.column_lower[index],
            upper: lp.column_upper[index],
        };
        let (mut root, mut child) = (col(j, a), col(k, b));
        if order.positions[&(original_row, self.columns[root.index])].1
            < order.positions[&(original_row, self.columns[child.index])].1
        {
            std::mem::swap(&mut root, &mut child);
        }
        let tolerance = options.small_matrix_value;
        let absa = root.coefficient.abs();
        let absb = child.coefficient.abs();
        let (eliminated, mut retained) = if absa < absb - tolerance
            || ((absa - absb).abs() <= tolerance && root.count < child.count)
        {
            (root, child)
        } else {
            (child, root)
        };
        let pivot = eliminated.coefficient;
        let coefficient = (retained.coefficient / pivot).round() * pivot;
        let rounded_rhs = (rhs / pivot).round() * pivot;
        if (retained.coefficient - coefficient).abs() > tolerance
            || (rhs - rounded_rhs).abs() > options.primal_tolerance
        {
            return false;
        }
        retained.coefficient = coefficient;
        let rhs = rounded_rhs;
        let mut decision =
            doubleton_projection(eliminated, retained, rhs, options.primal_tolerance);
        decision.lower = (decision.lower - options.primal_tolerance).ceil();
        decision.upper = (decision.upper + options.primal_tolerance).floor();
        if decision.lower > decision.upper {
            return false;
        }
        if decision.lower_tightened || decision.upper_tightened {
            self.mark_mip_column_rows(retained.index, worklist);
        }
        self.apply_doubleton(Some(row_index), decision, rhs, options, Some(worklist))
    }

    /// Process a singleton in the ordered MIP scan. Fixed columns are removed
    /// immediately while other affected rows stay on the worklist.
    pub(super) fn mip_reduce_singleton(
        &mut self,
        row_index: usize,
        integral: &[bool],
        options: SweepOptions,
        worklist: &mut MipRowWorklist,
    ) -> bool {
        let Some(lp) = &self.reduced else {
            return false;
        };
        let row = self.rows[row_index];
        let lower = lp.row_lower[row_index];
        let upper = lp.row_upper[row_index];
        let entries = self.mip_row_entries(row_index);
        let &[(column, coefficient)] = entries.as_slice() else {
            if !entries.is_empty() {
                return false;
            }
            if lower > options.primal_tolerance || upper < -options.primal_tolerance {
                worklist.note_empty_row_conflict(row, [lower, upper]);
                return false;
            }
            return self.reduce_row(row_index, options);
        };
        let original = self.columns[column];
        let lo = lp.column_lower[column];
        let hi = lp.column_upper[column];
        let range = lp.matrix.start[column]..lp.matrix.start[column + 1];
        let count = range.len();
        let max = range
            .filter(|&p| lp.matrix.index[p] != row_index)
            .map(|p| lp.matrix.value[p].abs())
            .fold(0., f64::max);
        let Ok(decision) = singleton_bounds(
            coefficient,
            (lower, upper),
            (lo, hi),
            options.primal_tolerance,
            max,
            integral[original],
        ) else {
            return false;
        };
        let lp = self.reduced.as_mut().expect("active row");
        if let Some(tree) = self.row_splay.as_mut() {
            tree.clear(row);
        }
        self.rows.remove(row_index);
        remove_sparse_row(lp, row_index, std::iter::once(column));
        worklist.unlink_column(original);
        let mut value = None;
        if let Some((lower, upper, lower_tightened, upper_tightened)) = decision {
            self.reductions.push(SweepReduction::Singleton {
                row,
                column: original,
                coefficient,
                lower: lower_tightened,
                upper: upper_tightened,
                bounds: [lower, upper],
            });
            lp.column_lower[column] = if lower_tightened && integral[original] {
                (lower - options.primal_tolerance).ceil()
            } else {
                lower
            };
            lp.column_upper[column] = if upper_tightened && integral[original] {
                (upper + options.primal_tolerance).floor()
            } else {
                upper
            };
            if lower == upper {
                value = Some(lp.column_lower[column]);
            } else if count == 1 {
                let Ok((_, fixed)) = empty_column(
                    lp.cost[column],
                    lp.column_lower[column],
                    lp.column_upper[column],
                    options.dual_tolerance,
                ) else {
                    return false;
                };
                value = Some(fixed);
            }
        } else {
            self.reductions.push(SweepReduction::RedundantRow { row });
        }
        if lo != lp.column_lower[column] || (value.is_none() && hi != lp.column_upper[column]) {
            self.mark_mip_column_rows(column, worklist);
        }
        if let Some(value) = value {
            self.remove_mip_fixed_column(column, value, None, worklist);
        }
        true
    }

    pub(super) fn remove_mip_fixed_column(
        &mut self,
        column: usize,
        value: f64,
        status: Option<u8>,
        worklist: &mut MipRowWorklist,
    ) {
        let lp = self.reduced.as_mut().expect("active column");
        let original = self.columns[column];
        let matrix = &lp.matrix;
        let order = self
            .matrix_order
            .get_or_insert_with(|| MatrixOrder::new(matrix, &self.rows, &self.columns));
        let mut coefficients = (matrix.start[column]..matrix.start[column + 1])
            .map(|p| (matrix.index[p], matrix.value[p]))
            .collect::<Vec<_>>();
        coefficients.sort_unstable_by_key(|&(row, _)| {
            std::cmp::Reverse(order.positions[&(self.rows[row], original)].1)
        });
        for (row, coefficient) in &mut coefficients {
            let delta = Compensated::product(-*coefficient, value);
            let original_row = self.rows[*row];
            for side in [&mut lp.row_lower[*row], &mut lp.row_upper[*row]] {
                if side.is_finite() {
                    let mut sum = delta;
                    sum.add(*side);
                    let new = sum.value();
                    if new != *side {
                        worklist.mark(original_row);
                        *side = new;
                    }
                }
            }
            *row = self.rows[*row];
            if let Some(tree) = self.row_splay.as_mut() {
                tree.remove(*row, original);
            }
            worklist.unlink(*row);
        }
        let cost = lp.cost[column];
        lp.offset += cost * value;
        self.reductions.push(SweepReduction::Fixed {
            column: original,
            value,
            cost,
            coefficients,
            status,
        });
        self.columns.remove(column);
        remove_column(lp, column);
    }

    pub(super) fn mark_mip_column_rows(&mut self, column: usize, worklist: &mut MipRowWorklist) {
        let matrix = &self.reduced.as_ref().expect("active column").matrix;
        let order = self
            .matrix_order
            .get_or_insert_with(|| MatrixOrder::new(matrix, &self.rows, &self.columns));
        let original = self.columns[column];
        let mut rows = (matrix.start[column]..matrix.start[column + 1])
            .map(|p| self.rows[matrix.index[p]])
            .collect::<Vec<_>>();
        rows.sort_unstable_by_key(|&r| std::cmp::Reverse(order.positions[&(r, original)].1));
        for row in rows {
            worklist.mark(row);
        }
    }

    pub(super) fn mip_reduce_column(
        &mut self,
        column: usize,
        integral: &[bool],
        options: SweepOptions,
        worklist: &mut MipRowWorklist,
    ) -> Option<bool> {
        let lp = self.reduced.as_ref().expect("admitted MIP");
        let lower = lp.column_lower[column];
        let upper = lp.column_upper[column];
        let range = lp.matrix.start[column]..lp.matrix.start[column + 1];
        if lower == upper && lower.is_finite() {
            self.remove_mip_fixed_column(column, lower, None, worklist);
            return Some(true);
        }
        if range.is_empty() {
            let (value, status) = mip_empty_fix(lp, column, options)?;
            self.remove_mip_fixed_column(column, value, Some(status), worklist);
            return Some(true);
        }
        if range.len() == 1 {
            let row = lp.matrix.index[range.start];
            if worklist.is_singleton(self.rows[row]) {
                let original = self.columns[column];
                if !self.mip_reduce_singleton(row, integral, options, worklist) {
                    return None;
                }
                // Redundancy can delete the singleton row but leave its empty column.
                if self.columns.get(column).copied() == Some(original) {
                    let (value, status) =
                        mip_empty_fix(self.reduced.as_ref().expect("active MIP"), column, options)?;
                    self.remove_mip_fixed_column(column, value, Some(status), worklist);
                }
                return Some(true);
            }
        }
        // Original row-dual signs can establish weak domination before
        // shifting a binary domain or running the more general dual rules.
        let [down, up] = monotone_locks(lp, column);
        if !down && lower.is_finite() || !up && upper.is_finite() {
            let (value, status) = if !down && lower.is_finite() {
                (lower, LOWER)
            } else {
                (upper, UPPER)
            };
            let drain = range.len() > 1;
            self.remove_mip_fixed_column(column, value, Some(status), worklist);
            return if !drain || worklist.drain(self, integral, options) {
                Some(true)
            } else {
                None
            };
        }
        if range.len() > 1 && integral[self.columns[column]] && lower != 0. && upper - lower == 1. {
            let (scale, constant) = if upper.abs() > lower.abs() {
                (1., lower)
            } else {
                (-1., upper)
            };
            if constant.abs() < 1000.5 {
                worklist.transform_variable_bounds(self.columns[column], scale, constant);
                self.mip_transform_column(column, scale, constant, options.primal_tolerance);
            }
        }
        if let Some((related, scale, constant)) =
            self.mip_dual_substitution(column, integral, options.primal_tolerance)
        {
            return self
                .apply_mip_affine(column, related, scale, constant, options, worklist)
                .then_some(true);
        }
        let lp = self.reduced.as_ref().expect("active MIP");
        if let Some((value, status)) = monotone_fix(lp, column, options) {
            self.remove_mip_fixed_column(column, value, Some(status), worklist);
            Some(true)
        } else {
            Some(false)
        }
    }

    pub(super) fn apply_mip_affine(
        &mut self,
        column: usize,
        related: usize,
        scale: f64,
        constant: f64,
        options: SweepOptions,
        worklist: &mut MipRowWorklist,
    ) -> bool {
        let lp = self.reduced.as_ref().expect("active MIP");
        let describe = |j, coefficient| DoubletonColumn {
            index: j,
            count: lp.matrix.start[j + 1] - lp.matrix.start[j],
            coefficient,
            lower: lp.column_lower[j],
            upper: lp.column_upper[j],
        };
        let retained = describe(related, -scale);
        let decision = DoubletonDecision {
            eliminated: describe(column, 1.),
            retained,
            lower: retained.lower,
            upper: retained.upper,
            lower_tightened: false,
            upper_tightened: false,
            constant,
            multiplier: scale,
        };
        self.apply_doubleton(None, decision, constant, options, Some(worklist))
    }

    pub(super) fn apply_mip_aggregate_doubleton(
        &mut self,
        row: usize,
        eliminate: (usize, f64),
        retain: (usize, f64),
        rhs: f64,
        options: SweepOptions,
        worklist: &mut MipRowWorklist,
    ) {
        let lp = self.reduced.as_ref().expect("active MIP");
        let describe = |(j, coefficient)| DoubletonColumn {
            index: j,
            count: lp.matrix.start[j + 1] - lp.matrix.start[j],
            coefficient,
            lower: lp.column_lower[j],
            upper: lp.column_upper[j],
        };
        let eliminated = describe(eliminate);
        let retained = describe(retain);
        let decision = DoubletonDecision {
            eliminated,
            retained,
            lower: retained.lower,
            upper: retained.upper,
            lower_tightened: false,
            upper_tightened: false,
            constant: rhs / eliminated.coefficient,
            multiplier: -retained.coefficient / eliminated.coefficient,
        };
        self.apply_doubleton(Some(row), decision, rhs, options, Some(worklist));
    }

    fn mip_dual_substitution(
        &mut self,
        column: usize,
        integral: &[bool],
        tolerance: f64,
    ) -> Option<(usize, f64, f64)> {
        let lp = self.reduced.as_ref().expect("active column");
        let columns = &self.columns;
        let lo = lp.column_lower[column];
        let hi = lp.column_upper[column];
        if !lo.is_finite() || !hi.is_finite() {
            return None;
        }
        let matrix = &lp.matrix;
        let range = matrix.start[column]..matrix.start[column + 1];
        let mut count = [
            usize::from(lp.cost[column] < 0.),
            usize::from(lp.cost[column] > 0.),
        ];
        let mut lock_row = [None, None];
        for p in range.clone() {
            let row = matrix.index[p];
            let a = matrix.value[p];
            let sides = if a > 0. {
                [lp.row_lower[row], lp.row_upper[row]]
            } else {
                [lp.row_upper[row], lp.row_lower[row]]
            };
            for (side, bound) in sides.into_iter().enumerate() {
                if bound.is_finite() {
                    count[side] += 1;
                    lock_row[side] = Some(row);
                }
            }
        }
        for (side, lock) in lock_row.into_iter().enumerate() {
            let Some(row) = lock.filter(|_| count[side] == 1) else {
                continue;
            };
            // The equality case uses the separate single-equation rule.
            if lp.row_lower[row] == lp.row_upper[row] {
                return None;
            }
            let terms = self.mip_row_entries(row);
            if terms.len() > 1000 {
                continue;
            }
            for &(candidate, _) in &terms {
                if candidate == column
                    || !integral[columns[candidate]]
                    || lp.column_lower[candidate] != 0.
                    || lp.column_upper[candidate] != 1.
                {
                    continue;
                }
                let covers = [false, true].into_iter().all(|upper| {
                    let bound = if upper {
                        lp.row_upper[row]
                    } else {
                        lp.row_lower[row]
                    };
                    !bound.is_finite()
                        || row_residual(lp, &terms, upper, Some((candidate, 0.)), None).is_some_and(
                            |activity| {
                                if upper {
                                    activity <= bound + tolerance
                                } else {
                                    activity >= bound - tolerance
                                }
                            },
                        )
                });
                if !covers {
                    continue;
                }
                if let Some(tree) = self
                    .row_splay
                    .as_mut()
                    .filter(|tree| tree.tracks_traversal())
                {
                    let length = |j| matrix.start[j + 1] - matrix.start[j];
                    let scan_column = length(column) < length(candidate);
                    let (scan, lookup) = if scan_column {
                        (column, candidate)
                    } else {
                        (candidate, column)
                    };
                    let mut entries: Vec<_> =
                        (matrix.start[scan]..matrix.start[scan + 1]).collect();
                    if let Some(order) = &self.matrix_order {
                        entries.sort_unstable_by_key(|&p| {
                            std::cmp::Reverse(
                                order.positions[&(self.rows[matrix.index[p]], columns[scan])].1,
                            )
                        });
                    } else {
                        entries.reverse();
                    }
                    for p in entries {
                        let row = matrix.index[p];
                        let upper = (matrix.value[p] < 0.) == (side == 0);
                        let bound = if upper {
                            lp.row_upper[row]
                        } else {
                            lp.row_lower[row]
                        };
                        if !scan_column || bound.is_finite() {
                            tree.find(self.rows[row], columns[lookup]);
                        }
                    }
                }
                let (active_value, idle_value) = if side == 0 { (hi, lo) } else { (lo, hi) };
                let implied = range.clone().any(|p| {
                    let row = matrix.index[p];
                    let a = matrix.value[p];
                    let upper_side = (a < 0.) == (side == 0);
                    let bound = if upper_side {
                        lp.row_upper[row]
                    } else {
                        lp.row_lower[row]
                    };
                    if !bound.is_finite() {
                        return false;
                    }
                    let terms = self.mip_row_entries(row);
                    if !terms.iter().any(|&(j, _)| j == candidate) {
                        return false;
                    }
                    let Some(residual) =
                        row_residual(lp, &terms, !upper_side, Some((candidate, 1.)), Some(column))
                    else {
                        return false;
                    };
                    let mut rhs = Compensated::new(bound);
                    rhs.add(-residual);
                    let mut conditional = rhs.divide(a).value();
                    if integral[columns[column]] {
                        conditional = if side == 0 {
                            (conditional - tolerance).ceil()
                        } else {
                            (conditional + tolerance).floor()
                        };
                    }
                    if side == 0 {
                        conditional >= active_value - tolerance
                    } else {
                        conditional <= active_value + tolerance
                    }
                });
                if implied {
                    return Some((candidate, active_value - idle_value, idle_value));
                }
            }
        }
        None
    }

    fn mip_transform_column(&mut self, column: usize, scale: f64, constant: f64, tolerance: f64) {
        let lp = self.reduced.as_mut().expect("active MIP");
        let lower = (lp.column_lower[column] - constant) * (1. / scale);
        let upper = (lp.column_upper[column] - constant) * (1. / scale);
        let (lower, upper) = if scale > 0. {
            (lower, upper)
        } else {
            (upper, lower)
        };
        lp.column_lower[column] = (lower - tolerance).ceil();
        lp.column_upper[column] = (upper + tolerance).floor();
        lp.offset += lp.cost[column] * constant;
        lp.cost[column] *= scale;
        for p in lp.matrix.start[column]..lp.matrix.start[column + 1] {
            let coefficient = lp.matrix.value[p];
            lp.matrix.value[p] *= scale;
            let row = lp.matrix.index[p];
            for side in [&mut lp.row_lower[row], &mut lp.row_upper[row]] {
                if side.is_finite() {
                    *side -= coefficient * constant;
                }
            }
        }
        self.reductions.push(SweepReduction::LinearTransform {
            column: self.columns[column],
            scale,
            constant,
        });
    }

    /// Scan the initial continuous columns in their input order.
    ///
    /// This implements the no-lock fixing, locally implied-free singleton,
    /// and zero-cost singleton paths. Implied bounds from other rows and the
    /// later HPresolve worklists need to be maintained by the outer driver.
    pub fn scan_initial_columns(&mut self, options: SweepOptions) {
        let mut column = 0;
        while let Some(lp) = self.reduced.as_ref() {
            if column >= lp.matrix.columns {
                break;
            }
            if self.fix_monotone_column(column, options).is_some() {
                continue;
            }
            let lp = self.reduced.as_ref().unwrap();
            if let Some(side) = singleton_substitution_side(lp, column, options) {
                if self.substitute_free_singleton(column, side) {
                    continue;
                }
            }
            if !self.project_zero_cost_singleton(column) {
                column += 1;
            }
        }
    }

    /// Collect changed-row notifications from continuous primal bound proofs
    /// during the initial scan, before any column reductions.
    pub fn initial_implied_row_notifications(&self, options: SweepOptions) -> Vec<usize> {
        let Some(lp) = &self.reduced else {
            return Vec::new();
        };
        let matrix = &lp.matrix;
        let mut entries = vec![Vec::new(); matrix.rows];
        for j in 0..matrix.columns {
            for p in matrix.start[j]..matrix.start[j + 1] {
                entries[matrix.index[p]].push((j, matrix.value[p]));
            }
        }
        let mut lower = vec![f64::NEG_INFINITY; matrix.columns];
        let mut upper = vec![f64::INFINITY; matrix.columns];
        let mut flagged = vec![true; matrix.rows];
        let mut pending = Vec::new();
        let t = options.primal_tolerance;
        for (row, entries) in entries.iter().enumerate() {
            let mut min_activity = Activity::new();
            let mut max_activity = Activity::new();
            for &(j, a) in entries {
                let (lo, hi) = activity_bounds(lp, j, a);
                min_activity.add(a, lo);
                max_activity.add(a, hi);
            }
            for &(j, a) in entries.iter().rev() {
                let (lo, hi) = activity_bounds(lp, j, a);
                let candidates = [
                    (lp.row_upper[row], min_activity.residual(a, lo), a > 0.),
                    (lp.row_lower[row], max_activity.residual(a, hi), a < 0.),
                ];
                for (side, residual, upper_side) in candidates {
                    let Some(bound) = residual.and_then(|sum| implied_bound(side, sum, a, t))
                    else {
                        continue;
                    };
                    let both_before =
                        lower[j] >= lp.column_lower[j] - t && upper[j] <= lp.column_upper[j] + t;
                    let changed = if upper_side && bound < upper[j] - 1000. * t {
                        upper[j] = bound;
                        bound < lp.column_upper[j]
                    } else if !upper_side && bound > lower[j] + 1000. * t {
                        lower[j] = bound;
                        bound > lp.column_lower[j]
                    } else {
                        continue;
                    };
                    let both_now =
                        lower[j] >= lp.column_lower[j] - t && upper[j] <= lp.column_upper[j] + t;
                    if changed || (both_now && !both_before) {
                        for p in (matrix.start[j]..matrix.start[j + 1]).rev() {
                            let neighbor = matrix.index[p];
                            if !flagged[neighbor] {
                                flagged[neighbor] = true;
                                pending.push(self.rows[neighbor]);
                            }
                        }
                    }
                }
            }
            flagged[row] = false;
        }
        pending
    }

    /// Process the first singleton and changed-row queues.
    pub fn scan_projected_rows(
        &mut self,
        start: usize,
        mut changed: Vec<usize>,
        options: SweepOptions,
    ) {
        let mut singleton = Vec::new();
        for edit in &self.reductions[start..] {
            match edit {
                SweepReduction::ZeroCostSingleton {
                    row, row_entries, ..
                } => {
                    if row_entries.len() == 2 {
                        singleton.push(*row);
                    } else {
                        changed.push(*row);
                    }
                }
                SweepReduction::Fixed { coefficients, .. } => {
                    changed.extend(coefficients.iter().rev().map(|&(row, _)| row));
                }
                _ => {}
            }
        }
        for row in singleton.into_iter().chain(changed) {
            if let Ok(row) = self.rows.binary_search(&row) {
                self.reduce_row(row, options);
            }
        }
    }

    /// Revisit neighboring columns after singleton projections invalidate
    /// their row-derived bounds.
    pub fn scan_projected_columns(&mut self, start: usize, options: SweepOptions) {
        let candidates: Vec<_> = self.reductions[start..]
            .iter()
            .flat_map(|edit| match edit {
                SweepReduction::ZeroCostSingleton { row_entries, .. } => row_entries.as_slice(),
                _ => &[],
            })
            .rev()
            .map(|&(column, _)| column)
            .collect();
        for column in candidates {
            if let Ok(j) = self.columns.binary_search(&column) {
                self.fix_monotone_column(j, options);
            }
        }
    }

    /// Detect and merge exactly parallel LP rows when basis undo is required.
    /// Separate HPresolve passes handle parallel columns and equation changes.
    pub fn scan_parallel_rows(&mut self, options: SweepOptions) {
        self.scan_parallel_row_pairs(options, |_, _, _| {});
    }

    pub(super) fn scan_parallel_row_pairs(
        &mut self,
        options: SweepOptions,
        mut merged: impl FnMut(&mut Self, usize, &[(usize, f64)]),
    ) {
        let Some(lp) = &self.reduced else {
            return;
        };
        let matrix = &lp.matrix;
        let mut entries = vec![Vec::new(); matrix.rows];
        let mut has_singleton = vec![false; matrix.rows];
        for column in 0..matrix.columns {
            let range = matrix.start[column]..matrix.start[column + 1];
            let singleton = range.len() == 1;
            for p in range {
                let row = matrix.index[p];
                entries[row].push((column, matrix.value[p]));
                has_singleton[row] |= singleton;
            }
        }
        let mut candidates: HashMap<_, Vec<usize>> = HashMap::new();
        for (i, row) in self.rows.clone().into_iter().enumerate() {
            let coefficients = &entries[i];
            if has_singleton[i] || coefficients.len() <= 1 {
                continue;
            }
            let reduced = self.rows.binary_search(&row).unwrap();
            let lp = self.reduced.as_ref().unwrap();
            if coefficients.len() == 2 && lp.row_lower[reduced] == lp.row_upper[reduced] {
                continue;
            }
            if coefficients
                .iter()
                .any(|&(j, _)| lp.matrix.start[j + 1] - lp.matrix.start[j] == 1)
            {
                continue;
            }
            let scale = parallel_row_scale(coefficients, options.small_matrix_value);
            if scale == 0. {
                continue;
            }
            let signature: Vec<_> = coefficients
                .iter()
                .map(|&(col, a)| (col, normalized_hash(a / scale)))
                .collect();
            let bucket = candidates.entry(signature).or_default();
            if bucket.iter().any(|candidate| {
                let retained = self.rows.binary_search(candidate).unwrap();
                self.merge_parallel_rows(retained, reduced, options)
            }) {
                merged(self, row, coefficients);
            } else {
                bucket.push(row);
            }
        }
    }

    /// Process equation and singleton work created by a duplicate row pass.
    pub fn scan_after_parallel_rows(&mut self, start: usize, options: SweepOptions) {
        let pending: Vec<_> = self.reductions[start..]
            .iter()
            .filter_map(|edit| match edit {
                SweepReduction::ParallelRow {
                    retained,
                    lower_tightened,
                    upper_tightened,
                    ..
                } if *lower_tightened || *upper_tightened => Some(*retained),
                _ => None,
            })
            .collect();
        for original_row in pending {
            let Ok(row) = self.rows.binary_search(&original_row) else {
                continue;
            };
            if self.reduce_row(row, options) {
                continue;
            }
            let Some(lp) = &self.reduced else {
                return;
            };
            if lp.row_lower[row] != lp.row_upper[row] {
                continue;
            }
            // The two-column rows enter this pass after the pair check has
            // visited their entries in increasing column order.
            let entries = row_entries(&lp.matrix, row);
            let [_, (root, _)] = entries.as_slice() else {
                continue;
            };
            if !self.substitute_doubleton(row, *root, options) {
                continue;
            }
            let Some(SweepReduction::Doubleton { column_entries, .. }) = self.reductions.last()
            else {
                unreachable!();
            };
            let affected = column_entries.clone();
            for (row, _) in affected {
                if let Ok(row) = self.rows.binary_search(&row) {
                    let lp = self.reduced.as_ref().unwrap();
                    if row_entries(&lp.matrix, row).len() <= 1 {
                        self.reduce_row(row, options);
                    }
                }
            }
        }
        let before = self.reductions.len();
        self.scan_initial_columns(options);
        self.scan_projected_rows(before, Vec::new(), options);
    }

    /// Check the proposed parallel pair and intersect its row bounds.
    pub fn merge_parallel_rows(
        &mut self,
        retained: usize,
        removed: usize,
        options: SweepOptions,
    ) -> bool {
        let Some(lp) = self.reduced.as_mut() else {
            return false;
        };
        let stay = row_entries(&lp.matrix, retained);
        let drop = row_entries(&lp.matrix, removed);
        if stay.len() != drop.len() || stay.is_empty() || retained == removed {
            return false;
        }
        let eps = options.small_matrix_value;
        let scale = parallel_row_scale(&stay, eps) / parallel_row_scale(&drop, eps);
        if !scale.is_finite() || scale == 0. {
            return false;
        }
        for ((j, a), (k, b)) in stay.into_iter().zip(drop) {
            let mut discrepancy = Compensated::product(-scale, b);
            discrepancy.add(a);
            if j != k || discrepancy.value().abs() > eps {
                return false;
            }
        }
        let (lo, hi) = (lp.row_lower[removed], lp.row_upper[removed]);
        let (scaled_lower, scaled_upper) = if scale > 0. {
            (lo * scale, hi * scale)
        } else {
            (hi * scale, lo * scale)
        };
        let old_lo = lp.row_lower[retained];
        let old_hi = lp.row_upper[retained];
        let tol = options.primal_tolerance;
        if scaled_upper < old_lo - tol || scaled_lower > old_hi.min(scaled_upper.max(old_lo)) + tol
        {
            return false;
        }
        let new_hi = old_hi.min(scaled_upper.max(old_lo));
        let new_lo = old_lo.max(scaled_lower.min(new_hi));
        self.reductions.push(SweepReduction::ParallelRow {
            retained: self.rows[retained],
            removed: self.rows[removed],
            scale,
            lower_tightened: new_lo > old_lo,
            upper_tightened: new_hi < old_hi,
        });
        lp.row_lower[retained] = new_lo;
        lp.row_upper[retained] = new_hi;
        if let Some(tree) = self.row_splay.as_mut() {
            tree.clear(self.rows[removed]);
        }
        self.rows.remove(removed);
        remove_row(lp, removed);
        true
    }

    /// Retain an equation after the caller has checked the row dual bound.
    pub fn make_implied_equation(&mut self, row: usize, at_lower: bool) -> Option<f64> {
        let lp = self.reduced.as_mut()?;
        let rhs = if at_lower {
            lp.row_lower[row]
        } else {
            lp.row_upper[row]
        };
        if !rhs.is_finite() {
            return None;
        }
        let entries = row_entries(&lp.matrix, row)
            .into_iter()
            .map(|(j, a)| (self.columns[j], a))
            .collect();
        self.reductions.push(SweepReduction::ImpliedEquation {
            row: self.rows[row],
            at_lower,
            row_entries: entries,
        });
        lp.row_lower[row] = rhs;
        lp.row_upper[row] = rhs;
        Some(rhs)
    }
    /// Apply a continuous equation with two entries. The pivot order is the
    /// order in which the row representation presents the two columns.
    pub fn substitute_doubleton(&mut self, row: usize, root: usize, options: SweepOptions) -> bool {
        let Some(lp) = self.reduced.as_mut() else {
            return false;
        };
        let rhs = lp.row_upper[row];
        if !rhs.is_finite() || rhs != lp.row_lower[row] {
            return false;
        }
        let matrix = &lp.matrix;
        let columns: Vec<_> = row_entries(matrix, row)
            .into_iter()
            .map(|(j, coefficient)| DoubletonColumn {
                index: j,
                count: matrix.start[j + 1] - matrix.start[j],
                coefficient,
                lower: lp.column_lower[j],
                upper: lp.column_upper[j],
            })
            .collect();
        let [a, b] = columns.as_slice() else {
            return false;
        };
        let (root, child) = if root == a.index {
            (*a, *b)
        } else if root == b.index {
            (*b, *a)
        } else {
            return false;
        };
        let decision = doubleton_decision(root, child, rhs, options.primal_tolerance);
        self.apply_doubleton(Some(row), decision, rhs, options, None)
    }

    fn apply_doubleton(
        &mut self,
        row: Option<usize>,
        decision: DoubletonDecision,
        rhs: f64,
        options: SweepOptions,
        mut worklist: Option<&mut MipRowWorklist>,
    ) -> bool {
        if decision.lower > decision.upper {
            return false;
        }
        let lp = self.reduced.as_mut().expect("identified doubleton");
        let matrix = &lp.matrix;
        let eliminate = decision.eliminated.index;
        let stay = decision.retained.index;
        let eliminated_column = self.columns[eliminate];
        let retained_column = self.columns[stay];
        let order = self
            .matrix_order
            .get_or_insert_with(|| MatrixOrder::new(matrix, &self.rows, &self.columns));
        let mut affected = Vec::new();
        let mut column: HashMap<_, _> = (matrix.start[stay]..matrix.start[stay + 1])
            .map(|p| (matrix.index[p], matrix.value[p]))
            .collect();
        let mut eliminated_entries: Vec<_> =
            (matrix.start[eliminate]..matrix.start[eliminate + 1]).collect();
        if let (Some(list), Some(row)) = (worklist.as_deref_mut(), row) {
            for (j, _) in row_entries(matrix, row) {
                if j != eliminate {
                    list.unlink_column(self.columns[j]);
                }
            }
        }
        eliminated_entries.sort_unstable_by_key(|&p| {
            std::cmp::Reverse(order.positions[&(self.rows[matrix.index[p]], eliminated_column)].1)
        });
        for p in eliminated_entries {
            let r = matrix.index[p];
            let original_row = self.rows[r];
            let coefficient = matrix.value[p];
            affected.push((original_row, coefficient));
            if Some(r) == row {
                continue;
            }
            if let Some(tree) = self.row_splay.as_mut() {
                tree.remove(original_row, eliminated_column);
                tree.find(original_row, retained_column);
            }
            if let Some(list) = worklist.as_deref_mut() {
                list.unlink(original_row);
                // HPresolve's addToMatrix posts the affected row even when
                // the added coefficient cancels an existing entry.
                list.mark(original_row);
                list.mark_column(retained_column);
            }
            let delta = Compensated::product(-coefficient, decision.constant);
            for side in [&mut lp.row_lower[r], &mut lp.row_upper[r]] {
                if side.is_finite() {
                    let mut shifted = delta;
                    shifted.add(*side);
                    *side = shifted.value();
                }
            }
            let add = decision.multiplier * coefficient;
            let sum = column.insert(r, add).map(|v| v + add);
            if let Some(sum) = sum {
                if worklist.is_some() {
                    order
                        .free_slots
                        .push(order.positions[&(original_row, eliminated_column)].0);
                }
                if sum.abs() <= options.small_matrix_value {
                    if worklist.is_some() {
                        order
                            .free_slots
                            .push(order.positions[&(original_row, retained_column)].0);
                    }
                    column.remove(&r);
                    if let Some(tree) = self.row_splay.as_mut() {
                        tree.remove(original_row, retained_column);
                    }
                    if let Some(list) = worklist.as_deref_mut() {
                        list.unlink(original_row);
                        list.unlink_column(retained_column);
                    }
                } else {
                    column.insert(r, sum);
                }
            } else {
                if let Some(tree) = self.row_splay.as_mut() {
                    tree.insert(original_row, retained_column);
                }
                if let Some(list) = worklist.as_deref_mut() {
                    list.link(original_row);
                    list.link_column(retained_column);
                }
                // HPresolve unlinks the eliminated entry immediately before
                // inserting a missing retained entry in that same free slot.
                let slot = order.positions[&(original_row, eliminated_column)].0;
                order.positions.insert(
                    (original_row, retained_column),
                    (slot, order.next_insertion),
                );
                order.next_insertion += 1;
            }
        }
        let cost = lp.cost[eliminate];
        if cost != 0. {
            lp.offset += cost * decision.constant;
            lp.cost[stay] += decision.multiplier * cost;
            if lp.cost[stay].abs() <= options.small_matrix_value {
                lp.cost[stay] = 0.;
            }
        }
        lp.column_lower[stay] = decision.lower;
        lp.column_upper[stay] = decision.upper;
        let record = if let Some(row) = row {
            SweepReduction::Doubleton {
                row: self.rows[row],
                eliminated: eliminated_column,
                retained: retained_column,
                decision,
                rhs,
                cost,
                column_entries: affected,
            }
        } else {
            SweepReduction::AffineSubstitution {
                eliminated: eliminated_column,
                retained: retained_column,
                scale: decision.multiplier,
                constant: decision.constant,
            }
        };
        self.reductions.push(record);
        let mut entries: Vec<_> = column.into_iter().collect();
        entries.sort_unstable_by_key(|&(r, _)| order.positions[&(self.rows[r], retained_column)].0);
        replace_column(&mut lp.matrix, stay, entries);
        self.columns.remove(eliminate);
        remove_column(lp, eliminate);
        if let Some(row) = row {
            if let Some(tree) = self.row_splay.as_mut() {
                tree.clear(self.rows[row]);
            }
            self.rows.remove(row);
            remove_row(lp, row);
        }
        true
    }

    /// Apply a main-loop singleton or redundant-row reduction using current
    /// LP bounds. Earlier implied-bound reductions belong to the caller.
    pub fn reduce_row(&mut self, row: usize, options: SweepOptions) -> bool {
        if self.reduced.is_none() {
            return false;
        }
        let entries = self.mip_row_entries(row);
        let lp = self.reduced.as_mut().expect("active row");
        let sides = (lp.row_lower[row], lp.row_upper[row]);
        let t = options.primal_tolerance;
        let record = if let &[(j, a)] = entries.as_slice() {
            let lo = lp.column_lower[j];
            let hi = lp.column_upper[j];
            let size = lp.matrix.start[j]..lp.matrix.start[j + 1];
            let max = lp.matrix.value[size]
                .iter()
                .map(|a| a.abs())
                .fold(0., f64::max);
            match singleton_bounds(a, sides, (lo, hi), t, max, false) {
                Ok(Some((lo, hi, lower, upper))) => {
                    lp.column_lower[j] = lo;
                    lp.column_upper[j] = hi;
                    SweepReduction::Singleton {
                        row: self.rows[row],
                        column: self.columns[j],
                        coefficient: a,
                        lower,
                        upper,
                        bounds: [lo, hi],
                    }
                }
                Ok(None) => SweepReduction::RedundantRow {
                    row: self.rows[row],
                },
                Err(_) => return false,
            }
        } else {
            let mut lower = Compensated::new(0.);
            let mut upper = Compensated::new(0.);
            for &(j, a) in &entries {
                let (lo, hi) = (lp.column_lower[j], lp.column_upper[j]);
                let (lo, hi) = if a > 0. { (lo, hi) } else { (hi, lo) };
                if !lo.is_finite() || !hi.is_finite() {
                    return false;
                }
                lower.add_product(a, lo);
                upper.add_product(a, hi);
            }
            if lower.value() < sides.0 - t || upper.value() > sides.1 + t {
                return false;
            }
            SweepReduction::RedundantRow {
                row: self.rows[row],
            }
        };
        self.reductions.push(record);
        if let Some(tree) = self.row_splay.as_mut() {
            tree.clear(self.rows[row]);
        }
        self.rows.remove(row);
        remove_sparse_row(lp, row, entries.iter().map(|&(column, _)| column));
        true
    }

    pub(super) fn record_redundant_mip_row(&mut self, row: usize, worklist: &mut MipRowWorklist) {
        let entries = self.mip_row_entries(row);
        for &(column, _) in &entries {
            worklist.unlink_column(self.columns[column]);
        }
        let row_id = self.rows.remove(row);
        if let Some(tree) = self.row_splay.as_mut() {
            tree.clear(row_id);
        }
        self.reductions
            .push(SweepReduction::RedundantRow { row: row_id });
        remove_sparse_row(
            self.reduced.as_mut().expect("active rows"),
            row,
            entries.iter().map(|&(column, _)| column),
        );
    }

    pub(super) fn reset_mip_matrix_order(&mut self) {
        let matrix = &self.reduced.as_ref().expect("active MIP").matrix;
        self.matrix_order = Some(MatrixOrder::new(matrix, &self.rows, &self.columns));
    }

    pub(super) fn mip_row_entries(&self, row: usize) -> Vec<(usize, f64)> {
        let matrix = &self.reduced.as_ref().expect("active row").matrix;
        if let Some(tree) = &self.row_splay {
            tree.columns(self.rows[row])
                .map(|column| {
                    let column = self.columns.binary_search(&column).expect("live column");
                    let p = (matrix.start[column]..matrix.start[column + 1])
                        .find(|&p| matrix.index[p] == row)
                        .expect("live row entry");
                    (column, matrix.value[p])
                })
                .collect()
        } else {
            row_entries(matrix, row)
        }
    }

    pub(super) fn visit_mip_coefficient(&mut self, row: usize, column: usize) {
        if let Some(tree) = self.row_splay.as_mut() {
            tree.find(self.rows[row], self.columns[column]);
        }
    }

    pub(super) fn tracks_mip_row_traversal(&self) -> bool {
        self.row_splay
            .as_ref()
            .is_some_and(RowSplay::tracks_traversal)
    }

    pub(super) fn mip_strengthening_entries(&self, row: usize) -> Vec<(usize, f64)> {
        let mut entries = self.mip_row_entries(row);
        if let Some(tree) = self
            .row_splay
            .as_ref()
            .filter(|tree| tree.tracks_traversal())
        {
            let order = tree.preorder(self.rows[row]);
            if order.len() == entries.len() {
                entries.sort_unstable_by_key(|&(col, _)| {
                    order
                        .iter()
                        .position(|&id| id == self.columns[col])
                        .unwrap_or(usize::MAX)
                });
                return entries;
            }
        }
        entries.reverse();
        entries
    }

    pub(super) fn drop_mip_row(&mut self, original: usize, worklist: &mut MipRowWorklist) {
        worklist.invalidate_variable_bound_row(original);
        let row = self.rows.binary_search(&original).expect("active row");
        let entries = self.mip_row_entries(row);
        let order = self.matrix_order.as_mut().expect("repacked MIP matrix");
        for &(column, _) in &entries {
            let id = self.columns[column];
            order
                .free_slots
                .push(order.positions.remove(&(original, id)).unwrap().0);
            worklist.unlink_column(id);
        }
        self.rows.remove(row);
        if let Some(tree) = self.row_splay.as_mut() {
            tree.clear(original);
        }
        remove_sparse_row(
            self.reduced.as_mut().expect("active rows"),
            row,
            entries.iter().map(|&(column, _)| column),
        );
    }

    pub(super) fn rewrite_mip_row(
        &mut self,
        original_row: usize,
        upper: bool,
        side: f64,
        entries: &[(usize, f64)],
        worklist: &mut MipRowWorklist,
    ) {
        let row = self.rows.binary_search(&original_row).expect("active row");
        let original_entries = self.mip_row_entries(row);
        let lp = self.reduced.as_mut().expect("active MIP");
        let matrix = &mut lp.matrix;
        let order = self.matrix_order.as_mut().expect("repacked MIP matrix");
        if let Some(tree) = self.row_splay.as_mut() {
            tree.clear(original_row);
        }
        for (column, _) in original_entries {
            let id = self.columns[column];
            let position = order.positions.remove(&(original_row, id)).unwrap().0;
            order.free_slots.push(position);
            let current = (matrix.start[column]..matrix.start[column + 1])
                .filter_map(|p| {
                    (matrix.index[p] != row).then_some((matrix.index[p], matrix.value[p]))
                })
                .collect::<Vec<_>>();
            replace_column(matrix, column, current);
            worklist.unlink(original_row);
            worklist.unlink_column(id);
        }
        for &(id, coefficient) in entries {
            if let Some(tree) = self.row_splay.as_mut() {
                tree.insert(original_row, id);
            }
            let column = self.columns.binary_search(&id).expect("active column");
            let position = order.free_slots.pop().unwrap_or(order.next_insertion);
            order
                .positions
                .insert((original_row, id), (position, order.next_insertion));
            order.next_insertion += 1;
            let mut current = (matrix.start[column]..matrix.start[column + 1])
                .map(|p| (matrix.index[p], matrix.value[p]))
                .collect::<Vec<_>>();
            current.push((row, coefficient));
            current.sort_unstable_by_key(|&(r, _)| order.positions[&(self.rows[r], id)].0);
            replace_column(matrix, column, current);
            worklist.link(original_row);
            worklist.link_column(id);
        }
        lp.row_lower[row] = if upper { f64::NEG_INFINITY } else { side };
        lp.row_upper[row] = if upper { side } else { f64::INFINITY };
    }

    pub(super) fn set_mip_coefficient(&mut self, row: usize, col: usize, value: f64) -> bool {
        let matrix = &mut self.reduced.as_mut().expect("active row").matrix;
        let p = (matrix.start[col]..matrix.start[col + 1])
            .find(|&p| matrix.index[p] == row)
            .expect("changing an existing coefficient");
        if matrix.value[p] == value {
            return false;
        }
        if let Some(tree) = self.row_splay.as_mut() {
            tree.find(self.rows[row], self.columns[col]);
            if value == 0. {
                tree.remove(self.rows[row], self.columns[col]);
            }
        }
        if value == 0. {
            matrix.index.remove(p);
            matrix.value.remove(p);
            for boundary in &mut matrix.start[col + 1..] {
                *boundary -= 1;
            }
        } else {
            matrix.value[p] = value;
        }
        true
    }

    /// Apply the singleton specialization once the outer presolver establishes
    /// that the column is implied free and the stated row side is eligible.
    pub fn substitute_free_singleton(&mut self, column: usize, side: SubstitutionSide) -> bool {
        let Some(lp) = &mut self.reduced else {
            return false;
        };
        let (start, end) = (lp.matrix.start[column], lp.matrix.start[column + 1]);
        if end - start != 1 {
            return false;
        }
        let row = lp.matrix.index[start];
        let a = lp.matrix.value[start];
        let rhs = match side {
            SubstitutionSide::Lower => lp.row_lower[row],
            SubstitutionSide::Upper => lp.row_upper[row],
            SubstitutionSide::Equality if lp.row_lower[row] == lp.row_upper[row] => {
                lp.row_upper[row]
            }
            SubstitutionSide::Equality => return false,
        };
        if !rhs.is_finite() || a == 0. {
            return false;
        }
        let cost = lp.cost[column];
        let objective_scale = Compensated::product(cost, -1. / a);
        let mut entries = Vec::new();
        for (j, &original) in self.columns.iter().enumerate() {
            for p in lp.matrix.start[j]..lp.matrix.start[j + 1] {
                if lp.matrix.index[p] == row {
                    let coefficient = lp.matrix.value[p];
                    entries.push((original, coefficient));
                    if cost != 0. && j != column {
                        let mut new_cost = objective_scale.multiply(coefficient);
                        new_cost.add(lp.cost[j]);
                        let new_cost = new_cost.value();
                        lp.cost[j] = if new_cost.abs() <= 1e-9 { 0. } else { new_cost };
                    }
                }
            }
        }
        if cost != 0. {
            let mut shift = objective_scale.multiply(-rhs);
            shift.add(lp.offset);
            lp.offset = shift.value();
        }
        self.reductions.push(SweepReduction::FreeSingleton {
            row: self.rows[row],
            column: self.columns[column],
            side,
            rhs,
            coefficient: a,
            cost,
            row_entries: entries,
        });
        self.columns.remove(column);
        self.rows.remove(row);
        remove_column(lp, column);
        remove_row(lp, row);
        true
    }

    /// Fix a continuous column with no lock or a safe worst-case bound at
    /// the objective-preferred endpoint of its box.
    pub fn fix_monotone_column(&mut self, column: usize, options: SweepOptions) -> Option<bool> {
        let lp = self.reduced.as_mut()?;
        let (fix, status) = monotone_fix(lp, column, options)?;
        let matrix = &lp.matrix;
        let cost = lp.cost[column];
        let range = matrix.start[column]..matrix.start[column + 1];
        let mut coefficients = Vec::with_capacity(range.len());
        for i in range.clone() {
            let row = matrix.index[i];
            let a = matrix.value[i];
            coefficients.push((self.rows[row], a));
            let delta = Compensated::product(-a, fix);
            for side in [&mut lp.row_lower[row], &mut lp.row_upper[row]] {
                if side.is_finite() {
                    let mut sum = Compensated::new(*side);
                    sum.add(delta.hi);
                    sum.lo += delta.lo;
                    *side = sum.value();
                }
            }
        }
        lp.offset += cost * fix;
        self.reductions.push(SweepReduction::Fixed {
            column: self.columns[column],
            value: fix,
            cost,
            coefficients,
            status: Some(status),
        });
        self.columns.remove(column);
        remove_column(lp, column);
        Some(status == LOWER)
    }

    /// Apply the zero-cost singleton rule at its column boundary. The outer
    /// presolve loop is responsible for testing its earlier rules first.
    pub fn project_zero_cost_singleton(&mut self, column: usize) -> bool {
        let Some(lp) = &mut self.reduced else {
            return false;
        };
        let matrix = &mut lp.matrix;
        let (start, end) = (matrix.start[column], matrix.start[column + 1]);
        if end - start != 1 || lp.cost[column] != 0. {
            return false;
        }
        let row = matrix.index[start];
        let coefficient = matrix.value[start];
        let sides = (lp.row_lower[row], lp.row_upper[row]);
        if !sides.0.is_finite() || !sides.1.is_finite() || !coefficient.is_finite() {
            return false;
        }
        let mut row_entries = Vec::new();
        for (j, &original) in self.columns.iter().enumerate() {
            for p in matrix.start[j]..matrix.start[j + 1] {
                if matrix.index[p] == row {
                    row_entries.push((original, matrix.value[p]));
                }
            }
        }
        if row_entries.len() <= 1 {
            return false;
        }
        let bounds = (lp.column_lower[column], lp.column_upper[column]);
        let projected = zero_cost_projection(coefficient, bounds, sides);
        self.reductions.push(SweepReduction::ZeroCostSingleton {
            row: self.rows[row],
            column: self.columns[column],
            coefficient,
            column_bounds: bounds,
            original_sides: sides,
            projected_sides: projected,
            row_entries,
        });
        lp.row_lower[row] = projected.0;
        lp.row_upper[row] = projected.1;
        self.columns.remove(column);
        remove_column(lp, column);
        true
    }

    /// Undo an LP basis and solution in the order of the HiGHS reduction stack.
    pub fn restore(
        &self,
        original: &HiGhsLp,
        reduced: SweepSolution,
        options: SweepOptions,
    ) -> SweepSolution {
        assert_eq!(self.status, SweepStatus::Complete);
        let mut restored = SweepSolution {
            point: vec![0.; original.matrix.columns],
            reduced_cost: vec![0.; original.matrix.columns],
            prices: vec![0.; original.matrix.rows],
            column_basis: vec![NONBASIC; original.matrix.columns],
            row_basis: vec![NONBASIC; original.matrix.rows],
        };
        for (i, &j) in self.columns.iter().enumerate() {
            restored.point[j] = reduced.point[i];
            restored.reduced_cost[j] = reduced.reduced_cost[i];
            restored.column_basis[j] = reduced.column_basis[i];
        }
        for (i, &r) in self.rows.iter().enumerate() {
            restored.prices[r] = reduced.prices[i];
            restored.row_basis[r] = reduced.row_basis[i];
        }
        for record in self.reductions.iter().rev() {
            match record {
                &SweepReduction::AffineSubstitution {
                    eliminated,
                    retained,
                    scale,
                    constant,
                } => {
                    restored.point[eliminated] = scale * restored.point[retained] + constant;
                }
                &SweepReduction::LinearTransform {
                    column,
                    scale,
                    constant,
                } => {
                    restored.point[column] = scale * restored.point[column] + constant;
                    restored.reduced_cost[column] /= scale;
                    if scale < 0. {
                        let status = &mut restored.column_basis[column];
                        *status = match *status {
                            LOWER => UPPER,
                            UPPER => LOWER,
                            status => status,
                        };
                    }
                }
                SweepReduction::Fixed {
                    column,
                    value,
                    cost,
                    coefficients,
                    status,
                } => {
                    let j = *column;
                    restored.point[j] = *value;
                    let mut dual = Compensated::new(*cost);
                    for &(r, value) in coefficients {
                        dual.add(-(value * restored.prices[r]));
                    }
                    restored.reduced_cost[j] = dual.value();
                    restored.column_basis[j] =
                        status.unwrap_or(if restored.reduced_cost[j] >= 0. {
                            LOWER
                        } else {
                            UPPER
                        });
                }
                SweepReduction::RedundantRow { row } => {
                    restored.prices[*row] = 0.;
                    restored.row_basis[*row] = BASIC;
                }
                &SweepReduction::Singleton {
                    row,
                    column,
                    coefficient,
                    lower,
                    upper,
                    ..
                } => {
                    let dual = restored.reduced_cost[column];
                    if dual > options.dual_tolerance {
                        restored.column_basis[column] = LOWER;
                    } else if dual < -options.dual_tolerance {
                        restored.column_basis[column] = UPPER;
                    }
                    let status = restored.column_basis[column];
                    if (lower && status == LOWER) || (upper && status == UPPER) {
                        restored.prices[row] = dual / coefficient;
                        restored.reduced_cost[column] = 0.;
                        restored.column_basis[column] = BASIC;
                        restored.row_basis[row] = if (status == LOWER) == (coefficient > 0.) {
                            LOWER
                        } else {
                            UPPER
                        };
                    } else {
                        restored.prices[row] = 0.;
                        restored.row_basis[row] = BASIC;
                    }
                }
                SweepReduction::ZeroCostSingleton {
                    row,
                    column,
                    coefficient,
                    column_bounds,
                    original_sides,
                    projected_sides,
                    row_entries,
                } => restore_projected(
                    &mut restored,
                    ProjectionUndo {
                        row: *row,
                        column: *column,
                        coefficient: *coefficient,
                        bounds: *column_bounds,
                        sides: *original_sides,
                        projected: *projected_sides,
                        entries: row_entries,
                    },
                    options.primal_tolerance,
                ),
                SweepReduction::FreeSingleton {
                    row,
                    column,
                    side,
                    rhs,
                    coefficient,
                    cost,
                    row_entries,
                } => {
                    let mut activity = Compensated::new(0.);
                    for &(j, a) in row_entries {
                        if j != *column {
                            activity.add(a * restored.point[j]);
                        }
                    }
                    let mut residual = Compensated::new(*rhs);
                    residual.add(-activity.hi);
                    residual.lo -= activity.lo;
                    restored.point[*column] = residual.divide(*coefficient).value();
                    let dual = Compensated::new(*cost).divide(*coefficient).value();
                    restored.prices[*row] = dual;
                    restored.reduced_cost[*column] = 0.;
                    restored.column_basis[*column] = BASIC;
                    restored.row_basis[*row] = match side {
                        SubstitutionSide::Lower => LOWER,
                        SubstitutionSide::Upper => UPPER,
                        SubstitutionSide::Equality => {
                            if dual < 0. {
                                UPPER
                            } else {
                                LOWER
                            }
                        }
                    };
                }
                SweepReduction::Doubleton {
                    row,
                    eliminated,
                    retained,
                    decision,
                    rhs,
                    cost,
                    column_entries,
                } => {
                    let a = decision.eliminated.coefficient;
                    let b = decision.retained.coefficient;
                    let mut primal = Compensated::product(-b, restored.point[*retained]);
                    primal.add(*rhs);
                    restored.point[*eliminated] = primal.divide(a).value();
                    restored.prices[*row] = 0.;
                    let mut row_dual = Compensated::new(0.);
                    for &(r, value) in column_entries {
                        row_dual.add(-(value * restored.prices[r]));
                    }
                    row_dual = row_dual.divide(a);
                    restored.reduced_cost[*eliminated] = *cost;
                    let v = &mut restored.reduced_cost[*retained];
                    if *v > options.dual_tolerance {
                        restored.column_basis[*retained] = LOWER;
                    } else if *v < -options.dual_tolerance {
                        restored.column_basis[*retained] = UPPER;
                    }
                    *v += *cost * b / a;
                    let status = restored.column_basis[*retained];
                    if (status == LOWER && decision.lower_tightened)
                        || (status == UPPER && decision.upper_tightened)
                    {
                        let d = *v / b;
                        row_dual.add(d);
                        *v = 0.;
                        let mut dual = Compensated::new(*cost);
                        dual.add(-d * a);
                        restored.reduced_cost[*eliminated] = dual.value();
                        let same_sign = a.is_sign_negative() == b.is_sign_negative();
                        restored.column_basis[*eliminated] = if same_sign == (status == UPPER) {
                            LOWER
                        } else {
                            UPPER
                        };
                        restored.column_basis[*retained] = BASIC;
                    } else {
                        let d = *cost / a;
                        row_dual.add(d);
                        let mut dual = Compensated::new(*v);
                        dual.add(-d * b);
                        *v = dual.value();
                        restored.reduced_cost[*eliminated] = 0.;
                        restored.column_basis[*eliminated] = BASIC;
                    }
                    let dual = row_dual.value();
                    restored.prices[*row] = dual;
                    restored.row_basis[*row] = if dual < 0. { UPPER } else { LOWER };
                }
                SweepReduction::ImpliedEquation {
                    row,
                    at_lower,
                    row_entries,
                } => {
                    let dual = restored.prices[*row];
                    let wrong_side = if *at_lower { dual < 0. } else { dual > 0. };
                    if wrong_side {
                        restored.prices[*row] = 0.;
                        for &(j, a) in row_entries {
                            restored.reduced_cost[j] += a * dual;
                        }
                    }
                }
                SweepReduction::ParallelRow {
                    retained,
                    removed,
                    scale,
                    lower_tightened,
                    upper_tightened,
                } => {
                    restored.prices[*removed] = 0.;
                    restored.row_basis[*removed] = BASIC;
                    if *lower_tightened || *upper_tightened {
                        let price = restored.prices[*retained];
                        if price > options.dual_tolerance {
                            restored.row_basis[*retained] = LOWER;
                        } else if price < -options.dual_tolerance {
                            restored.row_basis[*retained] = UPPER;
                        }
                        let status = restored.row_basis[*retained];
                        if (status == LOWER && *lower_tightened)
                            || (status == UPPER && *upper_tightened)
                        {
                            restored.prices[*removed] = price * scale;
                            restored.prices[*retained] = 0.;
                            restored.row_basis[*removed] = if (status == UPPER) == (*scale > 0.) {
                                UPPER
                            } else {
                                LOWER
                            };
                            restored.row_basis[*retained] = BASIC;
                        }
                    }
                }
            }
        }
        restored
    }
}

fn parallel_row_scale(entries: &[(usize, f64)], tolerance: f64) -> f64 {
    let mut largest = 0_f64;
    for &(_, value) in entries {
        if value.abs() > largest.abs() + tolerance {
            largest = value;
        }
    }
    largest
}

struct Activity {
    finite: Compensated,
    infinite: usize,
}

impl Activity {
    fn new() -> Self {
        Self {
            finite: Compensated::new(0.),
            infinite: 0,
        }
    }
    fn add(&mut self, coefficient: f64, bound: f64) {
        if bound.is_finite() {
            self.finite.add_product(coefficient, bound);
        } else {
            self.infinite += 1;
        }
    }
    fn residual(&self, coefficient: f64, bound: f64) -> Option<f64> {
        if bound.is_infinite() {
            return (self.infinite == 1).then(|| self.finite.value());
        }
        if self.infinite > 0 {
            return None;
        }
        let mut sum = self.finite;
        sum.add_product(-coefficient, bound);
        Some(sum.value())
    }
}

fn activity_bounds(lp: &HiGhsLp, column: usize, coefficient: f64) -> (f64, f64) {
    let lower = lp.column_lower[column];
    let upper = lp.column_upper[column];
    if coefficient > 0. {
        (lower, upper)
    } else {
        (upper, lower)
    }
}

fn row_residual(
    lp: &HiGhsLp,
    terms: &[(usize, f64)],
    upper: bool,
    fixed: Option<(usize, f64)>,
    skip: Option<usize>,
) -> Option<f64> {
    let mut activity = Compensated::new(0.);
    for &(column, a) in terms {
        if Some(column) == skip {
            continue;
        }
        let bound = match fixed {
            Some((j, value)) if column == j => value,
            _ if upper == (a > 0.) => lp.column_upper[column],
            _ => lp.column_lower[column],
        };
        if !bound.is_finite() {
            return None;
        }
        activity.add_product(a, bound);
    }
    Some(activity.value())
}

fn monotone_fix(lp: &HiGhsLp, column: usize, options: SweepOptions) -> Option<(f64, u8)> {
    let lower = lp.column_lower[column];
    let upper = lp.column_upper[column];
    let cost = lp.cost[column];
    if lower == upper {
        return None;
    }
    let [down, up] = monotone_locks(lp, column);
    let t = options.primal_tolerance;
    let status = if !down || !up {
        if !down { LOWER } else { UPPER }
    } else if cost >= 0. && worst_activity_fix(lp, column, true, lower, t) {
        LOWER
    } else if cost <= 0. && worst_activity_fix(lp, column, false, upper, t) {
        UPPER
    } else {
        return None;
    };
    let fix = if status == LOWER { lower } else { upper };
    fix.is_finite().then_some((fix, status))
}

fn monotone_locks(lp: &HiGhsLp, column: usize) -> [bool; 2] {
    let matrix = &lp.matrix;
    let mut down = lp.cost[column] < 0.;
    let mut up = lp.cost[column] > 0.;
    for i in matrix.start[column]..matrix.start[column + 1] {
        let row = matrix.index[i];
        let a = matrix.value[i];
        let lo = lp.row_lower[row].is_finite();
        let hi = lp.row_upper[row].is_finite();
        down |= if a > 0. { lo } else { hi };
        up |= if a > 0. { hi } else { lo };
    }
    [down, up]
}

fn worst_activity_fix(lp: &HiGhsLp, column: usize, to_lower: bool, end: f64, t: f64) -> bool {
    if !end.is_finite() {
        return false;
    }
    let matrix = &lp.matrix;
    for p in matrix.start[column]..matrix.start[column + 1] {
        let row = matrix.index[p];
        let coefficient = matrix.value[p];
        let test_lower = (coefficient > 0.) == to_lower;
        let side = if test_lower {
            lp.row_lower[row]
        } else {
            lp.row_upper[row]
        };
        if !side.is_finite() {
            continue;
        }
        let mut activity = Compensated::product(coefficient, end);
        for (j, a) in row_entries(matrix, row) {
            if j == column {
                continue;
            }
            let (lo, hi) = activity_bounds(lp, j, a);
            let bound = if test_lower { lo } else { hi };
            if !bound.is_finite() {
                return false;
            }
            activity.add_product(a, bound);
        }
        if (test_lower && activity.value() < side) || (!test_lower && activity.value() > side) {
            return false;
        }
    }
    let opposite = if to_lower {
        lp.column_upper[column]
    } else {
        lp.column_lower[column]
    };
    (opposite - end).abs() > t
}

fn implied_bound(side: f64, residual: f64, coefficient: f64, tolerance: f64) -> Option<f64> {
    if !side.is_finite() {
        return None;
    }
    let mut difference = Compensated::new(side);
    difference.add(-residual);
    let bound = difference.divide(coefficient).value();
    (bound.abs() * 1e-14 <= tolerance).then_some(bound)
}

fn singleton_substitution_side(
    lp: &HiGhsLp,
    column: usize,
    options: SweepOptions,
) -> Option<SubstitutionSide> {
    let matrix = &lp.matrix;
    let p = matrix.start[column];
    if matrix.start[column + 1] - p != 1 {
        return None;
    }
    let row = matrix.index[p];
    let a = matrix.value[p];
    let entries = row_entries(matrix, row);
    if entries.len() <= 1 {
        return None;
    }
    let mut min_activity = Compensated::new(0.);
    let mut max_activity = Compensated::new(0.);
    let mut has_min = true;
    let mut has_max = true;
    for (j, value) in entries {
        if j == column {
            continue;
        }
        let (lower, upper) = if value > 0. {
            (lp.column_lower[j], lp.column_upper[j])
        } else {
            (lp.column_upper[j], lp.column_lower[j])
        };
        has_min &= lower.is_finite();
        has_max &= upper.is_finite();
        if lower.is_finite() {
            min_activity.add_product(value, lower);
        }
        if upper.is_finite() {
            max_activity.add_product(value, upper);
        }
    }
    let bound = |side, activity: f64| {
        let mut difference = Compensated::new(side);
        difference.add(-activity);
        difference.divide(a).value()
    };
    let lower = lp.row_lower[row];
    let upper = lp.row_upper[row];
    let t = options.primal_tolerance;
    let from_lower = (has_max && lower.is_finite())
        .then(|| bound(lower, max_activity.value()))
        .filter(|b| b.abs() * 1e-14 <= t);
    let from_upper = (has_min && upper.is_finite())
        .then(|| bound(upper, min_activity.value()))
        .filter(|b| b.abs() * 1e-14 <= t);
    let (implied_lower, implied_upper) = if a > 0. {
        (from_lower, from_upper)
    } else {
        (from_upper, from_lower)
    };
    let col_lower = lp.column_lower[column];
    let col_upper = lp.column_upper[column];
    if col_lower.is_finite() && implied_lower.is_none_or(|b| b < col_lower - t)
        || col_upper.is_finite() && implied_upper.is_none_or(|b| b > col_upper + t)
    {
        return None;
    }
    if lp.row_lower[row] == lp.row_upper[row] {
        return Some(SubstitutionSide::Equality);
    }
    let marginal_price = lp.cost[column] / a;
    if upper.is_finite() && marginal_price <= options.dual_tolerance {
        return Some(SubstitutionSide::Upper);
    }
    if lower.is_finite() && marginal_price >= -options.dual_tolerance {
        return Some(SubstitutionSide::Lower);
    }
    None
}

fn remove_column(lp: &mut HiGhsLp, column: usize) {
    lp.column_lower.remove(column);
    lp.column_upper.remove(column);
    lp.cost.remove(column);
    let matrix = &mut lp.matrix;
    let range = matrix.start[column]..matrix.start[column + 1];
    let size = range.len();
    matrix.index.drain(range.clone());
    matrix.value.drain(range);
    matrix.start.remove(column + 1);
    for index in &mut matrix.start[column + 1..] {
        *index -= size;
    }
    matrix.columns -= 1;
}

fn row_entries(matrix: &SparseMatrix, row: usize) -> Vec<(usize, f64)> {
    let mut entries = Vec::new();
    for j in 0..matrix.columns {
        for p in matrix.start[j]..matrix.start[j + 1] {
            if matrix.index[p] == row {
                entries.push((j, matrix.value[p]));
            }
        }
    }
    entries
}

fn replace_column(
    matrix: &mut SparseMatrix,
    column: usize,
    entries: impl IntoIterator<Item = (usize, f64)>,
) {
    let (index, value): (Vec<_>, Vec<_>) = entries.into_iter().unzip();
    let count = index.len();
    let range = matrix.start[column]..matrix.start[column + 1];
    let previous = range.len();
    matrix.index.splice(range.clone(), index);
    matrix.value.splice(range, value);
    for start in &mut matrix.start[column + 1..] {
        *start = *start - previous + count;
    }
}

fn remove_row(lp: &mut HiGhsLp, row: usize) {
    lp.row_lower.remove(row);
    lp.row_upper.remove(row);
    let matrix = &mut lp.matrix;
    let mut target = 0;
    let mut source = 0;
    for end in matrix.start.iter_mut().skip(1) {
        for p in source..*end {
            let index = matrix.index[p];
            if index != row {
                matrix.index[target] = index - usize::from(index > row);
                matrix.value[target] = matrix.value[p];
                target += 1;
            }
        }
        source = *end;
        *end = target;
    }
    matrix.index.truncate(target);
    matrix.value.truncate(target);
    matrix.rows -= 1;
}

fn remove_sparse_row(lp: &mut HiGhsLp, row: usize, columns: impl IntoIterator<Item = usize>) {
    let matrix = &mut lp.matrix;
    let mut previous_end = 0;
    let mut previous_column = 0;
    let mut removed = 0;
    for column in columns {
        let position = (matrix.start[column]..matrix.start[column + 1])
            .find(|&p| matrix.index[p] == row)
            .expect("live row entry");
        if removed != 0 {
            matrix
                .index
                .copy_within(previous_end..position, previous_end - removed);
            matrix
                .value
                .copy_within(previous_end..position, previous_end - removed);
            for start in &mut matrix.start[previous_column + 1..=column] {
                *start -= removed;
            }
        }
        removed += 1;
        previous_end = position + 1;
        previous_column = column;
    }
    if removed != 0 {
        matrix
            .index
            .copy_within(previous_end.., previous_end - removed);
        matrix
            .value
            .copy_within(previous_end.., previous_end - removed);
        matrix.index.truncate(matrix.index.len() - removed);
        matrix.value.truncate(matrix.value.len() - removed);
        for start in &mut matrix.start[previous_column + 1..] {
            *start -= removed;
        }
    }
    for index in &mut matrix.index {
        *index -= usize::from(*index > row);
    }
    lp.row_lower.remove(row);
    lp.row_upper.remove(row);
    matrix.rows -= 1;
}

struct ProjectionUndo<'a> {
    row: usize,
    column: usize,
    coefficient: f64,
    bounds: (f64, f64),
    sides: (f64, f64),
    projected: (f64, f64),
    entries: &'a [(usize, f64)],
}

fn restore_projected(solution: &mut SweepSolution, edit: ProjectionUndo<'_>, primal_tol: f64) {
    let ProjectionUndo {
        row,
        column,
        coefficient,
        bounds,
        sides,
        projected,
        entries,
    } = edit;
    let (lower, upper) = bounds;
    let mut activity = Compensated::new(0.);
    solution.point[column] = 0.;
    for &(j, value) in entries {
        activity.add(value * solution.point[j]);
    }
    let add = |value: f64| {
        let mut sum = activity;
        sum.add(value);
        sum.value()
    };
    let row_lower = solution.row_basis[row] == LOWER || add(-primal_tol) <= projected.0;
    let row_upper = solution.row_basis[row] == UPPER || add(primal_tol) >= projected.1;
    let choice = if row_lower {
        Some(if coefficient > 0. { UPPER } else { LOWER })
    } else if row_upper {
        Some(if coefficient > 0. { LOWER } else { UPPER })
    } else {
        let range = sides.0 - primal_tol..=sides.1 + primal_tol;
        if range.contains(&add(coefficient * lower)) {
            Some(LOWER)
        } else if range.contains(&add(coefficient * upper)) {
            Some(UPPER)
        } else {
            None
        }
    };
    if let Some(status) = choice {
        solution.point[column] = if status == LOWER { lower } else { upper };
        solution.reduced_cost[column] = -coefficient * solution.prices[row];
        solution.column_basis[column] = status;
    } else {
        let solve = |side: f64| {
            let mut residual = Compensated::new(side);
            residual.add(-activity.hi);
            residual.lo -= activity.lo;
            residual.divide(coefficient).value()
        };
        let at_lower = solve(sides.0);
        let range = lower - primal_tol..=upper + primal_tol;
        let (status, value) = if range.contains(&at_lower) {
            (LOWER, at_lower)
        } else {
            (UPPER, solve(sides.1))
        };
        solution.point[column] = value;
        solution.reduced_cost[column] = 0.;
        solution.prices[row] = 0.;
        solution.column_basis[column] = BASIC;
        solution.row_basis[row] = status;
    }
}
