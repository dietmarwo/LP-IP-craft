use std::panic::{AssertUnwindSafe, catch_unwind};

use highs_rust::cxx::ub;
use lp_ip_craft::{Error, Result};

/// Catch inside capture so notes survive an unwind. The pinned revision emits
/// an untyped note for a stub whenever a capture is active.
pub(crate) fn guarded<T>(work: impl FnOnce() -> Result<T>) -> Result<T> {
    let (result, notes) = ub::capture(|| catch_unwind(AssertUnwindSafe(work)));
    if !notes.is_empty() {
        if result.is_ok() && notes == ["PresolveComponent::init and run (Phase 9)"] {
            return Err(Error::Unsupported(format!("highs-rust: {}", notes[0])));
        }
        let context = match &result {
            Ok(_) => String::new(),
            Err(payload) => format!("; panic: {}", panic_text(payload.as_ref())),
        };
        return Err(outside(&format!("{}{context}", notes.join("; "))));
    }
    match result {
        Ok(value) => value,
        Err(payload) => {
            let message = panic_text(payload.as_ref());
            if let Some(what) = message.strip_prefix("not yet ported: ") {
                Err(Error::Unsupported(format!("highs-rust: {what}")))
            } else {
                Err(outside(message))
            }
        }
    }
}

fn panic_text(payload: &(dyn std::any::Any + Send)) -> &str {
    payload
        .downcast_ref::<String>()
        .map(String::as_str)
        .or_else(|| payload.downcast_ref::<&str>().copied())
        .unwrap_or("non-string panic")
}

fn outside(message: &str) -> Error {
    Error::Backend(format!("highs-rust outside the ported domain: {message}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_all_exits_including_notes_before_an_unwind() {
        assert_eq!(guarded(|| Ok(7)), Ok(7));
        assert!(matches!(guarded(|| {
            ub::note("test note");
            Ok(())
        }), Err(Error::Backend(message)) if message.contains("test note")));
        assert!(matches!(guarded::<()>(|| {
            ub::note("test note");
            panic!("test panic");
        }), Err(Error::Backend(message)) if message.contains("test note") && message.contains("test panic")));
        assert!(matches!(guarded(|| {
            ub::endless("test loop");
            Ok(())
        }), Err(Error::Backend(message)) if message.contains("test loop")));
        assert!(
            matches!(guarded::<()>(|| panic!("not yet ported: test stub")),
            Err(Error::Unsupported(message)) if message.contains("test stub"))
        );
        assert_eq!(guarded(|| Ok(7)), Ok(7));
    }
}
