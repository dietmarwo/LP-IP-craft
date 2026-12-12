use crate::clock::monotonic_ns;
use serde::Serialize;
use serde_json::{json, Value};
use std::io::{self, BufWriter, Write};
use structure_primal::VerifiedPoint;

#[link(name = "crypto")]
extern "C" {
    fn SHA256(input: *const u8, size: usize, digest: *mut u8) -> *mut u8;
}

pub(crate) fn sha256(bytes: &[u8]) -> String {
    let mut digest = [0; 32];
    // SHA256 reads the provided bytes and writes exactly 32 digest bytes.
    let result = unsafe { SHA256(bytes.as_ptr(), bytes.len(), digest.as_mut_ptr()) };
    assert!(!result.is_null(), "SHA-256 unavailable");
    let mut hex = String::with_capacity(2 * digest.len());
    const DIGITS: &[u8] = b"0123456789abcdef";
    for byte in digest {
        hex.push(DIGITS[(byte >> 4) as usize] as char);
        hex.push(DIGITS[(byte & 15) as usize] as char);
    }
    hex
}

pub(crate) fn point_digest(values: &[f64]) -> String {
    #[cfg(target_endian = "little")]
    {
        // The slice consists entirely of initialized IEEE 754 values without padding.
        let bytes = unsafe {
            std::slice::from_raw_parts(values.as_ptr().cast::<u8>(), std::mem::size_of_val(values))
        };
        sha256(bytes)
    }
    #[cfg(target_endian = "big")]
    sha256(
        &values
            .iter()
            .flat_map(|x| x.to_le_bytes())
            .collect::<Vec<_>>(),
    )
}

#[derive(Clone, Serialize)]
pub(crate) struct CandidateInfo {
    pub(crate) candidate_id: u64,
    pub(crate) vector_digest: String,
    pub(crate) source: &'static str,
    pub(crate) origin: String,
    pub(crate) objective: f64,
}

pub(crate) struct Candidate {
    pub(crate) info: CandidateInfo,
    pub(crate) verified: VerifiedPoint,
}

#[derive(Serialize)]
struct PointEvent<'a> {
    event: &'static str,
    ts_ns: u64,
    elapsed_ns: u64,
    checkpoint: &'static str,
    #[serde(flatten)]
    info: &'a CandidateInfo,
    point: &'a [f64],
    violations: Value,
}

pub(crate) struct Output {
    entered_ns: u64,
    writer: BufWriter<Box<dyn Write>>,
    failed: bool,
}

impl Output {
    pub(crate) fn new(entered_ns: u64) -> Self {
        Self {
            entered_ns,
            writer: BufWriter::with_capacity(64 * 1024, Box::new(io::stdout())),
            failed: false,
        }
    }

    fn write(&mut self, value: &impl Serialize) -> bool {
        if self.failed {
            return false;
        }
        if let Err(error) = serde_json::to_writer(&mut self.writer, value)
            .map_err(io::Error::other)
            .and_then(|_| self.writer.write_all(b"\n"))
            .and_then(|_| self.writer.flush())
        {
            self.failed = true;
            eprintln!("worker event write failed: {error}");
        }
        !self.failed
    }

    pub(crate) fn event(&mut self, event: &str, fields: Value) -> bool {
        let ts_ns = monotonic_ns();
        let mut fields = match fields {
            Value::Object(_) => fields,
            detail => json!({"detail": detail}),
        };
        fields["event"] = json!(event);
        fields["ts_ns"] = json!(ts_ns);
        fields["elapsed_ns"] = json!(ts_ns.saturating_sub(self.entered_ns));
        self.write(&fields)
    }

    pub(crate) fn phase(&mut self, phase: &str, mut fields: Value) -> bool {
        if !fields.is_object() {
            fields = json!({"detail": fields});
        }
        fields["phase"] = json!(phase);
        self.event("phase", fields)
    }

    pub(crate) fn point(
        &mut self,
        candidate: &Candidate,
        checkpoint: &'static str,
        deadline_ns: u64,
    ) -> bool {
        let ts_ns = monotonic_ns();
        if ts_ns >= deadline_ns {
            return false;
        }
        let residual = candidate.verified.violations();
        let result = self.write(&PointEvent {
            event: "point",
            ts_ns,
            elapsed_ns: ts_ns.saturating_sub(self.entered_ns),
            checkpoint,
            info: &candidate.info,
            point: candidate.verified.values(),
            violations: json!({
                "bounds": residual.bounds,
                "integrality": residual.integrality,
                "rows": residual.rows,
            }),
        });
        if result {
            let phase = if checkpoint == "publication" {
                "published"
            } else {
                "return_emitted"
            };
            let mut fields = json!(candidate.info);
            fields["deadline_overrun"] = json!(monotonic_ns() >= deadline_ns);
            self.phase(phase, fields);
        }
        result
    }
}
