//! Bounded JSON policies for the specialized exact-cover solver.

mod control;
mod json;
mod score;
#[cfg(test)]
mod timing;

use std::collections::VecDeque;
use std::error::Error;
use std::fmt;
use std::sync::{Arc, Mutex, OnceLock};

use serde::Serialize;
use serde_json::Value;
use sha2::{Digest, Sha256};

pub use control::{DestroyOrder, Operation, Operations, RepairMethod, RowOrder};
pub use score::{Feature, Score, ScoreScratch};

pub const SCHEMA_VERSION: &str = "lp-ip-craft/heuristic/1";
pub const SCHEMA_JSON: &str = include_str!("schema.json");
pub const EXAMPLE_JSON: &str = include_str!("example.json");
pub const MAX_SOURCE_BYTES: usize = 64 * 1024;
pub const MAX_JSON_DEPTH: usize = 24;
pub const MAX_EXPRESSION_NODES: usize = 512;
pub const MAX_CONTROL_OPERATIONS: usize = 128;
pub const MAX_LOOP_DEPTH: usize = 2;
pub const MAX_OPERATION_VISITS: usize = 4096;

const TARGET: &str = "exact_cover";
const CACHE_ENTRIES: usize = 16;
const COMPILER_ID: &str = "registry/1;compiler/1;numeric/finite-binary64;target/exact_cover";

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProgramError {
    pub path: String,
    pub expected: String,
    pub reason: String,
}

impl ProgramError {
    fn new(
        path: impl Into<String>,
        expected: impl Into<String>,
        reason: impl Into<String>,
    ) -> Self {
        Self {
            path: path.into(),
            expected: expected.into(),
            reason: reason.into(),
        }
    }
}

impl fmt::Display for ProgramError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{}: expected {} ({})",
            self.path, self.expected, self.reason
        )
    }
}

impl Error for ProgramError {}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Capability {
    RowDuals,
    LpPrimal,
    SingletonSavings,
}

impl Capability {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::RowDuals => "row_duals",
            Self::LpPrimal => "lp_primal",
            Self::SingletonSavings => "singleton_savings",
        }
    }

    fn parse(text: &str) -> Option<Self> {
        [Self::RowDuals, Self::LpPrimal, Self::SingletonSavings]
            .into_iter()
            .find(|capability| capability.as_str() == text)
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ExecutionEngine {
    Reference,
    #[default]
    Bytecode,
}

/// A validated program. Binding and mutable search state belong to the host.
#[derive(Debug)]
pub struct Program {
    hash: String,
    required: Vec<Capability>,
    control: control::Control,
}

impl Program {
    pub fn hash(&self) -> &str {
        &self.hash
    }

    pub fn required_capabilities(&self) -> &[Capability] {
        &self.required
    }

    pub fn check_capabilities(&self, available: &[Capability]) -> Result<(), ProgramError> {
        if let Some(missing) = self
            .required
            .iter()
            .find(|capability| !available.contains(capability))
        {
            return Err(ProgramError::new(
                "$.requires",
                missing.as_str(),
                "model binding lacks the required capability",
            ));
        }
        Ok(())
    }

    pub fn operations(&self, engine: ExecutionEngine) -> Operations<'_> {
        self.control.operations(engine)
    }

    pub fn max_operation_visits(&self) -> usize {
        self.control.max_visits()
    }
}

#[derive(Clone, Copy, Debug, Serialize)]
pub struct OperandSpec {
    pub name: &'static str,
    pub value_type: &'static str,
}

#[derive(Clone, Copy, Debug, Serialize)]
pub struct OperationSpec {
    pub id: &'static str,
    pub operands: &'static [OperandSpec],
    pub required_capabilities: &'static [Capability],
    pub from: &'static str,
    pub to: &'static str,
    pub work: &'static str,
    pub cancellation_points: &'static str,
}

const fn operand(name: &'static str, value_type: &'static str) -> OperandSpec {
    OperandSpec { name, value_type }
}

/// The versioned operation registry used to validate control syntax.
pub fn operation_registry() -> &'static [OperationSpec] {
    &control::REGISTRY
}

type Cache = VecDeque<(String, Arc<Program>)>;
static CACHE: OnceLock<Mutex<Cache>> = OnceLock::new();

/// Parse, validate and lower source JSON, sharing immutable cache entries.
pub fn compile_heuristic(source: &str, target: &str) -> Result<Arc<Program>, ProgramError> {
    let (document, canonical) = parse(source, target)?;
    let cache = CACHE.get_or_init(|| Mutex::new(VecDeque::with_capacity(CACHE_ENTRIES)));
    {
        let mut entries = cache.lock().unwrap_or_else(|error| error.into_inner());
        if let Some(program) = get_cached(&mut entries, &canonical) {
            return Ok(program);
        }
    }

    let compiled = build(&document, &canonical)?;
    let mut entries = cache.lock().unwrap_or_else(|error| error.into_inner());
    if let Some(program) = get_cached(&mut entries, &canonical) {
        return Ok(program);
    }
    if entries.len() == CACHE_ENTRIES {
        entries.pop_back();
    }
    entries.push_front((canonical, Arc::clone(&compiled)));
    Ok(compiled)
}

/// Compile without reading or populating the shared cache.
pub fn compile_heuristic_uncached(
    source: &str,
    target: &str,
) -> Result<Arc<Program>, ProgramError> {
    let (document, canonical) = parse(source, target)?;
    build(&document, &canonical)
}

fn get_cached(entries: &mut Cache, canonical: &str) -> Option<Arc<Program>> {
    let index = entries.iter().position(|(key, _)| key == canonical)?;
    let entry = entries.remove(index)?;
    let program = Arc::clone(&entry.1);
    entries.push_front(entry);
    Some(program)
}

fn parse(source: &str, target: &str) -> Result<(Value, String), ProgramError> {
    #[cfg(test)]
    let _timer = timing::Timer::start(timing::Phase::Parse);
    if target != TARGET {
        return Err(ProgramError::new("$.target", TARGET, "unsupported target"));
    }
    let mut document = json::parse(source)?;
    document.sort_all_objects();
    let canonical = document.to_string();
    Ok((document, canonical))
}

fn build(document: &Value, canonical: &str) -> Result<Arc<Program>, ProgramError> {
    let fields = json::Fields::new(
        document,
        "$",
        &["schema", "target", "requires", "steps", "metadata"],
    )?;
    fields.literal("schema", SCHEMA_VERSION)?;
    fields.literal("target", TARGET)?;
    if let Some(metadata) = fields.optional("metadata") {
        let metadata = json::Fields::new(metadata, "$.metadata", &["name", "description"])?;
        for key in ["name", "description"] {
            if let Some(value) = metadata.optional(key) {
                json::string(value, &metadata.path_of(key))?;
            }
        }
    }

    let mut required = Vec::new();
    for (index, value) in fields.array("requires")?.iter().enumerate() {
        let path = format!("$.requires[{index}]");
        let name = json::string(value, &path)?;
        let capability = Capability::parse(name)
            .ok_or_else(|| ProgramError::new(&path, "known capability", "unknown capability"))?;
        if required.contains(&capability) {
            return Err(ProgramError::new(
                path,
                "unique capability",
                "repeated capability",
            ));
        }
        required.push(capability);
    }
    let control = control::Control::build(fields.array("steps")?, &required)?;
    let mut hash = Sha256::new();
    hash.update(COMPILER_ID);
    hash.update([0]);
    hash.update(canonical);
    Ok(Arc::new(Program {
        hash: format!("{:x}", hash.finalize()),
        required,
        control,
    }))
}
