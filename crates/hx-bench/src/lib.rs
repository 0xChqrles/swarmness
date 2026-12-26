//! Measuring service: clean builds, pinning, queue, lock, crash recovery, evaluator agent, doctor,
//! worker zones, file drop, host fault handling, alerts, and outside heartbeat.

pub mod alerts;
pub mod ask;
pub mod audit;
pub mod bench;
mod calls;
pub mod common;
pub mod debrief;
pub mod doctor;
pub mod eval_agent;
pub mod experiments;
pub mod filedrop;
pub mod goal;
pub mod host_faults;
mod instrument;
pub mod judge_suite;
pub mod keeper_loop;
pub mod keeper_prompt;
mod leftovers;
pub mod morning;
pub mod owner_decisions;
pub mod pairwise;
pub mod program_suite;
pub mod scheduler;
pub mod service_unit;
pub mod services;
pub mod stacks;
pub mod step_runner;
pub mod strategist_runner;
pub mod supervisor;
pub mod versions;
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
