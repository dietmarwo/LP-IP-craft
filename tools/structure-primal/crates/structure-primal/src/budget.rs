use std::fmt;
use std::time::Instant;

pub(crate) const CHECK_INTERVAL: usize = 256;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum StopReason {
    Deadline,
    WorkLimit,
    Cancelled,
}

impl fmt::Display for StopReason {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(match self {
            Self::Deadline => "deadline",
            Self::WorkLimit => "work limit",
            Self::Cancelled => "cancelled",
        })
    }
}

impl std::error::Error for StopReason {}

pub struct Budget<'a> {
    deadline: Instant,
    work_limit: u64,
    work: u64,
    clock: Option<&'a dyn Fn() -> Instant>,
    cancelled: Option<&'a dyn Fn() -> bool>,
}

impl<'a> Budget<'a> {
    pub fn new(deadline: Instant, work_limit: u64) -> Self {
        Self {
            deadline,
            work_limit,
            work: 0,
            clock: None,
            cancelled: None,
        }
    }

    pub fn with_clock(deadline: Instant, work_limit: u64, clock: &'a dyn Fn() -> Instant) -> Self {
        Self {
            clock: Some(clock),
            ..Self::new(deadline, work_limit)
        }
    }

    pub fn with_cancellation(mut self, cancelled: &'a dyn Fn() -> bool) -> Self {
        self.cancelled = Some(cancelled);
        self
    }

    pub fn work(&self) -> u64 {
        self.work
    }

    pub(crate) fn deadline(&self) -> Instant {
        self.deadline
    }

    pub(crate) fn remaining_work(&self) -> u64 {
        self.work_limit - self.work
    }

    /// Apply a temporary deadline and work allowance without resetting the
    /// clock, cancellation callback or charged work of the caller.
    pub(crate) fn scoped<T>(
        &mut self,
        deadline: Instant,
        allowance: u64,
        run: impl FnOnce(&mut Budget<'a>) -> T,
    ) -> T {
        let mut scoped = Self {
            deadline: deadline.min(self.deadline),
            work_limit: self.work_limit.min(self.work.saturating_add(allowance)),
            ..*self
        };
        let result = run(&mut scoped);
        self.work = scoped.work;
        result
    }

    pub fn check(&self) -> Result<(), StopReason> {
        if self.cancelled.is_some_and(|cancelled| cancelled()) {
            return Err(StopReason::Cancelled);
        }
        if self.now() >= self.deadline {
            return Err(StopReason::Deadline);
        }
        Ok(())
    }

    pub fn charge(&mut self, work: u64) -> Result<(), StopReason> {
        self.require(work)?;
        self.work += work;
        Ok(())
    }

    pub(crate) fn require(&self, work: u64) -> Result<(), StopReason> {
        self.check()?;
        if work > self.work_limit - self.work {
            return Err(StopReason::WorkLimit);
        }
        Ok(())
    }

    pub(crate) fn charge_sort(&mut self, length: usize) -> Result<(), StopReason> {
        let levels = usize::BITS - length.saturating_sub(1).leading_zeros();
        let work = (length as u64).saturating_mul(levels.into());
        self.charge(work)
    }

    pub(crate) fn now(&self) -> Instant {
        self.clock.map_or_else(Instant::now, |clock| clock())
    }
}
