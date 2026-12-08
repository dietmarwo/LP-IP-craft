//! Check native dual rays against the same small infeasible LPs in HiGHS.
use lp_ip_craft::{Bounds, CsrMatrix, Model, ModelData, Sense, VariableKind, safe_farkas_margin};
use lp_ip_craft_native::highs_layers::{
    HiGhsLp, Phase2Failure, Phase2Options, PriceStrategy, ScaleStrategy, SerialPhase2,
};

fn main() {
    let path = std::env::args_os().nth(1).expect("reference ray results");
    let reference = std::fs::read_to_string(path).unwrap();
    let mut cases = 0;
    for line in reference.lines() {
        let inputs: Vec<f64> = line
            .split_whitespace()
            .map(|x| x.parse().unwrap())
            .collect();
        let [a, direction, expected] = inputs.as_slice() else {
            panic!("reference ray record");
        };
        let rows = if *direction > 0. {
            Bounds::new(vec![2.], vec![f64::INFINITY])
        } else {
            Bounds::new(vec![f64::NEG_INFINITY], vec![-2.])
        };
        let model = Model::new(ModelData {
            sense: Sense::Minimize,
            objective: vec![0.],
            objective_offset: 0.,
            variables: Bounds::new(vec![0.], vec![0.]),
            kinds: vec![VariableKind::Continuous],
            matrix: CsrMatrix::from_dense(1, 1, &[*a]).unwrap(),
            rows,
        })
        .unwrap();
        let mut lp = HiGhsLp::from(&model);
        lp.consider_scaling(ScaleStrategy::Off, 20);
        let options = Phase2Options {
            pricing: PriceStrategy::RowsSwitchColumns,
            primal_tolerance: 1e-7,
            dual_tolerance: 1e-7,
            growth_tolerance: f64::EPSILON,
            factor_threshold: 0.1,
            factor_tolerance: 1e-10,
            skip_unnecessary_reinversion: true,
            force_phase_two: false,
            square_infeasibility: true,
            update_limit: 5_000,
        };
        let mut native = SerialPhase2::new(&lp, None, options, 0).unwrap();
        assert!(!native.prepare(&lp, 1.).unwrap());
        let Phase2Failure::PrimalInfeasibilityCandidate(ray) = native.step().unwrap_err() else {
            panic!("expected infeasibility ray for {line}");
        };
        assert_eq!(ray, [*expected], "signed ray for {line}");
        let margin = safe_farkas_margin(&model, model.variables(), &ray).unwrap();
        assert_eq!(
            margin.bound,
            Some(2.),
            "independent Farkas check for {line}"
        );
        cases += 1;
    }
    assert_eq!(cases, 6);
    println!("infeasible_rays={cases} conservative_margin=2");
}
