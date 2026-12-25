//! Quota ledger derivations, pacing (D32, M1-08), failure-class state machine (D33, M1-07),
//! and ordered pre-start checks 1..9 (`07-quota.md`).

use std::collections::{BTreeMap, BTreeSet};

use chrono::{DateTime, Duration, TimeZone, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::types::{
    Clearance, EndClass, PreflightOutcome, PreflightRefusalReason, QuotaProbeRow, TokenCounts,
};

/// Default reserve `q` kept for release days and owner use (D32, `07-quota.md` §3).
pub const DEFAULT_RESERVE_Q: f64 = 0.20;

/// Default burst `b` above the linear pacing line (D32, `07-quota.md` §3).
pub const DEFAULT_BURST_B: f64 = 0.05;

/// Default quota-point cap for the first 10 legs of a kind (`07-quota.md` §4: 2 points = 2%).
pub const DEFAULT_EARLY_LEG_CAP_POINTS: f64 = 2.0;

/// Number of plannable legs per `(provider, kind)` subject to the early-leg cap (D32).
pub const EARLY_LEG_COUNT_LIMIT: usize = 10;

/// Default freshness window for quota samples before starting a leg (`07-quota.md` §2.2: 15 min).
pub const DEFAULT_SAMPLE_FRESHNESS_SECS: i64 = 15 * 60;

/// Default initial backoff for `QUOTA(None)` (`07-quota.md` §5: 30m -> 60m -> 120m).
pub const DEFAULT_UNKNOWN_QUOTA_BACKOFF_MINS: i64 = 30;

/// Default initial backoff for `THROTTLE` (`07-quota.md` §5: 10m doubling up to 80m).
pub const DEFAULT_THROTTLE_BACKOFF_MINS: i64 = 10;

/// Maximum backoff for `THROTTLE` (`07-quota.md` §5: 80 minutes).
pub const DEFAULT_THROTTLE_MAX_BACKOFF_MINS: i64 = 80;

/// Window for counting a burst of 3 throttle limit events (`07-quota.md` §5: 10 minutes).
pub const THROTTLE_BURST_WINDOW_SECS: i64 = 10 * 60;

/// Window within which repeated throttles double the backoff (`07-quota.md` §5: 1 hour).
pub const THROTTLE_ESCALATION_WINDOW_SECS: i64 = 60 * 60;

/// Clean period required before recovering a halved session limit (`07-quota.md` §6: 24 hours).
pub const THROTTLE_RECOVERY_SECS: i64 = 24 * 3600;

/// Multiplier above median points per leg that triggers a hidden-quota jump alert (`07-quota.md` §2.3).
pub const JUMP_ALERT_MEDIAN_MULTIPLIER: f64 = 3.0;

/// Threshold at or above which a window is treated as exhausted during wake-up probes.
pub const EXHAUSTED_USED_THRESHOLD: f64 = 0.995;

/// Returns the UTC timestamp marking the end of Claude's half-usage period:
/// `2027-01-03T16:00:00-08:00` == `2027-01-04T00:00:00Z` (`07-quota.md` §2.2, `06-adapters.md` §4.2).
pub fn claude_half_usage_cutoff_utc() -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2027, 1, 4, 0, 0, 0)
        .single()
        .expect("valid cutoff timestamp")
}

/// Returns whether a sample taken for `provider` at `observed_at` is usable for planning
/// (`plannable` in SQLite, `usable_for_planning` in `quota.sampled`).
///
/// Claude samples strictly before `2027-01-04T00:00:00Z` (`2027-01-03T16:00:00-08:00`) are
/// marked `false` because usage counted half during that period (`07-quota.md` §2.2).
pub fn is_sample_plannable(provider: &str, observed_at: DateTime<Utc>) -> bool {
    !(provider.eq_ignore_ascii_case("claude") && observed_at < claude_half_usage_cutoff_utc())
}

/// Default duration for known window names (`07-quota.md` §2.1).
pub fn default_window_duration(window: &str) -> Duration {
    match window {
        "five_hour" | "5h" | "session" => Duration::hours(5),
        "week" | "seven_day" | "7d" => Duration::days(7),
        _ => Duration::days(7),
    }
}

/// One recorded quota sample (`02-data-model.md` §5.7, `07-quota.md` §2.2).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WindowSample {
    pub provider: String,
    pub window: String,
    /// Fraction used in `[0.0, 1.0]`. `None` when unknown (never guessed).
    pub used: Option<f64>,
    pub resets_at: Option<DateTime<Utc>>,
    pub opened_at: Option<DateTime<Utc>>,
    pub source: String,
    pub leg: Option<String>,
    pub usable_for_planning: bool,
    pub observed_at: DateTime<Utc>,
}

impl WindowSample {
    /// Constructs a `WindowSample` from a `QuotaProbeRow`, automatically setting
    /// `usable_for_planning` and deriving `opened_at = resets_at - window_duration`.
    pub fn from_probe_row(row: &QuotaProbeRow, leg: Option<String>) -> Self {
        let dur = row
            .window_duration_secs
            .filter(|&s| s > 0)
            .and_then(Duration::try_seconds)
            .unwrap_or_else(|| default_window_duration(&row.window));
        let opened_at = row.resets_at.and_then(|r| r.checked_sub_signed(dur));
        Self {
            provider: row.provider.clone(),
            window: row.window.clone(),
            used: row.used_fraction,
            resets_at: row.resets_at,
            opened_at,
            source: row.source.clone(),
            leg,
            usable_for_planning: is_sample_plannable(&row.provider, row.observed_at),
            observed_at: row.observed_at,
        }
    }

    /// Formats the `data` object for a `quota.sampled` ledger event (`02-data-model.md` §5.7).
    pub fn to_event_data(&self) -> Value {
        let mut obj = serde_json::Map::new();
        obj.insert("provider".to_string(), json!(self.provider));
        obj.insert("window".to_string(), json!(self.window));
        if let Some(u) = self.used {
            obj.insert("used".to_string(), json!(u));
        }
        obj.insert("source".to_string(), json!(self.source));
        if let Some(r) = self.resets_at {
            obj.insert("resets_at".to_string(), json!(r.to_rfc3339()));
        }
        if let Some(o) = self.opened_at {
            obj.insert("opened_at".to_string(), json!(o.to_rfc3339()));
        }
        if let Some(leg) = &self.leg {
            obj.insert("leg".to_string(), json!(leg));
        }
        obj.insert(
            "usable_for_planning".to_string(),
            json!(self.usable_for_planning),
        );
        Value::Object(obj)
    }
}

/// Pacing evaluation result for a single window (`07-quota.md` §3).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WindowPaceResult {
    pub window: String,
    pub allowed: bool,
    pub used: f64,
    pub allowed_limit: f64,
    pub elapsed_fraction: f64,
    /// When the linear pacing line catches up to `used`, if over pace.
    pub wake_at: Option<DateTime<Utc>>,
}

/// Alias for [`WindowPaceResult`] used by per-slot share pacing helpers (D65/D66).
pub type WindowPaceEvaluation = WindowPaceResult;

/// Default window duration (7 days in seconds) used by [`slot_headroom_score`] when
/// `window_duration_secs` is omitted.
const DEFAULT_HEADROOM_WINDOW_SECS: f64 = 7.0 * 86_400.0;

/// Maximum relative urgency boost applied to expiring windows in [`slot_headroom_score`].
/// Keeps final scores strictly inside `[0.0, 2.0]` (specifically `[0.0, 1.5]`) while
/// prioritizing remaining share ratio first.
const HEADROOM_URGENCY_WEIGHT: f64 = 0.5;

/// Converts a per-slot quota share percentage in `[0.0, 100.0]` into the equivalent D32
/// reserve fraction `q = 1.0 - share_pct / 100.0` (D65).
///
/// Returns `None` if `share_pct` is non-finite or outside `0.0..=100.0`.
pub fn reserve_from_share_pct(share_pct: f64) -> Option<f64> {
    if !share_pct.is_finite() || !(0.0..=100.0).contains(&share_pct) {
        return None;
    }
    Some((1.0 - share_pct / 100.0).clamp(0.0, 1.0))
}

/// Evaluates D32 window pacing for a subscription slot configured with `share_pct`
/// (`0.0..=100.0`) and burst allowance `burst_b` (D65/D66).
///
/// Uses [`reserve_from_share_pct`] to derive `reserve_q`, and additionally enforces
/// the hard per-slot cap: returns `allowed = false` whenever `share_pct <= 0.0` or
/// `sample.used >= share_pct / 100.0` (even when `burst_b > 0.0`).
pub fn evaluate_window_pace_with_share(
    sample: &WindowSample,
    now: DateTime<Utc>,
    share_pct: f64,
    burst_b: f64,
) -> Option<WindowPaceEvaluation> {
    let reserve_q = reserve_from_share_pct(share_pct)?;
    let mut res = evaluate_window_pace(sample, now, reserve_q, burst_b)?;
    let share_cap = (share_pct / 100.0).clamp(0.0, 1.0);
    res.allowed_limit = res.allowed_limit.min(share_cap);

    if share_pct <= 0.0 || res.used >= share_cap {
        res.allowed = false;
        res.wake_at = sample.resets_at;
    }
    Some(res)
}

/// Pure deterministic headroom score in `[0.0, 2.0]` for usage-driven slot routing (D66).
///
/// - Returns `0.0` when `share_pct <= 0.0`, inputs are non-finite, or `used_fraction >= share_pct / 100.0`.
/// - Prioritizes the remaining share ratio `((share - used) / share)` in `(0.0, 1.0]`.
/// - Applies a gentle multiplicative urgency boost for windows approaching reset so expiring
///   quota is preferred when remaining share ratios are comparable.
pub fn slot_headroom_score(
    used_fraction: f64,
    share_pct: f64,
    seconds_until_reset: Option<i64>,
    window_duration_secs: Option<i64>,
) -> f64 {
    if !used_fraction.is_finite() || !share_pct.is_finite() || share_pct <= 0.0 {
        return 0.0;
    }
    let share_frac = (share_pct / 100.0).clamp(0.0, 1.0);
    let used = used_fraction.max(0.0);
    if used >= share_frac {
        return 0.0;
    }
    let remaining_ratio = ((share_frac - used) / share_frac).clamp(0.0, 1.0);

    let urgency_boost = match seconds_until_reset {
        Some(rem) if rem > 0 => {
            let dur_secs = window_duration_secs
                .filter(|&d| d > 0)
                .map(|d| d as f64)
                .unwrap_or(DEFAULT_HEADROOM_WINDOW_SECS);
            let frac_remaining = ((rem as f64) / dur_secs).clamp(0.0, 1.0);
            let elapsed = 1.0 - frac_remaining;
            HEADROOM_URGENCY_WEIGHT * elapsed
        }
        _ => 0.0,
    };

    (remaining_ratio * (1.0 + urgency_boost)).clamp(0.0, 2.0)
}

/// Pure D32 pacing calculation for one window (`07-quota.md` §3):
/// `used(t) <= (1 - q) * (t - s) / (r - s) + b`.
pub fn evaluate_window_pace(
    sample: &WindowSample,
    now: DateTime<Utc>,
    reserve_q: f64,
    burst_b: f64,
) -> Option<WindowPaceResult> {
    let used = sample.used?;
    if !used.is_finite() || used < 0.0 || !reserve_q.is_finite() || !burst_b.is_finite() {
        return None;
    }

    // Rule 5 (`07-quota.md` §3): A window with no reset time and nothing used has not opened yet
    // and constrains nothing.
    let Some(resets_at) = sample.resets_at else {
        if used <= 0.0 {
            return Some(WindowPaceResult {
                window: sample.window.clone(),
                allowed: true,
                used: 0.0,
                allowed_limit: burst_b,
                elapsed_fraction: 0.0,
                wake_at: None,
            });
        }
        return None;
    };

    // Reject expired samples (`now >= resets_at`) so a stale sample from a just-expired window
    // can never clamp `elapsed_fraction` to `1.0` or produce a `wake_at` in the past.
    if now >= resets_at {
        return None;
    }

    let dur = sample
        .opened_at
        .map(|s| resets_at - s)
        .unwrap_or_else(|| default_window_duration(&sample.window));
    let dur_secs = dur.num_seconds() as f64;
    if !dur_secs.is_finite() || dur_secs <= 0.0 {
        return None;
    }
    let opened_at = resets_at - dur;
    let elapsed_secs = (now - opened_at).num_seconds() as f64;
    let elapsed_fraction = (elapsed_secs / dur_secs).clamp(0.0, 1.0);

    let slope = 1.0 - reserve_q;
    let allowed_limit = slope * elapsed_fraction + burst_b;
    if !allowed_limit.is_finite() {
        return None;
    }
    // Small epsilon guards IEEE-754 rounding on exact boundary comparisons (e.g. 0.29).
    let allowed = used <= allowed_limit + 1e-12;

    let wake_at = if allowed {
        None
    } else if slope <= 0.0 {
        Some(resets_at)
    } else {
        let req_fraction = ((used - burst_b) / slope).max(0.0);
        if !req_fraction.is_finite() || req_fraction >= 1.0 {
            Some(resets_at)
        } else {
            let wake_ms = (req_fraction * dur_secs * 1000.0).ceil() as i64;
            let candidate = opened_at + Duration::milliseconds(wake_ms);
            Some(candidate.min(resets_at))
        }
    };

    Some(WindowPaceResult {
        window: sample.window.clone(),
        allowed,
        used,
        allowed_limit,
        elapsed_fraction,
        wake_at,
    })
}

/// Detected outside usage (owner's own use of a shared plan between harness legs, `07-quota.md` §2.3).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct OutsideUseRecord {
    pub provider: String,
    pub window: String,
    /// Quota percentage points consumed outside the harness (1.0 = 1% of window).
    pub points: f64,
    pub from_at: DateTime<Utc>,
    pub to_at: DateTime<Utc>,
}

/// One finished leg's recorded quota usage for planning derivations.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LegQuotaRecord {
    pub provider: String,
    pub kind: String,
    pub leg_id: String,
    pub window: String,
    pub points: f64,
    pub tokens: TokenCounts,
    pub usable_for_planning: bool,
    pub recorded_at: DateTime<Utc>,
}

/// Result of evaluating a leg's quota expenditure against the early-leg cap and jump detector.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LegQuotaEvaluation {
    pub points: f64,
    pub usable_for_planning: bool,
    pub early_leg_cap_applied: bool,
    pub over_early_cap: bool,
    pub jump_alert: bool,
    pub median_points: Option<f64>,
    pub alert: Option<AdapterAlert>,
}

/// Tokens spent per quota point (`07-quota.md` §2.3), re-derived weekly from plannable legs.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CostPerPoint {
    pub provider: String,
    pub window: String,
    pub total_points: f64,
    pub leg_count: usize,
    pub input_per_point: f64,
    pub cached_input_per_point: f64,
    pub output_per_point: f64,
    pub reasoning_per_point: f64,
}

/// Why a provider is in state `closed` (`07-quota.md` §6).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "UPPERCASE")]
pub enum CloseReason {
    Quota,
    Throttle,
}

impl CloseReason {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Quota => "QUOTA",
            Self::Throttle => "THROTTLE",
        }
    }
}

/// Provider state machine (`07-quota.md` §6).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum ProviderState {
    Open,
    Paced {
        until: DateTime<Utc>,
        window: String,
    },
    Closed {
        until: DateTime<Utc>,
        reason: CloseReason,
    },
    Quarantined {
        reason: String,
    },
    Disabled {
        reason: String,
    },
}

impl ProviderState {
    pub fn name(&self) -> &'static str {
        match self {
            Self::Open => "open",
            Self::Paced { .. } => "paced",
            Self::Closed { .. } => "closed",
            Self::Quarantined { .. } => "quarantined",
            Self::Disabled { .. } => "disabled",
        }
    }

    pub fn until(&self) -> Option<DateTime<Utc>> {
        match self {
            Self::Paced { until, .. } | Self::Closed { until, .. } => Some(*until),
            _ => None,
        }
    }
}

/// Structured alert emitted by quota / failure-class logic (never carries private paths/prices).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AdapterAlert {
    pub code: String,
    pub message: String,
}

/// Runner action to apply to the question after a leg ends (`07-quota.md` §5 & §7).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum QuestionAction {
    CloseOrContinue,
    MoveOrWait,
    FreshSmallerBrief,
    OneContinuationThenRequeue,
    SnapshotAndRequeueOnce,
    BlockForOwner,
    RecordFailureAndRequeueOrStop,
}

/// Full outcome returned by `QuotaPacer::handle_end_class()`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FailureAction {
    pub provider: String,
    pub provider_state: ProviderState,
    pub session_limit: u32,
    pub state_changed: bool,
    pub provider_event: Option<Value>,
    pub question_action: QuestionAction,
    pub counts_as_question_failure: bool,
    pub never_resend_immediately: bool,
    pub alert: Option<AdapterAlert>,
}

/// Full outcome returned by `QuotaPacer::try_wake_with_outcome()`, preserving state-change
/// ledger events and alerts (such as the 3rd-wait `quota_unknown_persistent` alert).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WakeOutcome {
    pub provider: String,
    pub previous_state: ProviderState,
    pub state: ProviderState,
    pub state_changed: bool,
    pub provider_event: Option<Value>,
    pub alert: Option<AdapterAlert>,
}

/// Per-provider tracked state inside `QuotaPacer`.
#[derive(Debug, Clone)]
pub struct ProviderRuntime {
    pub provider: String,
    pub expected_windows: Vec<String>,
    pub state: ProviderState,
    pub session_limit: u32,
    pub session_ceiling: u32,
    pub unknown_quota_streak: u32,
    pub throttle_streak: u32,
    pub last_throttle_at: Option<DateTime<Utc>>,
    /// Timestamp of the last session-limit recovery or initial clean-day anchor, tracked
    /// separately from `last_throttle_at` so recovery never triggers false throttle escalation
    /// and day-0 does not jump `1 -> 2` before a 24h clean window.
    pub last_session_recovery_at: Option<DateTime<Utc>>,
    pub recent_throttle_events: Vec<DateTime<Utc>>,
    pub last_leg_ended_at: Option<DateTime<Utc>>,
    pub consecutive_auth_probe_failures: u32,
    /// Kinds held back after breaching the early-leg cap until owner review (`07-quota.md` §4).
    pub held_kinds: BTreeSet<String>,
}

impl ProviderRuntime {
    pub fn new(
        provider: impl Into<String>,
        expected_windows: Vec<String>,
        session_ceiling: u32,
    ) -> Self {
        Self {
            provider: provider.into(),
            expected_windows,
            state: ProviderState::Open,
            session_limit: 1,
            session_ceiling: session_ceiling.max(1),
            unknown_quota_streak: 0,
            throttle_streak: 0,
            last_throttle_at: None,
            last_session_recovery_at: None,
            recent_throttle_events: Vec::new(),
            last_leg_ended_at: None,
            consecutive_auth_probe_failures: 0,
            held_kinds: BTreeSet::new(),
        }
    }

    pub fn to_provider_changed_event(&self) -> Value {
        let mut obj = serde_json::Map::new();
        obj.insert("provider".to_string(), json!(self.provider));
        obj.insert("state".to_string(), json!(self.state.name()));
        obj.insert("session_limit".to_string(), json!(self.session_limit));
        match &self.state {
            ProviderState::Paced { until, window } => {
                obj.insert("until".to_string(), json!(until.to_rfc3339()));
                obj.insert("reason".to_string(), json!(format!("over_pace:{window}")));
            }
            ProviderState::Closed { until, reason } => {
                obj.insert("until".to_string(), json!(until.to_rfc3339()));
                obj.insert("reason".to_string(), json!(reason.as_str()));
            }
            ProviderState::Quarantined { reason } | ProviderState::Disabled { reason } => {
                obj.insert("reason".to_string(), json!(reason));
            }
            ProviderState::Open => {}
        }
        Value::Object(obj)
    }
}

/// Ordered start-check refusal codes matching `07-quota.md` §8 (checks 1..9).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum StartRefusal {
    Stop,
    Paused,
    NoLease,
    Preflight(PreflightRefusalReason),
    Provider(String),
    Class,
    QuotaUnknown,
    OverPace(String),
    Sessions,
    Disk,
}

impl StartRefusal {
    /// Exact reason code recorded in `start.refused` (`07-quota.md` §8).
    pub fn reason_code(&self) -> String {
        match self {
            Self::Stop => "stop".to_string(),
            Self::Paused => "paused".to_string(),
            Self::NoLease => "no_lease".to_string(),
            Self::Preflight(r) => format!("preflight:{}", r.as_str()),
            Self::Provider(state) => format!("provider:{state}"),
            Self::Class => "class".to_string(),
            Self::QuotaUnknown => "quota_unknown".to_string(),
            Self::OverPace(win) => format!("over_pace:{win}"),
            Self::Sessions => "sessions".to_string(),
            Self::Disk => "disk".to_string(),
        }
    }
}

/// Inputs for ordered pre-start checks 1..9 (`07-quota.md` §8).
#[derive(Debug, Clone)]
pub struct StartCheckInput {
    pub provider: String,
    pub kind: String,
    pub stop_file_present: bool,
    pub paused_or_draining: bool,
    pub lease_expires_at: Option<DateTime<Utc>>,
    pub preflight: PreflightOutcome,
    pub brief_class: Clearance,
    pub vendor_clearance: Clearance,
    pub active_provider_sessions_with_subagents: u32,
    pub active_fleet_legs: u32,
    pub fleet_ceiling: u32,
    pub disk_above_watermark: bool,
}

/// Configuration knobs for `QuotaPacer`.
#[derive(Debug, Clone)]
pub struct QuotaPacerConfig {
    pub reserve_q: f64,
    pub burst_b: f64,
    pub early_leg_cap_points: f64,
    pub early_leg_count_limit: usize,
    pub sample_freshness_secs: i64,
    /// Fixed seed for deterministic reset jitter (`60..=300` seconds).
    pub jitter_seed: u64,
}

impl Default for QuotaPacerConfig {
    fn default() -> Self {
        Self {
            reserve_q: DEFAULT_RESERVE_Q,
            burst_b: DEFAULT_BURST_B,
            early_leg_cap_points: DEFAULT_EARLY_LEG_CAP_POINTS,
            early_leg_count_limit: EARLY_LEG_COUNT_LIMIT,
            sample_freshness_secs: DEFAULT_SAMPLE_FRESHNESS_SECS,
            jitter_seed: 0x5EED_0001,
        }
    }
}

/// Owns quota samples, pacing math (D32), early-leg caps, outside-use tracking,
/// weekly cost-per-point derivation, and the provider failure-class state machine (D33).
#[derive(Debug, Clone)]
pub struct QuotaPacer {
    config: QuotaPacerConfig,
    providers: BTreeMap<String, ProviderRuntime>,
    /// Latest sample per `(provider, window)`.
    latest_samples: BTreeMap<(String, String), WindowSample>,
    /// Historical samples (append-only).
    sample_history: Vec<WindowSample>,
    /// Detected outside-use intervals.
    outside_uses: Vec<OutsideUseRecord>,
    /// Completed leg quota records.
    leg_records: Vec<LegQuotaRecord>,
}

impl QuotaPacer {
    pub fn new(config: QuotaPacerConfig) -> Self {
        Self {
            config,
            providers: BTreeMap::new(),
            latest_samples: BTreeMap::new(),
            sample_history: Vec::new(),
            outside_uses: Vec::new(),
            leg_records: Vec::new(),
        }
    }

    pub fn config(&self) -> &QuotaPacerConfig {
        &self.config
    }

    /// Registers a provider with its expected windows and session ceiling.
    pub fn register_provider(
        &mut self,
        provider: impl Into<String>,
        expected_windows: Vec<String>,
        session_ceiling: u32,
    ) {
        let name = provider.into();
        self.providers.insert(
            name.clone(),
            ProviderRuntime::new(name, expected_windows, session_ceiling),
        );
    }

    pub fn provider(&self, provider: &str) -> Option<&ProviderRuntime> {
        self.providers.get(provider)
    }

    pub fn provider_mut(&mut self, provider: &str) -> Option<&mut ProviderRuntime> {
        self.providers.get_mut(provider)
    }

    pub fn latest_sample(&self, provider: &str, window: &str) -> Option<&WindowSample> {
        self.latest_samples
            .get(&(provider.to_string(), window.to_string()))
    }

    pub fn outside_uses(&self) -> &[OutsideUseRecord] {
        &self.outside_uses
    }

    pub fn leg_records(&self) -> &[LegQuotaRecord] {
        &self.leg_records
    }

    /// Computes deterministic jitter in `[60, 300]` seconds (1 to 5 minutes, `07-quota.md` §5).
    pub fn deterministic_reset_jitter(&self, provider: &str, resets_at: DateTime<Utc>) -> Duration {
        let input = format!(
            "hx-jitter:{}:{}:{}",
            self.config.jitter_seed,
            provider,
            resets_at.timestamp()
        );
        let digest = hx_core::sha256_hex(input.as_bytes());
        let val = u64::from_str_radix(&digest[0..8], 16).unwrap_or(0);
        let secs = 60 + (val % 241) as i64; // 60..=300 seconds
        Duration::seconds(secs)
    }

    /// Records a new quota sample (marking `usable_for_planning` automatically for Claude pre-2027-01-04 UTC)
    /// and detects outside use whenever `used` rises between two samples with no leg in between.
    pub fn record_sample(
        &mut self,
        row: &QuotaProbeRow,
        leg: Option<String>,
        between_legs_idle: bool,
    ) -> (WindowSample, Option<OutsideUseRecord>) {
        let sample = WindowSample::from_probe_row(row, leg);
        let key = (sample.provider.clone(), sample.window.clone());

        let mut detected_outside = None;
        if between_legs_idle {
            if let Some(prev) = self.latest_samples.get(&key) {
                // Only compare within the same window reset cycle.
                let same_cycle = match (prev.resets_at, sample.resets_at) {
                    (Some(a), Some(b)) => (a - b).num_seconds().abs() <= 60,
                    (None, None) => true,
                    _ => false,
                };
                if same_cycle {
                    if let (Some(prev_u), Some(curr_u)) = (prev.used, sample.used) {
                        let delta_points = (curr_u - prev_u) * 100.0;
                        if delta_points > 1e-6 {
                            let rec = OutsideUseRecord {
                                provider: sample.provider.clone(),
                                window: sample.window.clone(),
                                points: delta_points,
                                from_at: prev.observed_at,
                                to_at: sample.observed_at,
                            };
                            self.outside_uses.push(rec.clone());
                            detected_outside = Some(rec);
                        }
                    }
                }
            }
        }

        // Reset consecutive auth probe failure counter on successful probe.
        if let Some(rt) = self.providers.get_mut(&sample.provider) {
            rt.consecutive_auth_probe_failures = 0;
        }

        self.latest_samples.insert(key, sample.clone());
        self.sample_history.push(sample.clone());
        (sample, detected_outside)
    }

    /// Records a probe failure with a sign-in reason. Two consecutive failures trigger `AUTH`
    /// (`06-adapters.md` §2.2).
    pub fn record_auth_probe_failure(
        &mut self,
        provider: &str,
        now: DateTime<Utc>,
    ) -> Option<FailureAction> {
        let count = {
            let rt = self.providers.get_mut(provider)?;
            rt.consecutive_auth_probe_failures += 1;
            rt.consecutive_auth_probe_failures
        };
        if count >= 2 {
            Some(self.handle_end_class(provider, &EndClass::Auth, None, now))
        } else {
            None
        }
    }

    /// Checks whether a sample is fresh for starting a leg (`07-quota.md` §2.2):
    /// taken after the last leg of that provider ended AND within `sample_freshness_secs`.
    pub fn is_sample_fresh(
        &self,
        provider: &str,
        sample: &WindowSample,
        now: DateTime<Utc>,
    ) -> bool {
        let age_secs = (now - sample.observed_at).num_seconds();
        if age_secs < 0 || age_secs > self.config.sample_freshness_secs {
            return false;
        }
        if let Some(rt) = self.providers.get(provider) {
            if let Some(ended_at) = rt.last_leg_ended_at {
                if sample.observed_at < ended_at {
                    return false;
                }
            }
        }
        true
    }

    /// Evaluates the D32 pacing rule across EVERY expected window of `provider`.
    ///
    /// Returns `Ok(results)` if every window has a fresh sample and passes the pacing line,
    /// `Err(StartRefusal::QuotaUnknown)` if any window lacks a fresh/known sample, or
    /// `Err(StartRefusal::OverPace(window))` if any window exceeds the pacing line (also
    /// transitioning the provider to `ProviderState::Paced` with the latest required `wake_at`).
    pub fn check_pace(
        &mut self,
        provider: &str,
        now: DateTime<Utc>,
    ) -> std::result::Result<Vec<WindowPaceResult>, StartRefusal> {
        let expected_windows = match self.providers.get(provider) {
            Some(rt) => rt.expected_windows.clone(),
            None => return Err(StartRefusal::QuotaUnknown),
        };
        if expected_windows.is_empty() {
            return Err(StartRefusal::QuotaUnknown);
        }

        let mut results = Vec::with_capacity(expected_windows.len());
        let mut worst_over: Option<(String, DateTime<Utc>)> = None;

        for win in &expected_windows {
            let Some(sample) = self.latest_sample(provider, win).cloned() else {
                return Err(StartRefusal::QuotaUnknown);
            };
            if !self.is_sample_fresh(provider, &sample, now) {
                return Err(StartRefusal::QuotaUnknown);
            }
            let Some(res) =
                evaluate_window_pace(&sample, now, self.config.reserve_q, self.config.burst_b)
            else {
                return Err(StartRefusal::QuotaUnknown);
            };
            if !res.allowed {
                let wake = res.wake_at.unwrap_or(now);
                match &worst_over {
                    Some((_, prev_wake)) if wake <= *prev_wake => {}
                    _ => worst_over = Some((win.clone(), wake)),
                }
            }
            results.push(res);
        }

        if let Some((over_win, wake_at)) = worst_over {
            let clamped_wake = if wake_at <= now {
                now + Duration::minutes(DEFAULT_THROTTLE_BACKOFF_MINS)
            } else {
                wake_at
            };
            if let Some(rt) = self.providers.get_mut(provider) {
                rt.state = ProviderState::Paced {
                    until: clamped_wake,
                    window: over_win.clone(),
                };
            }
            return Err(StartRefusal::OverPace(over_win));
        }

        Ok(results)
    }

    /// Runs the full ordered start checks 1..9 (`07-quota.md` §8).
    ///
    /// First failing check wins and returns `Err(StartRefusal)`. No process should be spawned
    /// when this returns `Err`.
    pub fn check_can_start(
        &mut self,
        input: &StartCheckInput,
        now: DateTime<Utc>,
    ) -> std::result::Result<(), StartRefusal> {
        // 1. No STOP file; not paused, not draining.
        if input.stop_file_present {
            return Err(StartRefusal::Stop);
        }
        if input.paused_or_draining {
            return Err(StartRefusal::Paused);
        }

        // 2. Live lease.
        match input.lease_expires_at {
            Some(exp) if exp > now => {}
            _ => return Err(StartRefusal::NoLease),
        }

        // 3. Adapter preflight.
        if !input.preflight.ok {
            let reason = input
                .preflight
                .reason
                .unwrap_or(PreflightRefusalReason::Disabled);
            if reason.should_quarantine() {
                self.quarantine_provider(&input.provider, reason.as_str());
            }
            return Err(StartRefusal::Preflight(reason));
        }

        // 4. Provider is open (and kind not held by early-leg cap review).
        let (state_name, is_open, kind_held, session_limit) =
            match self.providers.get(&input.provider) {
                Some(rt) => (
                    rt.state.name().to_string(),
                    matches!(rt.state, ProviderState::Open),
                    rt.held_kinds.contains(&input.kind),
                    rt.session_limit,
                ),
                None => return Err(StartRefusal::Provider("unknown".to_string())),
            };
        if !is_open {
            return Err(StartRefusal::Provider(state_name));
        }
        if kind_held {
            return Err(StartRefusal::Provider(format!("cap_hold:{}", input.kind)));
        }

        // 5. Brief class <= vendor clearance.
        if input.brief_class > input.vendor_clearance {
            return Err(StartRefusal::Class);
        }

        // 6 & 7. Fresh samples exist for every window AND pace rule holds on every window.
        let _ = self.check_pace(&input.provider, now)?;

        // 8. Sessions (subagents included) < session_limit AND fleet < ceiling.
        if input.active_provider_sessions_with_subagents >= session_limit
            || input.active_fleet_legs >= input.fleet_ceiling
        {
            return Err(StartRefusal::Sessions);
        }

        // 9. Disk below watermark.
        if input.disk_above_watermark {
            return Err(StartRefusal::Disk);
        }

        Ok(())
    }

    /// Checks mid-leg whether an in-flight leg has exceeded the early-leg quota-point cap
    /// (`07-quota.md` §4 rule 1). Returns `true` when the runner should stop the leg now.
    pub fn exceeds_early_leg_cap_mid_leg(
        &self,
        provider: &str,
        kind: &str,
        used_before: f64,
        current_used: f64,
    ) -> bool {
        let plannable_count = self.plannable_leg_count(provider, kind);
        if plannable_count >= self.config.early_leg_count_limit {
            return false;
        }
        let points = ((current_used - used_before).max(0.0)) * 100.0;
        points > self.config.early_leg_cap_points + 1e-9
    }

    /// Records a completed leg's quota usage, enforces the first-10-leg cap (`07-quota.md` §4),
    /// and checks the 3x-median jump alert (`07-quota.md` §2.3).
    #[allow(clippy::too_many_arguments)]
    pub fn record_leg_quota_usage(
        &mut self,
        provider: &str,
        kind: &str,
        leg_id: &str,
        window: &str,
        used_before: f64,
        used_after: f64,
        tokens: TokenCounts,
        observed_at: DateTime<Utc>,
    ) -> LegQuotaEvaluation {
        // When a quota window resets mid-leg (`used_after < used_before`) or either reading is
        // non-finite, the delta is unmeasurable; skip recording a spurious 0-point leg into
        // `leg_records` so medians and early-leg counts are never skewed downward.
        if !used_before.is_finite() || !used_after.is_finite() || used_after < used_before {
            if let Some(rt) = self.providers.get_mut(provider) {
                rt.last_leg_ended_at = Some(observed_at);
            }
            return LegQuotaEvaluation {
                points: 0.0,
                usable_for_planning: false,
                early_leg_cap_applied: false,
                over_early_cap: false,
                jump_alert: false,
                median_points: self.median_points_for_kind(provider, kind),
                alert: None,
            };
        }

        let points = (used_after - used_before) * 100.0;
        let usable_for_planning = is_sample_plannable(provider, observed_at);

        let existing_plannable_count = self.plannable_leg_count(provider, kind);
        let early_leg_cap_applied = existing_plannable_count < self.config.early_leg_count_limit;
        let over_early_cap =
            early_leg_cap_applied && points > self.config.early_leg_cap_points + 1e-9;

        let median_points = self.median_points_for_kind(provider, kind);
        let jump_alert = usable_for_planning
            && median_points
                .is_some_and(|med| med > 0.0 && points > med * JUMP_ALERT_MEDIAN_MULTIPLIER);

        if let Some(rt) = self.providers.get_mut(provider) {
            rt.last_leg_ended_at = Some(observed_at);
            if over_early_cap {
                rt.held_kinds.insert(kind.to_string());
            }
        }

        self.leg_records.push(LegQuotaRecord {
            provider: provider.to_string(),
            kind: kind.to_string(),
            leg_id: leg_id.to_string(),
            window: window.to_string(),
            points,
            tokens,
            usable_for_planning,
            recorded_at: observed_at,
        });

        let alert = if over_early_cap {
            Some(AdapterAlert {
                code: "early_leg_cap_exceeded".to_string(),
                message: format!(
                    "provider={provider} kind={kind} spent {points:.2} quota points (cap {:.2}); kind held pending owner review",
                    self.config.early_leg_cap_points
                ),
            })
        } else if jump_alert {
            Some(AdapterAlert {
                code: "quota_jump_detected".to_string(),
                message: format!(
                    "provider={provider} kind={kind} spent {points:.2} quota points (> 3x median {:.2})",
                    median_points.unwrap_or(0.0)
                ),
            })
        } else {
            None
        };

        LegQuotaEvaluation {
            points,
            usable_for_planning,
            early_leg_cap_applied,
            over_early_cap,
            jump_alert,
            median_points,
            alert,
        }
    }

    /// Releases an early-leg cap hold after owner review.
    pub fn clear_kind_hold(&mut self, provider: &str, kind: &str) {
        if let Some(rt) = self.providers.get_mut(provider) {
            rt.held_kinds.remove(kind);
        }
    }

    /// Count of plannable completed legs for `(provider, kind)`.
    /// Claude legs before `2027-01-04T00:00:00Z` do NOT count towards the ten (`07-quota.md` §4).
    pub fn plannable_leg_count(&self, provider: &str, kind: &str) -> usize {
        self.leg_records
            .iter()
            .filter(|r| r.usable_for_planning && r.provider == provider && r.kind == kind)
            .count()
    }

    /// Median quota points per leg for `(provider, kind)` over plannable legs only.
    pub fn median_points_for_kind(&self, provider: &str, kind: &str) -> Option<f64> {
        let mut pts: Vec<f64> = self
            .leg_records
            .iter()
            .filter(|r| r.usable_for_planning && r.provider == provider && r.kind == kind)
            .map(|r| r.points)
            .collect();
        if pts.is_empty() {
            return None;
        }
        pts.sort_by(|a, b| a.total_cmp(b));
        let mid = pts.len() / 2;
        if pts.len() % 2 == 1 {
            Some(pts[mid])
        } else {
            Some((pts[mid - 1] + pts[mid]) / 2.0)
        }
    }

    /// Derives the weekly token cost per quota point for `provider` on `window` since `since`
    /// (`07-quota.md` §2.3). Excludes all `usable_for_planning == false` legs.
    pub fn cost_per_point(
        &self,
        provider: &str,
        window: &str,
        since: DateTime<Utc>,
    ) -> Option<CostPerPoint> {
        let mut total_points = 0.0;
        let mut total_tokens = TokenCounts::default();
        let mut leg_count = 0usize;

        for rec in &self.leg_records {
            if rec.usable_for_planning
                && rec.provider == provider
                && rec.window == window
                && rec.recorded_at >= since
            {
                total_points += rec.points;
                total_tokens.add_assign(&rec.tokens);
                leg_count += 1;
            }
        }

        if total_points <= 0.0 || leg_count == 0 {
            return None;
        }

        Some(CostPerPoint {
            provider: provider.to_string(),
            window: window.to_string(),
            total_points,
            leg_count,
            input_per_point: total_tokens.input.unwrap_or(0) as f64 / total_points,
            cached_input_per_point: total_tokens.cached_input.unwrap_or(0) as f64 / total_points,
            output_per_point: total_tokens.output.unwrap_or(0) as f64 / total_points,
            reasoning_per_point: total_tokens.reasoning.unwrap_or(0) as f64 / total_points,
        })
    }

    /// Records a single inline `limit` event with `what: throttle` during a session.
    /// Three such events within 10 minutes constitute a throttle burst (`07-quota.md` §5).
    pub fn record_throttle_limit_event(
        &mut self,
        provider: &str,
        now: DateTime<Utc>,
    ) -> Option<FailureAction> {
        let burst_triggered = {
            let rt = self.providers.get_mut(provider)?;
            let cutoff = now - Duration::seconds(THROTTLE_BURST_WINDOW_SECS);
            rt.recent_throttle_events
                .retain(|t| *t >= cutoff && *t <= now);
            rt.recent_throttle_events.push(now);
            rt.recent_throttle_events.len() >= 3
        };
        if burst_triggered {
            if let Some(rt) = self.providers.get_mut(provider) {
                rt.recent_throttle_events.clear();
            }
            Some(self.handle_end_class(provider, &EndClass::Throttle, None, now))
        } else {
            None
        }
    }

    /// Quarantines a provider (e.g. on `DENIED`, `tool_version_changed`, or failed `hx doctor`).
    pub fn quarantine_provider(&mut self, provider: &str, reason: &str) -> Option<Value> {
        let rt = self.providers.get_mut(provider)?;
        rt.state = ProviderState::Quarantined {
            reason: reason.to_string(),
        };
        Some(rt.to_provider_changed_event())
    }

    /// Clears quarantine or disabled state after `hx doctor` passes, then transitions to `Open`
    /// or `Paced` based on fresh probe samples (`07-quota.md` §6).
    pub fn clear_after_doctor_and_probe(
        &mut self,
        provider: &str,
        fresh_samples: &[QuotaProbeRow],
        now: DateTime<Utc>,
    ) -> Option<ProviderState> {
        for row in fresh_samples {
            self.record_sample(row, None, false);
        }
        {
            let rt = self.providers.get_mut(provider)?;
            rt.state = ProviderState::Open;
            rt.unknown_quota_streak = 0;
            rt.consecutive_auth_probe_failures = 0;
        }
        let _ = self.check_pace(provider, now);
        self.providers.get(provider).map(|rt| rt.state.clone())
    }

    /// Applies the M1-07 failure-class transition table (`07-quota.md` §5 & §6).
    ///
    /// `probe_on_unknown_quota` is an optional fresh probe taken when `EndClass::Quota(None)`
    /// occurs; if it yields a known `resets_at`, the provider closes until reset + jitter,
    /// otherwise backs off 30m -> 60m -> 120m (alerting at 3rd wait).
    pub fn handle_end_class(
        &mut self,
        provider: &str,
        end_class: &EndClass,
        probe_on_unknown_quota: Option<&[QuotaProbeRow]>,
        now: DateTime<Utc>,
    ) -> FailureAction {
        self.apply_end_class_inner(provider, end_class, probe_on_unknown_quota, now, true)
    }

    fn apply_end_class_inner(
        &mut self,
        provider: &str,
        end_class: &EndClass,
        probe_on_unknown_quota: Option<&[QuotaProbeRow]>,
        now: DateTime<Utc>,
        update_last_leg_ended_at: bool,
    ) -> FailureAction {
        let prev_state = self
            .providers
            .get(provider)
            .map(|r| r.state.clone())
            .unwrap_or(ProviderState::Open);

        if update_last_leg_ended_at {
            if let Some(rt) = self.providers.get_mut(provider) {
                rt.last_leg_ended_at = Some(now);
            }
        }

        let mut alert: Option<AdapterAlert> = None;
        let question_action: QuestionAction;
        let counts_as_question_failure: bool;
        let never_resend_immediately: bool;

        match end_class {
            EndClass::Ok => {
                question_action = QuestionAction::CloseOrContinue;
                counts_as_question_failure = false;
                never_resend_immediately = false;
            }

            EndClass::Quota(maybe_reset) => {
                // If reset time is unknown, check whether a fresh probe provides one.
                let resolved_reset = (*maybe_reset).or_else(|| {
                    probe_on_unknown_quota.and_then(|rows| {
                        rows.iter()
                            .filter(|r| {
                                r.used_fraction
                                    .is_none_or(|u| u >= EXHAUSTED_USED_THRESHOLD)
                            })
                            .find_map(|r| r.resets_at)
                            .or_else(|| rows.iter().find_map(|r| r.resets_at))
                    })
                });

                // Only accept `resets_at + jitter` when it lies strictly in the future; if the
                // vendor reports a stale reset timestamp (`resets_at + jitter <= now`), fall back
                // to unknown-quota backoff so the provider never enters an infinite hot probe loop.
                let future_until = resolved_reset.and_then(|resets_at| {
                    let jitter = self.deterministic_reset_jitter(provider, resets_at);
                    let until = resets_at + jitter;
                    (until > now).then_some(until)
                });

                if let Some(until) = future_until {
                    if let Some(rt) = self.providers.get_mut(provider) {
                        rt.unknown_quota_streak = 0;
                        rt.state = ProviderState::Closed {
                            until,
                            reason: CloseReason::Quota,
                        };
                    }
                } else {
                    let streak = if let Some(rt) = self.providers.get_mut(provider) {
                        rt.unknown_quota_streak += 1;
                        let shift = (rt.unknown_quota_streak - 1).min(4);
                        let mins = DEFAULT_UNKNOWN_QUOTA_BACKOFF_MINS * (1_i64 << shift);
                        let until = now + Duration::minutes(mins);
                        rt.state = ProviderState::Closed {
                            until,
                            reason: CloseReason::Quota,
                        };
                        rt.unknown_quota_streak
                    } else {
                        1
                    };
                    // `07-quota.md` §11: alert goes out at the third wait (30m -> 60m -> 120m).
                    if streak >= 3 {
                        alert = Some(AdapterAlert {
                            code: "quota_unknown_persistent".to_string(),
                            message: format!(
                                "provider={provider} hit {streak} consecutive unknown-reset quota waits"
                            ),
                        });
                    }
                }

                // Also alert if ALL configured providers are now waiting (`07-quota.md` §6).
                if alert.is_none() {
                    if let Some(earliest) = self.earliest_wake_if_all_waiting() {
                        alert = Some(AdapterAlert {
                            code: "all_providers_waiting".to_string(),
                            message: format!(
                                "all providers waiting; earliest wake at {}",
                                earliest.to_rfc3339()
                            ),
                        });
                    }
                }

                question_action = QuestionAction::MoveOrWait;
                counts_as_question_failure = false;
                never_resend_immediately = true;
            }

            EndClass::Throttle => {
                let streak = if let Some(rt) = self.providers.get_mut(provider) {
                    // Guard against backward clock jumps (`elapsed < 0` must not escalate).
                    let within_hour = rt.last_throttle_at.is_some_and(|last| {
                        let elapsed = (now - last).num_seconds();
                        (0..=THROTTLE_ESCALATION_WINDOW_SECS).contains(&elapsed)
                    });
                    if within_hour {
                        rt.throttle_streak += 1;
                    } else {
                        rt.throttle_streak = 1;
                    }
                    rt.last_throttle_at = Some(now);

                    let shift = (rt.throttle_streak - 1).min(3);
                    let backoff_mins = (DEFAULT_THROTTLE_BACKOFF_MINS * (1_i64 << shift))
                        .min(DEFAULT_THROTTLE_MAX_BACKOFF_MINS);
                    rt.session_limit = (rt.session_limit / 2).max(1);
                    rt.state = ProviderState::Closed {
                        until: now + Duration::minutes(backoff_mins),
                        reason: CloseReason::Throttle,
                    };
                    rt.throttle_streak
                } else {
                    1
                };

                if streak >= 3 {
                    alert = Some(AdapterAlert {
                        code: "throttle_persistent".to_string(),
                        message: format!(
                            "provider={provider} experienced {streak} throttles within an hour"
                        ),
                    });
                }

                question_action = QuestionAction::MoveOrWait;
                counts_as_question_failure = false;
                never_resend_immediately = true;
            }

            EndClass::Context => {
                // Provider state unchanged; fresh leg from files with a smaller brief.
                question_action = QuestionAction::FreshSmallerBrief;
                counts_as_question_failure = false;
                never_resend_immediately = false;
            }

            EndClass::Auth => {
                if let Some(rt) = self.providers.get_mut(provider) {
                    rt.state = ProviderState::Disabled {
                        reason: "AUTH".to_string(),
                    };
                }
                alert = Some(AdapterAlert {
                    code: "auth_lost".to_string(),
                    message: format!(
                        "provider={provider} sign-in lost; provider disabled (no automated sign-in attempted)"
                    ),
                });
                question_action = QuestionAction::MoveOrWait;
                counts_as_question_failure = false;
                never_resend_immediately = true;
            }

            EndClass::Denied => {
                if let Some(rt) = self.providers.get_mut(provider) {
                    rt.state = ProviderState::Quarantined {
                        reason: "DENIED".to_string(),
                    };
                }
                alert = Some(AdapterAlert {
                    code: "adapter_quarantined".to_string(),
                    message: format!(
                        "provider={provider} tool call denied; adapter quarantined until hx doctor passes"
                    ),
                });
                question_action = QuestionAction::MoveOrWait;
                counts_as_question_failure = false;
                never_resend_immediately = true;
            }

            EndClass::Refused => {
                alert = Some(AdapterAlert {
                    code: "model_refused".to_string(),
                    message: format!(
                        "provider={provider} model safeguards refused question; blocked for owner review"
                    ),
                });
                question_action = QuestionAction::BlockForOwner;
                counts_as_question_failure = false;
                never_resend_immediately = true;
            }

            EndClass::Hung => {
                question_action = QuestionAction::SnapshotAndRequeueOnce;
                counts_as_question_failure = false;
                never_resend_immediately = false;
            }

            EndClass::NoArtifact => {
                question_action = QuestionAction::OneContinuationThenRequeue;
                counts_as_question_failure = false;
                never_resend_immediately = false;
            }

            EndClass::Error => {
                question_action = QuestionAction::RecordFailureAndRequeueOrStop;
                counts_as_question_failure = true;
                never_resend_immediately = false;
            }
        }

        let (new_state, session_limit, provider_event) = match self.providers.get(provider) {
            Some(rt) => (
                rt.state.clone(),
                rt.session_limit,
                Some(rt.to_provider_changed_event()),
            ),
            None => (prev_state.clone(), 1, None),
        };
        let state_changed = new_state != prev_state;

        FailureAction {
            provider: provider.to_string(),
            provider_state: new_state,
            session_limit,
            state_changed,
            provider_event: if state_changed { provider_event } else { None },
            question_action,
            counts_as_question_failure,
            never_resend_immediately,
            alert,
        }
    }

    /// Attempts to wake a `Closed` or `Paced` provider once `now >= until`, returning the full
    /// `WakeOutcome` including any state-change event and alerts (e.g. `quota_unknown_persistent`
    /// at the 3rd unknown-quota wait).
    ///
    /// Per `07-quota.md` §6: "Waking always starts with a probe."
    /// - Never clobbers `last_leg_ended_at` on wake probes.
    /// - Always clamps re-closed `until >= now + backoff` to prevent hot probe spin loops when
    ///   `resets_at + jitter <= now` or `check_pace` returns `QuotaUnknown`.
    pub fn try_wake_with_outcome(
        &mut self,
        provider: &str,
        fresh_samples: &[QuotaProbeRow],
        now: DateTime<Utc>,
    ) -> Option<WakeOutcome> {
        let current_state = self.providers.get(provider)?.state.clone();
        let (until, close_reason) = match &current_state {
            ProviderState::Closed { until, reason } => (*until, Some(*reason)),
            ProviderState::Paced { until, .. } => (*until, None),
            _ => {
                return Some(WakeOutcome {
                    provider: provider.to_string(),
                    previous_state: current_state.clone(),
                    state: current_state,
                    state_changed: false,
                    provider_event: None,
                    alert: None,
                });
            }
        };

        if now < until {
            return Some(WakeOutcome {
                provider: provider.to_string(),
                previous_state: current_state.clone(),
                state: current_state,
                state_changed: false,
                provider_event: None,
                alert: None,
            });
        }

        // Record all fresh probe samples first.
        for row in fresh_samples {
            self.record_sample(row, None, true);
        }

        // Check if still at plan limit.
        let still_exhausted = fresh_samples.iter().find(|r| {
            r.used_fraction
                .is_some_and(|u| u >= EXHAUSTED_USED_THRESHOLD)
        });
        if let Some(exhausted) = still_exhausted {
            let action = self.apply_end_class_inner(
                provider,
                &EndClass::Quota(exhausted.resets_at),
                Some(fresh_samples),
                now,
                false,
            );
            return Some(WakeOutcome {
                provider: provider.to_string(),
                previous_state: current_state,
                state: action.provider_state,
                state_changed: action.state_changed,
                provider_event: action.provider_event,
                alert: action.alert,
            });
        }

        if close_reason == Some(CloseReason::Quota)
            && (fresh_samples.is_empty() || fresh_samples.iter().any(|r| r.used_fraction.is_none()))
        {
            // Still unknown after probe -> double the unknown-quota wait (30 -> 60 -> 120m)
            // and propagate the 3rd-wait `quota_unknown_persistent` alert.
            let action = self.apply_end_class_inner(
                provider,
                &EndClass::Quota(None),
                Some(fresh_samples),
                now,
                false,
            );
            return Some(WakeOutcome {
                provider: provider.to_string(),
                previous_state: current_state,
                state: action.provider_state,
                state_changed: action.state_changed,
                provider_event: action.provider_event,
                alert: action.alert,
            });
        }

        // Temporarily mark open and run pacing check across all windows.
        if let Some(rt) = self.providers.get_mut(provider) {
            rt.state = ProviderState::Open;
        }
        match self.check_pace(provider, now) {
            Ok(_) => {
                if let Some(rt) = self.providers.get_mut(provider) {
                    rt.unknown_quota_streak = 0;
                }
                let rt = self.providers.get(provider)?;
                let state_changed = rt.state != current_state;
                let provider_event = state_changed.then(|| rt.to_provider_changed_event());
                Some(WakeOutcome {
                    provider: provider.to_string(),
                    previous_state: current_state,
                    state: rt.state.clone(),
                    state_changed,
                    provider_event,
                    alert: None,
                })
            }
            Err(StartRefusal::OverPace(_)) => {
                if let Some(rt) = self.providers.get_mut(provider) {
                    rt.unknown_quota_streak = 0;
                }
                let rt = self.providers.get(provider)?;
                let state_changed = rt.state != current_state;
                let provider_event = state_changed.then(|| rt.to_provider_changed_event());
                Some(WakeOutcome {
                    provider: provider.to_string(),
                    previous_state: current_state,
                    state: rt.state.clone(),
                    state_changed,
                    provider_event,
                    alert: None,
                })
            }
            Err(_) => {
                // Missing expected window sample, stale sample, or expired `resets_at <= now`:
                // re-close with strictly future backoff (`until >= now + backoff`) instead of
                // restoring an expired `until <= now` that would hot-spin probes.
                if let Some(rt) = self.providers.get_mut(provider) {
                    rt.state = current_state.clone();
                }
                let action =
                    self.apply_end_class_inner(provider, &EndClass::Quota(None), None, now, false);
                Some(WakeOutcome {
                    provider: provider.to_string(),
                    previous_state: current_state,
                    state: action.provider_state,
                    state_changed: action.state_changed,
                    provider_event: action.provider_event,
                    alert: action.alert,
                })
            }
        }
    }

    /// Attempts to wake a `Closed` or `Paced` provider once `now >= until`.
    ///
    /// Backward-compatible wrapper around `try_wake_with_outcome()` returning the resulting
    /// `ProviderState`. Callers needing alerts/events should call `try_wake_with_outcome()`.
    pub fn try_wake(
        &mut self,
        provider: &str,
        fresh_samples: &[QuotaProbeRow],
        now: DateTime<Utc>,
    ) -> Option<ProviderState> {
        self.try_wake_with_outcome(provider, fresh_samples, now)
            .map(|o| o.state)
    }

    /// Raises `session_limit` by 1 (up to `session_ceiling`) if no throttle occurred in 24 hours
    /// (`07-quota.md` §6).
    ///
    /// Tracks `last_session_recovery_at` separately from `last_throttle_at` so day-0 anchors
    /// without prematurely bumping `1 -> 2`, and a throttle shortly after recovery does not
    /// falsely escalate `throttle_streak`.
    pub fn maybe_recover_session_limit(
        &mut self,
        provider: &str,
        now: DateTime<Utc>,
    ) -> Option<u32> {
        let rt = self.providers.get_mut(provider)?;
        if rt.session_limit >= rt.session_ceiling {
            return Some(rt.session_limit);
        }
        let baseline = match (rt.last_throttle_at, rt.last_session_recovery_at) {
            (Some(a), Some(b)) => Some(a.max(b)),
            (Some(a), None) => Some(a),
            (None, Some(b)) => Some(b),
            (None, None) => None,
        };
        match baseline {
            None => {
                // Anchor day-0 clean period start; require a full 24h clean window before bumping.
                rt.last_session_recovery_at = Some(now);
            }
            Some(anchor) => {
                if (now - anchor).num_seconds() >= THROTTLE_RECOVERY_SECS {
                    rt.session_limit = (rt.session_limit + 1).min(rt.session_ceiling);
                    rt.last_session_recovery_at = Some(now);
                }
            }
        }
        Some(rt.session_limit)
    }

    /// Returns `Some(earliest_until)` if EVERY registered provider is non-`Open` and at least one
    /// has a scheduled wake timestamp (`07-quota.md` §6: supervisor sleeps to earliest wake while
    /// the bench runs queued confirmations).
    pub fn earliest_wake_if_all_waiting(&self) -> Option<DateTime<Utc>> {
        if self.providers.is_empty() {
            return None;
        }
        if self
            .providers
            .values()
            .any(|rt| matches!(rt.state, ProviderState::Open))
        {
            return None;
        }
        self.providers
            .values()
            .filter_map(|rt| rt.state.until())
            .min()
    }
}
