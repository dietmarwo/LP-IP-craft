use lp_ip_craft_native::highs_layers::{
    FactorHint, HiGhsLp, Phase2Failure, Phase2Options, Phase2Pivot, PriceStrategy, ScaleStrategy,
    SerialPhase2, SweepOptions, SweepSolution,
};

// The LP-only examples use the same solve driver without an observer.
#[allow(dead_code)]
pub enum LpEvent<'a> {
    Pivot(usize, &'a Phase2Pivot),
    Rebuild(usize, u8),
}

#[allow(dead_code)]
pub fn solve_lp(
    lp: &HiGhsLp,
    sweep: SweepOptions,
    basis: Option<&[u8]>,
    perturbation: f64,
) -> Result<(SweepSolution, usize), Phase2Failure> {
    solve_lp_observed(lp, sweep, basis, perturbation, |_| {})
}

pub fn solve_lp_observed(
    lp: &HiGhsLp,
    sweep: SweepOptions,
    basis: Option<&[u8]>,
    perturbation: f64,
    observe: impl FnMut(LpEvent<'_>),
) -> Result<(SweepSolution, usize), Phase2Failure> {
    if lp.matrix.columns == 0 && lp.matrix.rows == 0 {
        return Ok((
            SweepSolution {
                point: Vec::new(),
                reduced_cost: Vec::new(),
                prices: Vec::new(),
                column_basis: Vec::new(),
                row_basis: Vec::new(),
            },
            0,
        ));
    }
    let mut scaled = lp.clone();
    scaled.consider_scaling(ScaleStrategy::Equilibration, 20);
    solve_scaled_lp_observed(&scaled, sweep, basis, perturbation, observe)
}

pub fn solve_scaled_lp_observed(
    scaled: &HiGhsLp,
    sweep: SweepOptions,
    basis: Option<&[u8]>,
    perturbation: f64,
    observe: impl FnMut(LpEvent<'_>),
) -> Result<(SweepSolution, usize), Phase2Failure> {
    let mut engine = SerialPhase2::new(scaled, basis, options(sweep), 0)?;
    solve_prepared(&mut engine, scaled, perturbation, observe)
}

#[allow(dead_code)]
pub struct WarmLp {
    pub solution: SweepSolution,
    pub iterations: usize,
    pub engine: SerialPhase2,
    pub scaled: HiGhsLp,
}

#[allow(dead_code)]
pub fn reoptimize_bounds(
    warm: &mut WarmLp,
    lower: &[f64],
    upper: &[f64],
    basis: Option<&[u8]>,
    observe: impl FnMut(LpEvent<'_>),
) -> Result<(), Phase2Failure> {
    let scales = warm.scaled.scaling().0.to_vec();
    for (j, (&lower, &upper)) in lower.iter().zip(upper).enumerate() {
        let scale = scales.get(j).copied().unwrap_or(1.);
        warm.scaled.column_lower[j] = lower / scale;
        warm.scaled.column_upper[j] = upper / scale;
    }
    if let Some(basis) = basis {
        let mut options = warm.engine.options;
        options.force_phase_two = false;
        let mut engine = SerialPhase2::new(&warm.scaled, Some(basis), options, 0)?;
        engine.state.random = warm.engine.state.random;
        warm.engine = engine;
    }
    let (solution, iterations) = solve_prepared(&mut warm.engine, &warm.scaled, 1., observe)?;
    warm.solution = solution;
    warm.iterations = iterations;
    Ok(())
}

#[allow(dead_code)]
pub fn solve_scaled_lp_state(
    scaled: HiGhsLp,
    sweep: SweepOptions,
    basis: Option<&[u8]>,
    perturbation: f64,
    observe: impl FnMut(LpEvent<'_>),
) -> Result<WarmLp, Phase2Failure> {
    let mut engine = SerialPhase2::new(&scaled, basis, options(sweep), 0)?;
    let (solution, iterations) = solve_prepared(&mut engine, &scaled, perturbation, observe)?;
    Ok(WarmLp {
        solution,
        iterations,
        engine,
        scaled,
    })
}

#[allow(dead_code)]
pub fn warm_lp_observed(
    original: &HiGhsLp,
    changed: &HiGhsLp,
    sweep: SweepOptions,
    basis: &[u8],
    mut observe: impl FnMut(LpEvent<'_>),
) -> Result<WarmLp, Phase2Failure> {
    let mut parent = original.clone();
    parent.consider_scaling(ScaleStrategy::Equilibration, 20);
    let mut child = changed.clone();
    child.consider_scaling(ScaleStrategy::Equilibration, 20);
    let mut engine = SerialPhase2::new(&parent, Some(basis), options(sweep), 0)?;
    if !engine.prepare(&parent, 1.)? {
        return Err(Phase2Failure::NumericalTrouble);
    }
    let (solution, iterations) = solve_prepared(&mut engine, &child, 1., &mut observe)?;
    Ok(WarmLp {
        solution,
        iterations,
        engine,
        scaled: child,
    })
}

fn options(sweep: SweepOptions) -> Phase2Options {
    Phase2Options {
        pricing: PriceStrategy::RowsSwitchColumns,
        primal_tolerance: sweep.primal_tolerance,
        dual_tolerance: sweep.dual_tolerance,
        growth_tolerance: 1e-9,
        factor_threshold: 0.1,
        factor_tolerance: 1e-10,
        skip_unnecessary_reinversion: true,
        force_phase_two: false,
        square_infeasibility: true,
        update_limit: 5000,
    }
}

fn solve_prepared(
    engine: &mut SerialPhase2,
    scaled: &HiGhsLp,
    perturbation: f64,
    mut observe: impl FnMut(LpEvent<'_>),
) -> Result<(SweepSolution, usize), Phase2Failure> {
    let mut fresh = engine.prepare(scaled, perturbation)?;
    if !fresh {
        observe(LpEvent::Rebuild(0, 0));
    }
    loop {
        match engine.step()? {
            Some(pivot) => {
                observe(LpEvent::Pivot(engine.state.iteration - 1, &pivot));
                fresh = false;
                if pivot.hint != FactorHint::None {
                    observe(LpEvent::Rebuild(engine.state.iteration, pivot.hint as u8));
                    engine.rebuild(pivot.hint)?;
                }
            }
            None if fresh => break,
            None => {
                observe(LpEvent::Rebuild(engine.state.iteration, 3));
                engine.rebuild(FactorHint::None)?;
                fresh = true;
            }
        }
        if engine.state.iteration >= 100_000 {
            return Err(Phase2Failure::NumericalTrouble);
        }
    }
    engine.state.costs = scaled.working_vectors().0;
    engine.state.shifts.fill(0.);
    let y = engine.recompute_dual();
    let count = scaled.matrix.columns;
    let (col_scale, row_scale) = scaled.scaling();
    let scale_at = |factors: &[f64], index| factors.get(index).copied().unwrap_or(1.);
    let mut status: Vec<_> = engine
        .state
        .movement
        .iter()
        .enumerate()
        .map(|(j, &m)| {
            let fixed = engine.state.lower[j] == engine.state.upper[j];
            match (m, j < count, fixed) {
                (1, true, _) | (-1, false, _) => 0,
                (-1, true, _) | (1, false, _) => 2,
                (0, _, true) => {
                    if engine.state.reduced_cost[j] >= 0. {
                        0
                    } else {
                        2
                    }
                }
                _ => 3,
            }
        })
        .collect();
    for &j in &engine.state.basic {
        status[j] = 1;
    }
    Ok((
        SweepSolution {
            point: engine.values()[..count]
                .iter()
                .enumerate()
                .map(|(j, value)| value * scale_at(col_scale, j))
                .collect(),
            reduced_cost: engine.state.reduced_cost[..count]
                .iter()
                .enumerate()
                .map(|(j, value)| value / scale_at(col_scale, j))
                .collect(),
            prices: y
                .values
                .iter()
                .enumerate()
                .map(|(i, value)| value * scale_at(row_scale, i))
                .collect(),
            row_basis: status.split_off(count),
            column_basis: status,
        },
        engine.state.iteration,
    ))
}
