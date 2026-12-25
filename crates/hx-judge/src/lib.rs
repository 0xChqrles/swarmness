//! Pure verdict rule, planning table simulation, M0-T01 null resampling,
//! M0-T10 identical-pair backtesting, and M0-09 calibration & `hx chance` math.
//!
//! This crate is strictly pure:
//! - zero filesystem I/O
//! - zero clock access
//! - zero network calls
//! - zero external RNG crates
//! - zero global mutable state
//!
//! Given identical inputs (in any permutation of trials or order of calls), every
//! function produces identical outputs.

pub mod calibration;
pub mod math;
pub mod simulate;
pub mod types;
pub mod verdict;

pub use calibration::{
    compute_calibration, compute_chance, evaluate_chance_for_tree, prediction_interval_90,
    CalibrationError, CalibrationRecord, CalibrationTreeSummary, ChanceOutput, ChanceRefusal,
    LiveBar, PanelTreeInput, TreeChanceReport, TreeChanceRequest,
};
pub use math::{erf, erfc, exact_mean, exact_sample_sd, exact_sum, normal_cdf, SplitMix64};
pub use simulate::{
    backtest_identical_pairs, format_backtest_report, format_null_resample_report,
    format_planning_table, resample_null_diffs, resample_null_test, simulate_planning_table,
    BacktestReport, BacktestSeriesOutcome, NullResampleConfig, NullResampleReport, PlanningTable,
    SimulationConfig, SimulationRow,
};
pub use types::{
    ArmRole, FreezeCheck, FreezeReason, IgnoredJob, JobErrorEstimate, JobErrorSource, JobState,
    JobSummary, JudgeError, Outcome, TrialInput, Verdict, VerdictPlan,
};
pub use verdict::{check_null_freeze, compute_job_error, judge, summarize_jobs};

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
