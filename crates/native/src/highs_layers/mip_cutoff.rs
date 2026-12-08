//! Transformed-space cutoff from HiGHS 1.16.0 `computeNewUpperLimit`.
//! See LICENSE-HiGHS.
use crate::cutoff_policy::next_down;

/// Search thresholds for a reduced minimization model. `objective_scale` is
/// the reciprocal spacing supplied by objective integrality detection.
#[derive(Clone, Copy, Debug)]
pub struct MipCutoff {
    pub objective_scale: Option<f64>,
    pub offset: f64,
    pub feasibility: f64,
    pub epsilon: f64,
}

impl MipCutoff {
    /// Compute the incumbent cutoff with zero gaps, or the separate numerical
    /// optimality limit with the requested gaps. `upper` excludes the offset.
    pub fn limit(self, upper: f64, absolute_gap: f64, relative_gap: f64) -> f64 {
        let mut limit;
        if let Some(scale) = self.objective_scale {
            limit = (scale * upper - 0.5).floor() / scale;
            if relative_gap != 0. {
                let gap = (relative_gap * (upper + self.offset).abs() * scale - self.epsilon)
                    .ceil()
                    / scale;
                limit = first_min(limit, upper - gap);
            }
            if absolute_gap != 0. {
                let gap = (absolute_gap * scale - self.epsilon).ceil() / scale;
                limit = first_min(limit, upper - gap);
            }
            limit += self.feasibility;
        } else {
            limit = first_min(upper - self.feasibility, next_down(upper));
            if relative_gap != 0. {
                limit = first_min(limit, upper - relative_gap * (upper + self.offset).abs());
            }
            if absolute_gap != 0. {
                limit = first_min(limit, upper - absolute_gap);
            }
        }
        limit
    }
}

fn first_min(a: f64, b: f64) -> f64 {
    if b < a { b } else { a }
}
