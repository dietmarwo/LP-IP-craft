use std::sync::Arc;

use serde_json::Value;

use super::json::{Fields, string};
use super::{
    Capability, ExecutionEngine, MAX_CONTROL_OPERATIONS, MAX_LOOP_DEPTH, MAX_OPERATION_VISITS,
    OperationSpec, ProgramError, Score, operand,
};

const MAX_RESTARTS: usize = 64;
const MAX_TOP_K: usize = 64;
const MAX_ITERATIONS: usize = 64;
const MAX_DESTROY_COLUMNS: usize = 64;
const MAX_REPAIR_COLUMNS: usize = 4096;
const MAX_CONDITION_VALUE: usize = 1_000_000_000;

pub(super) const REGISTRY: [OperationSpec; 7] = [
    OperationSpec {
        id: "construct",
        operands: &[
            operand("row", "fewest_candidates"),
            operand("minimize", "numeric column expression"),
            operand("restarts", "integer in 1..=64"),
            operand("choice", "top-k choice object"),
        ],
        required_capabilities: &[],
        from: "closed",
        to: "closed",
        work: "candidate and incidence scans, search nodes and start checks",
        cancellation_points: "restart, search, score and validation boundaries",
    },
    OperationSpec {
        id: "destroy",
        operands: &[
            operand(
                "order",
                "highest_cost, overlap, random or lp_disagreement (requires lp_primal)",
            ),
            operand("columns", "integer in 1..=64"),
        ],
        required_capabilities: &[],
        from: "closed",
        to: "residual",
        work: "incumbent columns and their incidence",
        cancellation_points: "before and during residual preparation",
    },
    OperationSpec {
        id: "repair",
        operands: &[
            operand("method", "exact_cover or residual_mip"),
            operand("max_columns", "integer in 1..=4096"),
        ],
        required_capabilities: &[],
        from: "residual",
        to: "candidate",
        work: "residual extraction, bounded solve and candidate checks",
        cancellation_points: "residual scans and bounded solve work",
    },
    OperationSpec {
        id: "exchange",
        operands: &[operand("max_columns", "integer in 1..=4096")],
        required_capabilities: &[],
        from: "closed",
        to: "candidate",
        work: "candidate columns and changed incidence",
        cancellation_points: "within the candidate scan",
    },
    OperationSpec {
        id: "accept",
        operands: &[operand("rule", "strict_improvement")],
        required_capabilities: &[],
        from: "candidate",
        to: "closed",
        work: "full candidate validation",
        cancellation_points: "before candidate publication",
    },
    OperationSpec {
        id: "repeat",
        operands: &[
            operand("max_iterations", "integer in 1..=64"),
            operand("body", "nonempty operation array"),
        ],
        required_capabilities: &[],
        from: "closed",
        to: "closed",
        work: "bounded body visits",
        cancellation_points: "between dispatched primitive operations",
    },
    OperationSpec {
        id: "if",
        operands: &[
            operand("condition", "comparison of stall_count or remaining_work"),
            operand("body", "nonempty operation array"),
        ],
        required_capabilities: &[],
        from: "closed",
        to: "closed",
        work: "condition check and bounded body visits",
        cancellation_points: "between dispatched primitive operations",
    },
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RowOrder {
    FewestCandidates,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DestroyOrder {
    HighestCost,
    Random,
    Overlap,
    LpDisagreement,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RepairMethod {
    ExactCover,
    ResidualMip,
}

#[derive(Debug)]
pub enum Operation {
    Construct {
        row: RowOrder,
        score: Score,
        restarts: usize,
        top_k: usize,
    },
    Destroy {
        order: DestroyOrder,
        columns: usize,
    },
    Repair {
        method: RepairMethod,
        max_columns: usize,
    },
    Exchange {
        max_columns: usize,
    },
    Accept,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Trial {
    Closed,
    Residual,
    Candidate,
}

impl Trial {
    fn name(self) -> &'static str {
        match self {
            Self::Closed => "closed",
            Self::Residual => "residual",
            Self::Candidate => "candidate",
        }
    }
}

impl Operation {
    fn transition(&self) -> (Trial, Trial) {
        match self {
            Self::Construct { .. } => (Trial::Closed, Trial::Closed),
            Self::Destroy { .. } => (Trial::Closed, Trial::Residual),
            Self::Repair { .. } => (Trial::Residual, Trial::Candidate),
            Self::Exchange { .. } => (Trial::Closed, Trial::Candidate),
            Self::Accept => (Trial::Candidate, Trial::Closed),
        }
    }

    pub fn id(&self) -> &'static str {
        match self {
            Self::Construct { .. } => "construct",
            Self::Destroy { .. } => "destroy",
            Self::Repair { .. } => "repair",
            Self::Exchange { .. } => "exchange",
            Self::Accept => "accept",
        }
    }
}

#[derive(Clone, Copy, Debug)]
enum Counter {
    StallCount,
    RemainingWork,
}

#[derive(Clone, Copy, Debug)]
enum Comparison {
    Lt,
    Le,
    Eq,
    Ne,
    Ge,
    Gt,
}

#[derive(Clone, Copy, Debug)]
struct Condition {
    counter: Counter,
    compare: Comparison,
    value: u64,
}

impl Condition {
    fn parse(value: &Value, path: &str) -> Result<Self, ProgramError> {
        let fields = Fields::new(value, path, &["counter", "cmp", "value"])?;
        let counter = match fields.string("counter")? {
            "stall_count" => Counter::StallCount,
            "remaining_work" => Counter::RemainingWork,
            _ => {
                return Err(ProgramError::new(
                    fields.path_of("counter"),
                    "stall_count or remaining_work",
                    "unknown counter",
                ));
            }
        };
        let compare = match fields.string("cmp")? {
            "lt" => Comparison::Lt,
            "le" => Comparison::Le,
            "eq" => Comparison::Eq,
            "ne" => Comparison::Ne,
            "ge" => Comparison::Ge,
            "gt" => Comparison::Gt,
            _ => {
                return Err(ProgramError::new(
                    fields.path_of("cmp"),
                    "lt, le, eq, ne, ge or gt",
                    "unknown comparison",
                ));
            }
        };
        let value = fields.integer("value", 0, MAX_CONDITION_VALUE)? as u64;
        Ok(Self {
            counter,
            compare,
            value,
        })
    }

    fn passes(self, stall_count: usize, remaining_work: u64) -> bool {
        let observed = match self.counter {
            Counter::StallCount => stall_count as u64,
            Counter::RemainingWork => remaining_work,
        };
        match self.compare {
            Comparison::Lt => observed < self.value,
            Comparison::Le => observed <= self.value,
            Comparison::Eq => observed == self.value,
            Comparison::Ne => observed != self.value,
            Comparison::Ge => observed >= self.value,
            Comparison::Gt => observed > self.value,
        }
    }
}

#[derive(Debug)]
enum Step {
    Run(Arc<Operation>),
    Repeat {
        iterations: usize,
        body: Vec<Self>,
    },
    If {
        condition: Condition,
        body: Vec<Self>,
    },
}

struct Parser<'a> {
    required: &'a [Capability],
    operations: usize,
    expression_nodes: usize,
}

impl Parser<'_> {
    fn sequence(
        &mut self,
        values: &[Value],
        path: &str,
        loop_depth: usize,
    ) -> Result<(Vec<Step>, usize), ProgramError> {
        if values.is_empty() {
            return Err(ProgramError::new(
                path,
                "nonempty operation array",
                "empty control block",
            ));
        }
        let mut control = Vec::new();
        let mut visits = 0;
        let mut trial = Trial::Closed;
        for (index, value) in values.iter().enumerate() {
            let path = format!("{path}[{index}]");
            self.operations += 1;
            if self.operations > MAX_CONTROL_OPERATIONS {
                return Err(ProgramError::new(
                    path,
                    "at most 128 control operations",
                    "operation budget exceeded",
                ));
            }
            let op_path = format!("{path}.op");
            let id = value
                .get("op")
                .ok_or_else(|| ProgramError::new(&op_path, "operation ID", "missing operation"))?;
            let id = string(id, &op_path)?;
            let descriptor = REGISTRY
                .iter()
                .find(|operation| operation.id == id)
                .ok_or_else(|| {
                    ProgramError::new(op_path, "registered operation", "unknown operation")
                })?;
            let mut allowed = vec!["op"];
            allowed.extend(descriptor.operands.iter().map(|operand| operand.name));
            let fields = Fields::new(value, &path, &allowed)?;
            let (step, step_visits) = match id {
                "repeat" | "if" => {
                    check_trial(trial, Trial::Closed, &path)?;
                    let body_path = fields.path_of("body");
                    let body = fields.array("body")?;
                    if id == "repeat" {
                        if loop_depth == MAX_LOOP_DEPTH {
                            return Err(ProgramError::new(
                                path,
                                "at most two nested repeats",
                                "loop depth exceeded",
                            ));
                        }
                        let iterations = fields.integer("max_iterations", 1, MAX_ITERATIONS)?;
                        let (body, body_visits) =
                            self.sequence(body, &body_path, loop_depth + 1)?;
                        (
                            Step::Repeat { iterations, body },
                            repeat_visits(iterations, body_visits)
                                .ok_or_else(|| visit_error(&path))?,
                        )
                    } else {
                        let condition = Condition::parse(
                            fields.require("condition")?,
                            &fields.path_of("condition"),
                        )?;
                        let (body, body_visits) = self.sequence(body, &body_path, loop_depth)?;
                        (Step::If { condition, body }, 1 + body_visits)
                    }
                }
                _ => {
                    let operation = self.primitive(id, &fields)?;
                    let (before, after) = operation.transition();
                    check_trial(trial, before, &path)?;
                    trial = after;
                    (Step::Run(Arc::new(operation)), 1)
                }
            };
            visits = add_visits(visits, step_visits).ok_or_else(|| visit_error(&path))?;
            control.push(step);
        }
        check_trial(trial, Trial::Closed, path)?;
        Ok((control, visits))
    }

    fn primitive(&mut self, id: &str, fields: &Fields<'_>) -> Result<Operation, ProgramError> {
        Ok(match id {
            "construct" => {
                fields.literal("row", "fewest_candidates")?;
                let choice_path = fields.path_of("choice");
                let choice = Fields::new(fields.require("choice")?, &choice_path, &["top_k"])?;
                Operation::Construct {
                    row: RowOrder::FewestCandidates,
                    score: Score::build(
                        fields.require("minimize")?,
                        &fields.path_of("minimize"),
                        self.required,
                        &mut self.expression_nodes,
                    )?,
                    restarts: fields.integer("restarts", 1, MAX_RESTARTS)?,
                    top_k: choice.integer("top_k", 1, MAX_TOP_K)?,
                }
            }
            "destroy" => {
                let order = match fields.string("order")? {
                    "highest_cost" => DestroyOrder::HighestCost,
                    "random" => DestroyOrder::Random,
                    "overlap" => DestroyOrder::Overlap,
                    "lp_disagreement" if self.required.contains(&Capability::LpPrimal) => {
                        DestroyOrder::LpDisagreement
                    }
                    "lp_disagreement" => {
                        return Err(ProgramError::new(
                            fields.path_of("order"),
                            Capability::LpPrimal.as_str(),
                            "destroy capability is absent from requires",
                        ));
                    }
                    _ => {
                        return Err(ProgramError::new(
                            fields.path_of("order"),
                            "highest_cost, overlap, random or lp_disagreement",
                            "unknown destroy order",
                        ));
                    }
                };
                Operation::Destroy {
                    order,
                    columns: fields.integer("columns", 1, MAX_DESTROY_COLUMNS)?,
                }
            }
            "repair" => {
                let method = match fields.string("method")? {
                    "exact_cover" => RepairMethod::ExactCover,
                    "residual_mip" => RepairMethod::ResidualMip,
                    _ => {
                        return Err(ProgramError::new(
                            fields.path_of("method"),
                            "exact_cover or residual_mip",
                            "unknown repair method",
                        ));
                    }
                };
                Operation::Repair {
                    method,
                    max_columns: fields.integer("max_columns", 1, MAX_REPAIR_COLUMNS)?,
                }
            }
            "exchange" => Operation::Exchange {
                max_columns: fields.integer("max_columns", 1, MAX_REPAIR_COLUMNS)?,
            },
            "accept" => {
                fields.literal("rule", "strict_improvement")?;
                Operation::Accept
            }
            _ => unreachable!("registered primitive"),
        })
    }
}

fn check_trial(observed: Trial, expected: Trial, path: &str) -> Result<(), ProgramError> {
    if observed == expected {
        Ok(())
    } else {
        Err(ProgramError::new(
            path,
            format!("{} trial state", expected.name()),
            format!("found {} trial state", observed.name()),
        ))
    }
}

fn visit_error(path: &str) -> ProgramError {
    ProgramError::new(
        path,
        "at most 4096 expanded instruction visits",
        "operation visit budget exceeded",
    )
}

fn add_visits(total: usize, next: usize) -> Option<usize> {
    total
        .checked_add(next)
        .filter(|count| *count <= MAX_OPERATION_VISITS)
}

fn repeat_visits(iterations: usize, body_visits: usize) -> Option<usize> {
    let loop_visits = iterations.checked_mul(body_visits.checked_add(1)?)?;
    add_visits(1, loop_visits)
}

#[derive(Debug)]
enum Instruction {
    Run(Arc<Operation>),
    Repeat { iterations: usize, end: usize },
    LoopNext { head: usize },
    If { condition: Condition, end: usize },
}

fn lower(steps: &[Step], code: &mut Vec<Instruction>) {
    for step in steps {
        let head = code.len();
        match step {
            Step::Run(operation) => code.push(Instruction::Run(Arc::clone(operation))),
            Step::Repeat { iterations, body } => {
                code.push(Instruction::Repeat {
                    iterations: *iterations,
                    end: 0,
                });
                lower(body, code);
                code.push(Instruction::LoopNext { head });
                let end = code.len();
                code[head] = Instruction::Repeat {
                    iterations: *iterations,
                    end,
                };
            }
            Step::If { condition, body } => {
                code.push(Instruction::If {
                    condition: *condition,
                    end: 0,
                });
                lower(body, code);
                let end = code.len();
                code[head] = Instruction::If {
                    condition: *condition,
                    end,
                };
            }
        }
    }
}

fn verify(code: &[Instruction], start: usize, end: usize, loop_depth: usize) -> Option<usize> {
    let mut visits = 0;
    let mut pc = start;
    let mut state = Trial::Closed;
    if start >= end || end > code.len() {
        return None;
    }
    while pc < end {
        match &code[pc] {
            Instruction::Run(operation) => {
                let (before, after) = operation.transition();
                if state != before {
                    return None;
                }
                state = after;
                visits = add_visits(visits, 1)?;
                pc += 1;
            }
            Instruction::Repeat {
                iterations,
                end: loop_end,
            } => {
                if state != Trial::Closed
                    || loop_depth == MAX_LOOP_DEPTH
                    || !(1..=MAX_ITERATIONS).contains(iterations)
                    || *loop_end > end
                    || *loop_end <= pc + 2
                    || !matches!(code[loop_end - 1], Instruction::LoopNext { head } if head == pc)
                {
                    return None;
                }
                let body = verify(code, pc + 1, loop_end - 1, loop_depth + 1)?;
                visits = add_visits(visits, repeat_visits(*iterations, body)?)?;
                pc = *loop_end;
            }
            Instruction::If {
                end: branch_end, ..
            } => {
                if state != Trial::Closed || *branch_end > end {
                    return None;
                }
                let body = verify(code, pc + 1, *branch_end, loop_depth)?;
                visits = add_visits(visits, (1usize).checked_add(body)?)?;
                pc = *branch_end;
            }
            Instruction::LoopNext { .. } => return None,
        }
    }
    (state == Trial::Closed).then_some(visits)
}

#[derive(Debug)]
pub(super) struct Control {
    steps: Vec<Step>,
    code: Vec<Instruction>,
    max_visits: usize,
}

impl Control {
    pub(super) fn build(values: &[Value], required: &[Capability]) -> Result<Self, ProgramError> {
        let mut parser = Parser {
            required,
            operations: 0,
            expression_nodes: 0,
        };
        let (steps, max_visits) = parser.sequence(values, "$.steps", 0)?;
        let mut code = Vec::with_capacity(parser.operations);
        {
            #[cfg(test)]
            let _timer = super::timing::Timer::start(super::timing::Phase::Lower);
            lower(&steps, &mut code);
        }
        let verified = {
            #[cfg(test)]
            let _timer = super::timing::Timer::start(super::timing::Phase::Verify);
            verify(&code, 0, code.len(), 0)
        };
        if verified != Some(max_visits) {
            return Err(ProgramError::new(
                "$.steps",
                "verified bounded control flow",
                "bytecode verification failed",
            ));
        }
        Ok(Self {
            steps,
            code,
            max_visits,
        })
    }

    pub(super) fn operations(&self, engine: ExecutionEngine) -> Operations<'_> {
        let runner = match engine {
            ExecutionEngine::Reference => Runner::Reference(vec![Frame {
                steps: &self.steps,
                index: 0,
                remaining: 1,
            }]),
            ExecutionEngine::Bytecode => Runner::Bytecode {
                code: &self.code,
                pc: 0,
                remaining: [0; MAX_LOOP_DEPTH],
                depth: 0,
            },
        };
        Operations { runner }
    }

    pub(super) fn max_visits(&self) -> usize {
        self.max_visits
    }
}

struct Frame<'a> {
    steps: &'a [Step],
    index: usize,
    remaining: usize,
}

enum Runner<'a> {
    Reference(Vec<Frame<'a>>),
    Bytecode {
        code: &'a [Instruction],
        pc: usize,
        remaining: [usize; MAX_LOOP_DEPTH],
        depth: usize,
    },
}

/// Private execution cursor over a verified program's primitive operations.
pub struct Operations<'a> {
    runner: Runner<'a>,
}

impl<'a> Operations<'a> {
    /// Supply current host counters before dispatching each primitive.
    pub fn next_with(&mut self, stall_count: usize, remaining_work: u64) -> Option<&'a Operation> {
        match &mut self.runner {
            Runner::Reference(frames) => {
                while let Some(frame) = frames.last_mut() {
                    if let Some(step) = frame.steps.get(frame.index) {
                        frame.index += 1;
                        let (steps, remaining) = match step {
                            Step::Run(operation) => return Some(operation),
                            Step::Repeat { iterations, body } => (body, *iterations),
                            Step::If { condition, body }
                                if condition.passes(stall_count, remaining_work) =>
                            {
                                (body, 1)
                            }
                            Step::If { .. } => continue,
                        };
                        frames.push(Frame {
                            steps,
                            index: 0,
                            remaining,
                        });
                    } else {
                        frame.remaining -= 1;
                        if frame.remaining == 0 {
                            frames.pop();
                        } else {
                            frame.index = 0;
                        }
                    }
                }
            }
            Runner::Bytecode {
                code,
                pc,
                remaining,
                depth,
            } => {
                while let Some(instruction) = code.get(*pc) {
                    *pc += 1;
                    match instruction {
                        Instruction::Run(operation) => return Some(operation),
                        Instruction::Repeat { iterations, .. } => {
                            remaining[*depth] = *iterations;
                            *depth += 1;
                        }
                        Instruction::LoopNext { head } => {
                            remaining[*depth - 1] -= 1;
                            if remaining[*depth - 1] > 0 {
                                *pc = head + 1;
                            } else {
                                *depth -= 1;
                            }
                        }
                        Instruction::If { condition, end }
                            if !condition.passes(stall_count, remaining_work) =>
                        {
                            *pc = *end;
                        }
                        Instruction::If { .. } => {}
                    }
                }
            }
        }
        None
    }
}

impl<'a> Iterator for Operations<'a> {
    type Item = &'a Operation;

    /// Traverse using zero stalls and unlimited remaining host work.
    fn next(&mut self) -> Option<Self::Item> {
        self.next_with(0, u64::MAX)
    }
}
