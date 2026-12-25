//! Core ledger, blob store, SQLite view, pack loader/validator, fixtures loader, and shared types.

/// Returns the crate version string.
pub fn crate_version() -> &'static str {
    env!("CARGO_PKG_VERSION")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn version_matches_judge() {
        assert_eq!(crate_version(), hx_judge::crate_version());
    }
}
