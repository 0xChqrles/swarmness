//! Measuring service: clean builds, pinning, queue, lock, crash recovery, evaluator agent, and doctor.

/// Returns the crate version string.
pub fn crate_version() -> &'static str {
    env!("CARGO_PKG_VERSION")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn version_matches_core() {
        assert_eq!(crate_version(), hx_core::crate_version());
    }
}
