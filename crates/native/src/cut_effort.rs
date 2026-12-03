//! Per-family allocation of the root separator's exact arithmetic budget.

use crate::certified_cuts::{Cut, efficacy};

pub(crate) const FAMILIES: [&str; 5] = ["gmi", "mir", "path", "flow_cover", "mixed_cover"];
pub(crate) type Work = [u64; FAMILIES.len()];

#[derive(Default)]
pub(crate) struct Schedule {
    efficacy_per_work: [Option<f64>; FAMILIES.len()],
    empty_rounds: [u8; FAMILIES.len()],
}

impl Schedule {
    pub fn allocate(&self, cap: u64, enabled: [bool; FAMILIES.len()]) -> Work {
        let enabled: [bool; FAMILIES.len()] =
            std::array::from_fn(|i| enabled[i] && self.empty_rounds[i] < 2);
        let active = enabled.iter().filter(|&&value| value).count();
        if active == 0 {
            return [0; FAMILIES.len()];
        }
        let minimum = cap / (2 * active as u64);
        let mut remaining = cap - minimum * active as u64;
        let mut weights: [f64; FAMILIES.len()] = std::array::from_fn(|i| {
            if enabled[i] {
                self.efficacy_per_work[i].unwrap_or(0.)
            } else {
                0.
            }
        });
        let mut total: f64 = weights.iter().sum();
        if total == 0. {
            weights = enabled.map(|value| f64::from(u8::from(value)));
            total = active as f64;
        }
        let mut limits = [0; FAMILIES.len()];
        let last = enabled.iter().rposition(|&value| value).unwrap();
        for i in 0..=last {
            if enabled[i] {
                let extra = if i == last {
                    remaining
                } else if total > 0. {
                    (remaining as f64 * (weights[i] / total)).floor() as u64
                } else {
                    0
                }
                .min(remaining);
                limits[i] = minimum + extra;
                remaining -= extra;
                total -= weights[i];
            }
        }
        limits
    }

    pub fn observe(&mut self, limits: Work, work: Work, cuts: &[Cut], point: &[f64]) {
        let mut gains = [0.; FAMILIES.len()];
        for cut in cuts {
            if let Some(i) = FAMILIES.iter().position(|&family| cut.family == family) {
                let gain = efficacy(cut, point);
                if gain.is_finite() {
                    gains[i] += gain.max(0.);
                }
            }
        }
        for i in 0..FAMILIES.len() {
            if limits[i] == 0 {
                continue;
            }
            let value = gains[i] / work[i].max(1) as f64;
            if value.is_finite() {
                self.efficacy_per_work[i] =
                    Some(self.efficacy_per_work[i].map_or(value, |old| 0.5 * old + 0.5 * value));
            }
            self.empty_rounds[i] = if value > 0. {
                0
            } else {
                self.empty_rounds[i] + 1
            };
        }
    }

    pub fn stopped(&self) -> u64 {
        self.empty_rounds.iter().filter(|&&n| n >= 2).count() as u64
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn effort_follows_selected_efficacy_and_stops_after_two_empty_rounds() {
        let mut state = Schedule::default();
        let enabled = [true, true, true, false, false];
        let start = state.allocate(1_200, enabled);
        assert_eq!(start, [400, 400, 400, 0, 0]);
        let gmi = Cut {
            terms: vec![(0, 1.)],
            rhs: 0.,
            family: "gmi",
        };
        let path = Cut {
            family: "path",
            ..gmi.clone()
        };
        let cuts = [gmi, path];
        state.observe(start, [40, 100, 400, 0, 0], &cuts, &[1.]);
        let next = state.allocate(1_200, enabled);
        assert_eq!(next.iter().sum::<u64>(), 1_200);
        assert!(next[0] > next[2] && next[1] > 0);
        state.observe(next, [40, 100, 400, 0, 0], &cuts, &[1.]);
        let final_round = state.allocate(1_200, enabled);
        assert_eq!(final_round.iter().sum::<u64>(), 1_200);
        assert_eq!(final_round[1], 0);
        assert_eq!(state.stopped(), 1);
        assert_eq!(state.allocate(0, enabled), [0; FAMILIES.len()]);
    }
}
