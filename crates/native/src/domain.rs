//! Proven global bounds for one tree. Branch and propagation trails are
//! relative to this box and never publish their local bounds here.
use lp_ip_craft::Bounds;
use std::{borrow::Cow, ops::Deref};

#[derive(Clone, Copy)]
pub(crate) enum Reason {
    Primal,
    Dual,
    Cutoff(f64),
}

#[derive(Default)]
pub(crate) struct Changes {
    pub primal: u64,
    pub dual: u64,
    pub cutoff: u64,
    pub cutoff_value: Option<f64>,
}

impl Changes {
    pub fn record(&mut self, reason: Reason, count: u64) {
        if count == 0 {
            return;
        }
        match reason {
            Reason::Primal => self.primal += count,
            Reason::Dual => self.dual += count,
            Reason::Cutoff(value) => {
                self.cutoff += count;
                self.cutoff_value = Some(value);
            }
        }
    }
}

pub(crate) struct Global<'a> {
    bounds: Cow<'a, Bounds>,
    pub epoch: u64,
    pub changes: Changes,
}

impl<'a> Global<'a> {
    pub fn new(bounds: &'a Bounds) -> Self {
        Self {
            bounds: Cow::Borrowed(bounds),
            epoch: 0,
            changes: Changes::default(),
        }
    }

    pub fn replace(&mut self, next: Bounds, reason: Reason) {
        let count = (0..next.lower.len())
            .filter(|&j| {
                self.bounds.lower[j] != next.lower[j] || self.bounds.upper[j] != next.upper[j]
            })
            .count() as u64;
        debug_assert!((0..next.lower.len()).all(
            |j| next.lower[j] >= self.bounds.lower[j] && next.upper[j] <= self.bounds.upper[j]
        ));
        if count != 0 {
            self.changes.record(reason, count);
            self.epoch += 1;
            self.bounds = Cow::Owned(next);
        }
    }
}

impl Deref for Global<'_> {
    type Target = Bounds;

    fn deref(&self) -> &Bounds {
        &self.bounds
    }
}
