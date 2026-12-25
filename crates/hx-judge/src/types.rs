//! Core data types for the pure verdict rule, simulation, backtesting, and calibration.

use serde::{Deserialize, Serialize};
use std::fmt;

/// Role of an arm inside a D20 measurement job, or a half-panel in a `pairwise` job.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ArmRole {
    Base,
    Copy,
    Candidate,
    Ceiling,
    Trace,
    Panel,
    HalfA,
    HalfB,
}

impl ArmRole {
    /// Returns true if this role acts as the third (evaluated) arm in a job.
    pub fn is_evaluated_third_arm(self) -> bool {
        matches!(self, Self::Candidate | Self::Ceiling | Self::Panel)
    }
}

/// Lifecycle state of a job passed to the judge.
#[derive(
    Debug, Default, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
#[serde(rename_all = "lowercase")]
pub enum JobState {
    Queued,
    Building,
    Checking,
    Ready,
    Running,
    #[default]
    Done,
    Refused,
    Void,
    Interrupted,
}

impl JobState {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Queued => "queued",
            Self::Building => "building",
            Self::Checking => "checking",
            Self::Ready => "ready",
            Self::Running => "running",
            Self::Done => "done",
            Self::Refused => "refused",
            Self::Void => "void",
            Self::Interrupted => "interrupted",
        }
    }
}

/// Source of `job_error` used in a [`VerdictPlan`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum JobErrorSource {
    Planned,
    History,
}

impl JobErrorSource {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Planned => "planned",
            Self::History => "history",
        }
    }
}

/// Outcome of calling [`crate::judge`] on a series' trials.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Outcome {
    Continue,
    Accepted,
    Worse,
    Stopped,
    Level,
    Unresolved,
    Rider,
}

impl Outcome {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Continue => "continue",
            Self::Accepted => "accepted",
            Self::Worse => "worse",
            Self::Stopped => "stopped",
            Self::Level => "level",
            Self::Unresolved => "unresolved",
            Self::Rider => "rider",
        }
    }

    /// Returns true when the outcome ends the series (every outcome except `continue`).
    pub fn is_terminal(self) -> bool {
        !matches!(self, Self::Continue)
    }

    /// Per D9 / Spec 04 §9, only `level` and `worse` may support a closure.
    pub fn may_support_closure(self) -> bool {
        matches!(self, Self::Level | Self::Worse)
    }
}

impl fmt::Display for Outcome {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// One raw trial passed into the pure judge, resampling, or backtesting routines.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TrialInput {
    /// Identifier of the job this trial belongs to.
    pub job_id: String,
    /// Execution order index within the job (0 for lead-in, 1..N for counted trials).
    pub index: u32,
    /// Neutral arm name seen by the runner (e.g. "a", "b", "c").
    pub arm: String,
    /// Semantic role of the arm.
    pub role: ArmRole,
    /// Raw measured score of this trial.
    pub score: f64,
    /// Whether this trial is an uncounted lead-in warm-up run.
    #[serde(default)]
    pub lead_in: bool,
    /// Whether this trial came from an interrupted run.
    #[serde(default)]
    pub interrupted: bool,
    /// State of the job containing this trial. Only `done` jobs enter a verdict.
    #[serde(default)]
    pub job_state: JobState,
    /// Recorded fault on the job, if any (e.g. `foreign_process`, `temperature_gate`,
    /// `fallback_path`, `missing_trial`, `unequal_process_age`).
    #[serde(default)]
    pub job_fault: Option<String>,
    /// Optional binary artifact SHA-256 hash. Required (non-null, non-empty) for M0-T10
    /// identical-pair matching.
    #[serde(default)]
    pub artifact: Option<String>,
    /// Optional timestamp string used only for chronological grouping in M0-T10 backtest.
    /// Never read from any clock; purely input data.
    #[serde(default)]
    pub at: Option<String>,
}

/// Reducer that turns the trials of one job into `(d_j, c_j)` (Spec 04 §17.2, Spec 11 §5.1).
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ReduceKind {
    /// Existing D20/D21/D22 three-arm reducer (`program` and `blocks`).
    #[default]
    Arms,
    /// Two half-panels per pair reducer (`pairwise`).
    Halves,
}

impl ReduceKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Arms => "arms",
            Self::Halves => "halves",
        }
    }
}

fn default_tripwire_se() -> f64 {
    2.0
}

fn default_true() -> bool {
    true
}

/// One Goodhart tripwire in a [`VerdictPlan`] (Spec 04 §17.2, Spec 11 §12, M5-T15).
///
/// Always judged against `reference`, the fixed level recorded at the lock (never a moving base).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TripwireSpec {
    pub id: String,
    /// Maximum allowed loss relative to `reference` (non-negative).
    pub max_loss: f64,
    /// Fixed level recorded at the judge lock.
    pub reference: f64,
    /// `false` for deterministic wires (any excess over `max_loss` trips);
    /// `true` for noisy wires (excess >= `threshold_se * wire_se` trips, and row 1 is skipped
    /// while loss is not below `max_loss` by the same margin).
    #[serde(default)]
    pub noisy: bool,
    /// Per-job standard error of this wire from its own null history (used when `noisy = true`).
    #[serde(default)]
    pub null_error: f64,
    /// Standard-error threshold for noisy wires (default `2.0`).
    #[serde(default = "default_tripwire_se")]
    pub threshold_se: f64,
    /// If `true` (default), `loss = reference - mean(observed)` (drops below reference hurt).
    /// If `false`, `loss = mean(observed) - reference` (rises above reference hurt, e.g. unsubscribes).
    #[serde(default = "default_true")]
    pub lower_is_worse: bool,
    /// Observed readings for this candidate on this tripwire (one per job, or a single level).
    #[serde(default)]
    pub observed: Vec<f64>,
}

/// Fixed-in-advance plan stored with every verdict (Spec 02 §3.3, Spec 04 §8.1 & §17.2).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct VerdictPlan {
    /// Scheduled look counts, e.g. `[2, 4, 8]`.
    pub looks: Vec<usize>,
    /// Standard-error threshold for `accepted` (default `2.0`).
    pub accept_se: f64,
    /// Standard-error threshold for `worse` (default `2.0`).
    pub worse_se: f64,
    /// Per-job standard error (`sd(copy - base)` from null history, or planned fallback).
    pub job_error: f64,
    /// Whether `job_error` came from `planned` or `history`.
    pub job_error_source: JobErrorSource,
    /// Number of null jobs available when this look was computed.
    pub null_jobs: usize,
    /// True whenever `null_jobs < 20`.
    pub spread_provisional: bool,
    /// Pack's smallest useful gain (default `0.3`).
    pub smallest_gain: f64,
    /// Optional listed blind-spot id; enables `rider` outcome when not `worse`/`accepted`.
    pub blind_spot: Option<String>,
    /// M5 reducer (`arms` default for M0–M4 compatibility, `halves` for `pairwise`).
    #[serde(default)]
    pub reduce: ReduceKind,
    /// M5 SE floor (`0.0` default; `0.5 / sqrt(distinct_pairs)` for `pairwise`).
    #[serde(default)]
    pub se_floor: f64,
    /// M5 Goodhart tripwires judged against fixed references recorded at lock.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tripwires: Vec<TripwireSpec>,
    /// Optional M5 origin label recorded on the plan.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub origin: Option<String>,
    /// Optional M5 metric rung (`outcome`, `leading`, `local`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rung: Option<String>,
}

impl VerdictPlan {
    /// Default planning values from Spec 04 §8.
    pub fn default_planned() -> Self {
        Self {
            looks: vec![2, 4, 8],
            accept_se: 2.0,
            worse_se: 2.0,
            job_error: 0.25,
            job_error_source: JobErrorSource::Planned,
            null_jobs: 0,
            spread_provisional: true,
            smallest_gain: 0.3,
            blind_spot: None,
            reduce: ReduceKind::Arms,
            se_floor: 0.0,
            tripwires: Vec::new(),
            origin: None,
            rung: None,
        }
    }

    /// Build a plan using [`crate::compute_job_error`] on the current null history.
    pub fn from_null_history(
        null_diffs: &[f64],
        planned_job_error: f64,
        smallest_gain: f64,
        blind_spot: Option<String>,
    ) -> Self {
        let est = crate::compute_job_error(null_diffs, planned_job_error);
        Self {
            looks: vec![2, 4, 8],
            accept_se: 2.0,
            worse_se: 2.0,
            job_error: est.job_error,
            job_error_source: est.source,
            null_jobs: est.null_jobs,
            spread_provisional: est.spread_provisional,
            smallest_gain,
            blind_spot,
            reduce: ReduceKind::Arms,
            se_floor: 0.0,
            tripwires: Vec::new(),
            origin: None,
            rung: None,
        }
    }
}

/// Pairwise SE floor `0.5 / sqrt(distinct_pairs)` (Spec 11 §5.2, Spec 04 §17.2).
/// Returns `0.0` when `distinct_pairs == 0`.
pub fn pairwise_se_floor(distinct_pairs: usize) -> f64 {
    if distinct_pairs == 0 {
        0.0
    } else {
        0.5 / (distinct_pairs as f64).sqrt()
    }
}

/// A job excluded from a verdict, with the reason it was ignored.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IgnoredJob {
    pub job_id: String,
    pub reason: String,
}

/// Per-job summary computed from counted trials of a valid `done` job.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct JobSummary {
    pub job_id: String,
    /// Pooled candidate-minus-control difference: `mean(third) - mean(base + copy)`.
    pub d: f64,
    /// Null difference: `mean(copy) - mean(base)`.
    pub c: f64,
    pub base_mean: f64,
    pub copy_mean: f64,
    pub third_mean: f64,
    pub base_count: usize,
    pub copy_count: usize,
    pub third_count: usize,
}

/// Output of the pure `judge(trials, plan)` function.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Verdict {
    pub outcome: Outcome,
    /// Mean of `d_j` across counted jobs. `None` before the first look or between looks
    /// so no one-job or mid-look number leaks (Spec 04 §8.1, §8.9).
    pub mean: Option<f64>,
    /// Standard error `job_error / sqrt(n)` at a scheduled look. `None` before/between looks.
    pub se: Option<f64>,
    /// Canonical sorted list of valid `done` job ids used.
    pub jobs: Vec<String>,
    /// Jobs excluded because of faults, non-`done` state, interruption, trace role, or missing arms.
    pub ignored_jobs: Vec<IgnoredJob>,
    /// Always equal to `plan.null_jobs < 20` (M0-T01, Spec 04 §8.3).
    pub spread_provisional: bool,
    /// Tripped Goodhart tripwire id, if a tripwire forced `Worse` before row 1 (Spec 04 §17.2).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tripwire: Option<String>,
    /// Plan snapshot used for this verdict (with `spread_provisional` normalized).
    pub plan: VerdictPlan,
}

impl Verdict {
    /// Serialize this verdict to a JSON value for ledger storage or CLI output.
    pub fn to_json_value(&self) -> Result<serde_json::Value, serde_json::Error> {
        serde_json::to_value(self)
    }

    /// Serialize this verdict to a compact JSON string.
    pub fn to_json_string(&self) -> Result<String, serde_json::Error> {
        serde_json::to_string(self)
    }
}

/// Result of [`crate::compute_job_error`].
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct JobErrorEstimate {
    pub job_error: f64,
    pub source: JobErrorSource,
    pub null_jobs: usize,
    pub spread_provisional: bool,
}

/// Reason acceptances are frozen by the D21 null-history check (Spec 04 §8.10).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FreezeReason {
    Mean,
    Spread,
    MeanAndSpread,
}

impl FreezeReason {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Mean => "mean",
            Self::Spread => "spread",
            Self::MeanAndSpread => "mean_and_spread",
        }
    }
}

/// Result of [`crate::check_null_freeze`] (D21, Spec 04 §8.10).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FreezeCheck {
    pub frozen: bool,
    pub reason: Option<FreezeReason>,
    pub window_len: usize,
    pub null_mean: Option<f64>,
    pub null_se: Option<f64>,
    pub null_spread: Option<f64>,
    pub mean_threshold: Option<f64>,
    pub spread_threshold: Option<f64>,
}

/// Error returned by resampling or helper functions when input preconditions are violated.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum JudgeError {
    InsufficientNullJobs { found: usize, required: usize },
    InvalidPlan { detail: String },
}

impl fmt::Display for JudgeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InsufficientNullJobs { found, required } => {
                write!(
                    f,
                    "insufficient null jobs: found {found}, need at least {required}"
                )
            }
            Self::InvalidPlan { detail } => write!(f, "invalid plan: {detail}"),
        }
    }
}

impl std::error::Error for JudgeError {}
