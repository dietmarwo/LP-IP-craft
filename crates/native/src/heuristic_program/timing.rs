//! Optional release-mode measurements for the priced fixture.

use std::cell::Cell;
use std::hint::black_box;
use std::time::{Duration, Instant};

use super::{
    EXAMPLE_JSON, ExecutionEngine, Feature, Operation, Program, Score, ScoreScratch, TARGET,
    compile_heuristic_uncached,
};

#[derive(Clone, Copy)]
pub(super) enum Phase {
    Parse,
    Lower,
    Verify,
}

thread_local! {
    static PHASES: Cell<Option<[Duration; 3]>> = const { Cell::new(None) };
}

pub(super) struct Timer {
    phase: Phase,
    start: Option<Instant>,
}

impl Timer {
    pub(super) fn start(phase: Phase) -> Self {
        Self {
            phase,
            start: PHASES.get().is_some().then(Instant::now),
        }
    }
}

impl Drop for Timer {
    fn drop(&mut self) {
        if let Some(start) = self.start {
            let elapsed = start.elapsed();
            if let Some(mut phases) = PHASES.get() {
                phases[self.phase as usize] += elapsed;
                PHASES.set(Some(phases));
            }
        }
    }
}

#[derive(Clone, Copy)]
struct Candidate {
    reduced_cost: f64,
    conflict_count: f64,
    lp_value: f64,
}

impl Candidate {
    fn get(self, feature: Feature) -> Option<f64> {
        match feature {
            Feature::ReducedCost => Some(self.reduced_cost),
            Feature::ConflictCount => Some(self.conflict_count),
            Feature::LpValue => Some(self.lp_value),
            _ => None,
        }
    }

    fn native(self) -> f64 {
        self.reduced_cost + 0.3 * self.conflict_count + -2.0 * self.lp_value
    }
}

fn fixture_score(program: &Program) -> &Score {
    let Some(Operation::Construct { score, .. }) =
        program.operations(ExecutionEngine::Bytecode).next()
    else {
        panic!("priced fixture must start with a construct operation")
    };
    score
}

fn sample_summary(name: &str, duration: &mut [Duration]) {
    duration.sort_unstable();
    let microseconds = |index: usize| duration[index].as_secs_f64() * 1e6;
    let p50 = microseconds(duration.len().div_ceil(2) - 1);
    let p95 = microseconds((95 * duration.len()).div_ceil(100) - 1);
    println!("{name:22} p50 {p50:9.3} µs  p95 {p95:9.3} µs");
}

fn throughput(name: &str, inputs: &[Candidate], mut score: impl FnMut(Candidate) -> f64) {
    const REPEATS: usize = 4096;
    const SAMPLES: usize = 5;
    let calls = REPEATS * inputs.len();
    let mut timings = [Duration::ZERO; SAMPLES];
    for sample in &mut timings {
        let start = Instant::now();
        for _ in 0..REPEATS {
            for &input in inputs {
                black_box(score(black_box(input)));
            }
        }
        *sample = start.elapsed();
    }
    timings.sort_unstable();
    let duration = timings[SAMPLES / 2].as_secs_f64();
    let ns_per_score = 1e9 * duration / calls as f64;
    let scores_per_second = calls as f64 / duration;
    println!("{name:22} {ns_per_score:9.3} ns/score  {scores_per_second:12.0} scores/s");
}

#[test]
#[ignore = "opt-in release-mode timing with synthetic score inputs"]
fn priced_policy_runtime_phases() {
    const COMPILATIONS: usize = 1024;
    let inputs = (0..256)
        .map(|index| Candidate {
            reduced_cost: f64::from(index % 41 - 20) * 0.5,
            conflict_count: f64::from(index % 31),
            lp_value: f64::from(index % 27) / 26.0,
        })
        .collect::<Vec<_>>();

    let mut phases = [[Duration::ZERO; COMPILATIONS]; 3];
    let mut compile = [Duration::ZERO; COMPILATIONS];
    let mut first = [Duration::ZERO; COMPILATIONS];
    for sample in 0..COMPILATIONS {
        PHASES.set(Some([Duration::ZERO; 3]));
        let start = Instant::now();
        let program = compile_heuristic_uncached(black_box(EXAMPLE_JSON), TARGET).unwrap();
        compile[sample] = start.elapsed();
        let elapsed = PHASES.replace(None).unwrap();
        for (phase, duration) in phases.iter_mut().zip(elapsed) {
            phase[sample] = duration;
        }
        let score = fixture_score(&program);
        let input = inputs[sample % inputs.len()];
        let mut scratch = ScoreScratch::default();
        let start = Instant::now();
        let value = score
            .evaluate(
                ExecutionEngine::Bytecode,
                |feature| black_box(input).get(feature),
                &mut scratch,
            )
            .unwrap();
        first[sample] = start.elapsed();
        assert_eq!(value.to_bits(), input.native().to_bits());
    }

    println!("Priced example, {COMPILATIONS} uncached compilations in one process");
    sample_summary("Full uncached compile", &mut compile);
    for (name, values) in [
        "Parse and canonicalize",
        "Bytecode lowering",
        "Bytecode verification",
    ]
    .into_iter()
    .zip(&mut phases)
    {
        sample_summary(name, values);
    }
    sample_summary("First bytecode score", &mut first);
    println!("Synthetic feature inputs, scoring only");

    let program = compile_heuristic_uncached(EXAMPLE_JSON, TARGET).unwrap();
    let score = fixture_score(&program);
    let mut scratch = ScoreScratch::default();
    for input in &inputs {
        for engine in [ExecutionEngine::Reference, ExecutionEngine::Bytecode] {
            let value = score
                .evaluate(engine, |feature| input.get(feature), &mut scratch)
                .unwrap();
            assert_eq!(value.to_bits(), input.native().to_bits());
        }
    }
    throughput("Native direct score", &inputs, Candidate::native);
    for (name, engine) in [
        ("Reference score", ExecutionEngine::Reference),
        ("Warm bytecode score", ExecutionEngine::Bytecode),
    ] {
        throughput(name, &inputs, |input| {
            score
                .evaluate(engine, |feature| input.get(feature), &mut scratch)
                .unwrap()
        });
    }
}
