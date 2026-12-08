//! Candidate ranking inside HiGHS 1.16.0 `selectBranchingCandidate`.
//! See LICENSE-HiGHS.
use super::SerialPseudocost;

#[derive(Clone, Copy, Debug)]
pub struct BranchCandidate {
    pub column: usize,
    pub point: f64,
    /// Up and down gains. `+infinity` denotes an unprobed direction.
    pub gains: [f64; 2],
    pub reliable: [bool; 2],
    pub open_nodes: [usize; 2],
}

/// Rank the active candidates after a strong-branching probe, or make the
/// final choice after its budget is exhausted. The score floor carries from
/// one pass to the next and the caller supplies candidates in evaluation order.
pub fn select_branch_candidate(
    candidates: &mut [BranchCandidate],
    pseudocost: &SerialPseudocost,
    feasibility: f64,
    min_score: &mut f64,
    final_selection: bool,
) -> Option<usize> {
    let mut best = None;
    let mut best_score = -1.;
    let mut best_balance = (-1., 0);
    let previous_min_score = *min_score;
    for (i, candidate) in candidates.iter_mut().enumerate() {
        let [up, down] = candidate.gains;
        for (gain, reliable) in candidate.gains.into_iter().zip(&mut candidate.reliable) {
            *reliable |= gain <= previous_min_score;
        }
        let [reliable_up, reliable_down] = candidate.reliable;
        let confirmed =
            (if reliable_up { up } else { 0. }).min(if reliable_down { down } else { 0. });
        *min_score = min_score.max(1e-3 * confirmed);
        let column = candidate.column;
        let score = if up <= previous_min_score || down <= previous_min_score {
            pseudocost.score(
                column,
                [up.min(previous_min_score), down.min(previous_min_score)],
            )
        } else if up == f64::INFINITY || down == f64::INFINITY {
            if final_selection {
                pseudocost.score(
                    column,
                    pseudocost.predicted_gain(column, candidate.point, None),
                )
            } else {
                f64::INFINITY
            }
        } else {
            pseudocost.score(column, candidate.gains)
        };
        let [open_up, open_down] = candidate.open_nodes;
        let total = open_up + open_down;
        let ratio = if total == 0 {
            0.
        } else {
            (open_down as f64 / total as f64) * (open_up as f64 / total as f64)
        };
        let balance = (ratio, total);
        if score > best_score || (score > best_score - feasibility && balance > best_balance) {
            best = Some(i);
            best_score = score;
            best_balance = balance;
        }
    }
    best
}
