use std::ops::Range;
use std::time::Instant;

use highs_rust::highs::Highs;
use highs_rust::lp_data::hconst::{HighsBasisStatus, MatrixFormat};
use highs_rust::lp_data::highs_lp::HighsLp;
use highs_rust::lp_data::hstruct::HighsBasis;
use highs_rust::util::highs_int::HighsInt;
use highs_rust::util::highs_sparse_matrix::HighsSparseMatrix;
use lp_ip_craft::{CancellationToken, Error, Result, Status};
use lp_ip_craft_native::simplex_ab::{Answer, Engine, Matrix, Request, Side};

use crate::convert::{index, indices};
use crate::{guarded, interrupt, map_status, require_ok};

/// On the search thread, create a simplex instance for one node-LP matrix.
pub fn factory(matrix: Matrix) -> Result<Box<dyn Engine>> {
    guarded(|| {
        let n = matrix.cols;
        let m = matrix.rows;
        let mut highs = Highs::new();
        require_ok(highs.set_option_value_bool("output_flag", false), "output")?;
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
    last_node_options: Option<([u64; 2], [HighsInt; 2])>,
}

impl Port {
    fn refresh(&mut self, r: &Request) -> Result<bool> {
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
            self.update_bounds(0..self.n, r, Highs::change_cols_bounds_by_set)?;
            self.update_bounds(self.n..self.n + self.m, r, Highs::change_rows_bounds_by_set)?;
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
        let reused = self.basis == r.basis;
        if !reused && self.m > 0 {
            let (cols, rows) = r.basis.split_at(self.n);
            let basis = HighsBasis {
                col_status: cols.iter().copied().map(encode).collect(),
                row_status: rows.iter().copied().map(encode).collect(),
                ..HighsBasis::default()
            };
            require_ok(
                self.highs.set_basis(&basis, b"simplex-ab"),
                "restore node basis",
            )?;
            self.basis.clone_from(&r.basis);
        }
        Ok(reused)
    }

    fn update_bounds(
        &mut self,
        range: Range<usize>,
        r: &Request,
        change: ChangeBounds,
    ) -> Result<()> {
        let (set, lower, upper) = &mut self.bound_edits;
        set.clear();
        lower.clear();
        upper.clear();
        let start = range.start;
        for j in range {
            if self.lower[j] != r.lower[j] || self.upper[j] != r.upper[j] {
                set.push(index(j - start)?);
                lower.push(r.lower[j]);
                upper.push(r.upper[j]);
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
        let mut answer = Answer {
            status: Status::NumericalFailure,
            iterations: 0,
            basic: Vec::new(),
            basis: Vec::new(),
            values: Vec::new(),
            reduced_costs: Vec::new(),
            row_duals: Vec::new(),
            dual_ray: None,
            primal_ray: None,
            reused: false,
        };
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
        answer.reused = self.refresh(&r)?;
        let seconds = r
            .seconds
            .map_or(f64::INFINITY, |s| s - began.elapsed().as_secs_f64());
        if seconds <= 0. {
            answer.status = Status::TimeLimit;
            return Ok(answer);
        }
        require_ok(
            self.highs.set_option_value_double("time_limit", seconds),
            "time_limit",
        )?;
        let tolerances = [r.primal_tolerance, r.dual_tolerance];
        let integers = [
            HighsInt::try_from(r.iterations).unwrap_or(HighsInt::MAX),
            if r.unweighted { 0 } else { -1 },
        ];
        let current = (tolerances.map(f64::to_bits), integers);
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
        let call = self.highs.run();
        answer.status = map_status(*self.highs.get_model_status(), call);
        answer.iterations =
            u64::try_from(self.highs.get_info().simplex_iteration_count).unwrap_or(0);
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
                .zip(r.lower.iter().zip(&r.upper))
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
        Ok(answer)
    }
}

type ChangeBounds = fn(
    &mut Highs,
    HighsInt,
    Option<&[HighsInt]>,
    Option<&[f64]>,
    Option<&[f64]>,
) -> highs_rust::lp_data::highs_status::HighsStatus;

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
