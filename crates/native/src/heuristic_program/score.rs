use serde_json::Value;

use super::{Capability, ExecutionEngine, MAX_EXPRESSION_NODES, ProgramError, json};

const MAX_REGISTERS: usize = 2 * MAX_EXPRESSION_NODES;
const MAX_INSTRUCTIONS: usize = 4 * MAX_EXPRESSION_NODES;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Feature {
    Cost,
    ReducedCost,
    LpValue,
    ConflictCount,
    CoverageSize,
    SingletonSavings,
    RowSupport,
}

impl Feature {
    const ALL: [Self; 7] = [
        Self::Cost,
        Self::ReducedCost,
        Self::LpValue,
        Self::ConflictCount,
        Self::CoverageSize,
        Self::SingletonSavings,
        Self::RowSupport,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Cost => "cost",
            Self::ReducedCost => "reduced_cost",
            Self::LpValue => "lp_value",
            Self::ConflictCount => "conflict_count",
            Self::CoverageSize => "coverage_size",
            Self::SingletonSavings => "singleton_savings",
            Self::RowSupport => "row_support",
        }
    }

    fn capability(self) -> Option<Capability> {
        match self {
            Self::ReducedCost => Some(Capability::RowDuals),
            Self::LpValue => Some(Capability::LpPrimal),
            Self::SingletonSavings => Some(Capability::SingletonSavings),
            _ => None,
        }
    }

    fn bit(self) -> u8 {
        1 << self as u8
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Type {
    Number,
    Boolean,
}

impl Type {
    fn name(self) -> &'static str {
        match self {
            Self::Number => "numeric expression",
            Self::Boolean => "boolean expression",
        }
    }
}

#[derive(Clone, Copy, Debug)]
enum Scalar {
    Number(f64),
    Boolean(bool),
}

impl Scalar {
    fn ty(self) -> Type {
        match self {
            Self::Number(_) => Type::Number,
            Self::Boolean(_) => Type::Boolean,
        }
    }

    fn number(self) -> f64 {
        match self {
            Self::Number(value) => value,
            Self::Boolean(_) => unreachable!("validated score type"),
        }
    }

    fn boolean(self) -> bool {
        match self {
            Self::Boolean(value) => value,
            Self::Number(_) => unreachable!("validated score type"),
        }
    }
}

#[derive(Clone, Copy, Debug)]
enum Binary {
    Add,
    Mul,
    Sub,
    Min,
    Max,
    Div,
    Lt,
    Le,
    Eq,
    Ne,
    Ge,
    Gt,
}

impl Binary {
    fn parse(op: &str) -> Option<Self> {
        Some(match op {
            "add" => Self::Add,
            "mul" => Self::Mul,
            "sub" => Self::Sub,
            "min" => Self::Min,
            "max" => Self::Max,
            "lt" => Self::Lt,
            "le" => Self::Le,
            "eq" => Self::Eq,
            "ne" => Self::Ne,
            "ge" => Self::Ge,
            "gt" => Self::Gt,
            _ => return None,
        })
    }

    fn variadic(self) -> bool {
        matches!(self, Self::Add | Self::Mul | Self::Min | Self::Max)
    }

    fn result(self) -> Type {
        match self {
            Self::Lt | Self::Le | Self::Eq | Self::Ne | Self::Ge | Self::Gt => Type::Boolean,
            _ => Type::Number,
        }
    }

    fn apply(self, a: Scalar, b: Scalar) -> Result<Scalar, EvaluationError> {
        let a = a.number();
        let b = b.number();
        let number = match self {
            Self::Add => a + b,
            Self::Mul => a * b,
            Self::Sub => a - b,
            Self::Min => a.min(b),
            Self::Max => a.max(b),
            Self::Div => a / b,
            Self::Lt => return Ok(Scalar::Boolean(a < b)),
            Self::Le => return Ok(Scalar::Boolean(a <= b)),
            Self::Eq => return Ok(Scalar::Boolean(a == b)),
            Self::Ne => return Ok(Scalar::Boolean(a != b)),
            Self::Ge => return Ok(Scalar::Boolean(a >= b)),
            Self::Gt => return Ok(Scalar::Boolean(a > b)),
        };
        if number.is_finite() {
            Ok(Scalar::Number(number))
        } else {
            Err(EvaluationError::Arithmetic)
        }
    }
}

#[derive(Debug)]
enum EvaluationError {
    MissingFeature(Feature),
    NonfiniteFeature(Feature),
    Arithmetic,
}

impl EvaluationError {
    fn at(self, path: &str) -> ProgramError {
        match self {
            Self::MissingFeature(feature) => {
                ProgramError::new(path, feature.as_str(), "feature value is missing")
            }
            Self::NonfiniteFeature(feature) => {
                ProgramError::new(path, feature.as_str(), "feature value must be finite")
            }
            Self::Arithmetic => {
                ProgramError::new(path, "finite numeric result", "arithmetic overflow")
            }
        }
    }
}

fn feature_value(
    feature: Feature,
    get: &mut impl FnMut(Feature) -> Option<f64>,
) -> Result<Scalar, EvaluationError> {
    let number = get(feature).ok_or(EvaluationError::MissingFeature(feature))?;
    if number.is_finite() {
        Ok(Scalar::Number(number))
    } else {
        Err(EvaluationError::NonfiniteFeature(feature))
    }
}

#[derive(Debug)]
enum Expression {
    Literal(Scalar),
    Feature(Feature),
    Fold(Binary, Vec<Self>),
    If {
        condition: Box<Self>,
        yes: Box<Self>,
        no: Box<Self>,
    },
    GuardDiv {
        numerator: Box<Self>,
        denominator: Box<Self>,
        if_zero: Box<Self>,
    },
}

impl Expression {
    fn ty(&self) -> Type {
        match self {
            Self::Literal(value) => value.ty(),
            Self::Feature(_) | Self::GuardDiv { .. } => Type::Number,
            Self::Fold(op, _) => op.result(),
            Self::If { yes, .. } => yes.ty(),
        }
    }

    fn expect_type(&self, expected: Type, path: &str) -> Result<(), ProgramError> {
        if self.ty() == expected {
            Ok(())
        } else {
            Err(ProgramError::new(
                path,
                expected.name(),
                "incorrect expression type",
            ))
        }
    }

    fn evaluate(
        &self,
        get: &mut impl FnMut(Feature) -> Option<f64>,
    ) -> Result<Scalar, EvaluationError> {
        match self {
            Self::Literal(value) => Ok(*value),
            Self::Feature(feature) => feature_value(*feature, get),
            Self::Fold(op, operands) => {
                let mut value = operands[0].evaluate(get)?;
                for operand in &operands[1..] {
                    value = op.apply(value, operand.evaluate(get)?)?;
                }
                Ok(value)
            }
            Self::If { condition, yes, no } => {
                if condition.evaluate(get)?.boolean() {
                    yes.evaluate(get)
                } else {
                    no.evaluate(get)
                }
            }
            Self::GuardDiv {
                numerator,
                denominator,
                if_zero,
            } => {
                let numerator = numerator.evaluate(get)?;
                let denominator = denominator.evaluate(get)?;
                if denominator.number() == 0.0 {
                    if_zero.evaluate(get)
                } else {
                    Binary::Div.apply(numerator, denominator)
                }
            }
        }
    }
}

struct Parser<'a> {
    node_count: &'a mut usize,
    required: &'a [Capability],
    features: u8,
}

impl Parser<'_> {
    fn expression(&mut self, value: &Value, path: &str) -> Result<Expression, ProgramError> {
        *self.node_count += 1;
        if *self.node_count > MAX_EXPRESSION_NODES {
            return Err(ProgramError::new(
                path,
                "at most 512 expression nodes",
                "expression budget exceeded",
            ));
        }
        if let Some(value) = value.as_bool() {
            return Ok(Expression::Literal(Scalar::Boolean(value)));
        }
        if let Some(value) = value.as_f64() {
            return Ok(Expression::Literal(Scalar::Number(value)));
        }
        let (operator, args) = json::array(value, path)?.split_first().ok_or_else(|| {
            ProgramError::new(path, "nonempty expression", "missing expression operator")
        })?;
        let op = json::string(operator, &format!("{path}[0]"))?;
        match op {
            "feature" => {
                arity(args, op, 1, false, path)?;
                let operand_path = format!("{path}[1]");
                let name = json::string(&args[0], &operand_path)?;
                let feature = Feature::ALL
                    .into_iter()
                    .find(|feature| feature.as_str() == name)
                    .ok_or_else(|| {
                        ProgramError::new(&operand_path, "known column feature", "unknown feature")
                    })?;
                if feature == Feature::RowSupport {
                    return Err(ProgramError::new(
                        operand_path,
                        "column feature",
                        "row feature in column expression",
                    ));
                }
                if let Some(required) = feature
                    .capability()
                    .filter(|capability| !self.required.contains(capability))
                {
                    return Err(ProgramError::new(
                        operand_path,
                        required.as_str(),
                        "feature capability is absent from requires",
                    ));
                }
                self.features |= feature.bit();
                Ok(Expression::Feature(feature))
            }
            "if" | "div" => {
                arity(args, op, 3, false, path)?;
                let first_path = format!("{path}[1]");
                let first_type = if op == "if" {
                    Type::Boolean
                } else {
                    Type::Number
                };
                let first = Box::new(self.expression(&args[0], &first_path)?);
                first.expect_type(first_type, &first_path)?;
                let second_path = format!("{path}[2]");
                let second = Box::new(self.expression(&args[1], &second_path)?);
                if op == "div" {
                    second.expect_type(Type::Number, &second_path)?;
                }
                let third_path = format!("{path}[3]");
                let third = Box::new(self.expression(&args[2], &third_path)?);
                third.expect_type(second.ty(), &third_path)?;
                if op == "if" {
                    Ok(Expression::If {
                        condition: first,
                        yes: second,
                        no: third,
                    })
                } else {
                    Ok(Expression::GuardDiv {
                        numerator: first,
                        denominator: second,
                        if_zero: third,
                    })
                }
            }
            _ => {
                let binary = Binary::parse(op).ok_or_else(|| {
                    ProgramError::new(
                        format!("{path}[0]"),
                        "known expression operator",
                        "unknown operator",
                    )
                })?;
                arity(args, op, 2, binary.variadic(), path)?;
                let mut operands = Vec::new();
                for (index, value) in args.iter().enumerate() {
                    let operand_path = format!("{path}[{}]", index + 1);
                    let expression = self.expression(value, &operand_path)?;
                    expression.expect_type(Type::Number, &operand_path)?;
                    operands.push(expression);
                }
                Ok(Expression::Fold(binary, operands))
            }
        }
    }
}

fn arity(
    args: &[Value],
    op: &str,
    count: usize,
    variadic: bool,
    path: &str,
) -> Result<(), ProgramError> {
    if args.len() == count || (variadic && args.len() > count) {
        return Ok(());
    }
    let expected = if variadic {
        format!("at least {count} operands")
    } else {
        format!("{count} operands")
    };
    Err(ProgramError::new(
        path,
        expected,
        format!("{op} received {} operands", args.len()),
    ))
}

/// A validated column expression with a reference tree and private register bytecode.
#[derive(Debug)]
pub struct Score {
    path: String,
    expression: Expression,
    features: u8,
    bytecode: Bytecode,
    work_bound: u64,
}

/// Reuse one private register buffer across candidates in a solve.
#[derive(Debug, Default)]
pub struct ScoreScratch {
    registers: Vec<Scalar>,
}

impl Score {
    pub(super) fn build(
        value: &Value,
        path: &str,
        required: &[Capability],
        expression_nodes: &mut usize,
    ) -> Result<Self, ProgramError> {
        let first_node = *expression_nodes;
        let mut parser = Parser {
            node_count: expression_nodes,
            required,
            features: 0,
        };
        let expression = parser.expression(value, path)?;
        expression.expect_type(Type::Number, path)?;
        let bytecode = Bytecode::compile(&expression);
        bytecode
            .verify()
            .map_err(|reason| ProgramError::new(path, "verified numeric bytecode", reason))?;
        let reference_work = 2 * (*parser.node_count - first_node);
        let work_bound = reference_work.max(bytecode.instructions.len()) as u64;
        Ok(Self {
            path: path.to_owned(),
            expression,
            features: parser.features,
            bytecode,
            work_bound,
        })
    }

    pub fn requires_feature(&self, feature: Feature) -> bool {
        self.features & feature.bit() != 0
    }

    /// Upper bound for expression dispatch and arithmetic, excluding host feature reads.
    pub fn work_bound(&self) -> u64 {
        self.work_bound
    }

    pub fn evaluate(
        &self,
        engine: ExecutionEngine,
        mut get_feature: impl FnMut(Feature) -> Option<f64>,
        scratch: &mut ScoreScratch,
    ) -> Result<f64, ProgramError> {
        let value = match engine {
            ExecutionEngine::Reference => self.expression.evaluate(&mut get_feature),
            ExecutionEngine::Bytecode => self.bytecode.evaluate(&mut get_feature, scratch),
        };
        value
            .map(Scalar::number)
            .map_err(|error| error.at(&self.path))
    }
}

type Register = usize;

#[derive(Clone, Copy, Debug)]
enum Test {
    False,
    Zero,
}

impl Test {
    fn ty(self) -> Type {
        match self {
            Self::False => Type::Boolean,
            Self::Zero => Type::Number,
        }
    }

    fn passes(self, value: Scalar) -> bool {
        match self {
            Self::False => !value.boolean(),
            Self::Zero => value.number() == 0.0,
        }
    }
}

#[derive(Debug)]
enum Instruction {
    Literal {
        value: Scalar,
        to: Register,
    },
    Feature {
        feature: Feature,
        to: Register,
    },
    Binary {
        op: Binary,
        a: Register,
        b: Register,
        to: Register,
    },
    Copy {
        from: Register,
        to: Register,
    },
    Branch {
        test: Test,
        from: Register,
        target: usize,
    },
    Jump {
        target: usize,
    },
}

#[derive(Debug)]
struct Bytecode {
    instructions: Vec<Instruction>,
    types: Vec<Type>,
    result: Register,
}

impl Bytecode {
    fn compile(expression: &Expression) -> Self {
        #[cfg(test)]
        let _timer = super::timing::Timer::start(super::timing::Phase::Lower);
        let mut code = Self {
            instructions: Vec::new(),
            types: Vec::new(),
            result: 0,
        };
        code.result = code.lower(expression);
        code
    }

    fn register(&mut self, ty: Type) -> Register {
        let register = self.types.len();
        self.types.push(ty);
        register
    }

    fn lower(&mut self, expression: &Expression) -> Register {
        // A feature read aborts folding, so the compiler never consumes host
        // input or removes an evaluated fallible expression.
        if let Ok(value) = expression.evaluate(&mut |_| None) {
            let to = self.register(value.ty());
            self.instructions.push(Instruction::Literal { value, to });
            return to;
        }
        match expression {
            Expression::Literal(_) => unreachable!("folded literal"),
            Expression::Feature(feature) => {
                let to = self.register(Type::Number);
                self.instructions.push(Instruction::Feature {
                    feature: *feature,
                    to,
                });
                to
            }
            Expression::Fold(op, operands) => {
                let mut a = self.lower(&operands[0]);
                for operand in &operands[1..] {
                    let b = self.lower(operand);
                    let to = self.register(op.result());
                    self.instructions
                        .push(Instruction::Binary { op: *op, a, b, to });
                    a = to;
                }
                a
            }
            Expression::If { condition, yes, no } => {
                let from = self.lower(condition);
                let to = self.register(expression.ty());
                let branch = self.branch(Test::False, from);
                let yes = self.lower(yes);
                self.instructions.push(Instruction::Copy { from: yes, to });
                let exit = self.jump();
                self.set_target(branch);
                let no = self.lower(no);
                self.instructions.push(Instruction::Copy { from: no, to });
                self.set_target(exit);
                to
            }
            Expression::GuardDiv {
                numerator,
                denominator,
                if_zero,
            } => {
                let a = self.lower(numerator);
                let b = self.lower(denominator);
                let to = self.register(Type::Number);
                let branch = self.branch(Test::Zero, b);
                self.instructions.push(Instruction::Binary {
                    op: Binary::Div,
                    a,
                    b,
                    to,
                });
                let exit = self.jump();
                self.set_target(branch);
                let zero = self.lower(if_zero);
                self.instructions.push(Instruction::Copy { from: zero, to });
                self.set_target(exit);
                to
            }
        }
    }

    fn branch(&mut self, test: Test, from: Register) -> usize {
        let index = self.instructions.len();
        self.instructions.push(Instruction::Branch {
            test,
            from,
            target: 0,
        });
        index
    }

    fn jump(&mut self) -> usize {
        let index = self.instructions.len();
        self.instructions.push(Instruction::Jump { target: 0 });
        index
    }

    fn set_target(&mut self, index: usize) {
        let end = self.instructions.len();
        match &mut self.instructions[index] {
            Instruction::Branch { target, .. } | Instruction::Jump { target } => *target = end,
            _ => unreachable!("compiler patch site"),
        }
    }

    fn verify(&self) -> Result<(), &'static str> {
        #[cfg(test)]
        let _timer = super::timing::Timer::start(super::timing::Phase::Verify);
        let end = self.instructions.len();
        if self.types.len() > MAX_REGISTERS || end > MAX_INSTRUCTIONS {
            return Err("bytecode size limit exceeded");
        }
        let mut incoming = vec![None; end + 1];
        incoming[0] = Some(Initialized::default());
        for (index, instruction) in self.instructions.iter().enumerate() {
            let Some(mut initialized) = incoming[index] else {
                return Err("unreachable instruction");
            };
            let read = |register, ty| self.check_read(initialized, register, ty);
            let mut write = None;
            let mut branches = [None, Some(index + 1)];
            match *instruction {
                Instruction::Literal { value, to } => write = Some((to, value.ty())),
                Instruction::Feature { to, .. } => write = Some((to, Type::Number)),
                Instruction::Binary { op, a, b, to } => {
                    read(a, Type::Number)?;
                    read(b, Type::Number)?;
                    write = Some((to, op.result()));
                }
                Instruction::Copy { from, to } => {
                    let ty = *self.types.get(to).ok_or("invalid destination register")?;
                    read(from, ty)?;
                    write = Some((to, ty));
                }
                Instruction::Branch { test, from, target } => {
                    read(from, test.ty())?;
                    branches[0] = Some(target);
                }
                Instruction::Jump { target } => branches = [Some(target), None],
            }
            if let Some((register, ty)) = write {
                if self.types.get(register) != Some(&ty) {
                    return Err("incorrect destination register type");
                }
                initialized.set(register);
            }
            for target in branches.into_iter().flatten() {
                if target <= index || target > end {
                    return Err("invalid or backward branch target");
                }
                if let Some(existing) = &mut incoming[target] {
                    existing.intersect(initialized);
                } else {
                    incoming[target] = Some(initialized);
                }
            }
        }
        let initialized = incoming[end].ok_or("score has no exit")?;
        self.check_read(initialized, self.result, Type::Number)
    }

    fn check_read(
        &self,
        initialized: Initialized,
        register: Register,
        ty: Type,
    ) -> Result<(), &'static str> {
        if self.types.get(register) != Some(&ty) || !initialized.has(register) {
            return Err("uninitialized register or incorrect operand type");
        }
        Ok(())
    }

    fn evaluate(
        &self,
        get: &mut impl FnMut(Feature) -> Option<f64>,
        scratch: &mut ScoreScratch,
    ) -> Result<Scalar, EvaluationError> {
        scratch
            .registers
            .resize(self.types.len(), Scalar::Number(0.0));
        let registers = &mut scratch.registers;
        let mut pc = 0;
        while let Some(instruction) = self.instructions.get(pc) {
            match *instruction {
                Instruction::Literal { value, to } => registers[to] = value,
                Instruction::Feature { feature, to } => {
                    registers[to] = feature_value(feature, get)?
                }
                Instruction::Binary { op, a, b, to } => {
                    registers[to] = op.apply(registers[a], registers[b])?
                }
                Instruction::Copy { from, to } => registers[to] = registers[from],
                Instruction::Branch { test, from, target } if test.passes(registers[from]) => {
                    pc = target;
                    continue;
                }
                Instruction::Jump { target } => {
                    pc = target;
                    continue;
                }
                Instruction::Branch { .. } => {}
            }
            pc += 1;
        }
        Ok(registers[self.result])
    }
}

#[derive(Clone, Copy, Default)]
struct Initialized([u64; MAX_REGISTERS.div_ceil(64)]);

impl Initialized {
    fn has(self, register: Register) -> bool {
        self.0[register / 64] & (1u64 << (register % 64)) != 0
    }

    fn set(&mut self, register: Register) {
        self.0[register / 64] |= 1u64 << (register % 64);
    }

    fn intersect(&mut self, other: Self) {
        for (left, right) in self.0.iter_mut().zip(other.0) {
            *left &= right;
        }
    }
}
