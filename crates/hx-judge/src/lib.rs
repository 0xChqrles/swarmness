//! Pure verdict rule, simulation, resampling, backtest, and calibration math.
//!
//! This crate is strictly pure: no filesystem I/O, no clock, no network, and no
//! external state. Given identical inputs, every function produces identical outputs.

/// Returns the crate version string for smoke checks and lock-hash identity wiring.
pub fn crate_version() -> &'static str {
    env!("CARGO_PKG_VERSION")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn version_is_non_empty() {
        assert!(!crate_version().is_empty());
    }
}
