//! Measuring service: clean builds, pinning, queue, lock, crash recovery, evaluator agent, doctor,
//! worker zones, file drop, host fault handling, alerts, and outside heartbeat.

pub mod alerts;
pub mod audit;
pub mod bench;
pub mod common;
pub mod debrief;
pub mod doctor;
pub mod eval_agent;
pub mod experiments;
pub mod filedrop;
pub mod host_faults;
pub mod judge_suite;
pub mod morning;
pub mod pairwise;
pub mod scheduler;
pub mod service_unit;
pub mod stacks;
pub mod step_runner;
pub mod strategist_runner;
pub mod supervisor;
pub mod watcher;
pub mod worker_zone;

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
