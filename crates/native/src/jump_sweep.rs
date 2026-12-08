//! Feasibility Jump with a convex breakpoint sweep over each sampled column.
//! Activities, penalties and scores guide the heuristic only.
use crate::Budget;
use crate::heuristic_budget::{Meter, Stop, Work};
use crate::jump::Stats;
use crate::local_mip::Rng;
use lp_ip_craft::{Bounds, Model, Tolerances};
use std::time::Duration;

const NO_SLOT: usize = usize::MAX;
const ROW_SAMPLE: usize = 4;
const COLUMN_SAMPLE: usize = 24;

/// MT19937 with the same integer draws used by the reference jump search.
struct JumpRandom {
    state: [u32; 624],
    next: usize,
}

impl JumpRandom {
    fn new() -> Self {
        let mut state = [0_u32; 624];
        for i in 1..624 {
            let prev = state[i - 1];
            state[i] = 1812433253_u32
                .wrapping_mul(prev ^ (prev >> 30))
                .wrapping_add(i as u32);
        }
        Self { state, next: 624 }
    }

    fn draw(&mut self) -> u32 {
        if self.next == 624 {
            for i in 0..624 {
                let pair =
                    (self.state[i] & 0x8000_0000) | (self.state[(i + 1) % 624] & 0x7fff_ffff);
                self.state[i] = self.state[(i + 397) % 624]
                    ^ (pair >> 1)
                    ^ (0x9908_b0df & 0_u32.wrapping_sub(pair & 1));
            }
            self.next = 0;
        }
        let mut value = self.state[self.next];
        self.next += 1;
        value ^= value >> 11;
        value ^= (value << 7) & 0x9d2c_5680;
        value ^= (value << 15) & 0xefc6_0000;
        value ^ (value >> 18)
    }

    fn unit(&mut self) -> f64 {
        (f64::from(self.draw()) + f64::from(self.draw()) * 4_294_967_296.)
            / 18_446_744_073_709_551_616.
    }

    fn index(&mut self, n: usize) -> usize {
        self.draw() as usize % n
    }
}

#[derive(Clone, Copy)]
struct Move {
    column: usize,
    value: f64,
    gain: f64,
}

#[derive(Default)]
struct Cache {
    version: u64,
    last_sample: u64,
    candidate: Option<Move>,
}

struct Improving {
    columns: Vec<usize>,
    positions: Vec<usize>,
}

impl Improving {
    fn new(n: usize) -> Self {
        Self {
            columns: Vec::new(),
            positions: vec![NO_SLOT; n],
        }
    }

    fn update(&mut self, column: usize, gain: f64) {
        let pos = self.positions[column];
        if gain > 0. && pos == NO_SLOT {
            self.positions[column] = self.columns.len();
            self.columns.push(column);
        } else if gain <= 0. && pos != NO_SLOT {
            self.columns.swap_remove(pos);
            self.positions[column] = NO_SLOT;
            if let Some(&moved) = self.columns.get(pos) {
                self.positions[moved] = pos;
            }
        }
    }
}

pub(crate) struct NearPoint {
    pub point: Vec<f64>,
    pub violated: usize,
}

impl NearPoint {
    pub(crate) fn keep_best(saved: &mut Option<Self>, candidate: Option<Self>) {
        if let Some(candidate) = candidate {
            if saved
                .as_ref()
                .is_none_or(|old| candidate.violated < old.violated)
            {
                *saved = Some(candidate);
            }
        }
    }
}

struct Search<'a> {
    model: &'a Model,
    tolerance: f64,
    domains: Vec<(f64, f64)>,
    point: Vec<f64>,
    incident: Vec<Vec<(usize, f64)>>,
    activity: Vec<f64>,
    weight: Vec<f64>,
    row_version: Vec<u64>,
    scores: Vec<Cache>,
    violated: Vec<usize>,
    slot: Vec<usize>,
    objective_scale: f64,
    events: Vec<(f64, f64)>,
}

fn violation(model: &Model, row: usize, activity: f64) -> f64 {
    (model.rows().lower[row] - activity)
        .max(activity - model.rows().upper[row])
        .max(0.)
}

fn domains(model: &Model, bounds: &Bounds, j: usize) -> (f64, f64) {
    let (lo, hi) = (bounds.lower[j], bounds.upper[j]);
    if model.kinds()[j].is_integral() {
        (lo.ceil(), hi.floor())
    } else {
        (lo, hi)
    }
}

impl<'a> Search<'a> {
    fn new(
        model: &'a Model,
        bounds: &Bounds,
        seed: &[f64],
        tolerance: f64,
        meter: &mut Meter<'_, '_>,
    ) -> Result<Self, Stop> {
        meter.ready()?;
        let domains: Vec<_> = (0..model.n()).map(|j| domains(model, bounds, j)).collect();
        let mut point = Vec::with_capacity(model.n());
        for (j, (&value, &(lo, hi))) in seed.iter().zip(&domains).enumerate() {
            if lo > hi {
                return Err(Stop::NoMove);
            }
            let value = if model.kinds()[j].is_integral() {
                value.round()
            } else {
                value
            };
            let value = value.clamp(lo, hi);
            if !value.is_finite() {
                return Err(Stop::Numerical);
            }
            point.push(value);
        }
        let mut search = Self {
            model,
            tolerance,
            domains,
            point,
            incident: vec![Vec::new(); model.n()],
            activity: vec![0.; model.m()],
            weight: vec![1.; model.m()],
            row_version: vec![1; model.m()],
            scores: (0..model.n()).map(|_| Cache::default()).collect(),
            violated: Vec::new(),
            slot: vec![NO_SLOT; model.m()],
            objective_scale: 1e-3 / model.objective().iter().map(|c| c.abs()).fold(1., f64::max),
            events: Vec::new(),
        };
        let matrix = model.matrix();
        for i in 0..model.m() {
            meter.charge(Work::Bookkeeping, 1)?;
            if !model.rows().lower[i].is_finite() && !model.rows().upper[i].is_finite() {
                continue;
            }
            for k in matrix.pattern.indptr[i]..matrix.pattern.indptr[i + 1] {
                meter.charge(Work::Setup, 1)?;
                let (j, a) = (matrix.pattern.indices[k], matrix.values[k]);
                if a != 0. && search.domains[j].0 != search.domains[j].1 {
                    search.incident[j].push((i, a));
                }
                search.activity[i] += a * search.point[j];
            }
            if !search.activity[i].is_finite() {
                return Err(Stop::Numerical);
            }
            search.update_violation(i);
        }
        Ok(search)
    }

    fn update_violation(&mut self, i: usize) {
        let slot = self.slot[i];
        let violated = violation(self.model, i, self.activity[i]) > self.tolerance;
        if violated && slot == NO_SLOT {
            self.slot[i] = self.violated.len();
            self.violated.push(i);
        } else if !violated && slot != NO_SLOT {
            self.violated.swap_remove(slot);
            self.slot[i] = NO_SLOT;
            if let Some(&moved) = self.violated.get(slot) {
                self.slot[moved] = slot;
            }
        }
    }

    fn score(&mut self, j: usize, meter: &mut Meter<'_, '_>) -> Result<Option<Move>, Stop> {
        let rows = &self.incident[j];
        if rows.is_empty() {
            return Ok(None);
        }
        meter.charge(Work::Generation, rows.len() as u64)?;
        let version = rows
            .iter()
            .map(|&(i, _)| self.row_version[i])
            .max()
            .unwrap_or(0);
        if version != self.scores[j].version {
            self.scores[j].candidate = self.best_move(j, meter)?;
            self.scores[j].version = version;
        }
        Ok(self.scores[j].candidate)
    }

    fn best_move(&mut self, j: usize, meter: &mut Meter<'_, '_>) -> Result<Option<Move>, Stop> {
        let model = self.model;
        let old = self.point[j];
        let (lo, hi) = self.domains[j];
        let rows = &self.incident[j];
        let objective = crate::oriented(model, model.objective()[j]) * self.objective_scale;
        let integral = model.kinds()[j].is_integral();
        if integral && hi == lo + 1. {
            let value = if old == lo { hi } else { lo };
            return self.score_value(j, value, objective, meter);
        }
        self.events.clear();
        let mut gradient = objective;
        for &(i, a) in rows {
            meter.charge(Work::Generation, 1)?;
            let weight = self.weight[i] * a.abs();
            let (l, u) = (model.rows().lower[i], model.rows().upper[i]);
            if (if a > 0. { l } else { u }).is_finite() {
                gradient -= weight;
            }
            for rhs in [l, u] {
                if rhs.is_finite() {
                    let v = old + (rhs - self.activity[i]) / a;
                    if !v.is_finite() || !weight.is_finite() {
                        return Ok(None);
                    }
                    self.events.push((v, weight));
                }
            }
        }
        if !gradient.is_finite() {
            return Ok(None);
        }
        let n = self.events.len();
        if n > 1 {
            meter.charge(
                Work::Generation,
                n.saturating_mul(n.ilog2() as usize + 1) as u64,
            )?;
            self.events.sort_unstable_by(|a, b| a.0.total_cmp(&b.0));
        }
        let mut optimum = if gradient >= 0. { lo } else { hi };
        let mut left = lo;
        let mut right = hi;
        let initial = gradient;
        for &(value, rise) in &self.events {
            meter.charge(Work::Generation, 1)?;
            if value < old {
                left = left.max(value);
            } else if value > old {
                right = right.min(value);
            }
            if gradient < 0. && gradient + rise >= 0. {
                optimum = value;
            }
            gradient += rise;
        }
        if !optimum.is_finite() && !self.events.is_empty() {
            optimum = if initial >= 0. {
                self.events[0].0
            } else {
                self.events[n - 1].0
            };
        }
        let candidates = if integral {
            [optimum.floor(), optimum.ceil(), old - 1., old + 1., lo, hi]
        } else {
            [optimum, left, right, lo, hi, old]
        };
        let mut best: Option<Move> = None;
        let mut tried = [old; 7];
        let mut end = 1;
        for candidate in candidates {
            let value = candidate.clamp(lo, hi);
            if !value.is_finite() || tried[..end].contains(&value) {
                continue;
            }
            tried[end] = value;
            end += 1;
            if let Some(candidate) = self.score_value(j, value, objective, meter)? {
                if best.is_none_or(|saved| candidate.gain > saved.gain) {
                    best = Some(candidate);
                }
            }
        }
        Ok(best)
    }

    fn score_value(
        &self,
        j: usize,
        value: f64,
        objective: f64,
        meter: &mut Meter<'_, '_>,
    ) -> Result<Option<Move>, Stop> {
        let delta = value - self.point[j];
        meter.charge(Work::Scoring, self.incident[j].len() as u64)?;
        let gain = self.incident[j]
            .iter()
            .map(|&(i, a)| {
                let old = self.activity[i];
                let next = old + a * delta;
                if next.is_finite() {
                    self.weight[i]
                        * (violation(self.model, i, old) - violation(self.model, i, next))
                } else {
                    f64::NEG_INFINITY
                }
            })
            .sum::<f64>()
            - objective * delta;
        Ok(gain.is_finite().then_some(Move {
            column: j,
            value,
            gain,
        }))
    }

    fn apply(
        &mut self,
        candidate: Move,
        version: u64,
        meter: &mut Meter<'_, '_>,
    ) -> Result<(), Stop> {
        let j = candidate.column;
        let delta = candidate.value - self.point[j];
        self.point[j] = candidate.value;
        for k in 0..self.incident[j].len() {
            meter.charge(Work::Update, 1)?;
            let (i, a) = self.incident[j][k];
            self.activity[i] += a * delta;
            if !self.activity[i].is_finite() {
                return Err(Stop::Numerical);
            }
            self.row_version[i] = version;
            self.update_violation(i);
        }
        Ok(())
    }

    fn refresh(&mut self, version: u64, meter: &mut Meter<'_, '_>) -> Result<(), Stop> {
        let matrix = self.model.matrix();
        for i in 0..self.model.m() {
            let range = matrix.pattern.indptr[i]..matrix.pattern.indptr[i + 1];
            meter.charge(Work::Refresh, range.len().saturating_add(1) as u64)?;
            self.activity[i] = range
                .map(|k| matrix.values[k] * self.point[matrix.pattern.indices[k]])
                .sum();
            if !self.activity[i].is_finite() {
                return Err(Stop::Numerical);
            }
            self.row_version[i] = version;
            self.update_violation(i);
        }
        Ok(())
    }

    fn run(
        &mut self,
        limit: u64,
        meter: &mut Meter<'_, '_>,
        stats: &mut Stats,
        mut near: Option<&mut Option<NearPoint>>,
    ) -> Result<(), Stop> {
        let matrix = self.model.matrix();
        let mut rng = Rng(0x1a01425d);
        let mut last_column = None;
        for step in 0..limit {
            meter.progress(self.violated.len());
            if self.violated.is_empty() {
                return Ok(());
            }
            if let Some(saved) = near.as_deref_mut() {
                self.capture_near(saved);
            }
            meter.ready()?;
            let mut best: Option<Move> = None;
            let mut sampled = [NO_SLOT; ROW_SAMPLE];
            for (sample, slot) in sampled.iter_mut().enumerate().take(self.violated.len()) {
                let k = if self.violated.len() <= ROW_SAMPLE {
                    sample
                } else {
                    rng.index(self.violated.len())
                };
                let row = self.violated[k];
                *slot = row;
                let range = matrix.pattern.indptr[row]..matrix.pattern.indptr[row + 1];
                let start = if range.len() <= COLUMN_SAMPLE {
                    0
                } else {
                    rng.index(range.len())
                };
                for offset in 0..range.len().min(COLUMN_SAMPLE) {
                    meter.charge(Work::Generation, 1)?;
                    let j = matrix.pattern.indices[range.start + (start + offset) % range.len()];
                    if self.scores[j].last_sample == step + 1 {
                        continue;
                    }
                    self.scores[j].last_sample = step + 1;
                    if let Some(candidate) = self.score(j, meter)? {
                        stats.proposals += 1;
                        if (candidate.gain > 1e-10 || Some(j) != last_column)
                            && best.is_none_or(|saved| candidate.gain > saved.gain)
                        {
                            best = Some(candidate);
                        }
                    }
                }
            }
            // A bump and a subsequent move have distinct cache versions.
            let version = 2 * step + 2;
            if best.is_none_or(|candidate| candidate.gain <= 1e-10) {
                stats.bumps += 1;
                for row in sampled.into_iter().take_while(|&row| row != NO_SLOT) {
                    self.weight[row] = (self.weight[row] + 1.).min(1e6);
                    self.row_version[row] = version;
                }
            }
            if let Some(candidate) = best {
                self.apply(candidate, version + 1, meter)?;
                last_column = Some(candidate.column);
                stats.steps += 1;
                if stats.steps % 512 == 0 {
                    self.refresh(version + 1, meter)?;
                }
            } else {
                last_column = None;
            }
        }
        meter.progress(self.violated.len());
        if let Some(saved) = near {
            self.capture_near(saved);
        }
        if self.violated.is_empty() {
            Ok(())
        } else {
            Err(Stop::StepLimit)
        }
    }

    /// Keep a set of improving endpoint moves as touched row activities change.
    /// A bounded continuous variable can participate in this trial at either
    /// endpoint. The original feasibility check remains authoritative.
    fn run_endpoints(
        &mut self,
        limit: u64,
        meter: &mut Meter<'_, '_>,
        stats: &mut Stats,
        near: Option<&mut Option<NearPoint>>,
    ) -> Result<(), Stop> {
        let model = self.model;
        let matrix = model.matrix();
        let mut rng = JumpRandom::new();
        let mut good = Improving::new(model.n());
        let mut gains = vec![f64::NEG_INFINITY; model.n()];
        let mut weights = vec![[1., 1.]; model.m()];
        let violation_sides = |row: usize, y: f64| {
            [
                (model.rows().lower[row] - y).max(0.),
                (y - model.rows().upper[row]).max(0.),
            ]
        };
        let loss = |row: usize, y: f64, weight: [f64; 2]| {
            let [lo, hi] = violation_sides(row, y);
            lo * weight[0] + hi * weight[1]
        };
        let mut near = near;
        for step in 0..limit {
            meter.progress(self.violated.len());
            if self.violated.is_empty() {
                return Ok(());
            }
            if let Some(saved) = near.as_deref_mut() {
                self.capture_near(saved);
            }
            meter.ready()?;
            if step % 32768 == 0 {
                if step != 0 {
                    self.refresh(step, meter)?;
                }
                for (j, gain) in gains.iter_mut().enumerate() {
                    if self.domains[j].0 != self.domains[j].1 {
                        meter.charge(Work::Scoring, self.incident[j].len() as u64)?;
                        let flip = 1. - 2. * self.point[j];
                        *gain = self.incident[j]
                            .iter()
                            .map(|&(row, a)| {
                                let y = self.activity[row];
                                loss(row, y, weights[row]) - loss(row, y + a * flip, weights[row])
                            })
                            .sum();
                        good.update(j, *gain);
                    }
                }
            }
            if self.violated.is_empty() {
                return Ok(());
            }
            let j = if good.columns.is_empty() {
                stats.bumps += 1;
                for &row in &self.violated {
                    let range = matrix.pattern.indptr[row]..matrix.pattern.indptr[row + 1];
                    meter.charge(Work::Update, range.len() as u64)?;
                    let y = self.activity[row];
                    let old_sides = violation_sides(row, y);
                    let side = usize::from(old_sides[1] > old_sides[0]);
                    weights[row][side] += 1.;
                    for k in range {
                        let col = matrix.pattern.indices[k];
                        if gains[col].is_finite() {
                            let new = y + matrix.values[k] * (1. - 2. * self.point[col]);
                            gains[col] += old_sides[side] - violation_sides(row, new)[side];
                            good.update(col, gains[col]);
                        }
                    }
                }
                let row = self.violated[rng.index(self.violated.len())];
                let range = matrix.pattern.indptr[row]..matrix.pattern.indptr[row + 1];
                let columns = &matrix.pattern.indices[range];
                meter.charge(Work::Generation, columns.len() as u64)?;
                if columns.is_empty() {
                    return Err(Stop::NoMove);
                }
                let explore = rng.unit() < 0.01;
                let chosen = explore.then(|| columns[rng.index(columns.len())]);
                chosen
                    .filter(|&j| gains[j].is_finite())
                    .or_else(|| {
                        columns
                            .iter()
                            .copied()
                            .filter(|&j| gains[j].is_finite())
                            .max_by(|&a, &b| gains[a].total_cmp(&gains[b]).then_with(|| b.cmp(&a)))
                    })
                    .ok_or(Stop::NoMove)?
            } else {
                let samples = if rng.unit() < 0.001 {
                    1
                } else {
                    good.columns.len().min(25)
                };
                meter.charge(Work::Generation, samples as u64)?;
                let mut best = good.columns[rng.index(good.columns.len())];
                for _ in 1..samples {
                    let j = good.columns[rng.index(good.columns.len())];
                    if gains[j] > gains[best] {
                        best = j;
                    }
                }
                best
            };
            let delta = 1. - 2. * self.point[j];
            self.point[j] = 1. - self.point[j];
            gains[j] = -gains[j];
            good.update(j, gains[j]);
            for entry in 0..self.incident[j].len() {
                let (row, a) = self.incident[j][entry];
                let range = matrix.pattern.indptr[row]..matrix.pattern.indptr[row + 1];
                meter.charge(Work::Update, range.len() as u64)?;
                let old = self.activity[row];
                let new = old + a * delta;
                if !new.is_finite() {
                    return Err(Stop::Numerical);
                }
                self.activity[row] = new;
                self.update_violation(row);
                let old_loss = loss(row, old, weights[row]);
                let new_loss = loss(row, new, weights[row]);
                for k in range {
                    let col = matrix.pattern.indices[k];
                    if col == j || !gains[col].is_finite() {
                        continue;
                    }
                    let flip = matrix.values[k] * (1. - 2. * self.point[col]);
                    let before = old_loss - loss(row, old + flip, weights[row]);
                    let after = new_loss - loss(row, new + flip, weights[row]);
                    gains[col] += after - before;
                    good.update(col, gains[col]);
                }
            }
            stats.steps += 1;
        }
        meter.progress(self.violated.len());
        if let Some(saved) = near {
            self.capture_near(saved);
        }
        if self.violated.is_empty() {
            Ok(())
        } else {
            Err(Stop::StepLimit)
        }
    }

    fn capture_near(&self, saved: &mut Option<NearPoint>) {
        let violated = self.violated.len();
        // Small snapshots only, with at most sixteen strict improvements.
        if (1..=16).contains(&violated) && saved.as_ref().is_none_or(|old| violated < old.violated)
        {
            *saved = Some(NearPoint {
                point: self.point.clone(),
                violated,
            });
        }
    }

    fn feasible_change(
        &self,
        first: Move,
        second: Option<Move>,
        meter: &mut Meter<'_, '_>,
    ) -> Result<bool, Stop> {
        let a = &self.incident[first.column];
        let b = second.map_or(&[][..], |m| self.incident[m.column].as_slice());
        meter.charge(Work::Scoring, a.len().saturating_add(b.len()) as u64)?;
        let da = first.value - self.point[first.column];
        let db = second.map_or(0., |m| m.value - self.point[m.column]);
        let (mut i, mut j) = (0, 0);
        while i < a.len() || j < b.len() {
            let row = a
                .get(i)
                .map_or(usize::MAX, |v| v.0)
                .min(b.get(j).map_or(usize::MAX, |v| v.0));
            let mut activity = self.activity[row];
            if let Some(&(_, c)) = a.get(i).filter(|v| v.0 == row) {
                activity += c * da;
                i += 1;
            }
            if let Some(&(_, c)) = b.get(j).filter(|v| v.0 == row) {
                activity += c * db;
                j += 1;
            }
            if !activity.is_finite() || violation(self.model, row, activity) > self.tolerance {
                return Ok(false);
            }
        }
        Ok(true)
    }
}

/// One objective-improving integer step or a two-column swap. Feasibility
/// is screened against the sparse union of their incident rows and then
/// independently checked by the incumbent acceptance path.
pub(crate) fn improve_incumbent(
    model: &Model,
    bounds: &Bounds,
    incumbent: &[f64],
    tolerance: f64,
    budget: &Budget<'_>,
) -> Option<Vec<f64>> {
    let effort = (model.nnz() as u64).saturating_mul(24).max(1024);
    let mut meter = Meter::new(budget, effort, effort);
    let mut search = Search::new(model, bounds, incumbent, tolerance, &mut meter).ok()?;
    if !search.violated.is_empty() {
        return None;
    }
    let mut steps = [Vec::new(), Vec::new()];
    for (j, &x) in search.point.iter().enumerate() {
        if !model.kinds()[j].is_integral() {
            continue;
        }
        meter.charge(Work::Generation, 1).ok()?;
        let (lo, hi) = search.domains[j];
        for (k, delta) in [-1., 1.].into_iter().enumerate() {
            let value = x + delta;
            if lo <= value && value <= hi && value != x {
                let gain = -crate::oriented(model, model.objective()[j]) * delta;
                steps[k].push(Move {
                    column: j,
                    value,
                    gain,
                });
            }
        }
    }
    for side in &mut steps {
        side.sort_unstable_by(|a, b| b.gain.total_cmp(&a.gain).then(a.column.cmp(&b.column)));
    }
    let mut best = None;
    let mut best_gain = 0.;
    'flips: for side in &steps {
        for &m in side {
            if m.gain <= best_gain {
                break;
            }
            match search.feasible_change(m, None, &mut meter) {
                Ok(true) => {
                    best = Some((m, None));
                    best_gain = m.gain;
                    break;
                }
                Ok(false) => (),
                Err(_) => break 'flips,
            }
        }
    }
    'swaps: for &a in steps[0].iter().take(32) {
        for &b in steps[1].iter().take(32) {
            let gain = a.gain + b.gain;
            if gain <= best_gain {
                break;
            }
            if a.column == b.column {
                continue;
            }
            match search.feasible_change(a, Some(b), &mut meter) {
                Ok(true) => {
                    best_gain = gain;
                    best = Some((a, Some(b)));
                    break;
                }
                Ok(false) => (),
                Err(_) => break 'swaps,
            }
        }
    }
    let (a, b) = best?;
    search.point[a.column] = a.value;
    if let Some(b) = b {
        search.point[b.column] = b.value;
    }
    Some(search.point)
}

fn mixed_feasibility(model: &Model) -> bool {
    model.is_mip()
        && model.kinds().iter().any(|kind| !kind.is_integral())
        && model.objective().iter().all(|&cost| cost == 0.)
}

pub(crate) fn meter<'a, 's>(budget: &'a Budget<'s>, model: &Model) -> Meter<'a, 's> {
    let nnz = (model.nnz() as u64).max(1);
    let mixed = mixed_feasibility(model);
    let share = if mixed { 0.12 } else { 0.01 };
    let seconds = budget
        .settings
        .time_limit_seconds
        .map_or(1., |cap| (cap * share).min(5.));
    Meter::new(
        budget,
        nnz.saturating_mul(1024),
        nnz.saturating_mul(if mixed { 512 } else { 256 }),
    )
    .with_duration(Duration::from_secs_f64(seconds))
}

#[cfg(test)]
pub(crate) fn search(
    model: &Model,
    bounds: &Bounds,
    seed: &[f64],
    tolerances: &Tolerances,
    limit: u64,
    meter: &mut Meter<'_, '_>,
) -> (Result<Vec<f64>, Stop>, Stats) {
    search_near(model, bounds, seed, tolerances, limit, meter, None)
}

pub(crate) fn search_near(
    model: &Model,
    bounds: &Bounds,
    seed: &[f64],
    tolerances: &Tolerances,
    limit: u64,
    meter: &mut Meter<'_, '_>,
    near: Option<&mut Option<NearPoint>>,
) -> (Result<Vec<f64>, Stop>, Stats) {
    let mut stats = Stats::default();
    if limit == 0 {
        return (Err(Stop::StepLimit), stats);
    }
    let candidate =
        Search::new(model, bounds, seed, tolerances.feasibility, meter).and_then(|mut search| {
            let endpoints = mixed_feasibility(model)
                && search
                    .domains
                    .iter()
                    .zip(&search.point)
                    .all(|(&bounds, &x)| {
                        matches!(bounds, (0., 0.) | (0., 1.) | (1., 1.)) && matches!(x, 0. | 1.)
                    });
            if endpoints {
                search.run_endpoints(limit, meter, &mut stats, near)?;
            } else {
                search.run(limit, meter, &mut stats, near)?;
            }
            Ok(search.point)
        });
    stats.work = meter.used();
    stats.feasible = u64::from(candidate.is_ok());
    (candidate, stats)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::NativeOptions;
    use lp_ip_craft::{CancellationToken, CsrMatrix, ModelData, Sense, VariableKind, check};
    use std::time::Instant;

    fn fixture(n: usize, matrix: &[f64], rows: Bounds, variables: Bounds) -> Model {
        Model::new(ModelData {
            sense: Sense::Minimize,
            objective: vec![0.; n],
            objective_offset: 0.,
            variables,
            kinds: vec![VariableKind::Integer; n],
            matrix: CsrMatrix::from_dense(rows.lower.len(), n, matrix).unwrap(),
            rows,
        })
        .unwrap()
    }

    #[test]
    fn sampled_sweep_matches_legacy_on_small_feasible_repairs() {
        let options = NativeOptions::default();
        let cancel = CancellationToken::default();
        let budget = Budget {
            start: Instant::now(),
            settings: &options,
            cancel: &cancel,
            pivots: 0,
        };
        let tolerances = Tolerances::default();
        for count in 1..=6 {
            for rhs in 1..=count {
                let model = fixture(
                    count,
                    &vec![1.; count],
                    Bounds::fixed(vec![rhs as f64]),
                    Bounds::new(vec![0.; count], vec![1.; count]),
                );
                let anchor = vec![0.; count];
                let (baseline, work) =
                    crate::jump::search(&model, model.variables(), &anchor, &budget, 16);
                assert!(baseline.is_some());
                let (candidate, _) = search(
                    &model,
                    model.variables(),
                    &anchor,
                    &tolerances,
                    work.steps,
                    &mut meter(&budget, &model),
                );
                assert!(
                    check::evaluate(&model, &candidate.unwrap(), &tolerances)
                        .unwrap()
                        .feasible_candidate
                );
            }
        }
    }

    #[test]
    fn breakpoint_sweep_matches_enumeration_with_signed_and_one_sided_rows() {
        let options = NativeOptions::default();
        let cancel = CancellationToken::default();
        let budget = Budget {
            start: Instant::now(),
            settings: &options,
            cancel: &cancel,
            pivots: 0,
        };
        for lo in -8..8 {
            for hi in -8..8 {
                let model = fixture(
                    1,
                    &[2., -3., 4.],
                    Bounds::new(
                        vec![f64::NEG_INFINITY, f64::from(lo), f64::from(hi)],
                        vec![f64::from(hi), f64::INFINITY, f64::from(hi + 3)],
                    ),
                    Bounds::new(vec![-5.], vec![5.]),
                );
                let mut meter = meter(&budget, &model);
                let mut search =
                    Search::new(&model, model.variables(), &[0.], 1e-9, &mut meter).unwrap();
                let proposal = search.best_move(0, &mut meter).unwrap().unwrap();
                let loss = |x| {
                    [2., -3., 4.]
                        .into_iter()
                        .enumerate()
                        .map(|(i, c)| violation(&model, i, x * c))
                        .sum::<f64>()
                };
                let optimal = (-5..=5)
                    .map(f64::from)
                    .map(loss)
                    .fold(f64::INFINITY, f64::min);
                assert!((loss(proposal.value).min(loss(0.)) - optimal).abs() < 1e-9);
            }
        }
    }

    #[test]
    fn updating_an_incident_row_invalidates_its_sampled_scores() {
        let model = fixture(
            2,
            &[1., 1.],
            Bounds::fixed(vec![1.]),
            Bounds::new(vec![0.; 2], vec![1.; 2]),
        );
        let options = NativeOptions::default();
        let cancel = CancellationToken::default();
        let budget = Budget {
            start: Instant::now(),
            settings: &options,
            cancel: &cancel,
            pivots: 0,
        };
        let mut meter = meter(&budget, &model);
        let mut search =
            Search::new(&model, model.variables(), &[0., 0.], 1e-9, &mut meter).unwrap();
        let x = search.score(0, &mut meter).unwrap().unwrap();
        assert_eq!(search.score(1, &mut meter).unwrap().unwrap().gain, 1.);
        search.apply(x, 2, &mut meter).unwrap();
        assert!(search.violated.is_empty());
        assert_eq!(search.score(1, &mut meter).unwrap().unwrap().gain, -1.);
    }

    #[test]
    fn root_objective_swap_checks_the_shared_balance_row_once() {
        let initial = fixture(
            2,
            &[1., 1.],
            Bounds::fixed(vec![1.]),
            Bounds::new(vec![0.; 2], vec![1.; 2]),
        );
        let mut data = initial.data().clone();
        data.objective = vec![4., 1.];
        let model = Model::new(data).unwrap();
        let options = NativeOptions::default();
        let cancel = CancellationToken::default();
        let budget = Budget {
            start: Instant::now(),
            settings: &options,
            cancel: &cancel,
            pivots: 0,
        };
        let improved =
            improve_incumbent(&model, model.variables(), &[1., 0.], 1e-9, &budget).unwrap();
        assert_eq!(improved, vec![0., 1.]);
    }
}
