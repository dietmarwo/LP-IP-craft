//! HiGHS 1.16.0 C API adapter for the benchmark binding only.
use lp_ip_craft::{CancellationToken, Error, Result, Status};
use lp_ip_craft_native::simplex_ab::{Answer, Engine, Matrix, Request, Side};
use std::ffi::{c_char, c_void};
use std::ptr::{NonNull, null_mut};
use std::time::Instant;

type Ptr = *mut c_void;
type Callback = unsafe extern "C" fn(i32, *const c_char, Ptr, *mut i32, Ptr);
type ChangeBounds = unsafe extern "C" fn(Ptr, i32, *const i32, *const f64, *const f64) -> i32;

#[link(name = "highs")]
unsafe extern "C" {
    fn Highs_create() -> Ptr;
    fn Highs_destroy(h: Ptr);
    fn Highs_getSizeofHighsInt(h: Ptr) -> i32;
    fn Highs_versionMajor() -> i32;
    fn Highs_versionMinor() -> i32;
    fn Highs_versionPatch() -> i32;
    fn Highs_setBoolOptionValue(h: Ptr, key: *const c_char, val: i32) -> i32;
    fn Highs_setIntOptionValue(h: Ptr, key: *const c_char, val: i32) -> i32;
    fn Highs_setDoubleOptionValue(h: Ptr, key: *const c_char, val: f64) -> i32;
    fn Highs_setStringOptionValue(h: Ptr, key: *const c_char, val: *const c_char) -> i32;
    fn Highs_passLp(
        h: Ptr,
        n: i32,
        m: i32,
        nz: i32,
        format: i32,
        sense: i32,
        offset: f64,
        costs: *const f64,
        lower: *const f64,
        upper: *const f64,
        row_lower: *const f64,
        row_upper: *const f64,
        start: *const i32,
        index: *const i32,
        value: *const f64,
    ) -> i32;
    fn Highs_getNumNz(h: Ptr) -> i32;
    fn Highs_changeColsBoundsBySet(
        h: Ptr,
        n: i32,
        set: *const i32,
        l: *const f64,
        u: *const f64,
    ) -> i32;
    fn Highs_changeRowsBoundsBySet(
        h: Ptr,
        n: i32,
        set: *const i32,
        l: *const f64,
        u: *const f64,
    ) -> i32;
    fn Highs_changeColsCostBySet(h: Ptr, n: i32, indices: *const i32, costs: *const f64) -> i32;
    fn Highs_setBasis(h: Ptr, column: *const i32, row: *const i32) -> i32;
    fn Highs_getBasis(h: Ptr, column: *mut i32, row: *mut i32) -> i32;
    fn Highs_getBasicVariables(h: Ptr, basic: *mut i32) -> i32;
    fn Highs_getBasisInverseRow(
        h: Ptr,
        row: i32,
        values: *mut f64,
        nnz: *mut i32,
        index: *mut i32,
    ) -> i32;
    fn Highs_run(h: Ptr) -> i32;
    fn Highs_zeroAllClocks(h: Ptr) -> i32;
    fn Highs_getModelStatus(h: Ptr) -> i32;
    fn Highs_getIntInfoValue(h: Ptr, key: *const c_char, value: *mut i32) -> i32;
    fn Highs_getSolution(h: Ptr, x: *mut f64, d: *mut f64, row: *mut f64, y: *mut f64) -> i32;
    fn Highs_getDualRay(h: Ptr, present: *mut i32, values: *mut f64) -> i32;
    fn Highs_getPrimalRay(h: Ptr, present: *mut i32, values: *mut f64) -> i32;
    fn Highs_setCallback(h: Ptr, cb: Option<Callback>, data: Ptr) -> i32;
    fn Highs_startCallback(h: Ptr, kind: i32) -> i32;
}

struct Handle(NonNull<c_void>);

// The object is uniquely owned. The A/B driver is serial, and the handle is
// used only through &mut self, including in the synchronous C callback.
unsafe impl Send for Handle {}

impl Drop for Handle {
    fn drop(&mut self) {
        // SAFETY: this is the unique pointer from Highs_create.
        unsafe { Highs_destroy(self.0.as_ptr()) }
    }
}

fn ok(status: i32, operation: &str) -> Result<()> {
    if status < 0 {
        return Err(Error::Backend(format!(
            "HiGHS simplex A/B: {operation} returned {status}"
        )));
    }
    Ok(())
}

fn index(value: usize) -> Result<i32> {
    i32::try_from(value).map_err(|_| Error::Unsupported("32-bit HiGHS matrix index".into()))
}

pub fn factory(matrix: Matrix) -> Result<Box<dyn Engine>> {
    // SAFETY: we check the required version and 32-bit C ABI before passing arrays.
    let h = Handle(
        NonNull::new(unsafe { Highs_create() })
            .ok_or_else(|| Error::Backend("HiGHS simplex A/B: create failed".into()))?,
    );
    let ptr = h.0.as_ptr();
    unsafe {
        if Highs_getSizeofHighsInt(ptr) != 4
            || (
                Highs_versionMajor(),
                Highs_versionMinor(),
                Highs_versionPatch(),
            ) != (1, 16, 0)
        {
            return Err(Error::Unsupported(
                "the simplex A/B requires 32-bit HiGHS 1.16.0".into(),
            ));
        }
        ok(
            Highs_setBoolOptionValue(ptr, c"output_flag".as_ptr(), 0),
            "output",
        )?;
        for (key, value) in [
            (c"presolve", c"off"),
            (c"parallel", c"off"),
            (c"solver", c"simplex"),
        ] {
            ok(
                Highs_setStringOptionValue(ptr, key.as_ptr(), value.as_ptr()),
                "string option",
            )?;
        }
        for (key, value) in [
            (c"threads", 1),
            (c"random_seed", 0),
            (c"simplex_strategy", 1),
        ] {
            ok(
                Highs_setIntOptionValue(ptr, key.as_ptr(), value),
                "serial dual options",
            )?;
        }
        ok(
            Highs_setDoubleOptionValue(ptr, c"small_matrix_value".as_ptr(), 1e-12),
            "small coefficients",
        )?;
        ok(
            Highs_setDoubleOptionValue(ptr, c"large_matrix_value".as_ptr(), 1e25),
            "large coefficients",
        )?;
        ok(
            Highs_setDoubleOptionValue(ptr, c"infinite_bound".as_ptr(), 1e30),
            "infinite bound",
        )?;
    }
    Ok(Box::new(Highs {
        h,
        n: matrix.cols,
        m: matrix.rows,
        pending: Some(matrix),
        lower: vec![],
        upper: vec![],
        costs: vec![],
        basis: vec![],
    }))
}

struct Highs {
    h: Handle,
    n: usize,
    m: usize,
    pending: Option<Matrix>,
    lower: Vec<f64>,
    upper: Vec<f64>,
    costs: Vec<f64>,
    basis: Vec<Side>,
}

fn encode(side: Side) -> i32 {
    match side {
        Side::Lower => 0,
        Side::Basic => 1,
        Side::Upper => 2,
        Side::Zero => 3,
    }
}

fn decode(code: i32, lower: f64, upper: f64) -> Side {
    match code {
        0 => Side::Lower,
        1 => Side::Basic,
        2 => Side::Upper,
        3 => Side::Zero,
        _ if lower.is_finite() => Side::Lower,
        _ if upper.is_finite() => Side::Upper,
        _ => Side::Zero,
    }
}

unsafe extern "C" fn interrupt(_: i32, _: *const c_char, _: Ptr, flag: *mut i32, data: Ptr) {
    // SAFETY: HighsCallbackDataIn starts with an int. The Rust token stays
    // alive through the synchronous Highs_run call that registered it.
    unsafe {
        if (*data.cast::<CancellationToken>()).is_cancelled() {
            *flag = 1;
        }
    }
}

impl Highs {
    fn refresh(&mut self, r: &Request) -> Result<bool> {
        let h = self.h.0.as_ptr();
        if r.lower
            .iter()
            .chain(&r.upper)
            .any(|x| x.is_finite() && x.abs() >= 1e30)
        {
            return Err(Error::Unsupported(
                "finite bound outside the HiGHS adapter range".into(),
            ));
        }
        if let Some(a) = self.pending.take() {
            let start: Vec<_> = a.starts.into_iter().map(index).collect::<Result<_>>()?;
            let indices: Vec<_> = a.indices.into_iter().map(index).collect::<Result<_>>()?;
            let nz = index(indices.len())?;
            // SAFETY: all vectors match the matrix and its row/column dimensions.
            unsafe {
                ok(
                    Highs_passLp(
                        h,
                        index(self.n)?,
                        index(self.m)?,
                        nz,
                        1,
                        1,
                        0.,
                        r.costs.as_ptr(),
                        r.lower.as_ptr(),
                        r.upper.as_ptr(),
                        r.lower[self.n..].as_ptr(),
                        r.upper[self.n..].as_ptr(),
                        start.as_ptr(),
                        indices.as_ptr(),
                        a.values.as_ptr(),
                    ),
                    "load LP",
                )?;
                if Highs_getNumNz(h) != nz {
                    return Err(Error::Unsupported(
                        "HiGHS changed the LP matrix sparsity".into(),
                    ));
                }
            }
        } else {
            for (range, f) in [
                (0..self.n, Highs_changeColsBoundsBySet as ChangeBounds),
                (
                    self.n..self.n + self.m,
                    Highs_changeRowsBoundsBySet as ChangeBounds,
                ),
            ] {
                let mut indices = Vec::new();
                let mut lower = Vec::new();
                let mut upper = Vec::new();
                let offset = range.start;
                for j in range {
                    if r.lower[j] != self.lower[j] || r.upper[j] != self.upper[j] {
                        indices.push(index(j - offset)?);
                        lower.push(r.lower[j]);
                        upper.push(r.upper[j]);
                    }
                }
                if !indices.is_empty() {
                    // SAFETY: all arrays have one item per changed bound.
                    ok(
                        unsafe {
                            f(
                                h,
                                index(indices.len())?,
                                indices.as_ptr(),
                                lower.as_ptr(),
                                upper.as_ptr(),
                            )
                        },
                        "change bounds",
                    )?;
                }
            }
            let mut indices = Vec::new();
            let mut costs = Vec::new();
            for (j, (&previous, &next)) in self.costs.iter().zip(&r.costs).enumerate() {
                if previous != next {
                    indices.push(index(j)?);
                    costs.push(next);
                }
            }
            if !indices.is_empty() {
                // SAFETY: both arrays have one item per changed cost.
                ok(
                    unsafe {
                        Highs_changeColsCostBySet(
                            h,
                            index(indices.len())?,
                            indices.as_ptr(),
                            costs.as_ptr(),
                        )
                    },
                    "change costs",
                )?;
            }
        }
        self.lower.clone_from(&r.lower);
        self.upper.clone_from(&r.upper);
        self.costs.clone_from(&r.costs);
        let reused = self.basis == r.basis;
        if !reused && self.m > 0 {
            let encoded: Vec<_> = r.basis.iter().copied().map(encode).collect();
            // SAFETY: arrays have one slot per column and row.
            ok(
                unsafe { Highs_setBasis(h, encoded.as_ptr(), encoded[self.n..].as_ptr()) },
                "restore basis",
            )?;
        }
        Ok(reused)
    }
}

impl Engine for Highs {
    fn solve(&mut self, r: Request, cancel: &CancellationToken) -> Result<Answer> {
        let started = Instant::now();
        let h = self.h.0.as_ptr();
        let mut result = Answer {
            status: Status::NumericalFailure,
            iterations: 0,
            basic: vec![],
            basis: vec![],
            values: vec![],
            reduced_costs: vec![],
            row_duals: vec![],
            dual_ray: None,
            primal_ray: None,
            reused: self.refresh(&r)?,
        };
        if self.n == 0 {
            if let Some(i) = (0..self.m).find(|&i| r.lower[i] > 0. || r.upper[i] < 0.) {
                result.status = Status::Infeasible;
                let mut ray = vec![0.; self.m];
                ray[i] = 1.;
                result.dual_ray = Some(ray);
            } else {
                result.status = Status::Optimal;
                result.basic = (0..self.m).collect();
                result.basis = vec![Side::Basic; self.m];
                result.values = vec![0.; self.m];
                result.reduced_costs = vec![0.; self.m];
                result.row_duals = vec![0.; self.m];
            }
            return Ok(result);
        }
        let seconds = r.seconds.map(|s| s - started.elapsed().as_secs_f64());
        if seconds.is_some_and(|s| s <= 0.) {
            result.status = Status::TimeLimit;
            return Ok(result);
        }
        // SAFETY: the unique handle and all arrays remain live through this call.
        // Only Highs_run invokes the callback; it is removed before token release.
        unsafe {
            for (key, value) in [
                (c"time_limit", seconds.unwrap_or(f64::INFINITY)),
                (c"primal_feasibility_tolerance", r.primal_tolerance),
                (c"dual_feasibility_tolerance", r.dual_tolerance),
            ] {
                ok(
                    Highs_setDoubleOptionValue(h, key.as_ptr(), value),
                    "run tolerance or deadline",
                )?;
            }
            ok(
                Highs_setIntOptionValue(
                    h,
                    c"simplex_iteration_limit".as_ptr(),
                    r.iterations.min(i32::MAX as u64) as i32,
                ),
                "iteration limit",
            )?;
            ok(
                Highs_setIntOptionValue(
                    h,
                    c"simplex_dual_edge_weight_strategy".as_ptr(),
                    if r.unweighted { 0 } else { -1 },
                ),
                "pricing",
            )?;
            ok(Highs_zeroAllClocks(h), "reset clock")?;
            ok(
                Highs_setCallback(
                    h,
                    Some(interrupt),
                    std::ptr::from_ref(cancel).cast_mut().cast(),
                ),
                "callback",
            )?;
            ok(Highs_startCallback(h, 1), "start simplex callback")?;
            let code = Highs_run(h);
            ok(Highs_setCallback(h, None, null_mut()), "clear callback")?;
            let mut iterations = 0;
            let got_info =
                Highs_getIntInfoValue(h, c"simplex_iteration_count".as_ptr(), &mut iterations);
            if got_info >= 0 {
                result.iterations = iterations.max(0) as u64;
            }
            let status = Highs_getModelStatus(h);
            result.status = match status {
                6 | 7 if code >= 0 => Status::Optimal,
                8 if code >= 0 => Status::Infeasible,
                10 if code >= 0 => Status::Unbounded,
                13 => Status::TimeLimit,
                14 => Status::IterationLimit,
                17 | 19 => Status::Cancelled,
                _ => Status::NumericalFailure,
            };
            let mut basis = vec![4; self.n + self.m];
            let mut basic = vec![0; self.m];
            if matches!(
                result.status,
                Status::Optimal | Status::Infeasible | Status::Unbounded
            ) && Highs_getBasis(h, basis.as_mut_ptr(), basis[self.n..].as_mut_ptr()) >= 0
                && (self.m == 0 || Highs_getBasicVariables(h, basic.as_mut_ptr()) >= 0)
            {
                result.basic = basic
                    .into_iter()
                    .map(|j| {
                        if j >= 0 {
                            j as usize
                        } else {
                            self.n + (-1_i64 - j as i64) as usize
                        }
                    })
                    .collect();
                result.basis = basis
                    .into_iter()
                    .enumerate()
                    .map(|(j, code)| decode(code, r.lower[j], r.upper[j]))
                    .collect();
            }
            self.basis.clone_from(&result.basis);
            if result.status == Status::Optimal {
                result.values = vec![0.; self.n + self.m];
                result.reduced_costs = vec![0.; self.n + self.m];
                result.row_duals = vec![0.; self.m];
                if Highs_getSolution(
                    h,
                    result.values.as_mut_ptr(),
                    result.reduced_costs.as_mut_ptr(),
                    result.values[self.n..].as_mut_ptr(),
                    result.row_duals.as_mut_ptr(),
                ) < 0
                {
                    result.status = Status::NumericalFailure;
                }
                for (d, y) in result.reduced_costs[self.n..]
                    .iter_mut()
                    .zip(&result.row_duals)
                {
                    *d = *y;
                }
            }
            // Query availability before asking for a ray. Fetching a missing
            // ray could otherwise start an auxiliary solve outside the budget.
            let mut present = 0;
            if self.m > 0
                && result.status == Status::Infeasible
                && Highs_getDualRay(h, &mut present, null_mut()) >= 0
                && present != 0
            {
                let mut ray = vec![0.; self.m];
                if Highs_getDualRay(h, &mut present, ray.as_mut_ptr()) >= 0 && present != 0 {
                    result.dual_ray = Some(ray);
                }
            }
            if self.m > 0
                && result.status == Status::Unbounded
                && Highs_getPrimalRay(h, &mut present, null_mut()) >= 0
                && present != 0
            {
                let mut ray = vec![0.; self.n];
                if Highs_getPrimalRay(h, &mut present, ray.as_mut_ptr()) >= 0 && present != 0 {
                    result.primal_ray = Some(ray);
                }
            }
        }
        Ok(result)
    }

    fn tableau_row(&mut self, row: usize, weights: &mut [f64]) -> bool {
        // SAFETY: the LP has exactly weights.len() active rows.
        unsafe {
            weights.len() == self.m
                && row < self.m
                && Highs_getBasisInverseRow(
                    self.h.0.as_ptr(),
                    row as i32,
                    weights.as_mut_ptr(),
                    null_mut(),
                    null_mut(),
                ) >= 0
        }
    }
}
