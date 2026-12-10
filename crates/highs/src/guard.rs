use std::panic::AssertUnwindSafe;

use highs_rust::embed::{self, Outside};
use lp_ip_craft::{Error, Result};

pub(crate) fn guarded<T>(work: impl FnOnce() -> Result<T>) -> Result<T> {
    embed::guarded(AssertUnwindSafe(work)).map_err(|error| match error {
        Outside::NotPorted(what) => Error::Unsupported(format!("highs-rust: {what}")),
        other => Error::Backend(format!("highs-rust outside the ported domain: {other}")),
    })?
}

#[cfg(test)]
mod tests {
    use super::*;
    use highs_rust::cxx::ub;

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
        }), Err(Error::Backend(message)) if message.contains("test note")));
        assert!(matches!(guarded(|| {
            ub::endless("test loop");
            Ok(())
        }), Err(Error::Backend(message)) if message.contains("test loop")));
        assert!(matches!(guarded(|| {
            ub::not_ported("test stub");
            Ok(())
        }), Err(Error::Unsupported(message)) if message.contains("test stub")));
        assert_eq!(guarded(|| Ok(7)), Ok(7));
    }
}
