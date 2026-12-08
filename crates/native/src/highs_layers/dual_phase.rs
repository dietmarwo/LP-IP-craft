// Serial scaled phase-two control and updates from HEkkDual and HEkk.
// HiGHS 1.16.0. See LICENSE-HiGHS.
use super::{
    Factor, FactorClock, FactorHint, HiGhsLp, HighsRandom, IndexedVector, LeavingRows, PriceEntry,
    PriceStrategy, PricingMatrix, RatioFailure, RatioPivot, RatioTest, collect_column, dot_column,
    empty_vector, primal_infeasibility, unit_vector,
};

#[derive(Clone, Copy, Debug)]
pub struct Phase2Options {
    pub pricing: PriceStrategy,
    pub primal_tolerance: f64,
    pub dual_tolerance: f64,
    pub growth_tolerance: f64,
    pub factor_threshold: f64,
    pub factor_tolerance: f64,
    pub skip_unnecessary_reinversion: bool,
    pub force_phase_two: bool,
    pub square_infeasibility: bool,
    pub update_limit: usize,
}

#[derive(Clone, Copy, Debug)]
pub struct SolveDensities {
    pub row: f64,
    pub price: f64,
    pub entering: f64,
    pub flips: f64,
    pub edge: f64,
    pub primal: f64,
    pub dual: f64,
}

#[derive(Debug)]
pub struct Phase2State {
    pub iteration: usize,
    pub basic: Vec<usize>,
    pub movement: Vec<i8>,
    pub permutation: Vec<usize>,
    pub lower: Vec<f64>,
    pub upper: Vec<f64>,
    pub range: Vec<f64>,
    pub costs: Vec<f64>,
    pub shifts: Vec<f64>,
    pub nonbasic_value: Vec<f64>,
    pub reduced_cost: Vec<f64>,
    pub basic_value: Vec<f64>,
    pub weight: Vec<f64>,
    pub infeasibility: Vec<f64>,
    pub leaving_rows: LeavingRows,
    pub random: HighsRandom,
    pub density: SolveDensities,
}

#[derive(Debug)]
pub struct Phase2Pivot {
    pub row: usize,
    pub leaving: usize,
    pub delta: f64,
    pub weight: f64,
    pub ratio: RatioPivot,
    pub hint: FactorHint,
}

#[derive(Debug)]
pub enum Phase2Failure {
    InvalidBasis,
    RequiresPhaseOne,
    RequiresDevex,
    SingularBasis,
    SmallPivot,
    RatioTest(RatioFailure),
    PrimalInfeasibilityCandidate(Vec<f64>),
    NumericalTrouble,
    ExcessivePrimal,
    FreeDualInfeasibility,
}

pub struct SerialPhase2 {
    pub pricing: PricingMatrix,
    pub state: Phase2State,
    pub factor: Factor,
    pub clock: FactorClock,
    pub options: Phase2Options,
    pub dse_known: bool,
}

impl Default for SolveDensities {
    fn default() -> Self {
        Self {
            row: 0.,
            price: 0.,
            entering: 0.,
            flips: 0.,
            edge: 0.,
            primal: 0.,
            dual: 1.,
        }
    }
}

fn average(density: &mut f64, local: f64) {
    *density = 0.95 * *density + 0.05 * local;
}

fn norm_squared(v: &IndexedVector) -> f64 {
    let mut value = 0.;
    for &row in &v.index {
        value += v.values[row] * v.values[row];
    }
    value
}

fn growth_scale(value: f64) -> f64 {
    if value == 0. {
        return 1.;
    }
    let bits = value.to_bits();
    let exponent = ((bits >> 52) & 0x7ff) as i32 - 1023;
    let exact_power = bits & ((1_u64 << 52) - 1) == 0;
    2_f64.powi(-exponent - i32::from(!exact_power))
}

impl SerialPhase2 {
    /// Construct the serial basis for a new scaled LP. External HiGHS basis
    /// statuses have one element per structural and logical variable.
    pub fn new(
        lp: &HiGhsLp,
        statuses: Option<&[u8]>,
        options: Phase2Options,
        seed: u32,
    ) -> Result<Self, Phase2Failure> {
        let cols = lp.matrix.columns;
        let rows = lp.matrix.rows;
        let total = cols + rows;
        let (_, lo, hi) = lp.working_vectors();
        let mut movement = vec![0; total];
        let mut nonbasic = vec![1; total];
        let basic = if let Some(statuses) = statuses {
            if statuses.len() != total || statuses.iter().any(|&status| status > 3) {
                return Err(Phase2Failure::InvalidBasis);
            }
            let mut basic = Vec::with_capacity(rows);
            for (j, &status) in statuses.iter().enumerate() {
                if status == 1 {
                    basic.push(j);
                    nonbasic[j] = 0;
                } else if lo[j] != hi[j] {
                    let signed = match status {
                        0 => 1,
                        2 => -1,
                        _ => 0,
                    };
                    movement[j] = if j < cols { signed } else { -signed };
                }
            }
            basic
        } else {
            nonbasic[cols..].fill(0);
            for j in 0..cols {
                movement[j] = if lo[j] == hi[j] {
                    0
                } else if lo[j].abs() < hi[j].abs() {
                    1
                } else if hi[j].is_finite() {
                    -1
                } else {
                    0
                };
            }
            (cols..total).collect()
        };
        if basic.len() != rows {
            return Err(Phase2Failure::InvalidBasis);
        }
        let pricing = PricingMatrix::new(lp.matrix.clone(), nonbasic);
        let built = Factor::build(
            &lp.matrix,
            &basic,
            options.factor_threshold,
            options.factor_tolerance,
        )
        .ok_or(Phase2Failure::SingularBasis)?;
        let mut random = HighsRandom::seed(seed);
        // initialiseEkk prepares random vectors before initialiseForSolve
        // generates a fresh set for the actual call.
        random.simplex_vectors(cols, rows);
        let state = Phase2State {
            iteration: 0,
            basic: built.basics,
            movement,
            permutation: Vec::new(),
            lower: lo,
            upper: hi,
            range: Vec::new(),
            costs: vec![0.; total],
            shifts: vec![0.; total],
            nonbasic_value: vec![0.; total],
            reduced_cost: vec![0.; total],
            basic_value: vec![0.; rows],
            weight: vec![1.; rows],
            infeasibility: vec![0.; rows],
            leaving_rows: LeavingRows::from_snapshot(Vec::new(), false, 0., rows),
            random,
            density: SolveDensities::default(),
        };
        Ok(Self {
            pricing,
            state,
            factor: built.factor,
            clock: FactorClock {
                build_ticks: built.ticks,
                ..FactorClock::default()
            },
            options,
            dse_known: false,
        })
    }

    /// Initialise phase two after loading an LP or changing its bounds.
    /// The caller may reuse the basis and generator across calls.
    pub fn prepare(
        &mut self,
        lp: &HiGhsLp,
        perturbation_multiplier: f64,
    ) -> Result<bool, Phase2Failure> {
        let cols = self.pricing.matrix.columns;
        let rows = self.pricing.matrix.rows;
        let (cost, lo, hi) = lp.working_vectors();
        self.state.lower = lo;
        self.state.upper = hi;
        self.state.range = self
            .state
            .lower
            .iter()
            .zip(&self.state.upper)
            .map(|(l, u)| u - l)
            .collect();
        self.state.costs.clone_from(&cost);
        self.state.shifts.fill(0.);
        self.state.density = SolveDensities::default();
        self.state.iteration = 0;
        let (permutation, random_values) = self.state.random.simplex_vectors(cols, rows);
        self.state.permutation = permutation;
        self.initialise_nonbasic();
        self.recompute_primal();
        self.recompute_dual();
        let (primal_count, primal_max) = self.primal_infeasibilities();
        let dual_max = self.dual_infeasibility();
        if primal_count == 0 && dual_max <= self.options.dual_tolerance {
            // HEkk::getSolution exports basic values through its work array.
            // A subsequent bounds-only call retains those slots.
            for (&j, &value) in self.state.basic.iter().zip(&self.state.basic_value) {
                self.state.nonbasic_value[j] = value;
            }
            return Ok(true);
        }
        self.options.force_phase_two |= dual_max * dual_max < self.options.dual_tolerance;
        let near_optimal = (dual_max <= self.options.dual_tolerance
            || self.options.force_phase_two)
            && primal_count < 1000
            && primal_max < 1e-3;
        if !near_optimal && perturbation_multiplier != 0. {
            self.perturb_costs(perturbation_multiplier, &random_values);
        }
        if !self.dse_known {
            if self.state.basic.iter().any(|&j| j < cols) {
                if near_optimal {
                    return Err(Phase2Failure::RequiresDevex);
                }
                for row in 0..rows {
                    let mut ep = unit_vector(rows, row, false);
                    self.factor.btran(&mut ep, self.state.density.row);
                    average(
                        &mut self.state.density.row,
                        ep.index.len() as f64 / rows as f64,
                    );
                    self.state.weight[row] = norm_squared(&ep);
                }
            }
            self.dse_known = true;
        }
        if !near_optimal {
            self.recompute_dual();
            if !self.options.force_phase_two
                && self.dual_infeasibility() >= self.options.dual_tolerance
            {
                return Err(Phase2Failure::RequiresPhaseOne);
            }
        }
        self.rebuild(FactorHint::None)?;
        Ok(false)
    }

    fn initialise_nonbasic(&mut self) {
        let state = &mut self.state;
        for (j, &nonbasic) in self.pricing.nonbasic().iter().enumerate() {
            if nonbasic == 0 {
                state.movement[j] = 0;
                continue;
            }
            let lo = state.lower[j];
            let hi = state.upper[j];
            let (movement, value) = if lo == hi {
                (0, lo)
            } else if lo.is_finite() {
                if hi.is_finite() && state.movement[j] == -1 {
                    (-1, hi)
                } else {
                    (1, lo)
                }
            } else if hi.is_finite() {
                (-1, hi)
            } else {
                (0, 0.)
            };
            state.movement[j] = movement;
            state.nonbasic_value[j] = value;
        }
    }

    fn primal_infeasibilities(&self) -> (usize, f64) {
        let mut count = 0;
        let mut max = 0_f64;
        for (&j, &value) in self.state.basic.iter().zip(&self.state.basic_value) {
            let v = (self.state.lower[j] - value).max(value - self.state.upper[j]);
            if v > self.options.primal_tolerance {
                count += 1;
                max = max.max(v);
            }
        }
        (count, max)
    }

    fn dual_infeasibility(&self) -> f64 {
        let mut maximum = 0_f64;
        for (j, &nonbasic) in self.pricing.nonbasic().iter().enumerate() {
            if nonbasic == 0 {
                continue;
            }
            let dual = self.state.reduced_cost[j];
            let violation = if self.state.lower[j] == f64::NEG_INFINITY
                && self.state.upper[j] == f64::INFINITY
            {
                dual.abs()
            } else {
                -f64::from(self.state.movement[j]) * dual
            };
            maximum = maximum.max(violation);
        }
        maximum
    }

    fn perturb_costs(&mut self, multiplier: f64, random: &[f64]) {
        let state = &mut self.state;
        let cols = self.pricing.matrix.columns;
        let mut max_cost = state.costs[..cols]
            .iter()
            .map(|c| c.abs())
            .fold(0., f64::max);
        if max_cost == 0. {
            max_cost = 1.;
        }
        if max_cost > 100. {
            max_cost = max_cost.sqrt().sqrt();
        }
        let boxed = state.range.iter().filter(|&&range| range < 1e30).count();
        if (boxed as f64) / (state.range.len() as f64) < 0.01 {
            max_cost = max_cost.min(1.);
        }
        let base = multiplier * 5e-7 * max_cost;
        for (j, &random) in random.iter().enumerate().take(cols) {
            let lo = state.lower[j];
            let hi = state.upper[j];
            let cost = &mut state.costs[j];
            let shift = (1. + random) * (cost.abs() + 1.) * base;
            if lo == f64::NEG_INFINITY && hi == f64::INFINITY || lo == hi {
                continue;
            }
            let positive = hi == f64::INFINITY || (lo != f64::NEG_INFINITY && *cost >= 0.);
            *cost += if positive { shift } else { -shift };
        }
        let base = multiplier * 1e-12;
        for (cost, &random) in state.costs[cols..].iter_mut().zip(&random[cols..]) {
            *cost += (0.5 - random) * base;
        }
    }

    pub fn step(&mut self) -> Result<Option<Phase2Pivot>, Phase2Failure> {
        let Some((row, mut ep)) = self.choose_leaving() else {
            return Ok(None);
        };
        let leaving = self.state.basic[row];
        let delta = if self.state.basic_value[row] < self.state.lower[leaving] {
            self.state.basic_value[row] - self.state.lower[leaving]
        } else {
            self.state.basic_value[row] - self.state.upper[leaving]
        };
        let weight = self.state.weight[row];
        let (packed, ratio) = match self.choose_entering(&ep, delta) {
            Err(Phase2Failure::RatioTest(RatioFailure::NonpositiveStepOrNoCandidates)) => {
                let sign = if delta < 0. { -1. } else { 1. };
                let mut ray = ep.values;
                for coefficient in &mut ray {
                    if *coefficient != 0. {
                        *coefficient *= sign;
                    }
                }
                return Err(Phase2Failure::PrimalInfeasibilityCandidate(ray));
            }
            other => other?,
        };
        let entering = ratio.entering;
        let mut flipped = empty_vector(self.pricing.matrix.rows);
        for &(j, change) in &ratio.flips {
            self.flip_bound(j);
            collect_column(&self.pricing.matrix, &mut flipped, j, change);
        }
        if !flipped.index.is_empty() {
            self.factor.ftran(&mut flipped, self.state.density.flips);
        }
        let inv_rows = 1. / self.pricing.matrix.rows as f64;
        average(
            &mut self.state.density.flips,
            flipped.index.len() as f64 * inv_rows,
        );
        let mut col = empty_vector(self.pricing.matrix.rows);
        col.pack_requested = true;
        collect_column(&self.pricing.matrix, &mut col, entering, 1.);
        self.factor.ftran(&mut col, self.state.density.entering);
        average(
            &mut self.state.density.entering,
            col.index.len() as f64 * inv_rows,
        );
        let alpha = col.values[row];
        self.factor.ftran(&mut ep, self.state.density.edge);
        average(
            &mut self.state.density.edge,
            ep.index.len() as f64 * inv_rows,
        );
        let diff = (alpha.abs() - ratio.alpha.abs()).abs();
        if self.clock.updates > 0 && diff / alpha.abs().min(ratio.alpha.abs()) > 1e-7 {
            return Err(Phase2Failure::NumericalTrouble);
        }
        self.update_dual(entering, leaving, ratio.theta, &packed);
        self.update_primal(&flipped, 1.)?;
        self.state.leaving_rows.extend(
            &flipped.index,
            &self.state.infeasibility,
            &self.state.weight,
        );
        let bound = if delta < 0. {
            self.state.lower[leaving]
        } else {
            self.state.upper[leaving]
        };
        let theta = (self.state.basic_value[row] - bound) / alpha;
        self.update_primal(&col, theta)?;
        self.update_weights(row, &col, &ep, alpha);
        self.state
            .leaving_rows
            .extend(&col.index, &self.state.infeasibility, &self.state.weight);
        self.clock.charge(col.ticks, ep.ticks);
        self.factor.update(
            row,
            alpha,
            &col.pack_index,
            &col.pack_value,
            &ep.pack_index,
            &ep.pack_value,
        );
        let hint = self.clock.updated(self.options.update_limit);
        self.pricing.update(entering, leaving);
        self.state.basic[row] = entering;
        self.state.movement[entering] = 0;
        self.state.movement[leaving] = if self.state.lower[leaving] == self.state.upper[leaving] {
            0
        } else if delta < 0. {
            1
        } else {
            -1
        };
        self.state.nonbasic_value[leaving] =
            if self.state.lower[leaving] == self.state.upper[leaving] {
                self.state.lower[leaving]
            } else {
                bound
            };
        let new_value = self.state.nonbasic_value[entering] + theta;
        self.state.basic_value[row] = new_value;
        self.state.infeasibility[row] = self.infeasibility(row, new_value);
        self.state.iteration += 1;
        Ok(Some(Phase2Pivot {
            row,
            leaving,
            delta,
            weight,
            ratio,
            hint,
        }))
    }

    fn choose_leaving(&mut self) -> Option<(usize, IndexedVector)> {
        let rows = self.pricing.matrix.rows;
        loop {
            let row = self.state.leaving_rows.choose(
                &self.state.infeasibility,
                &self.state.weight,
                &mut self.state.random,
            )?;
            let mut ep = unit_vector(rows, row, true);
            self.factor.btran(&mut ep, self.state.density.row);
            let updated = self.state.weight[row];
            let computed = norm_squared(&ep);
            self.state.weight[row] = computed;
            if updated >= 0.25 * computed {
                let local = ep.index.len() as f64 * (1. / rows as f64);
                average(&mut self.state.density.row, local);
                return Some((row, ep));
            }
        }
    }

    fn choose_entering(
        &mut self,
        ep: &IndexedVector,
        delta: f64,
    ) -> Result<(Vec<PriceEntry>, RatioPivot), Phase2Failure> {
        let cols = self.pricing.matrix.columns;
        let ap = self
            .pricing
            .price(ep, self.state.density.price, self.options.pricing);
        average(
            &mut self.state.density.price,
            ap.index.len() as f64 / cols as f64,
        );
        let direction = if delta < 0. { -1. } else { 1. };
        let threshold = match self.clock.updates {
            0..10 => 1e-9,
            10..20 => 3e-8,
            _ => 1e-6,
        };
        let mut max = 0_f64;
        let mut packed = Vec::with_capacity(ap.index.len() + ep.index.len());
        for (j, coefficient) in ap
            .index
            .into_iter()
            .map(|j| (j, ap.values[j]))
            .chain(ep.index.iter().map(|&r| (cols + r, ep.values[r])))
        {
            let mut movement = self.state.movement[j];
            if self.pricing.nonbasic()[j] != 0
                && self.state.lower[j] == f64::NEG_INFINITY
                && self.state.upper[j] == f64::INFINITY
            {
                let exact = dot_column(&self.pricing.matrix, &ep.values, j);
                if exact.abs() > threshold {
                    movement = if exact * direction > 0. { 1 } else { -1 };
                }
            }
            packed.push(PriceEntry {
                variable: j,
                coefficient,
                movement,
                reduced_cost: self.state.reduced_cost[j],
                bound_range: self.state.range[j],
                permutation: self.state.permutation[j],
            });
            max = max.max(coefficient.abs());
        }
        let pivot = RatioTest::prepare(
            &packed,
            delta,
            self.options.dual_tolerance,
            self.clock.updates,
        )
        .choose()
        .map_err(Phase2Failure::RatioTest)?;
        if (growth_scale(max) * pivot.alpha).abs() <= self.options.growth_tolerance {
            return Err(Phase2Failure::SmallPivot);
        }
        Ok((packed, pivot))
    }

    fn flip_bound(&mut self, j: usize) {
        self.state.movement[j] = -self.state.movement[j];
        self.state.nonbasic_value[j] = if self.state.movement[j] == 1 {
            self.state.lower[j]
        } else {
            self.state.upper[j]
        };
    }

    fn update_dual(&mut self, entering: usize, leaving: usize, theta: f64, packed: &[PriceEntry]) {
        if theta == 0. {
            let shift = -self.state.reduced_cost[entering];
            if shift != 0. {
                self.state.shifts[entering] = shift;
            }
        } else {
            for item in packed {
                self.state.reduced_cost[item.variable] -= theta * item.coefficient;
            }
        }
        self.state.reduced_cost[entering] = 0.;
        self.state.reduced_cost[leaving] = -theta;
        let shift = self.state.shifts[leaving];
        if shift != 0. {
            self.state.shifts[leaving] = 0.;
            self.state.reduced_cost[leaving] -= shift;
        }
    }

    fn infeasibility(&self, row: usize, value: f64) -> f64 {
        let j = self.state.basic[row];
        primal_infeasibility(
            value,
            self.state.lower[j],
            self.state.upper[j],
            self.options.primal_tolerance,
            self.options.square_infeasibility,
        )
    }

    fn update_primal(&mut self, column: &IndexedVector, theta: f64) -> Result<(), Phase2Failure> {
        let rows = self.pricing.matrix.rows;
        let mut update = |row| {
            self.state.basic_value[row] -= theta * column.values[row];
            let value: f64 = self.state.basic_value[row];
            self.state.infeasibility[row] = self.infeasibility(row, value);
            if value.abs() >= 1e25 {
                Err(Phase2Failure::ExcessivePrimal)
            } else {
                Ok(())
            }
        };
        if column.dense || column.index.len() as f64 > 0.4 * rows as f64 {
            for row in 0..rows {
                update(row)?;
            }
        } else {
            for &row in &column.index {
                update(row)?;
            }
        }
        Ok(())
    }

    fn update_weights(
        &mut self,
        row: usize,
        col: &IndexedVector,
        edge: &IndexedVector,
        alpha: f64,
    ) {
        let weight = self.state.weight[row] / (alpha * alpha);
        let kai = -2. / alpha;
        let mut update = |i: usize| {
            let a = col.values[i];
            if a != 0. {
                self.state.weight[i] += a * (weight * a + kai * edge.values[i]);
                self.state.weight[i] = self.state.weight[i].max(1e-4);
            }
        };
        let rows = self.pricing.matrix.rows;
        if !col.dense && (col.index.len() as f64) < 0.4 * rows as f64 {
            for &i in &col.index {
                update(i);
            }
        } else {
            for i in 0..rows {
                update(i);
            }
        }
        self.state.weight[row] = weight;
    }

    pub fn rebuild(&mut self, hint: FactorHint) -> Result<(), Phase2Failure> {
        let state = &mut self.state;
        if self.clock.updates > 0
            && (hint != FactorHint::None || !self.options.skip_unnecessary_reinversion)
        {
            let mut scattered = vec![0.; state.movement.len()];
            for (&j, &weight) in state.basic.iter().zip(&state.weight) {
                scattered[j] = weight;
            }
            let built = Factor::build(
                &self.pricing.matrix,
                &state.basic,
                self.options.factor_threshold,
                self.options.factor_tolerance,
            )
            .ok_or(Phase2Failure::SingularBasis)?;
            for (weight, &j) in state.weight.iter_mut().zip(&built.basics) {
                *weight = scattered[j];
            }
            state.basic = built.basics;
            self.factor = built.factor;
            self.clock = FactorClock {
                build_ticks: built.ticks,
                ..FactorClock::default()
            };
        }
        self.recompute_dual();
        self.correct_dual()?;
        self.options.force_phase_two = false;
        self.recompute_primal();
        self.state.leaving_rows = LeavingRows::build(
            &self.state.infeasibility,
            &self.state.weight,
            self.state.density.entering,
        );
        self.clock.total_ticks = 0.;
        Ok(())
    }

    pub fn recompute_dual(&mut self) -> IndexedVector {
        let state = &mut self.state;
        let rows = self.pricing.matrix.rows;
        let cols = self.pricing.matrix.columns;
        let mut y = empty_vector(rows);
        for (row, &j) in state.basic.iter().enumerate() {
            let value = state.costs[j] + state.shifts[j];
            if value != 0. {
                y.index.push(row);
                y.values[row] = value;
            }
        }
        for ((dst, &cost), &shift) in state
            .reduced_cost
            .iter_mut()
            .zip(&state.costs)
            .zip(&state.shifts)
        {
            *dst = cost + shift;
        }
        if !y.index.is_empty() {
            self.factor.btran(&mut y, state.density.dual);
            average(&mut state.density.dual, y.index.len() as f64 / rows as f64);
            let row = self.pricing.price_columns(&y);
            for (dest, term) in state.reduced_cost[..cols].iter_mut().zip(row.values) {
                *dest -= term;
            }
            for (dest, &term) in state.reduced_cost[cols..].iter_mut().zip(&y.values) {
                *dest -= term;
            }
        }
        y
    }

    fn correct_dual(&mut self) -> Result<(), Phase2Failure> {
        for j in 0..self.state.movement.len() {
            if self.pricing.nonbasic()[j] == 0 {
                continue;
            }
            let lo = self.state.lower[j];
            let hi = self.state.upper[j];
            let dual = self.state.reduced_cost[j];
            let movement = self.state.movement[j];
            if lo == f64::NEG_INFINITY && hi == f64::INFINITY {
                if dual.abs() >= self.options.dual_tolerance {
                    return Err(Phase2Failure::FreeDualInfeasibility);
                }
                continue;
            }
            if -f64::from(movement) * dual < self.options.dual_tolerance {
                continue;
            }
            if lo == hi || (!self.options.force_phase_two && lo.is_finite() && hi.is_finite()) {
                self.flip_bound(j);
            } else {
                let scale = 1. + self.state.random.fraction();
                let signed_scale = if movement == 1 { scale } else { -scale };
                let replacement = signed_scale * self.options.dual_tolerance;
                self.state.costs[j] += replacement - dual;
                self.state.reduced_cost[j] = replacement;
            }
        }
        Ok(())
    }

    pub fn recompute_primal(&mut self) {
        let rows = self.pricing.matrix.rows;
        let mut rhs = empty_vector(rows);
        for (j, (&nonbasic, &value)) in self
            .pricing
            .nonbasic()
            .iter()
            .zip(&self.state.nonbasic_value)
            .enumerate()
        {
            if nonbasic != 0 && value != 0. {
                collect_column(&self.pricing.matrix, &mut rhs, j, value);
            }
        }
        if !rhs.index.is_empty() {
            self.factor.ftran(&mut rhs, self.state.density.primal);
            average(
                &mut self.state.density.primal,
                rhs.index.len() as f64 / rows as f64,
            );
        }
        for (row, value) in rhs.values.into_iter().enumerate() {
            self.state.basic_value[row] = -value;
            self.state.infeasibility[row] = self.infeasibility(row, -value);
        }
    }

    pub fn values(&self) -> Vec<f64> {
        let mut values = self.state.nonbasic_value.clone();
        for (&j, &value) in self.state.basic.iter().zip(&self.state.basic_value) {
            values[j] = value;
        }
        values
    }
}
