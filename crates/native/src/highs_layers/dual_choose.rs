// The serial chooseNormal and bound-flipping ratio branches of HEkkDualRHS
// and HEkkDualRow at HiGHS 1.16.0. See LICENSE-HiGHS.
use super::HighsRandom;

const ZERO: f64 = 1e-50;
const INITIAL_CHANGE: f64 = 1e-12;
const REMAIN_THETA: f64 = 1e100;
const MAX_SELECT_THETA: f64 = 1e18;

#[derive(Debug)]
pub struct LeavingRows {
    rows: Vec<usize>,
    marked: Vec<bool>,
    dense: bool,
    cutoff: f64,
}

impl LeavingRows {
    /// Rebuild HEkkDualRHS's candidate list from the per-row infeasibilities.
    pub fn build(infeasibility: &[f64], weight: &[f64], column_density: f64) -> Self {
        let n = infeasibility.len();
        assert_eq!(n, weight.len());
        let mut marked: Vec<_> = infeasibility.iter().map(|&x| x != 0.).collect();
        let mut rows: Vec<_> = (0..n).filter(|&row| marked[row]).collect();
        let mut cutoff = 0.;
        if rows.len() as f64 > (n as f64 * 0.01).max(500.) && column_density < 0.05 {
            let keep = (rows.len() as f64 * 0.001).max(500.) as usize;
            let mut merit: Vec<_> = rows
                .iter()
                .map(|&r| -infeasibility[r] / weight[r])
                .collect();
            let maximum = -merit.iter().copied().fold(0., f64::min);
            let (_, pivot, _) = merit.select_nth_unstable_by(keep, f64::total_cmp);
            let cut_merit = -*pivot;
            cutoff = (maximum * 0.99999).min(cut_merit * 1.00001);
            rows.clear();
            for row in 0..n {
                marked[row] = infeasibility[row] >= weight[row] * cutoff;
                if marked[row] {
                    rows.push(row);
                }
            }
            if rows.len() as f64 > keep as f64 * 1.5 {
                let mut position = 0;
                rows.retain(|&r| {
                    let keep_row = position < keep || infeasibility[r] > weight[r] * cut_merit;
                    marked[r] = keep_row;
                    position += 1;
                    keep_row
                });
            }
        }
        let dense = rows.len() as f64 > n as f64 * 0.2;
        if dense {
            cutoff = 0.;
        }
        Self {
            rows,
            marked,
            dense,
            cutoff,
        }
    }

    pub fn from_snapshot(rows: Vec<usize>, dense: bool, cutoff: f64, count: usize) -> Self {
        let mut marked = vec![false; count];
        for &r in &rows {
            marked[r] = true;
        }
        Self {
            rows,
            marked,
            dense,
            cutoff,
        }
    }

    pub fn rows(&self) -> &[usize] {
        &self.rows
    }

    pub fn dense(&self) -> bool {
        self.dense
    }

    pub fn cutoff(&self) -> f64 {
        self.cutoff
    }

    /// Use the ordered indices of the last sparse primal update.
    pub fn extend(&mut self, changed: &[usize], infeasibility: &[f64], weight: &[f64]) {
        if self.dense {
            return;
        }
        for &row in changed {
            if !self.marked[row] && infeasibility[row] > weight[row] * self.cutoff {
                self.rows.push(row);
                self.marked[row] = true;
            }
        }
    }

    /// Run a single rotated scan. A sparse list can request reconstruction.
    pub fn scan(
        &self,
        infeasibility: &[f64],
        weight: &[f64],
        random: &mut HighsRandom,
    ) -> LeavingScan {
        let size = if self.dense {
            infeasibility.len()
        } else {
            self.rows.len()
        };
        let start = random.index(u32::try_from(size).expect("32-bit HiGHS index")) as usize;
        let mut best_row = None;
        let mut best_merit = 0.;
        for position in (start..size).chain(0..start) {
            let row = if self.dense {
                position
            } else {
                self.rows[position]
            };
            let score = infeasibility[row];
            if score > ZERO && best_merit * weight[row] < score {
                best_row = Some(row);
                best_merit = score / weight[row];
            }
        }
        let refresh = size != 0
            && !self.dense
            && match best_row {
                Some(_) => best_merit <= self.cutoff * 0.99,
                None => self.cutoff > 0.,
            };
        LeavingScan {
            start,
            row: best_row,
            merit: best_merit,
            refresh,
        }
    }

    pub fn choose(
        &mut self,
        infeasibility: &[f64],
        weight: &[f64],
        random: &mut HighsRandom,
    ) -> Option<usize> {
        loop {
            let result = self.scan(infeasibility, weight, random);
            if !result.refresh {
                return result.row;
            }
            *self = Self::build(infeasibility, weight, 0.);
        }
    }
}

#[derive(Debug)]
pub struct LeavingScan {
    pub start: usize,
    pub row: Option<usize>,
    pub merit: f64,
    pub refresh: bool,
}

pub fn primal_infeasibility(
    value: f64,
    lower: f64,
    upper: f64,
    tolerance: f64,
    square: bool,
) -> f64 {
    let delta = if value < lower - tolerance {
        lower - value
    } else if value > upper + tolerance {
        value - upper
    } else {
        0.
    };
    if square { delta * delta } else { delta.abs() }
}

#[derive(Clone, Copy, Debug)]
pub struct PriceEntry {
    pub variable: usize,
    pub coefficient: f64,
    pub movement: i8,
    pub reduced_cost: f64,
    pub bound_range: f64,
    pub permutation: usize,
}

#[derive(Clone, Copy, Debug)]
pub struct RatioCandidate {
    pub entry: PriceEntry,
    pub alpha: f64,
}

#[derive(Debug)]
pub struct RatioTest {
    candidates: Vec<RatioCandidate>,
    theta: f64,
    delta: f64,
    tolerance: f64,
}

#[derive(Debug)]
pub struct RatioPivot {
    pub entering: usize,
    pub alpha: f64,
    pub theta: f64,
    pub flips: Vec<(usize, f64)>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RatioFailure {
    NonpositiveStepOrNoCandidates,
    NoBreakpoint,
}

impl RatioTest {
    pub fn prepare(packed: &[PriceEntry], delta: f64, tolerance: f64, updates: usize) -> Self {
        let threshold = match updates {
            0..10 => 1e-9,
            10..20 => 3e-8,
            _ => 1e-6,
        };
        let direction = if delta < 0. { -1. } else { 1. };
        let mut theta = f64::INFINITY;
        let mut candidates = Vec::new();
        for &entry in packed {
            let movement = f64::from(entry.movement);
            let alpha = entry.coefficient * direction * movement;
            if alpha > threshold {
                let relax = entry.reduced_cost * movement + tolerance;
                if theta * alpha > relax {
                    theta = relax / alpha;
                }
                candidates.push(RatioCandidate { entry, alpha });
            }
        }
        Self {
            candidates,
            theta,
            delta,
            tolerance,
        }
    }

    pub fn candidates(&self) -> &[RatioCandidate] {
        &self.candidates
    }

    pub fn expanded_step(&self) -> f64 {
        self.theta
    }

    pub fn choose(mut self) -> Result<RatioPivot, RatioFailure> {
        if self.theta <= 0. || self.candidates.is_empty() {
            return Err(RatioFailure::NonpositiveStepOrNoCandidates);
        }
        let front = self.reduce();
        let groups = self.breakpoints(front)?;
        let max_alpha = self.candidates[..*groups.last().unwrap()]
            .iter()
            .map(|candidate| candidate.alpha)
            .fold(0., f64::max);
        let acceptable = (0.1 * max_alpha).min(1.);
        for group in groups.windows(2).rev() {
            let start = group[0];
            let end = group[1];
            let mut best: Option<RatioCandidate> = None;
            for &candidate in &self.candidates[start..end] {
                if best.is_none_or(|old| {
                    old.alpha < candidate.alpha
                        || (old.alpha == candidate.alpha
                            && candidate.entry.permutation < old.entry.permutation)
                }) {
                    best = Some(candidate);
                }
            }
            let Some(best) = best.filter(|best| best.alpha > acceptable) else {
                continue;
            };
            let direction = if self.delta < 0. { -1. } else { 1. };
            let movement = f64::from(best.entry.movement);
            let alpha = best.alpha * direction * movement;
            let theta = if best.entry.reduced_cost * movement > 0. {
                best.entry.reduced_cost / alpha
            } else {
                0.
            };
            let mut flips = Vec::new();
            if theta != 0. {
                flips.extend(self.candidates[..start].iter().map(|p| {
                    (
                        p.entry.variable,
                        f64::from(p.entry.movement) * p.entry.bound_range,
                    )
                }));
                flips.sort_unstable_by_key(|&(variable, _)| variable);
            }
            return Ok(RatioPivot {
                entering: best.entry.variable,
                alpha,
                theta,
                flips,
            });
        }
        Err(RatioFailure::NoBreakpoint)
    }

    fn reduce(&mut self) -> usize {
        let mut front = 0;
        let mut change = 0.;
        let mut theta = 10. * self.theta + 1e-7;
        loop {
            let scan_start = front;
            for i in scan_start..self.candidates.len() {
                let p = self.candidates[i];
                let margin = f64::from(p.entry.movement) * p.entry.reduced_cost;
                if p.alpha * theta >= margin {
                    self.candidates.swap(front, i);
                    front += 1;
                    change += p.entry.bound_range * p.alpha;
                }
            }
            theta *= 10.;
            if change >= self.delta.abs() || front == self.candidates.len() {
                return front;
            }
        }
    }

    fn breakpoints(&mut self, full: usize) -> Result<Vec<usize>, RatioFailure> {
        let mut front = 0;
        let mut theta = self.theta;
        let mut change = INITIAL_CHANGE;
        let mut previous = (0, theta, REMAIN_THETA);
        let mut groups = vec![0];
        while theta < MAX_SELECT_THETA {
            let mut remain = REMAIN_THETA;
            let scan_start = front;
            for i in scan_start..full {
                let p = self.candidates[i];
                let dual = f64::from(p.entry.movement) * p.entry.reduced_cost;
                if dual <= theta * p.alpha {
                    self.candidates.swap(front, i);
                    front += 1;
                    change += p.alpha * p.entry.bound_range;
                } else if dual + self.tolerance < remain * p.alpha {
                    remain = (dual + self.tolerance) / p.alpha;
                }
            }
            groups.push(front);
            theta = remain;
            if previous == (front, theta, remain) {
                return Err(RatioFailure::NoBreakpoint);
            }
            previous = (front, theta, remain);
            if change >= self.delta.abs() || front == full {
                break;
            }
        }
        if groups.len() <= 1 {
            return Err(RatioFailure::NoBreakpoint);
        }
        Ok(groups)
    }
}
