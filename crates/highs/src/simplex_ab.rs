use std::time::Instant;

use highs_rust::highs::Highs;
use highs_rust::lp_data::hconst::{HighsBasisStatus, HighsModelStatus, MatrixFormat};
use highs_rust::lp_data::highs_lp::HighsLp;
use highs_rust::lp_data::hstruct::HighsBasis;
use highs_rust::util::highs_int::HighsInt;
use highs_rust::util::highs_sparse_matrix::HighsSparseMatrix;
use lp_ip_craft::{CancellationToken, Error, Result, Status, Tolerances};
use lp_ip_craft_native::simplex_ab::{
    Answer, BoundEdit, Engine, Limits, Matrix, Request, Side, record_reference_timing,
};

use crate::convert::{index, indices};
use crate::{guarded, interrupt, map_status, require_ok};

/// On the search thread, create a simplex instance for one node-LP matrix.
pub fn factory(matrix: Matrix) -> Result<Box<dyn Engine>> {
    guarded(|| {
        let n = matrix.cols;
        let m = matrix.rows;
        let mut highs = Highs::new();
        require_ok(highs.set_option_value_bool("output_flag", false), "output")?;
        // The pinned reference may predate the optional Rust node path.
        let _ = highs.set_option_value_bool("rust_node_reoptimization", true);
        for (key, value) in [
            ("presolve", "off"),
            ("parallel", "off"),
            ("solver", "simplex"),
        ] {
            require_ok(highs.set_option_value_string(key, value), key)?;
        }
        for (key, value) in [("threads", 1), ("random_seed", 0), ("simplex_strategy", 1)] {
            require_ok(highs.set_option_value_int(key, value), key)?;
        }
        for (key, value) in [
            ("small_matrix_value", 1e-12),
            ("large_matrix_value", 1e25),
            ("infinite_bound", 1e30),
        ] {
            require_ok(highs.set_option_value_double(key, value), key)?;
        }
        let matrix = HighsSparseMatrix {
            format_: MatrixFormat::Colwise,
            num_col_: index(n)?,
            num_row_: index(m)?,
            start_: indices(&matrix.starts)?,
            index_: indices(&matrix.indices)?,
            value_: matrix.values,
            ..HighsSparseMatrix::default()
        };
        Ok(Box::new(Port {
            highs,
            n,
            m,
            pending: Some(matrix),
            lower: Vec::new(),
            upper: Vec::new(),
            costs: Vec::new(),
            basis: Vec::new(),
            failed: false,
            bound_edits: (Vec::new(), Vec::new(), Vec::new()),
            cost_edits: (Vec::new(), Vec::new()),
            basic_scratch: Vec::new(),
            row_activity: Vec::new(),
            feasibility_retries: 0,
            last_node_options: None,
        }) as Box<dyn Engine>)
    })
}

struct Port {
    highs: Highs,
    n: usize,
    m: usize,
    pending: Option<HighsSparseMatrix>,
    lower: Vec<f64>,
    upper: Vec<f64>,
    costs: Vec<f64>,
    basis: Vec<Side>,
    failed: bool,
    bound_edits: (Vec<HighsInt>, Vec<f64>, Vec<f64>),
    cost_edits: (Vec<HighsInt>, Vec<f64>),
    basic_scratch: Vec<HighsInt>,
    row_activity: Vec<f64>,
    feasibility_retries: u64,
    last_node_options: Option<([u64; 2], [HighsInt; 2])>,
}

impl Port {
    fn refresh(&mut self, r: &Request) -> Result<()> {
        if let Some(matrix) = self.pending.take() {
            let expected = index(matrix.value_.len())?;
            require_ok(
                self.highs.pass_model_lp(HighsLp {
                    num_col_: matrix.num_col_,
                    num_row_: matrix.num_row_,
                    col_cost_: r.costs.clone(),
                    col_lower_: r.lower[..self.n].to_vec(),
                    col_upper_: r.upper[..self.n].to_vec(),
                    row_lower_: r.lower[self.n..].to_vec(),
                    row_upper_: r.upper[self.n..].to_vec(),
                    a_matrix_: matrix,
                    ..HighsLp::default()
                }),
                "load node LP",
            )?;
            if self.highs.get_num_nz() != expected {
                return Err(Error::Unsupported(
                    "highs-rust: changed the node LP sparsity".into(),
                ));
            }
            self.lower.clone_from(&r.lower);
            self.upper.clone_from(&r.upper);
            self.costs.clone_from(&r.costs);
        } else {
            let bounds = |range: std::ops::Range<usize>| {
                range.map(|index| BoundEdit {
                    index,
                    lower: r.lower[index],
                    upper: r.upper[index],
                })
            };
            self.update_bounds(0, bounds(0..self.n), Highs::change_cols_bounds_by_set)?;
            self.update_bounds(
                self.n,
                bounds(self.n..self.n + self.m),
                Highs::change_rows_bounds_by_set,
            )?;
            let (columns, costs) = &mut self.cost_edits;
            columns.clear();
            costs.clear();
            for (j, (&old, &new)) in self.costs.iter().zip(&r.costs).enumerate() {
                if old != new {
                    columns.push(index(j)?);
                    costs.push(new);
                }
            }
            if !columns.is_empty() {
                require_ok(
                    self.highs.change_cols_cost_by_set(
                        index(columns.len())?,
                        Some(columns),
                        Some(costs),
                    ),
                    "change node costs",
                )?;
                for (&j, &cost) in columns.iter().zip(costs.iter()) {
                    self.costs[j as usize] = cost;
                }
            }
        }
        Ok(())
    }

    fn refresh_basis(&mut self, sides: &[Side]) -> Result<bool> {
        let reused = self.basis == sides;
        if !reused && self.m > 0 {
            // A complete basis can use a retained factor. An incomplete
            // basis still goes through HiGHS's basis completion.
            let alien = sides.iter().filter(|&&side| side == Side::Basic).count() != self.m;
            let basis = node_basis(sides, self.n, alien);
            require_ok(
                self.highs.set_basis(&basis, b"simplex-ab"),
                "restore node basis",
            )?;
            self.basis.clear();
            self.basis.extend_from_slice(sides);
        }
        Ok(reused)
    }

    fn update_bounds(
        &mut self,
        start: usize,
        edits: impl IntoIterator<Item = BoundEdit>,
        change: ChangeBounds,
    ) -> Result<()> {
        let (set, lower, upper) = &mut self.bound_edits;
        set.clear();
        lower.clear();
        upper.clear();
        for BoundEdit {
            index: j,
            lower: lo,
            upper: hi,
        } in edits
        {
            if self.lower[j] != lo || self.upper[j] != hi {
                set.push(index(j - start)?);
                lower.push(lo);
                upper.push(hi);
            }
        }
        if !set.is_empty() {
            require_ok(
                change(
                    &mut self.highs,
                    index(set.len())?,
                    Some(set),
                    Some(lower),
                    Some(upper),
                ),
                "change node bounds",
            )?;
            for (&index, (&lo, &hi)) in set.iter().zip(lower.iter().zip(upper.iter())) {
                let column = start + index as usize;
                self.lower[column] = lo;
                self.upper[column] = hi;
            }
        }
        Ok(())
    }

    fn run(&mut self, r: Request, cancel: &CancellationToken) -> Result<Answer> {
        let began = Instant::now();
        if r.lower.len() != self.n + self.m
            || r.upper.len() != r.lower.len()
            || r.costs.len() != self.n
            || r.basis.len() != r.lower.len()
        {
            return Err(Error::InvalidInput(
                "highs-rust: inconsistent node request sizes".into(),
            ));
        }
        if r.lower
            .iter()
            .chain(&r.upper)
            .any(|x| x.is_finite() && x.abs() >= 1e30)
            || r.costs.iter().any(|x| !x.is_finite() || x.abs() >= 1e20)
        {
            return Err(Error::Unsupported(
                "highs-rust: node bounds or costs outside the supported range".into(),
            ));
        }
        let mut answer = empty_answer(Status::NumericalFailure);
        if cancel.is_cancelled() {
            answer.status = Status::Cancelled;
            return Ok(answer);
        }
        if self.n == 0 {
            if let Some(i) = (0..self.m).find(|&i| r.lower[i] > 0. || r.upper[i] < 0.) {
                answer.status = Status::Infeasible;
                let mut ray = vec![0.; self.m];
                ray[i] = if r.lower[i] > 0. { 1. } else { -1. };
                answer.dual_ray = Some(ray);
            } else {
                answer.status = Status::Optimal;
                answer.basic = (0..self.m).collect();
                answer.basis = vec![Side::Basic; self.m];
                answer.values = vec![0.; self.m];
                answer.reduced_costs = vec![0.; self.m];
                answer.row_duals = vec![0.; self.m];
            }
            return Ok(answer);
        }
        self.refresh(&r)?;
        let reused = self.refresh_basis(&r.basis)?;
        self.solve_loaded(r.limits(), cancel, began, reused)
    }

    fn run_bound_edits(
        &mut self,
        edits: &[BoundEdit],
        basis: &[Side],
        limits: Limits,
        cancel: &CancellationToken,
    ) -> Result<Answer> {
        let began = Instant::now();
        if cancel.is_cancelled() {
            return Ok(empty_answer(Status::Cancelled));
        }
        if basis.len() != self.n + self.m
            || edits.windows(2).any(|pair| pair[0].index >= pair[1].index)
            || edits.iter().any(|e| {
                e.index >= basis.len()
                    || [e.lower, e.upper]
                        .iter()
                        .any(|x| x.is_nan() || (x.is_finite() && x.abs() >= 1e30))
            })
        {
            return Err(Error::InvalidInput(
                "highs-rust: invalid sparse node request".into(),
            ));
        }
        let (cols, rows) = edits.split_at(edits.partition_point(|e| e.index < self.n));
        self.update_bounds(0, cols.iter().copied(), Highs::change_cols_bounds_by_set)?;
        self.update_bounds(
            self.n,
            rows.iter().copied(),
            Highs::change_rows_bounds_by_set,
        )?;
        let reused = self.refresh_basis(basis)?;
        self.solve_loaded(limits, cancel, began, reused)
    }

    fn point_is_feasible(&mut self, primal_tolerance: f64) -> bool {
        let point = self.highs.get_solution();
        if !point.value_valid || point.col_value.len() != self.n {
            return false;
        }
        self.row_activity.resize(self.m, 0.0);
        self.row_activity.fill(0.0);
        self.highs.get_lp().a_matrix_.alpha_product_plus_y(
            1.0,
            &point.col_value,
            &mut self.row_activity,
            false,
        );
        let tolerance = primal_tolerance.max(Tolerances::default().feasibility);
        point
            .col_value
            .iter()
            .chain(&self.row_activity)
            .zip(self.lower.iter().zip(&self.upper))
            .all(|(&x, (&lo, &hi))| x.is_finite() && x >= lo - tolerance && x <= hi + tolerance)
    }

    fn retry_after_feasibility_check(
        &mut self,
        answer: &mut Answer,
        limits: Limits,
        cancel: &CancellationToken,
        began: Instant,
    ) -> Result<()> {
        self.feasibility_retries += 1;
        answer.reused = false;
        require_ok(self.highs.clear_solver(), "discard the invalid node factor")?;
        self.last_node_options = None;
        if cancel.is_cancelled() {
            answer.status = Status::Cancelled;
            return Ok(());
        }
        let remaining_pivots = limits.iterations.saturating_sub(answer.iterations);
        if remaining_pivots == 0 {
            answer.status = Status::IterationLimit;
            return Ok(());
        }
        let limit = HighsInt::try_from(remaining_pivots).unwrap_or(HighsInt::MAX);
        require_ok(
            self.highs
                .set_option_value_int("simplex_iteration_limit", limit),
            "retry iteration limit",
        )?;
        if self.m > 0 {
            let basis = node_basis(&self.basis, self.n, true);
            require_ok(
                self.highs.set_basis(&basis, b"node feasibility retry"),
                "refactor the requested basis",
            )?;
        }
        let remaining_seconds = limits
            .seconds
            .map_or(f64::INFINITY, |s| s - began.elapsed().as_secs_f64());
        if remaining_seconds <= 0.0 {
            answer.status = Status::TimeLimit;
            return Ok(());
        }
        require_ok(
            self.highs
                .set_option_value_double("time_limit", remaining_seconds),
            "retry time limit",
        )?;
        self.highs.zero_all_clocks();
        let _ = self
            .highs
            .set_option_value_bool("rust_node_reoptimization", false);
        let call = self.highs.run();
        let _ = self
            .highs
            .set_option_value_bool("rust_node_reoptimization", true);
        answer.iterations +=
            u64::try_from(self.highs.get_info().simplex_iteration_count).unwrap_or(0);
        answer.status = map_status(*self.highs.get_model_status(), call);
        if answer.status == Status::Optimal && !self.point_is_feasible(limits.primal_tolerance) {
            require_ok(
                self.highs.clear_solver(),
                "discard the invalid retried solution",
            )?;
            answer.status = Status::NumericalFailure;
        }
        Ok(())
    }

    fn solve_loaded(
        &mut self,
        limits: Limits,
        cancel: &CancellationToken,
        began: Instant,
        reused: bool,
    ) -> Result<Answer> {
        let mut answer = empty_answer(Status::NumericalFailure);
        answer.reused = reused;
        let seconds = limits
            .seconds
            .map_or(f64::INFINITY, |s| s - began.elapsed().as_secs_f64());
        if seconds <= 0. {
            answer.status = Status::TimeLimit;
            return Ok(answer);
        }
        let tolerances = [limits.primal_tolerance, limits.dual_tolerance];
        let integers = [
            HighsInt::try_from(limits.iterations).unwrap_or(HighsInt::MAX),
            if limits.unweighted { 0 } else { -1 },
        ];
        let current = (tolerances.map(f64::to_bits), integers);
        // A result for the identical admitted LP is still valid. A model
        // change invalidates this status even if basic membership is unchanged.
        let previous = reused
            && self
                .last_node_options
                .is_some_and(|(tol, _)| tol == current.0)
            && *self.highs.get_model_status() == HighsModelStatus::Optimal
            && self.highs.get_solution().value_valid
            && self.highs.get_solution().dual_valid;
        let (run_started, extraction_started) = if previous {
            if cancel.is_cancelled() {
                answer.status = Status::Cancelled;
                return Ok(answer);
            }
            answer.status = Status::Optimal;
            let now = Instant::now();
            (now, now)
        } else {
            require_ok(
                self.highs.set_option_value_double("time_limit", seconds),
                "time_limit",
            )?;
            if self.last_node_options != Some(current) {
                for (key, value) in ["primal_feasibility_tolerance", "dual_feasibility_tolerance"]
                    .into_iter()
                    .zip(tolerances)
                {
                    require_ok(self.highs.set_option_value_double(key, value), key)?;
                }
                for (key, value) in [
                    "simplex_iteration_limit",
                    "simplex_dual_edge_weight_strategy",
                ]
                .into_iter()
                .zip(integers)
                {
                    require_ok(self.highs.set_option_value_int(key, value), key)?;
                }
                self.last_node_options = Some(current);
            }
            self.highs.zero_all_clocks();
            interrupt(&mut self.highs, cancel)?;
            let run_started = Instant::now();
            let call = self.highs.run();
            answer.status = map_status(*self.highs.get_model_status(), call);
            answer.iterations =
                u64::try_from(self.highs.get_info().simplex_iteration_count).unwrap_or(0);
            if answer.status == Status::Optimal && !self.point_is_feasible(limits.primal_tolerance)
            {
                self.retry_after_feasibility_check(&mut answer, limits, cancel, began)?;
            }
            (run_started, Instant::now())
        };
        let basis = self.highs.get_basis();
        if matches!(
            answer.status,
            Status::Optimal | Status::Infeasible | Status::Unbounded
        ) && basis.valid
        {
            answer.basis = basis
                .col_status
                .iter()
                .chain(&basis.row_status)
                .zip(self.lower.iter().zip(&self.upper))
                .map(|(&side, (&lo, &hi))| decode(side, lo, hi))
                .collect();
            if self.m > 0 {
                self.basic_scratch.resize(self.m, 0);
                require_ok(
                    self.highs
                        .get_basic_variables(Some(&mut self.basic_scratch)),
                    "get basic variables",
                )?;
            }
            answer.basic = self
                .basic_scratch
                .iter()
                .copied()
                .map(|j| {
                    if j >= 0 {
                        j as usize
                    } else {
                        self.n + (!j) as usize
                    }
                })
                .collect();
        }
        self.basis.clone_from(&answer.basis);
        if answer.status == Status::Optimal {
            let solution = self.highs.get_solution();
            if !solution.value_valid || !solution.dual_valid {
                return Err(Error::Backend(
                    "highs-rust: optimal node has no valid primal-dual solution".into(),
                ));
            }
            answer.values = solution
                .col_value
                .iter()
                .chain(&solution.row_value)
                .copied()
                .collect();
            answer.reduced_costs = solution
                .col_dual
                .iter()
                .chain(&solution.row_dual)
                .copied()
                .collect();
            answer.row_duals = solution.row_dual.clone();
        }
        // An unavailable ray must not trigger an auxiliary solve.
        let mut available = false;
        if self.m > 0 && answer.status == Status::Infeasible {
            require_ok(
                self.highs.get_dual_ray(&mut available, None),
                "query dual ray",
            )?;
            if available {
                let mut ray = vec![0.; self.m];
                require_ok(
                    self.highs.get_dual_ray(&mut available, Some(&mut ray)),
                    "get dual ray",
                )?;
                answer.dual_ray = available.then_some(ray);
            }
        }
        if self.m > 0 && answer.status == Status::Unbounded {
            require_ok(
                self.highs.get_primal_ray(&mut available, None),
                "query primal ray",
            )?;
            if available {
                let mut ray = vec![0.; self.n];
                require_ok(
                    self.highs.get_primal_ray(&mut available, Some(&mut ray)),
                    "get primal ray",
                )?;
                answer.primal_ray = available.then_some(ray);
            }
        }
        record_reference_timing(
            answer.reused,
            (run_started - began).as_secs_f64(),
            (extraction_started - run_started).as_secs_f64(),
            extraction_started.elapsed().as_secs_f64(),
        );
        Ok(answer)
    }
}

fn empty_answer(status: Status) -> Answer {
    Answer {
        status,
        iterations: 0,
        basic: Vec::new(),
        basis: Vec::new(),
        values: Vec::new(),
        reduced_costs: Vec::new(),
        row_duals: Vec::new(),
        dual_ray: None,
        primal_ray: None,
        reused: false,
    }
}

type ChangeBounds = fn(
    &mut Highs,
    HighsInt,
    Option<&[HighsInt]>,
    Option<&[f64]>,
    Option<&[f64]>,
) -> highs_rust::lp_data::highs_status::HighsStatus;

impl Drop for Port {
    fn drop(&mut self) {
        if std::env::var_os("LPIP_SIMPLEX_NODE_STATS").is_none() {
            return;
        }
        let mut counters = vec![format!("feasibility_retries={}", self.feasibility_retries)];
        for key in [
            "primal_reuses",
            "dual_reuses",
            "primal_rebuilds",
            "dual_rebuilds",
            "delta_ftrans",
            "sibling_restores",
            "first_rebuilds_saved",
            "edge_weight_btrans",
            "factorizations",
            "prepared_snapshots",
            "factor_checks",
            "factor_checks_reused",
            "optimal_checks",
            "clean_kkt_checks",
        ] {
            let mut value = 0;
            if self
                .highs
                .get_info_value_int(&format!("rust_node_{key}"), &mut value)
                == highs_rust::lp_data::highs_status::HighsStatus::Ok
            {
                counters.push(format!("{key}={value}"));
            }
        }
        eprintln!("node simplex {}x{} {}", self.m, self.n, counters.join(" "));
    }
}

impl Engine for Port {
    fn solve(&mut self, request: Request, cancel: &CancellationToken) -> Result<Answer> {
        if self.failed {
            return Err(Error::Backend(
                "highs-rust: previous node LP call failed".into(),
            ));
        }
        let result = guarded(|| self.run(request, cancel));
        self.failed = result.is_err();
        result
    }

    fn solve_bound_edits(
        &mut self,
        edits: &[BoundEdit],
        basis: &[Side],
        limits: Limits,
        cancel: &CancellationToken,
    ) -> Option<Result<Answer>> {
        if self.failed || self.pending.is_some() || self.n == 0 {
            return None;
        }
        let result = guarded(|| self.run_bound_edits(edits, basis, limits, cancel));
        self.failed = result.is_err();
        Some(result)
    }

    fn keep_parent_basis(&mut self) {
        if self.pending.is_none() && !self.failed {
            let _ = self
                .highs
                .set_option_value_bool("rust_node_keep_parent_basis", true);
        }
    }

    fn tableau_row(&mut self, row: usize, weights: &mut [f64]) -> bool {
        if self.failed || row >= self.m || weights.len() != self.m {
            return false;
        }
        // The seam asks for row weights of B⁻¹ to aggregate the original rows.
        // get_reduced_row returns B⁻¹ A and has the wrong dimension.
        let result = guarded(|| {
            require_ok(
                self.highs
                    .get_basis_inverse_row(index(row)?, Some(weights), None, None),
                "read node basis inverse row",
            )
        });
        if result.is_err() {
            self.failed = true;
            return false;
        }
        weights.iter().all(|v| v.is_finite())
    }
}

fn node_basis(sides: &[Side], n: usize, alien: bool) -> HighsBasis {
    let (cols, rows) = sides.split_at(n);
    HighsBasis {
        alien,
        was_alien: alien,
        col_status: cols.iter().copied().map(encode).collect(),
        row_status: rows.iter().copied().map(encode).collect(),
        ..HighsBasis::default()
    }
}

fn encode(side: Side) -> HighsBasisStatus {
    match side {
        Side::Lower => HighsBasisStatus::Lower,
        Side::Basic => HighsBasisStatus::Basic,
        Side::Upper => HighsBasisStatus::Upper,
        Side::Zero => HighsBasisStatus::Zero,
    }
}

fn decode(status: HighsBasisStatus, lower: f64, upper: f64) -> Side {
    match status {
        HighsBasisStatus::Lower => Side::Lower,
        HighsBasisStatus::Basic => Side::Basic,
        HighsBasisStatus::Upper => Side::Upper,
        HighsBasisStatus::Zero => Side::Zero,
        HighsBasisStatus::Nonbasic if lower.is_finite() => Side::Lower,
        HighsBasisStatus::Nonbasic if upper.is_finite() => Side::Upper,
        HighsBasisStatus::Nonbasic => Side::Zero,
    }
}
