//! Estimate unexplored work from dyadic branch weights and certified gaps.
//! The periodic restart vote follows HighsMipSolver::checkRestart (MIT,
//! 68b9b17). These estimates only choose a search policy.

const INTERVAL: u64 = 100;
const HUGE_TREE: f64 = 20.;
const GAP_PROGRESS: f64 = 0.05;
const VOTES: u64 = 2;

#[derive(Clone, Copy)]
struct Sample {
    nodes: u64,
    closed: f64,
    gap: f64,
}

pub(crate) struct Progress {
    next: u64,
    previous: Option<Sample>,
    consecutive: u64,
    pub checks: u64,
    pub votes: u64,
    pub estimated_nodes: Option<f64>,
}

impl Progress {
    pub fn new(min_nodes: u64) -> Self {
        Self {
            next: min_nodes.max(INTERVAL),
            previous: None,
            consecutive: 0,
            checks: 0,
            votes: 0,
            estimated_nodes: None,
        }
    }

    pub fn due(&self, nodes: u64) -> bool {
        nodes >= self.next
    }

    pub fn check(
        &mut self,
        nodes: u64,
        gap: Option<f64>,
        open_depths: impl Iterator<Item = usize>,
    ) -> bool {
        debug_assert!(self.due(nodes));
        self.next = nodes.saturating_add(INTERVAL);
        let Some(gap) = gap.filter(|v| v.is_finite() && *v > 0.) else {
            self.previous = None;
            self.consecutive = 0;
            return false;
        };
        // Binary branches partition the previous node's weight. Subtract
        // the remaining frontier, including the popped node, from one.
        let remaining = open_depths
            .map(|depth| 2f64.powi(-(depth.min(1074) as i32)))
            .sum::<f64>()
            .clamp(0., 1.);
        let sample = Sample {
            nodes,
            closed: 1. - remaining,
            gap,
        };
        self.checks += 1;
        let Some(before) = self.previous.replace(sample) else {
            return false;
        };
        let pace = (sample.closed - before.closed).max(1e-9);
        let estimate = nodes as f64 + (nodes - before.nodes) as f64 * remaining / pace;
        self.estimated_nodes = Some(estimate);
        let stalled = gap > (1. - GAP_PROGRESS) * before.gap;
        let huge = estimate >= HUGE_TREE * nodes as f64;
        if stalled && huge {
            self.votes += 1;
            self.consecutive += 1;
        } else {
            self.consecutive = 0;
        }
        self.consecutive >= VOTES
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn restart_progress_needs_two_stalled_large_estimates() {
        let depths = [1, 2, 3, 4, 5, 6, 7, 8, 9];
        let mut vote = Progress::new(16);
        assert!(!vote.due(99));
        assert!(!vote.check(100, Some(100.), depths.into_iter()));
        assert!(!vote.check(200, Some(99.), depths.into_iter()));
        assert!(!vote.check(300, Some(80.), depths.into_iter()));
        assert!(!vote.check(400, Some(79.), depths.into_iter()));
        assert!(vote.check(500, Some(78.), depths.into_iter()));
        assert_eq!(vote.votes, 3);
        assert!(vote.estimated_nodes.unwrap() >= 10_000.);
        assert!(!vote.check(600, None, depths.into_iter()));
        assert!(!vote.check(700, Some(77.), depths.into_iter()));
    }
}
