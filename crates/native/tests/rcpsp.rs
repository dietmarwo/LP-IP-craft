use lp_ip_craft::{CancellationToken, Status};
use lp_ip_craft_native::rcpsp::{Branching, Options, Project, Propagation, ScheduleHeuristic};

fn exhaustive(
    durations: &[usize],
    demands: &[Vec<u32>],
    capacities: &[u32],
    arcs: &[(usize, usize)],
) -> usize {
    let horizon: usize = durations.iter().sum();
    let base = horizon + 1;
    let n = durations.len();
    let mut best = horizon;
    for mut code in 0..base.pow(n as u32) {
        let mut starts = Vec::with_capacity(n);
        for _ in 0..n {
            starts.push(code % base);
            code /= base;
        }
        let ends: Vec<_> = starts.iter().zip(durations).map(|(s, d)| s + d).collect();
        let end = *ends.iter().max().unwrap();
        if end >= best || arcs.iter().any(|&(i, j)| ends[i] > starts[j]) {
            continue;
        }
        let feasible = capacities.iter().enumerate().all(|(r, &cap)| {
            (0..end).all(|t| {
                (0..n)
                    .filter(|&i| (starts[i]..ends[i]).contains(&t))
                    .map(|i| demands[i][r])
                    .sum::<u32>()
                    <= cap
            })
        });
        if feasible {
            best = end;
        }
    }
    best
}

#[test]
fn all_search_modes_match_independent_enumeration() {
    let cancel = CancellationToken::default();
    let mut seed = 4813u64;
    let mut random = |n: u64| {
        seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1);
        (seed >> 32) % n
    };
    for trial in 0..160 {
        let n = if trial % 8 == 0 { 5 } else { 4 };
        let durations: Vec<_> = (0..n).map(|_| 1 + random(3) as usize).collect();
        let capacities = vec![2 + random(3) as u32, 2 + random(3) as u32];
        let demands: Vec<Vec<_>> = (0..n)
            .map(|_| {
                capacities
                    .iter()
                    .map(|&c| random(u64::from(c + 1)) as u32)
                    .collect()
            })
            .collect();
        let mut arcs = Vec::new();
        for i in 0..n {
            for j in 0..i {
                if random(3) == 0 {
                    arcs.push((i, j)); // IDs are in reverse topological order.
                }
            }
        }
        let expected = exhaustive(&durations, &demands, &capacities, &arcs);
        let project = Project::new(durations, demands, capacities, &arcs).unwrap();
        for propagation in [
            Propagation::Precedence,
            Propagation::Timetable,
            Propagation::Energetic,
            Propagation::EnergyFilter,
        ] {
            for branching in [Branching::Earliest, Branching::Bisect, Branching::Conflict] {
                for (disjunctive_pairs, unary_edges) in
                    [(false, false), (true, false), (false, true), (true, true)]
                {
                    let options = Options {
                        propagation,
                        branching,
                        descending: trial % 2 == 0,
                        heuristic: ScheduleHeuristic::Index,
                        disjunctive_pairs,
                        unary_edges,
                        ..Options::default()
                    };
                    let result = project.solve(&options, None, &cancel).unwrap();
                    assert_eq!(result.status, Status::Optimal, "{trial}: {options:?}");
                    assert_eq!(result.lower_bound, expected, "{trial}: {options:?}");
                    assert_eq!(result.makespan, Some(expected));
                    assert_eq!(project.check(&result.starts.unwrap()), Some(expected));
                }
            }
        }
    }
}

#[test]
fn verifies_starts_and_preserves_bound_at_limits() {
    let project = Project::new(
        vec![0, 2, 2, 0],
        vec![vec![0], vec![1], vec![1], vec![0]],
        vec![1],
        &[(0, 1), (0, 2), (1, 3), (2, 3)],
    )
    .unwrap();
    assert_eq!(project.check(&[0, 0, 2, 4]), Some(4));
    assert_eq!(project.check(&[0, 0, 1, 3]), None);
    assert_eq!(project.check(&[0, usize::MAX, 2, 4]), None);
    let options = Options {
        time_limit_seconds: Some(0.),
        ..Options::default()
    };
    let cancel = CancellationToken::default();
    let answer = project.solve(&options, None, &cancel).unwrap();
    assert_eq!(answer.status, Status::TimeLimit);
    assert_eq!(answer.lower_bound, 4);
    assert_eq!(answer.makespan, None);
    assert!(
        project
            .solve(&options, Some(&[0, 0, 1, 3]), &cancel)
            .is_err()
    );
    cancel.cancel();
    assert_eq!(
        project
            .solve(&Options::default(), None, &cancel)
            .unwrap()
            .status,
        Status::Cancelled
    );
    assert!(Project::new(vec![1; 2], vec![vec![]; 2], vec![], &[(0, 1), (1, 0)]).is_err());
}

/// Larger random projects with zero-duration milestones: no enumeration is
/// possible, but all twelve propagation and branching modes, both deadline
/// orders, the heuristics and the pair and edge options must agree on a
/// checked optimum, and no mode may refute a deadline at or above it.
#[test]
fn search_modes_agree_on_larger_projects_with_milestones() {
    let cancel = CancellationToken::default();
    let mut seed = 977u64;
    let mut random = |n: u64| {
        seed = seed
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        (seed >> 33) % n
    };
    let (mut searched, mut stopped) = (0, 0);
    for _ in 0..24 {
        let n = 8 + random(3) as usize;
        let durations: Vec<_> = (0..n)
            .map(|i| {
                if i % 4 == 3 {
                    0
                } else {
                    1 + random(4) as usize
                }
            })
            .collect();
        let capacities = vec![2 + random(3) as u32, 1 + random(3) as u32];
        let demands: Vec<Vec<_>> = (0..n)
            .map(|_| {
                capacities
                    .iter()
                    .map(|&c| random(u64::from(c) + 1) as u32)
                    .collect()
            })
            .collect();
        let mut arcs = Vec::new();
        for j in 1..n {
            for i in 0..j {
                if random(5) == 0 {
                    arcs.push((i, j));
                }
            }
        }
        let project = Project::new(durations, demands, capacities, &arcs).unwrap();
        let mut optimum = None;
        let mut bracketing = Vec::new();
        for propagation in [
            Propagation::Precedence,
            Propagation::Timetable,
            Propagation::Energetic,
            Propagation::EnergyFilter,
        ] {
            for branching in [Branching::Earliest, Branching::Bisect, Branching::Conflict] {
                for (descending, heuristic, disjunctive_pairs, unary_edges) in [
                    (true, ScheduleHeuristic::Index, false, false),
                    (false, ScheduleHeuristic::Justify, true, false),
                    (false, ScheduleHeuristic::Local, false, true),
                    (true, ScheduleHeuristic::Justify, true, true),
                ] {
                    let options = Options {
                        propagation,
                        branching,
                        descending,
                        heuristic,
                        disjunctive_pairs,
                        unary_edges,
                        trials: 8,
                        node_limit: if matches!(propagation, Propagation::Precedence) {
                            10_000
                        } else {
                            100_000
                        },
                        ..Options::default()
                    };
                    let r = project.solve(&options, None, &cancel).unwrap();
                    let makespan = r.makespan.unwrap();
                    assert_eq!(project.check(&r.starts.unwrap()), Some(makespan));
                    assert!(r.infeasible_deadlines.iter().all(|&d| d < r.lower_bound));
                    assert!(r.lower_bound <= makespan);
                    // Precedence windows alone may exhaust the node limit.
                    if r.status == Status::NodeLimit
                        && matches!(propagation, Propagation::Precedence)
                    {
                        bracketing.push((r.lower_bound, makespan));
                        continue;
                    }
                    assert_eq!(r.status, Status::Optimal, "{options:?}");
                    assert_eq!(r.lower_bound, makespan);
                    assert_eq!(*optimum.get_or_insert(makespan), makespan, "{options:?}");
                    searched += usize::from(!r.infeasible_deadlines.is_empty());
                }
            }
        }
        let optimum = optimum.unwrap();
        assert!(
            bracketing
                .iter()
                .all(|&(low, high)| low <= optimum && optimum <= high)
        );
        stopped += bracketing.len();
    }
    // Most projects need the deadline search, not only the bounds
    // (seed-fixed: 746 searched solves, 22 precedence-only stops).
    assert!(searched >= 600 && stopped <= 60, "{searched} {stopped}");
}
