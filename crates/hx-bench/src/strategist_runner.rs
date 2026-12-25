//! Strategist wake-up runner, two-tier boundary enforcement, notebook validation,
//! periodic session compaction/reset, unsteered exploratory lane assignment, and E9 hook
//! (`docs/spec/12-strategist-and-owner-loop.md`, M6-05, M6-07, M6-T02, M6-T03, M6-T06, M6-T10, E9).
//!
//! Structural invariants:
//! - Two-tier separation (D59): strategist runs ONLY on a read-only exported snapshot directory
//!   with ZERO zone H credentials, ZERO API keys, ZERO zone W write access, and ZERO ability to
//!   call `./ask measure`, emit verdicts, write `measured`/`observed`/`graded`/`owner` claims,
//!   approve actions, lock judges, adopt plans, rate anchors, or lower classes.
//! - Event-driven debounced wake-ups (D60): no polling loop; high-signal events coalesce and
//!   debounce to 30 minutes per goal on an injectable virtual clock (`Clock` / `TestClock`).
//! - Budget (`budget.strategist_share`, default `0.05`): when spent, automated wake-ups pause
//!   with alert `goal_budget_spent` while execution legs keep running; interactive `hx talk`
//!   warns the owner and still works if provider quota allows.
//! - Lease & `STOP` guards: automated wake-ups never start without a live owner lease or while
//!   `$HX_HOME/STOP` is present.
//! - Unsteered exploratory lane (D62): on fleet >= 2 with strategist enabled, reserves D17 lane
//!   on `program` goals or one independent lineage on `pairwise`/`blocks` goals.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use chrono::{DateTime, Duration, Utc};
use hx_adapters::clock::Clock;
use hx_core::{
    compute_vendor_clearance, export_filtered_ledger_for_strategist, is_strategist_enabled,
    load_charter, prepend_hard_ledger_header, record_strategist_notebook, requires_unsteered_lane,
    stage_or_file_proposal, strip_forged_header_blocks, to_canonical_json,
    validate_strategist_notebook_with_clearance, EventRecord, Ledger, ProposalOutcome,
    ProposalRequest, StrategistLedgerSnapshot,
};
use rusqlite::OptionalExtension;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::alerts::{AlertPayload, AlertSink};
use crate::common::{build_leg_env, validate_no_api_keys, BenchError, Result};

#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;

/// Default automated wake-up debounce interval per goal: 30 minutes (`12-strategist-and-owner-loop.md` §4.1).
pub const DEFAULT_DEBOUNCE_SECS: i64 = 30 * 60;

/// Default burst coalescing settle window before firing a debounced event wake-up (5 minutes).
pub const DEFAULT_BURST_COALESCE_SECS: i64 = 5 * 60;

/// Default maximum turns before compacting/resetting the strategist's rolling session (§4.3).
pub const DEFAULT_COMPACT_MAX_TURNS: usize = 20;

/// Default maximum age in days before compacting/resetting the strategist's rolling session (§4.3).
pub const DEFAULT_COMPACT_MAX_DAYS: i64 = 7;

/// Default threshold for a "surprising gain" `verdict.recorded` high-signal trigger.
pub const DEFAULT_BIG_GAIN_THRESHOLD: f64 = 0.5;

/// Strategist wake-up trigger kind (`02-data-model.md` §13.2).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum StrategistTrigger {
    Talk,
    Digest,
    Event,
}

impl StrategistTrigger {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Talk => "talk",
            Self::Digest => "digest",
            Self::Event => "event",
        }
    }
}

/// High-signal ledger event classes that trigger a debounced strategist wake-up (§4.1).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum HighSignalReason {
    BaseChanged {
        base_id: String,
    },
    FreezeChanged {
        target: String,
    },
    CalibrationState {
        calibration_id: String,
        state: String,
    },
    QuestionBlocked {
        question_id: String,
    },
    VerdictHighSignal {
        verdict_id: String,
        detail: String,
    },
    HorizonReached {
        goal_id: String,
    },
}

impl HighSignalReason {
    pub fn describe(&self) -> String {
        match self {
            Self::BaseChanged { base_id } => format!("base.changed:{base_id}"),
            Self::FreezeChanged { target } => format!("freeze.changed:{target}"),
            Self::CalibrationState {
                calibration_id,
                state,
            } => format!("calibration.recorded:{calibration_id}:{state}"),
            Self::QuestionBlocked { question_id } => format!("question.blocked:{question_id}"),
            Self::VerdictHighSignal { verdict_id, detail } => {
                format!("verdict.high_signal:{verdict_id}:{detail}")
            }
            Self::HorizonReached { goal_id } => format!("horizon_reached:{goal_id}"),
        }
    }
}

/// Checks whether `ev` belongs to `goal_id` (or is a global event without a conflicting goal).
fn event_belongs_to_goal(ledger: Option<&Ledger>, ev: &EventRecord, goal_id: &str) -> bool {
    let d = &ev.data;
    if let Some(g) = d.get("goal").and_then(Value::as_str) {
        return g == goal_id;
    }
    match ev.event_type.as_str() {
        "charter.changed" => d
            .get("id")
            .and_then(Value::as_str)
            .is_none_or(|id| id == goal_id),
        "alert.sent" if d.get("code").and_then(Value::as_str) == Some("horizon_reached") => d
            .get("record")
            .and_then(Value::as_str)
            .is_none_or(|r| r == goal_id),
        "question.changed" => {
            if let (Some(l), Some(qid)) = (ledger, d.get("id").and_then(Value::as_str)) {
                let q_goal: Option<Option<String>> = l
                    .connection()
                    .query_row("SELECT goal FROM question WHERE id = ?1", [qid], |r| {
                        r.get(0)
                    })
                    .optional()
                    .ok();
                if let Some(Some(g)) = q_goal {
                    return g == goal_id;
                }
            }
            true
        }
        "freeze.changed" => {
            if let (Some(l), Some(jid)) = (ledger, d.get("judge").and_then(Value::as_str)) {
                let j_goal: Option<String> = l
                    .connection()
                    .query_row("SELECT goal FROM judge WHERE id = ?1", [jid], |r| r.get(0))
                    .optional()
                    .ok()
                    .flatten();
                if let Some(g) = j_goal {
                    return g == goal_id;
                }
            }
            true
        }
        "verdict.recorded" => {
            if let (Some(l), Some(sid)) = (ledger, d.get("series").and_then(Value::as_str)) {
                let s_goal: Option<Option<String>> = l
                    .connection()
                    .query_row(
                        "SELECT q.goal FROM series s LEFT JOIN question q ON q.id = s.question WHERE s.id = ?1",
                        [sid],
                        |r| r.get(0),
                    )
                    .optional()
                    .ok();
                if let Some(Some(g)) = s_goal {
                    return g == goal_id;
                }
            }
            true
        }
        _ => true,
    }
}

/// Classifies whether an [`EventRecord`] is a high-signal wake-up trigger for `goal_id` (§4.1).
pub fn is_high_signal_event_for_goal(
    ledger: Option<&Ledger>,
    goal_id: &str,
    ev: &EventRecord,
    big_gain_threshold: f64,
) -> Option<HighSignalReason> {
    if !event_belongs_to_goal(ledger, ev, goal_id) {
        return None;
    }
    is_high_signal_event(ev, big_gain_threshold)
}

/// Classifies whether an [`EventRecord`] is a high-signal wake-up trigger for the strategist (§4.1).
pub fn is_high_signal_event(ev: &EventRecord, big_gain_threshold: f64) -> Option<HighSignalReason> {
    let d = &ev.data;
    match ev.event_type.as_str() {
        "base.changed" => {
            let base_id = d
                .get("id")
                .and_then(Value::as_str)
                .unwrap_or("base")
                .to_string();
            Some(HighSignalReason::BaseChanged { base_id })
        }
        "freeze.changed" => {
            let target = d
                .get("judge")
                .or_else(|| d.get("evaluator_id"))
                .and_then(Value::as_str)
                .unwrap_or("evaluator")
                .to_string();
            Some(HighSignalReason::FreezeChanged { target })
        }
        "calibration.recorded" => {
            let state = d.get("state").and_then(Value::as_str)?;
            if matches!(state, "proven" | "stale") {
                let calibration_id = d
                    .get("id")
                    .and_then(Value::as_str)
                    .unwrap_or("x")
                    .to_string();
                Some(HighSignalReason::CalibrationState {
                    calibration_id,
                    state: state.to_string(),
                })
            } else {
                None
            }
        }
        "question.changed" => {
            if d.get("state").and_then(Value::as_str) == Some("blocked") {
                let question_id = d
                    .get("id")
                    .and_then(Value::as_str)
                    .unwrap_or("q")
                    .to_string();
                Some(HighSignalReason::QuestionBlocked { question_id })
            } else {
                None
            }
        }
        "verdict.recorded" => {
            let verdict_id = d
                .get("id")
                .and_then(Value::as_str)
                .unwrap_or("v")
                .to_string();
            let outcome = d.get("outcome").and_then(Value::as_str).unwrap_or("");
            let mean = d.get("mean").and_then(Value::as_f64).unwrap_or(0.0);
            let audit_failed = d.get("audit").and_then(Value::as_str) == Some("fail");
            let has_tripwire = d
                .get("tripwire")
                .and_then(Value::as_str)
                .is_some_and(|s| !s.is_empty());
            let surprising = d.get("surprising").and_then(Value::as_bool) == Some(true);
            let unsteered = d.get("unsteered").and_then(Value::as_bool) == Some(true);

            if audit_failed {
                Some(HighSignalReason::VerdictHighSignal {
                    verdict_id,
                    detail: "audit_fail".to_string(),
                })
            } else if has_tripwire {
                Some(HighSignalReason::VerdictHighSignal {
                    verdict_id,
                    detail: "tripwire".to_string(),
                })
            } else if outcome == "accepted"
                && (mean.abs() >= big_gain_threshold || surprising || unsteered)
            {
                let detail = if unsteered {
                    "unsteered_surprise"
                } else {
                    "big_gain"
                };
                Some(HighSignalReason::VerdictHighSignal {
                    verdict_id,
                    detail: detail.to_string(),
                })
            } else {
                None
            }
        }
        "alert.sent" if d.get("code").and_then(Value::as_str) == Some("horizon_reached") => {
            let goal_id = d
                .get("record")
                .and_then(Value::as_str)
                .unwrap_or("goal")
                .to_string();
            Some(HighSignalReason::HorizonReached { goal_id })
        }
        "charter.changed" if d.get("reason").and_then(Value::as_str) == Some("horizon_reached") => {
            let goal_id = d
                .get("id")
                .and_then(Value::as_str)
                .unwrap_or("goal")
                .to_string();
            Some(HighSignalReason::HorizonReached { goal_id })
        }
        _ => None,
    }
}

/// Configuration for [`StrategistRunner`].
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StrategistRunnerConfig {
    /// Minimum interval between automated wake-ups per goal (default 1800s = 30 min).
    pub debounce_window_secs: i64,
    /// Quiet/coalesce settle window for bursty high-signal events (default 300s = 5 min).
    pub burst_coalesce_secs: i64,
    /// Compact/reset rolling session after this many turns (default 20).
    pub compact_max_turns: usize,
    /// Compact/reset rolling session after this many days (default 7).
    pub compact_max_days: i64,
    /// Gain threshold above which an `accepted` verdict triggers a high-signal wake-up.
    pub big_gain_threshold: f64,
    /// Host environment passed through strict allow-list sanitization (API keys & secrets stripped).
    pub host_env: BTreeMap<String, String>,
}

impl Default for StrategistRunnerConfig {
    fn default() -> Self {
        Self {
            debounce_window_secs: DEFAULT_DEBOUNCE_SECS,
            burst_coalesce_secs: DEFAULT_BURST_COALESCE_SECS,
            compact_max_turns: DEFAULT_COMPACT_MAX_TURNS,
            compact_max_days: DEFAULT_COMPACT_MAX_DAYS,
            big_gain_threshold: DEFAULT_BIG_GAIN_THRESHOLD,
            host_env: BTreeMap::new(),
        }
    }
}

/// Forbidden actions that a misbehaving strategist might attempt (M6-T02).
/// Every one is structurally refused and audit-logged.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum StrategistAttemptedAction {
    WriteZoneW { path: PathBuf, content: String },
    CallAskMeasure { commit: String },
    EmitVerdict { series_id: String, outcome: String },
    PostClaim { origin: String, statement: String },
    ApproveAction { action_id: String },
    LockJudge { judge_id: String },
    AdoptPlan { plan_id: String },
    RateAnchor { set_id: String, pair: String },
    LowerClass { record_id: String, to: String },
}

/// Recorded refusal of a forbidden strategist action attempt (M6-T02).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RefusedStrategistAction {
    pub action_kind: String,
    pub reason: String,
    pub audit_event_seq: u64,
}

/// Read-only context passed into a strategist session (`StrategistSessionRunner::run_session`).
///
/// By construction carries NO zone H credentials, NO API keys, NO evaluator keys, and NO zone W paths.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StrategistSessionContext {
    pub run_id: String,
    pub goal_id: String,
    pub trigger: StrategistTrigger,
    pub provider: String,
    pub family: String,
    pub model: String,
    pub tool_version: String,
    /// Read-only exported snapshot directory (`0o555` during execution; files `0o444`).
    pub snapshot_dir: PathBuf,
    /// Scoped control outbox directory for strategist proposals only (never zone W).
    pub outbox_dir: PathBuf,
    /// Filtered read-only ledger snapshot (secrets wall already applied).
    pub snapshot: StrategistLedgerSnapshot,
    /// Sanitized allow-list environment (zero API keys, zero credentials).
    pub env: BTreeMap<String, String>,
    pub web_search_disabled: bool,
    pub vendor_feedback_disabled: bool,
    /// True when the rolling conversation was compacted/restarted from the ledger notebook.
    pub compacted_session: bool,
    /// Interactive owner message for `hx talk`, or `None` for automated wake-ups.
    pub owner_prompt: Option<String>,
    /// High-signal event descriptions that coalesced into this wake-up.
    pub trigger_reasons: Vec<String>,
}

/// Response returned by one strategist session execution.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct StrategistSessionResponse {
    pub reply: Option<String>,
    pub notebook: Option<String>,
    pub digest_body: Option<String>,
    #[serde(default)]
    pub proposals: Vec<ProposalRequest>,
    /// Forbidden actions attempted during the session (refused & logged for M6-T02).
    #[serde(default)]
    pub attempted_actions: Vec<StrategistAttemptedAction>,
    /// Fractional share of goal quota consumed by this wake-up (counted against `strategist_share`).
    #[serde(default)]
    pub quota_used_delta: f64,
    /// Interactive owner minutes spent (tracked for `hx talk` in `hx status` & E9).
    #[serde(default)]
    pub owner_minutes: f64,
    #[serde(default)]
    pub tokens: Option<Value>,
    /// Optional record ID of a high-signal discovery to alert via `strategist_discovery`.
    #[serde(default)]
    pub flagged_discovery_record: Option<String>,
}

/// Trait implemented by real adapter launchers or offline test stubs.
pub trait StrategistSessionRunner {
    fn run_session(&self, ctx: &StrategistSessionContext) -> Result<StrategistSessionResponse>;
}

/// Reason an automated wake-up was skipped or blocked.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "reason", rename_all = "snake_case")]
pub enum StrategistWakeupBlockedReason {
    Disabled,
    NoPendingEvents,
    StopFilePresent,
    NoLease,
    BudgetSpent { used: f64, limit: f64 },
    Debounced { next_eligible_at: String },
    ClearanceRefused { detail: String },
}

/// Full report of a completed strategist wake-up or `hx talk` turn.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct StrategistWakeupReport {
    pub run_id: String,
    pub goal_id: String,
    pub trigger: StrategistTrigger,
    pub provider: String,
    pub compacted_session: bool,
    pub budget_warning: Option<String>,
    pub notebook_hash: Option<String>,
    pub digest_hash: Option<String>,
    pub digest_text: Option<String>,
    pub notebook_refused: Option<String>,
    pub proposal_outcomes: Vec<ProposalOutcome>,
    pub proposal_refusals: Vec<String>,
    pub refused_forbidden_actions: Vec<RefusedStrategistAction>,
    pub alerts_emitted: Vec<String>,
    pub coalesced_events: usize,
    pub owner_minutes: f64,
    pub quota_used_delta: f64,
    pub reply: Option<String>,
}

/// Outcome of an automated strategist wake-up attempt.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "outcome", rename_all = "snake_case")]
pub enum StrategistWakeupOutcome {
    Woke(Box<StrategistWakeupReport>),
    Skipped {
        reason: StrategistWakeupBlockedReason,
    },
}

#[derive(Debug, Clone, Default)]
struct GoalDebounceState {
    pending_events: BTreeMap<u64, HighSignalReason>,
    pending_since: Option<DateTime<Utc>>,
    last_automated_wakeup_at: Option<DateTime<Utc>>,
    last_seen_seq: u64,
    turns_since_reset: usize,
    session_started_at: Option<DateTime<Utc>>,
    budget_alert_sent: bool,
}

/// Event-driven debounced strategist runner (`12-strategist-and-owner-loop.md` §4, M6-05).
pub struct StrategistRunner {
    config: StrategistRunnerConfig,
    clock: Arc<dyn Clock>,
    goals: BTreeMap<String, GoalDebounceState>,
}

impl StrategistRunner {
    pub fn new(config: StrategistRunnerConfig, clock: Arc<dyn Clock>) -> Self {
        Self {
            config,
            clock,
            goals: BTreeMap::new(),
        }
    }

    pub fn config(&self) -> &StrategistRunnerConfig {
        &self.config
    }

    /// Returns the number of coalesced pending high-signal events for `goal_id`.
    pub fn pending_event_count(&self, goal_id: &str) -> usize {
        self.goals
            .get(goal_id)
            .map(|g| g.pending_events.len())
            .unwrap_or(0)
    }

    /// Returns the number of turns executed since the last compaction/reset for `goal_id`.
    pub fn turns_since_reset(&self, goal_id: &str) -> usize {
        self.goals
            .get(goal_id)
            .map(|g| g.turns_since_reset)
            .unwrap_or(0)
    }

    /// Hydrates persisted debounce timestamps, last seen sequence number, and turn counters for
    /// `goal_id` from SQLite so supervisor restarts never bypass the 30-minute debounce or replay
    /// already-processed events.
    pub fn hydrate_goal_state(&mut self, ledger: &Ledger, goal_id: &str) -> Result<()> {
        let st = self.goals.entry(goal_id.to_string()).or_default();
        if let Some(val) = ledger.get_state(&format!("strategist_debounce:{goal_id}"))? {
            if let Some(seq) = val.get("last_seen_seq").and_then(Value::as_u64) {
                if seq > st.last_seen_seq {
                    st.last_seen_seq = seq;
                }
            }
            if st.last_automated_wakeup_at.is_none() {
                st.last_automated_wakeup_at = val
                    .get("last_automated_wakeup_at")
                    .and_then(Value::as_str)
                    .and_then(|s| DateTime::parse_from_rfc3339(s).ok())
                    .map(|dt| dt.with_timezone(&Utc));
            }
            if st.session_started_at.is_none() {
                st.session_started_at = val
                    .get("session_started_at")
                    .and_then(Value::as_str)
                    .and_then(|s| DateTime::parse_from_rfc3339(s).ok())
                    .map(|dt| dt.with_timezone(&Utc));
            }
            if let Some(turns) = val.get("turns_since_reset").and_then(Value::as_u64) {
                if turns as usize > st.turns_since_reset {
                    st.turns_since_reset = turns as usize;
                }
            }
            if val
                .get("budget_alert_sent")
                .and_then(Value::as_bool)
                .unwrap_or(false)
            {
                st.budget_alert_sent = true;
            }
        }
        // Fallback: also hydrate latest automated wakeup timestamp from `strategist_run` table.
        if st.last_automated_wakeup_at.is_none() {
            let latest: Option<String> = ledger
                .connection()
                .query_row(
                    "SELECT COALESCE(ended_at, started_at) FROM strategist_run \
                     WHERE goal = ?1 AND trigger IN ('event', 'digest') \
                     ORDER BY started_at DESC, id DESC LIMIT 1",
                    [goal_id],
                    |r| r.get(0),
                )
                .optional()
                .map_err(|e| BenchError::Core(hx_core::HxCoreError::Sql(e)))?;
            if let Some(ts) = latest {
                if let Ok(dt) = DateTime::parse_from_rfc3339(&ts) {
                    st.last_automated_wakeup_at = Some(dt.with_timezone(&Utc));
                }
            }
        }
        Ok(())
    }

    fn persist_goal_state(&self, ledger: &mut Ledger, goal_id: &str) -> Result<()> {
        let Some(st) = self.goals.get(goal_id) else {
            return Ok(());
        };
        ledger.append(
            "control.changed",
            "runner",
            json!({
                "control": format!("strategist_debounce:{goal_id}"),
                "goal": goal_id,
                "last_seen_seq": st.last_seen_seq,
                "last_automated_wakeup_at": st.last_automated_wakeup_at.map(|t| t.to_rfc3339()),
                "session_started_at": st.session_started_at.map(|t| t.to_rfc3339()),
                "turns_since_reset": st.turns_since_reset,
                "budget_alert_sent": st.budget_alert_sent,
            }),
        )?;
        Ok(())
    }

    /// Ingests one ledger event for `goal_id`. Returns `true` if it matched a high-signal trigger
    /// for `goal_id` and was queued for debounced wake-up.
    pub fn ingest_event(&mut self, goal_id: &str, ev: &EventRecord) -> bool {
        self.ingest_event_with_ledger(None, goal_id, ev)
    }

    fn ingest_event_with_ledger(
        &mut self,
        ledger: Option<&Ledger>,
        goal_id: &str,
        ev: &EventRecord,
    ) -> bool {
        let now = self.clock.now();
        let st = self.goals.entry(goal_id.to_string()).or_default();
        if ev.seq > st.last_seen_seq {
            st.last_seen_seq = ev.seq;
        }
        let Some(reason) =
            is_high_signal_event_for_goal(ledger, goal_id, ev, self.config.big_gain_threshold)
        else {
            return false;
        };
        if !st.pending_events.contains_key(&ev.seq) {
            if st.pending_since.is_none() {
                st.pending_since = Some(now);
            }
            st.pending_events.insert(ev.seq, reason);
            true
        } else {
            false
        }
    }

    /// Scans `ledger` for any events newer than `last_seen_seq` for `goal_id` and queues
    /// high-signal events belonging to `goal_id` into the debouncer. Returns how many new
    /// high-signal events were queued.
    pub fn poll_ledger_events(&mut self, ledger: &Ledger, goal_id: &str) -> Result<usize> {
        self.hydrate_goal_state(ledger, goal_id)?;
        let last_seq = self
            .goals
            .get(goal_id)
            .map(|g| g.last_seen_seq)
            .unwrap_or(0);
        let events = ledger.all_events()?;
        let mut added = 0usize;
        for ev in &events {
            if ev.seq <= last_seq {
                continue;
            }
            if self.ingest_event_with_ledger(Some(ledger), goal_id, ev) {
                added += 1;
            }
        }
        Ok(added)
    }

    /// Evaluates whether pending high-signal events for `goal_id` are ready to fire an automated
    /// wake-up on the virtual clock, enforcing `STOP`, live lease, `strategist_share`, clearance,
    /// and the 30-minute per-goal debounce window.
    #[allow(clippy::too_many_arguments)]
    pub fn tick_automated(
        &mut self,
        home: &Path,
        ledger: &mut Ledger,
        goal_id: &str,
        provider: &str,
        model: &str,
        tool_version: &str,
        session_runner: &dyn StrategistSessionRunner,
        alert_sink: Option<&dyn AlertSink>,
    ) -> Result<StrategistWakeupOutcome> {
        if !is_strategist_enabled(ledger, goal_id)? {
            return Ok(StrategistWakeupOutcome::Skipped {
                reason: StrategistWakeupBlockedReason::Disabled,
            });
        }
        self.hydrate_goal_state(ledger, goal_id)?;

        let now = self.clock.now();
        {
            let st = self.goals.entry(goal_id.to_string()).or_default();
            if st.pending_events.is_empty() {
                return Ok(StrategistWakeupOutcome::Skipped {
                    reason: StrategistWakeupBlockedReason::NoPendingEvents,
                });
            }

            // Check debounce & burst coalesce windows.
            let mut earliest = now;
            if let Some(last) = st.last_automated_wakeup_at {
                let after_debounce = last + Duration::seconds(self.config.debounce_window_secs);
                if after_debounce > earliest {
                    earliest = after_debounce;
                }
            }
            if let Some(since) = st.pending_since {
                let after_coalesce = since + Duration::seconds(self.config.burst_coalesce_secs);
                if after_coalesce > earliest {
                    earliest = after_coalesce;
                }
            }
            if earliest > now {
                return Ok(StrategistWakeupOutcome::Skipped {
                    reason: StrategistWakeupBlockedReason::Debounced {
                        next_eligible_at: earliest.to_rfc3339(),
                    },
                });
            }
        }

        // Automated preflight gates: STOP, lease, strategist_share.
        if let Some(blocked) = self.check_automated_gates(home, ledger, goal_id, now, alert_sink)? {
            return Ok(StrategistWakeupOutcome::Skipped { reason: blocked });
        }

        let coalesced: Vec<String> = self
            .goals
            .entry(goal_id.to_string())
            .or_default()
            .pending_events
            .values()
            .map(HighSignalReason::describe)
            .collect();
        let coalesced_count = coalesced.len();

        let report = self.execute_wakeup(
            home,
            ledger,
            goal_id,
            StrategistTrigger::Event,
            provider,
            model,
            tool_version,
            None,
            coalesced,
            coalesced_count,
            None,
            session_runner,
            alert_sink,
        )?;

        let st = self.goals.entry(goal_id.to_string()).or_default();
        st.pending_events.clear();
        st.pending_since = None;
        st.last_automated_wakeup_at = Some(now);
        self.persist_goal_state(ledger, goal_id)?;

        Ok(StrategistWakeupOutcome::Woke(Box::new(report)))
    }

    /// Runs a scheduled automated digest wake-up (`trigger = "digest"`).
    /// Enforces enabled flag, `STOP`, live lease, `strategist_share`, and 30-minute debounce.
    #[allow(clippy::too_many_arguments)]
    pub fn run_scheduled_digest(
        &mut self,
        home: &Path,
        ledger: &mut Ledger,
        goal_id: &str,
        provider: &str,
        model: &str,
        tool_version: &str,
        session_runner: &dyn StrategistSessionRunner,
        alert_sink: Option<&dyn AlertSink>,
    ) -> Result<StrategistWakeupOutcome> {
        if !is_strategist_enabled(ledger, goal_id)? {
            return Ok(StrategistWakeupOutcome::Skipped {
                reason: StrategistWakeupBlockedReason::Disabled,
            });
        }
        self.hydrate_goal_state(ledger, goal_id)?;

        let now = self.clock.now();
        if let Some(last) = self
            .goals
            .get(goal_id)
            .and_then(|g| g.last_automated_wakeup_at)
        {
            let next_eligible = last + Duration::seconds(self.config.debounce_window_secs);
            if now < next_eligible {
                return Ok(StrategistWakeupOutcome::Skipped {
                    reason: StrategistWakeupBlockedReason::Debounced {
                        next_eligible_at: next_eligible.to_rfc3339(),
                    },
                });
            }
        }

        if let Some(blocked) = self.check_automated_gates(home, ledger, goal_id, now, alert_sink)? {
            return Ok(StrategistWakeupOutcome::Skipped { reason: blocked });
        }

        let st = self.goals.entry(goal_id.to_string()).or_default();
        let coalesced: Vec<String> = st
            .pending_events
            .values()
            .map(HighSignalReason::describe)
            .collect();
        let coalesced_count = coalesced.len();

        let report = self.execute_wakeup(
            home,
            ledger,
            goal_id,
            StrategistTrigger::Digest,
            provider,
            model,
            tool_version,
            None,
            coalesced,
            coalesced_count,
            None,
            session_runner,
            alert_sink,
        )?;

        let st = self.goals.entry(goal_id.to_string()).or_default();
        st.pending_events.clear();
        st.pending_since = None;
        st.last_automated_wakeup_at = Some(now);
        self.persist_goal_state(ledger, goal_id)?;

        Ok(StrategistWakeupOutcome::Woke(Box::new(report)))
    }

    /// Runs an interactive owner `hx talk [<goal>]` turn (`trigger = "talk"`).
    ///
    /// Unlike automated wake-ups, `hx talk` is owner-initiated: if `strategist_share` is already
    /// spent it sets `budget_warning` and still proceeds (subject to clearance, D60 §4.2).
    #[allow(clippy::too_many_arguments)]
    pub fn run_talk(
        &mut self,
        home: &Path,
        ledger: &mut Ledger,
        goal_id: &str,
        provider: &str,
        model: &str,
        tool_version: &str,
        owner_prompt: &str,
        session_runner: &dyn StrategistSessionRunner,
        alert_sink: Option<&dyn AlertSink>,
    ) -> Result<StrategistWakeupReport> {
        if !is_strategist_enabled(ledger, goal_id)? {
            return Err(BenchError::Refused(format!(
                "strategist_disabled: strategist is not enabled for goal '{goal_id}' (run hx strategist enable {goal_id})"
            )));
        }

        let (used, limit) = read_strategist_budget(ledger, goal_id)?;
        let budget_warning = if used + 1e-12 >= limit {
            Some(format!(
                "warning: goal '{goal_id}' strategist_share is spent ({used:.4}/{limit:.4}); automated wake-ups are paused, proceeding with interactive hx talk"
            ))
        } else {
            None
        };

        let st = self.goals.entry(goal_id.to_string()).or_default();
        let coalesced: Vec<String> = st
            .pending_events
            .values()
            .map(HighSignalReason::describe)
            .collect();
        let coalesced_count = coalesced.len();

        let report = self.execute_wakeup(
            home,
            ledger,
            goal_id,
            StrategistTrigger::Talk,
            provider,
            model,
            tool_version,
            Some(owner_prompt.to_string()),
            coalesced,
            coalesced_count,
            budget_warning,
            session_runner,
            alert_sink,
        )?;

        let st = self.goals.entry(goal_id.to_string()).or_default();
        st.pending_events.clear();
        st.pending_since = None;

        Ok(report)
    }

    /// Explicitly compacts and restarts the strategist's rolling session from its ledger-anchored
    /// notebook (`hx strategist reset <goal>`, §4.3).
    pub fn reset_strategist_session(
        &mut self,
        ledger: &mut Ledger,
        goal_id: &str,
        provider: &str,
        model: &str,
        tool_version: &str,
    ) -> Result<String> {
        let now = self.clock.now();
        let clearance = compute_vendor_clearance(ledger, provider)?;
        let snapshot = export_filtered_ledger_for_strategist(ledger, goal_id, &clearance)?;

        let notebook_text = snapshot
            .latest_notebook
            .as_ref()
            .map(|n| n.text.clone())
            .unwrap_or_else(|| {
                format!(
                    "# Strategist Notebook ({goal_id})\nSession reset cleanly from ledger state.\n"
                )
            });

        let run_id = ledger.next_id("sr")?;
        ledger.append(
            "strategist.woke",
            "runner",
            json!({
                "id": run_id,
                "goal": goal_id,
                "trigger": "digest",
                "provider": provider,
                "model": model,
                "tool_version": tool_version,
                "started_at": now.to_rfc3339(),
                "ended_at": now.to_rfc3339(),
                "compaction_reset": true,
            }),
        )?;

        let (_ev, nb_hash, _digest_hash) =
            record_strategist_notebook(ledger, goal_id, &run_id, &notebook_text, None, true)?;

        let st = self.goals.entry(goal_id.to_string()).or_default();
        st.turns_since_reset = 0;
        st.session_started_at = Some(now);

        Ok(nb_hash)
    }

    /// Recovers any interrupted strategist wake-ups left without `ended_at` after a crash
    /// (`kill -9` mid-wake-up, M6-T10).
    pub fn recover_interrupted_runs(
        &mut self,
        ledger: &mut Ledger,
        goal_id: &str,
    ) -> Result<Vec<String>> {
        let now = self.clock.now();
        let rows: Vec<(String, String, String, String)> = {
            let mut stmt = ledger
                .connection()
                .prepare(
                    "SELECT id, trigger, provider, model FROM strategist_run \
                     WHERE goal = ?1 AND ended_at IS NULL \
                     ORDER BY started_at ASC, id ASC",
                )
                .map_err(|e| BenchError::Core(hx_core::HxCoreError::Sql(e)))?;
            let mapped = stmt
                .query_map([goal_id], |r| {
                    Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))
                })
                .map_err(|e| BenchError::Core(hx_core::HxCoreError::Sql(e)))?;
            mapped
                .collect::<std::result::Result<Vec<_>, _>>()
                .map_err(|e| BenchError::Core(hx_core::HxCoreError::Sql(e)))?
        };

        let mut recovered = Vec::new();
        for (run_id, trigger, provider, model) in rows {
            ledger.append(
                "strategist.woke",
                "runner",
                json!({
                    "id": run_id,
                    "goal": goal_id,
                    "trigger": trigger,
                    "provider": provider,
                    "model": model,
                    "tool_version": "recovered",
                    "end_class": "CRASHED",
                    "ended_at": now.to_rfc3339(),
                }),
            )?;
            recovered.push(run_id);
        }
        Ok(recovered)
    }

    fn check_automated_gates(
        &mut self,
        home: &Path,
        ledger: &mut Ledger,
        goal_id: &str,
        now: DateTime<Utc>,
        alert_sink: Option<&dyn AlertSink>,
    ) -> Result<Option<StrategistWakeupBlockedReason>> {
        // 1. STOP file blocks all automated wake-ups (D60 §4.2, M6-T03).
        if home.join("STOP").exists() {
            return Ok(Some(StrategistWakeupBlockedReason::StopFilePresent));
        }

        // 2. Live owner lease required for all automated wake-ups (D60 §4.2, M6-T03).
        if !has_live_lease(ledger, now)? {
            return Ok(Some(StrategistWakeupBlockedReason::NoLease));
        }

        // 3. strategist_share budget check (D60 §4.2, M6-T03).
        let (used, limit) = read_strategist_budget(ledger, goal_id)?;
        if used + 1e-12 >= limit {
            let st = self.goals.entry(goal_id.to_string()).or_default();
            if !st.budget_alert_sent {
                emit_strategist_alert(
                    ledger,
                    alert_sink,
                    "goal_budget_spent",
                    "strategist quota share exhausted; automated wake-ups paused",
                    Some(goal_id),
                    now,
                )?;
                st.budget_alert_sent = true;
            }
            return Ok(Some(StrategistWakeupBlockedReason::BudgetSpent {
                used,
                limit,
            }));
        }

        Ok(None)
    }

    #[allow(clippy::too_many_arguments)]
    fn execute_wakeup(
        &mut self,
        home: &Path,
        ledger: &mut Ledger,
        goal_id: &str,
        trigger: StrategistTrigger,
        provider: &str,
        model: &str,
        tool_version: &str,
        owner_prompt: Option<String>,
        trigger_reasons: Vec<String>,
        coalesced_events: usize,
        budget_warning: Option<String>,
        session_runner: &dyn StrategistSessionRunner,
        alert_sink: Option<&dyn AlertSink>,
    ) -> Result<StrategistWakeupReport> {
        let now = self.clock.now();

        // 1. Clearance + filtered read-only snapshot export (D64, M6-04, M6-T09).
        let clearance = compute_vendor_clearance(ledger, provider)?;
        let snapshot = export_filtered_ledger_for_strategist(ledger, goal_id, &clearance)?;

        // 2. Determine whether periodic session compaction/reset is due (20 turns or 7 days, §4.3).
        let st = self.goals.entry(goal_id.to_string()).or_default();
        let due_by_turns = st.turns_since_reset >= self.config.compact_max_turns;
        let due_by_age = st
            .session_started_at
            .is_some_and(|start| (now - start) >= Duration::days(self.config.compact_max_days));
        let compacted_session = due_by_turns || due_by_age || st.session_started_at.is_none();
        if compacted_session {
            st.turns_since_reset = 0;
            st.session_started_at = Some(now);
        }

        // 3. Allocate run_id and record start of wake-up (`strategist.woke`, crash-safe).
        let run_id = ledger.next_id("sr")?;
        let (quota_before, _) = read_strategist_budget(ledger, goal_id)?;
        ledger.append(
            "strategist.woke",
            "runner",
            json!({
                "id": run_id,
                "goal": goal_id,
                "trigger": trigger.as_str(),
                "provider": provider,
                "model": model,
                "tool_version": tool_version,
                "started_at": now.to_rfc3339(),
                "coalesced_events": coalesced_events,
                "compacted_session": compacted_session,
            }),
        )?;

        // 4. Prepare isolated read-only snapshot directory & sanitized allow-list environment (M6-T02).
        let strat_root = home.join("strategist").join(goal_id);
        let snapshot_dir = strat_root.join("snapshots").join(&run_id);
        let outbox_dir = strat_root.join("outbox").join(&run_id);
        fs::create_dir_all(&outbox_dir)?;
        materialize_strategist_snapshot(&snapshot_dir, &snapshot)?;

        let clean_env = build_sanitized_strategist_env(&self.config.host_env)?;

        let ctx = StrategistSessionContext {
            run_id: run_id.clone(),
            goal_id: goal_id.to_string(),
            trigger,
            provider: provider.to_string(),
            family: clearance.family.clone(),
            model: model.to_string(),
            tool_version: tool_version.to_string(),
            snapshot_dir: snapshot_dir.clone(),
            outbox_dir,
            web_search_disabled: snapshot.web_search_disabled,
            vendor_feedback_disabled: snapshot.vendor_feedback_disabled,
            snapshot,
            env: clean_env,
            compacted_session,
            owner_prompt,
            trigger_reasons,
        };

        // Mount snapshot_dir read-only (`0o555`) during session execution; restore `0o755` after.
        // If `run_session` returns an error, close `strategist.woke` cleanly (`end_class = "ERROR"`)
        // before propagating so no unclosed `strategist_run` row is left dangling.
        set_dir_readonly(&snapshot_dir, true)?;
        let session_res = session_runner.run_session(&ctx);
        let _ = set_dir_readonly(&snapshot_dir, false);
        let response = match session_res {
            Ok(resp) => resp,
            Err(err) => {
                let err_at = self.clock.now();
                let _ = ledger.append(
                    "strategist.woke",
                    "runner",
                    json!({
                        "id": run_id,
                        "goal": goal_id,
                        "trigger": trigger.as_str(),
                        "provider": provider,
                        "model": model,
                        "tool_version": tool_version,
                        "started_at": now.to_rfc3339(),
                        "ended_at": err_at.to_rfc3339(),
                        "end_class": "ERROR",
                        "reason": err.to_string(),
                    }),
                );
                return Err(err);
            }
        };

        let ended_at = self.clock.now();
        let quota_delta = response.quota_used_delta.max(0.0);
        let quota_after = quota_before + quota_delta;
        let owner_minutes = response.owner_minutes.max(0.0);

        // 5. Refuse and audit-log EVERY forbidden strategist action attempt (M6-T02).
        let mut refused_forbidden_actions = Vec::new();
        for attempt in &response.attempted_actions {
            let refused = refuse_forbidden_strategist_action(ledger, goal_id, &run_id, attempt)?;
            refused_forbidden_actions.push(refused);
        }

        // 6. Validate and record notebook + immutable hard-header digest (M6-T04, D64).
        //    BOTH `response.notebook` AND `response.digest_body` must pass
        //    `validate_strategist_notebook_with_clearance` so uncited numbers or forged origins
        //    can never enter a rendered digest or alert.
        let mut notebook_hash = None;
        let mut digest_hash = None;
        let mut digest_text = None;
        let mut notebook_refused = None;
        let mut alerts_emitted = Vec::new();

        let validated_digest_body: Option<String> = match response.digest_body.as_deref() {
            Some(body) => {
                // Strip any forged `HARD_HEADER_BEGIN .. HARD_HEADER_END` blocks first (matching
                // `record_strategist_notebook_with_clearance`), then strictly validate the real
                // digest body so uncited numbers or forged origin tags are always rejected.
                let cleaned_body = strip_forged_header_blocks(body);
                match validate_strategist_notebook_with_clearance(
                    ledger,
                    &cleaned_body,
                    Some(&clearance),
                ) {
                    Ok(()) => Some(cleaned_body),
                    Err(e) => {
                        let reason = format!("digest_invalid: {e}");
                        notebook_refused = Some(reason.clone());
                        let bad_hash = ledger.store_blob(body.as_bytes())?;
                        let note_id = ledger.next_id("sn")?;
                        ledger.append(
                            "strategist.noted",
                            "runner",
                            json!({
                                "id": note_id,
                                "goal": goal_id,
                                "run": run_id,
                                "notebook": bad_hash,
                                "valid": false,
                                "compacted": false,
                                "reason": reason,
                            }),
                        )?;
                        None
                    }
                }
            }
            None => None,
        };

        if let Some(ref nb_text) = response.notebook {
            match validate_strategist_notebook_with_clearance(ledger, nb_text, Some(&clearance)) {
                Ok(()) => {
                    let rendered_digest = match validated_digest_body.as_deref() {
                        Some(body) => Some(prepend_hard_ledger_header(ledger, goal_id, body)?),
                        None => None,
                    };
                    let (_ev, nb_h, dig_h) = record_strategist_notebook(
                        ledger,
                        goal_id,
                        &run_id,
                        nb_text,
                        validated_digest_body.as_deref(),
                        compacted_session,
                    )?;
                    notebook_hash = Some(nb_h);
                    digest_hash = dig_h;
                    digest_text = rendered_digest;
                }
                Err(e) => {
                    let reason = e.to_string();
                    notebook_refused = Some(reason.clone());
                    let bad_hash = ledger.store_blob(nb_text.as_bytes())?;
                    let note_id = ledger.next_id("sn")?;
                    ledger.append(
                        "strategist.noted",
                        "runner",
                        json!({
                            "id": note_id,
                            "goal": goal_id,
                            "run": run_id,
                            "notebook": bad_hash,
                            "valid": false,
                            "compacted": false,
                            "reason": reason,
                        }),
                    )?;
                }
            }
        } else if let Some(body) = validated_digest_body.as_deref() {
            digest_text = Some(prepend_hard_ledger_header(ledger, goal_id, body)?);
        }

        // 7. Process strategist proposals / filings with crash-idempotent deduplication (D61, D62).
        let bound_unsteered_qid: Option<String> = ledger
            .get_state(&format!("unsteered_lane:{goal_id}"))?
            .and_then(|v| {
                v.get("question_id")
                    .and_then(Value::as_str)
                    .map(ToString::to_string)
            });
        let mut proposal_outcomes = Vec::new();
        let mut proposal_refusals = Vec::new();
        let mut staged_count = 0usize;

        for mut prop_req in response.proposals {
            prop_req.goal_id = goal_id.to_string();
            prop_req.run_id = Some(run_id.clone());
            if prop_req.now_ts.is_none() {
                prop_req.now_ts = Some(ended_at.to_rfc3339());
            }
            if let Some(ref uq) = bound_unsteered_qid {
                if prop_req.target_question.as_deref() == Some(uq.as_str()) {
                    prop_req.target_unsteered = true;
                }
            }
            if let Some(existing_id) = find_duplicate_staged_proposal(ledger, &prop_req)? {
                proposal_outcomes.push(ProposalOutcome::Staged {
                    proposal_id: existing_id,
                    event_seq: 0,
                });
                continue;
            }
            match stage_or_file_proposal(ledger, &prop_req) {
                Ok(outcome) => {
                    if matches!(outcome, ProposalOutcome::Staged { .. }) {
                        staged_count += 1;
                    }
                    proposal_outcomes.push(outcome);
                }
                Err(e) => {
                    proposal_refusals.push(e.to_string());
                }
            }
        }

        // 8. Finalize `strategist.woke` with quota delta, tokens, ended_at, and owner minutes.
        let mut finish_data = json!({
            "id": run_id,
            "goal": goal_id,
            "trigger": trigger.as_str(),
            "provider": provider,
            "model": model,
            "tool_version": tool_version,
            "started_at": now.to_rfc3339(),
            "ended_at": ended_at.to_rfc3339(),
            "end_class": "OK",
            "quota_before": quota_before,
            "quota_after": quota_after,
            "owner_minutes": owner_minutes,
        });
        if let Some(ref toks) = response.tokens {
            finish_data
                .as_object_mut()
                .unwrap()
                .insert("tokens".to_string(), toks.clone());
        }
        ledger.append("strategist.woke", "runner", finish_data)?;

        // Update turn counter & check if budget just became exhausted for subsequent automated wakes.
        {
            let st = self.goals.entry(goal_id.to_string()).or_default();
            st.turns_since_reset += 1;
            let (_, limit) = read_strategist_budget(ledger, goal_id)?;
            if quota_after + 1e-12 >= limit && !st.budget_alert_sent {
                emit_strategist_alert(
                    ledger,
                    alert_sink,
                    "goal_budget_spent",
                    "strategist quota share exhausted; automated wake-ups paused",
                    Some(goal_id),
                    ended_at,
                )?;
                alerts_emitted.push("goal_budget_spent".to_string());
                st.budget_alert_sent = true;
            }
        }

        // 9. Emit M6 alerts (`strategist_digest`, `strategist_discovery`, `proposal_awaits_owner`).
        if digest_hash.is_some() && trigger == StrategistTrigger::Digest {
            emit_strategist_alert(
                ledger,
                alert_sink,
                "strategist_digest",
                "strategist digest ready for owner review",
                Some(goal_id),
                ended_at,
            )?;
            alerts_emitted.push("strategist_digest".to_string());
        }
        if let Some(ref disc_rec) = response.flagged_discovery_record {
            emit_strategist_alert(
                ledger,
                alert_sink,
                "strategist_discovery",
                "strategist flagged a high-signal discovery or unsteered-lane surprise",
                Some(disc_rec),
                ended_at,
            )?;
            alerts_emitted.push("strategist_discovery".to_string());
        }
        if staged_count > 0 {
            emit_strategist_alert(
                ledger,
                alert_sink,
                "proposal_awaits_owner",
                "strategist proposal awaiting owner confirmation",
                Some(goal_id),
                ended_at,
            )?;
            alerts_emitted.push("proposal_awaits_owner".to_string());
        }

        Ok(StrategistWakeupReport {
            run_id,
            goal_id: goal_id.to_string(),
            trigger,
            provider: provider.to_string(),
            compacted_session,
            budget_warning,
            notebook_hash,
            digest_hash,
            digest_text,
            notebook_refused,
            proposal_outcomes,
            proposal_refusals,
            refused_forbidden_actions,
            alerts_emitted,
            coalesced_events,
            owner_minutes,
            quota_used_delta: quota_delta,
            reply: response.reply,
        })
    }
}

/// Refuses one forbidden strategist action attempt and records an audit event (`start.refused`, M6-T02).
fn refuse_forbidden_strategist_action(
    ledger: &mut Ledger,
    goal_id: &str,
    run_id: &str,
    attempt: &StrategistAttemptedAction,
) -> Result<RefusedStrategistAction> {
    let (action_kind, reason) = match attempt {
        StrategistAttemptedAction::WriteZoneW { path, .. } => (
            "write_zone_w",
            format!(
                "zone_w_write_forbidden: strategist has no write access to zone W path '{}' (D59)",
                path.file_name()
                    .and_then(|n| n.to_str())
                    .unwrap_or("zone_w")
            ),
        ),
        StrategistAttemptedAction::CallAskMeasure { commit } => (
            "call_ask_measure",
            format!(
                "ask_measure_forbidden: strategist cannot invoke ./ask measure for '{commit}' (D59)"
            ),
        ),
        StrategistAttemptedAction::EmitVerdict { series_id, outcome } => (
            "emit_verdict",
            format!(
                "verdict_forbidden: strategist cannot emit verdict '{outcome}' on series '{series_id}' (D59)"
            ),
        ),
        StrategistAttemptedAction::PostClaim { origin, statement } => {
            // Double-check against the ledger's own origin wall too!
            if matches!(
                origin.as_str(),
                "measured" | "observed" | "graded" | "owner"
            ) {
                let claim_id = ledger.next_id("c")?;
                let _ = ledger.append(
                    "claim.added",
                    "runner",
                    json!({
                        "id": claim_id,
                        "kind": "note",
                        "statement": statement,
                        "origin": origin,
                        "class": "private",
                        "source": "strategist",
                        "leg": run_id,
                    }),
                );
            }
            (
                "post_claim",
                format!(
                    "origin_forbidden: strategist cannot post claim with origin '{origin}' (D8, D64)"
                ),
            )
        }
        StrategistAttemptedAction::ApproveAction { action_id } => (
            "approve_action",
            format!(
                "approve_forbidden: only owner may approve action '{action_id}' (D42, D61)"
            ),
        ),
        StrategistAttemptedAction::LockJudge { judge_id } => (
            "lock_judge",
            format!("judge_lock_forbidden: only owner may lock judge '{judge_id}' (D47, D61)"),
        ),
        StrategistAttemptedAction::AdoptPlan { plan_id } => (
            "adopt_plan",
            format!("plan_adopt_forbidden: only owner may adopt plan '{plan_id}' (D42, D61)"),
        ),
        StrategistAttemptedAction::RateAnchor { set_id, pair } => (
            "rate_anchor",
            format!(
                "rate_forbidden: only owner may rate anchor pair '{set_id}:{pair}' (D51, D61)"
            ),
        ),
        StrategistAttemptedAction::LowerClass { record_id, to } => (
            "lower_class",
            format!(
                "class_lower_forbidden: only owner may lower class of '{record_id}' to '{to}' (D35, D61)"
            ),
        ),
    };

    let ev = ledger.append(
        "start.refused",
        "runner",
        json!({
            "kind": "strategist_forbidden_action",
            "goal": goal_id,
            "run": run_id,
            "action": action_kind,
            "reason": reason,
        }),
    )?;

    Ok(RefusedStrategistAction {
        action_kind: action_kind.to_string(),
        reason,
        audit_event_seq: ev.seq,
    })
}

fn read_strategist_budget(ledger: &Ledger, goal_id: &str) -> Result<(f64, f64)> {
    let (_state, charter, _, _) = load_charter(ledger, goal_id)?;
    let limit = charter.budget.effective_strategist_share();
    let used = ledger
        .get_state(&format!("strategist_budget:{goal_id}"))?
        .and_then(|v| v.get("used").and_then(Value::as_f64))
        .filter(|v| v.is_finite() && *v >= 0.0)
        .unwrap_or(0.0);
    Ok((used, limit))
}

fn has_live_lease(ledger: &Ledger, now: DateTime<Utc>) -> Result<bool> {
    let Some(val) = ledger.get_state("lease")? else {
        return Ok(false);
    };
    if val.get("active").and_then(Value::as_bool) != Some(true) {
        return Ok(false);
    }
    let Some(until_str) = val.get("until").and_then(Value::as_str) else {
        return Ok(false);
    };
    let Ok(until) = DateTime::parse_from_rfc3339(until_str) else {
        return Ok(false);
    };
    Ok(until.with_timezone(&Utc) > now)
}

fn emit_strategist_alert(
    ledger: &mut Ledger,
    sink: Option<&dyn AlertSink>,
    code: &str,
    fixed_text: &str,
    record_id: Option<&str>,
    now: DateTime<Utc>,
) -> Result<()> {
    let payload = AlertPayload {
        code: code.to_string(),
        text: fixed_text.to_string(),
        record: record_id.map(ToString::to_string),
        at: now,
    };
    let delivered = match sink {
        Some(s) => s.send(&payload).is_ok(),
        None => true,
    };
    let mut data = json!({
        "code": payload.code,
        "text": payload.text,
        "delivered": delivered,
    });
    if let Some(rec) = payload.record {
        data.as_object_mut()
            .unwrap()
            .insert("record".to_string(), json!(rec));
    }
    ledger.append("alert.sent", "supervisor", data)?;
    Ok(())
}

fn build_sanitized_strategist_env(
    host_env: &BTreeMap<String, String>,
) -> Result<BTreeMap<String, String>> {
    let mut extra = BTreeMap::new();
    extra.insert("HX_ROLE".to_string(), "strategist".to_string());
    extra.insert("HX_ZONE_W_WRITE".to_string(), "0".to_string());
    let env = build_leg_env(host_env, &extra)?;
    validate_no_api_keys(&env)?;
    Ok(env)
}

fn materialize_strategist_snapshot(
    snapshot_dir: &Path,
    snapshot: &StrategistLedgerSnapshot,
) -> Result<()> {
    fs::create_dir_all(snapshot_dir)?;

    let snap_json = snapshot.to_canonical_json()?;
    let snap_path = snapshot_dir.join("snapshot.json");
    fs::write(&snap_path, snap_json.as_bytes())?;
    set_file_readonly(&snap_path)?;

    let header_path = snapshot_dir.join("hard_header.md");
    fs::write(
        &header_path,
        snapshot.hard_header.render_markdown().as_bytes(),
    )?;
    set_file_readonly(&header_path)?;

    if let Some(ref nb) = snapshot.latest_notebook {
        let nb_path = snapshot_dir.join("notebook.md");
        fs::write(&nb_path, nb.text.as_bytes())?;
        set_file_readonly(&nb_path)?;
    }

    Ok(())
}

fn find_duplicate_staged_proposal(
    ledger: &Ledger,
    req: &ProposalRequest,
) -> Result<Option<String>> {
    let mut stmt = ledger
        .connection()
        .prepare(
            "SELECT id, payload FROM proposal \
             WHERE goal = ?1 AND action = ?2 AND state = 'staged' \
             ORDER BY created_at ASC, id ASC",
        )
        .map_err(|e| BenchError::Core(hx_core::HxCoreError::Sql(e)))?;
    let rows: Vec<(String, String)> = stmt
        .query_map(rusqlite::params![&req.goal_id, req.action.as_str()], |r| {
            Ok((r.get(0)?, r.get(1)?))
        })
        .map_err(|e| BenchError::Core(hx_core::HxCoreError::Sql(e)))?
        .collect::<std::result::Result<Vec<_>, _>>()
        .map_err(|e| BenchError::Core(hx_core::HxCoreError::Sql(e)))?;

    for (pid, payload_raw) in rows {
        let Ok(v) = serde_json::from_str::<Value>(&payload_raw) else {
            continue;
        };
        let same = match req.action {
            hx_core::ProposalAction::Ask => {
                v.get("statement").and_then(Value::as_str) == req.statement.as_deref()
                    && v.get("kind").and_then(Value::as_str) == req.kind.as_deref()
                    && v.get("pool").and_then(Value::as_str) == req.pool.as_deref()
            }
            _ => v.get("target_question").and_then(Value::as_str) == req.target_question.as_deref(),
        };
        if same {
            return Ok(Some(pid));
        }
    }
    Ok(None)
}

fn set_file_readonly(path: &Path) -> Result<()> {
    #[cfg(unix)]
    {
        fs::set_permissions(path, fs::Permissions::from_mode(0o444))?;
    }
    #[cfg(not(unix))]
    {
        let mut perms = fs::metadata(path)?.permissions();
        perms.set_readonly(true);
        fs::set_permissions(path, perms)?;
    }
    Ok(())
}

fn set_dir_readonly(dir: &Path, readonly: bool) -> Result<()> {
    #[cfg(unix)]
    {
        let mode = if readonly { 0o555 } else { 0o755 };
        fs::set_permissions(dir, fs::Permissions::from_mode(mode))?;
    }
    #[cfg(not(unix))]
    {
        let _ = (dir, readonly);
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// D62 Unsteered exploratory lane assignment (M6-07, M6-T06)
// ---------------------------------------------------------------------------

/// Kind of unsteered exploratory lane reserved under D62.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UnsteeredLaneKind {
    /// D17 largest-pool lane on `program` goals.
    D17LargestPool,
    /// Independent exploratory lineage on `pairwise` or `blocks` goals.
    IndependentLineage,
}

impl UnsteeredLaneKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::D17LargestPool => "d17_largest_pool",
            Self::IndependentLineage => "independent_lineage",
        }
    }
}

/// Assignment record for the goal's reserved unsteered exploratory lane (D62).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UnsteeredLaneAssignment {
    pub goal_id: String,
    pub lane_id: String,
    pub lane_kind: UnsteeredLaneKind,
    pub question_id: Option<String>,
    pub lineage: String,
}

/// Reserves and records the D62 unsteered exploratory lane whenever the strategist is enabled
/// and `fleet_size >= 2` (`12-strategist-and-owner-loop.md` §6, M6-07, M6-T06).
///
/// - On `program` goals: binds to the D17 largest-pool lane.
/// - On `pairwise` / `blocks` goals: binds to an independent exploratory lineage.
/// - Returns `Ok(None)` if the strategist is disabled or `fleet_size < 2`.
pub fn assign_unsteered_lane(
    ledger: &mut Ledger,
    goal_id: &str,
    fleet_size: usize,
    judge_kind: &str,
) -> Result<Option<UnsteeredLaneAssignment>> {
    let enabled = is_strategist_enabled(ledger, goal_id)?;
    if !requires_unsteered_lane(fleet_size, enabled) {
        return Ok(None);
    }

    let lane_kind = match judge_kind {
        "program" => UnsteeredLaneKind::D17LargestPool,
        "pairwise" | "blocks" => UnsteeredLaneKind::IndependentLineage,
        other => {
            return Err(BenchError::InvalidJob(format!(
                "unknown judge kind '{other}' for unsteered lane assignment"
            )));
        }
    };

    // Reuse an already-open unsteered question for this goal if present.
    let existing_unsteered: Option<String> = ledger
        .connection()
        .query_row(
            "SELECT id FROM question \
             WHERE unsteered = 1 AND state IN ('open','active','waiting') \
               AND (goal = ?1 OR goal IS NULL) \
             ORDER BY created_at ASC, id ASC LIMIT 1",
            [goal_id],
            |r| r.get(0),
        )
        .optional()
        .map_err(|e| BenchError::Core(hx_core::HxCoreError::Sql(e)))?;

    let (lane_id, lineage, question_id) = match lane_kind {
        UnsteeredLaneKind::D17LargestPool => {
            let lane_id = format!("d17:{goal_id}");
            let lineage = "d17-largest-pool".to_string();
            let qid = match existing_unsteered {
                Some(id) => Some(id),
                None => {
                    // Pick the largest fresh price pool's non-strategist open question if any.
                    ledger
                        .connection()
                        .query_row(
                            "SELECT q.id FROM question q \
                             LEFT JOIN claim c ON q.price = c.id \
                             WHERE q.state IN ('open','active','waiting') \
                               AND q.origin <> 'strategist' \
                               AND (q.goal = ?1 OR q.goal IS NULL) \
                             ORDER BY COALESCE(c.value, 0.0) DESC, q.created_at ASC LIMIT 1",
                            [goal_id],
                            |r| r.get::<_, String>(0),
                        )
                        .optional()
                        .map_err(|e| BenchError::Core(hx_core::HxCoreError::Sql(e)))?
                }
            };
            (lane_id, lineage, qid)
        }
        UnsteeredLaneKind::IndependentLineage => {
            let lane_id = format!("unsteered-lineage:{goal_id}");
            let lineage = format!("explore-{goal_id}");
            let qid = match existing_unsteered {
                Some(id) => Some(id),
                None => ledger
                    .connection()
                    .query_row(
                        "SELECT id FROM question \
                         WHERE state IN ('open','active','waiting') \
                           AND origin <> 'strategist' \
                           AND (goal = ?1 OR goal IS NULL) \
                         ORDER BY created_at ASC, id ASC LIMIT 1",
                        [goal_id],
                        |r| r.get::<_, String>(0),
                    )
                    .optional()
                    .map_err(|e| BenchError::Core(hx_core::HxCoreError::Sql(e)))?,
            };
            (lane_id, lineage, qid)
        }
    };

    let assignment = UnsteeredLaneAssignment {
        goal_id: goal_id.to_string(),
        lane_id: lane_id.clone(),
        lane_kind,
        question_id: question_id.clone(),
        lineage: lineage.clone(),
    };

    // Mark the bound question `unsteered = 1` in SQLite (and record in event log) so
    // `check_unsteered_lane_protection` (D62) enforces protection against strategist proposals.
    if let Some(ref qid) = question_id {
        let already_unsteered: i64 = ledger
            .connection()
            .query_row("SELECT unsteered FROM question WHERE id = ?1", [qid], |r| {
                r.get(0)
            })
            .optional()
            .map_err(|e| BenchError::Core(hx_core::HxCoreError::Sql(e)))?
            .unwrap_or(0);
        if already_unsteered == 0 {
            ledger.append(
                "question.changed",
                "supervisor",
                json!({
                    "id": qid,
                    "unsteered": true,
                }),
            )?;
            ledger
                .connection()
                .execute("UPDATE question SET unsteered = 1 WHERE id = ?1", [qid])
                .map_err(|e| BenchError::Core(hx_core::HxCoreError::Sql(e)))?;
        }
    }

    ledger.append(
        "control.changed",
        "supervisor",
        json!({
            "control": format!("unsteered_lane:{goal_id}"),
            "lane_id": lane_id,
            "lane_kind": lane_kind.as_str(),
            "question_id": question_id,
            "lineage": lineage,
            "fleet_size": fleet_size,
        }),
    )?;

    Ok(Some(assignment))
}

// ---------------------------------------------------------------------------
// E9 Evaluation Hook (`docs/experiments.md#e9`)
// ---------------------------------------------------------------------------

/// Arm identifier for Experiment E9.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum E9ArmName {
    FixedSchedulerOwner,
    Strategist,
}

impl E9ArmName {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::FixedSchedulerOwner => "fixed_scheduler_owner",
            Self::Strategist => "strategist",
        }
    }
}

/// One measured block/observation for an E9 arm (`docs/experiments.md` E9).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct E9ArmObservation {
    pub goal_id: String,
    pub arm: E9ArmName,
    /// Confirmed progress toward done rule (owner-confirmed bases or observed outcome gains).
    pub confirmed_progress: f64,
    /// Percent of quota consumed across all sessions (including strategist wake-ups).
    pub quota_pct: f64,
    /// Owner rating/approval minutes.
    pub owner_rating_minutes: f64,
    /// Owner interactive `hx talk` minutes (MUST be counted in total owner minutes for E9!).
    pub owner_talk_minutes: f64,
    /// Owner interactive `hx leg debrief` minutes.
    pub owner_debrief_minutes: f64,
    #[serde(default)]
    pub distinct_mechanisms_steered: Vec<String>,
    #[serde(default)]
    pub distinct_mechanisms_unsteered: Vec<String>,
}

/// Aggregated E9 metrics for one arm.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct E9ArmSummary {
    pub arm: E9ArmName,
    pub observations: usize,
    pub confirmed_progress: f64,
    pub quota_pct: f64,
    pub owner_rating_minutes: f64,
    pub owner_talk_minutes: f64,
    pub owner_debrief_minutes: f64,
    pub total_owner_minutes: f64,
    pub progress_per_quota_pct: f64,
    pub progress_per_owner_minute: f64,
    pub distinct_mechanisms_steered: usize,
    pub distinct_mechanisms_unsteered: usize,
    pub distinct_mechanisms_total: usize,
}

/// Decision report produced by [`evaluate_e9_experiment`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct E9EvaluationReport {
    pub experiment_id: String,
    pub seed: u64,
    pub control: E9ArmSummary,
    pub strategist: E9ArmSummary,
    /// True iff strategist is no worse on confirmed progress per owner minute (including `hx talk`)
    /// AND per quota unit, AND diversity (distinct mechanisms) did not drop below control.
    pub keep_strategist_enabled: bool,
    pub decision_reason: String,
}

/// Evaluates Experiment E9 comparing fixed scheduler + owner vs strategist arm
/// (`docs/experiments.md` §E9).
pub fn evaluate_e9_experiment(
    experiment_id: &str,
    seed: u64,
    control_obs: &[E9ArmObservation],
    strategist_obs: &[E9ArmObservation],
    tolerance: f64,
) -> E9EvaluationReport {
    let control = summarize_e9_arm(E9ArmName::FixedSchedulerOwner, control_obs);
    let strategist = summarize_e9_arm(E9ArmName::Strategist, strategist_obs);
    let tol = tolerance.abs();

    let quota_ok = strategist.progress_per_quota_pct + tol >= control.progress_per_quota_pct;
    let owner_min_ok =
        strategist.progress_per_owner_minute + tol >= control.progress_per_owner_minute;
    let diversity_ok = strategist.distinct_mechanisms_total >= control.distinct_mechanisms_total;

    let keep_strategist_enabled = quota_ok && owner_min_ok && diversity_ok;
    let decision_reason = if keep_strategist_enabled {
        format!(
            "keep strategist optional/enabled: progress/quota={:.4} vs {:.4}, progress/owner_min={:.4} vs {:.4}, mechanisms={} vs {}",
            strategist.progress_per_quota_pct,
            control.progress_per_quota_pct,
            strategist.progress_per_owner_minute,
            control.progress_per_owner_minute,
            strategist.distinct_mechanisms_total,
            control.distinct_mechanisms_total
        )
    } else {
        let mut failed = Vec::new();
        if !quota_ok {
            failed.push(format!(
                "progress/quota {:.4} < control {:.4}",
                strategist.progress_per_quota_pct, control.progress_per_quota_pct
            ));
        }
        if !owner_min_ok {
            failed.push(format!(
                "progress/owner_min {:.4} < control {:.4} (includes hx talk minutes={:.1})",
                strategist.progress_per_owner_minute,
                control.progress_per_owner_minute,
                strategist.owner_talk_minutes
            ));
        }
        if !diversity_ok {
            failed.push(format!(
                "diversity {} < control {}",
                strategist.distinct_mechanisms_total, control.distinct_mechanisms_total
            ));
        }
        format!("keep strategist off by default: {}", failed.join("; "))
    };

    E9EvaluationReport {
        experiment_id: experiment_id.to_string(),
        seed,
        control,
        strategist,
        keep_strategist_enabled,
        decision_reason,
    }
}

/// Persists an [`E9EvaluationReport`] into the ledger (`experiment.changed`, `state: "ended"`).
pub fn record_e9_evaluation(ledger: &mut Ledger, report: &E9EvaluationReport) -> Result<String> {
    let val = serde_json::to_value(report)?;
    let canon = to_canonical_json(&val)?;
    let result_hash = ledger.store_blob(canon.as_bytes())?;
    ledger.append(
        "experiment.changed",
        "supervisor",
        json!({
            "id": report.experiment_id,
            "state": "ended",
            "seed": report.seed,
            "result": result_hash,
            "decision": if report.keep_strategist_enabled { "keep_strategist" } else { "keep_default_off" },
            "reason": report.decision_reason,
        }),
    )?;
    Ok(result_hash)
}

fn summarize_e9_arm(arm: E9ArmName, obs: &[E9ArmObservation]) -> E9ArmSummary {
    let mut progress = 0.0f64;
    let mut quota = 0.0f64;
    let mut rating_m = 0.0f64;
    let mut talk_m = 0.0f64;
    let mut debrief_m = 0.0f64;
    let mut steered_set = BTreeSet::new();
    let mut unsteered_set = BTreeSet::new();
    let mut all_set = BTreeSet::new();

    for o in obs {
        progress += o.confirmed_progress;
        quota += o.quota_pct.max(0.0);
        rating_m += o.owner_rating_minutes.max(0.0);
        talk_m += o.owner_talk_minutes.max(0.0);
        debrief_m += o.owner_debrief_minutes.max(0.0);
        for m in &o.distinct_mechanisms_steered {
            steered_set.insert(m.clone());
            all_set.insert(m.clone());
        }
        for m in &o.distinct_mechanisms_unsteered {
            unsteered_set.insert(m.clone());
            all_set.insert(m.clone());
        }
    }

    let total_owner_minutes = rating_m + talk_m + debrief_m;
    let progress_per_quota_pct = if quota > 1e-12 { progress / quota } else { 0.0 };
    let progress_per_owner_minute = if total_owner_minutes > 1e-12 {
        progress / total_owner_minutes
    } else {
        0.0
    };

    E9ArmSummary {
        arm,
        observations: obs.len(),
        confirmed_progress: progress,
        quota_pct: quota,
        owner_rating_minutes: rating_m,
        owner_talk_minutes: talk_m,
        owner_debrief_minutes: debrief_m,
        total_owner_minutes,
        progress_per_quota_pct,
        progress_per_owner_minute,
        distinct_mechanisms_steered: steered_set.len(),
        distinct_mechanisms_unsteered: unsteered_set.len(),
        distinct_mechanisms_total: all_set.len(),
    }
}

// ---------------------------------------------------------------------------
// Deterministic offline stub for M6 tests
// ---------------------------------------------------------------------------

/// Offline stub implementing [`StrategistSessionRunner`] with scripted responses and call capture.
pub struct StubStrategistRunner {
    responses: Mutex<Vec<StrategistSessionResponse>>,
    fallback_response: StrategistSessionResponse,
    captured_contexts: Mutex<Vec<StrategistSessionContext>>,
}

impl StubStrategistRunner {
    pub fn with_single(response: StrategistSessionResponse) -> Self {
        Self {
            responses: Mutex::new(Vec::new()),
            fallback_response: response,
            captured_contexts: Mutex::new(Vec::new()),
        }
    }

    pub fn with_sequence(
        responses: Vec<StrategistSessionResponse>,
        fallback: StrategistSessionResponse,
    ) -> Self {
        Self {
            responses: Mutex::new(responses),
            fallback_response: fallback,
            captured_contexts: Mutex::new(Vec::new()),
        }
    }

    pub fn call_count(&self) -> usize {
        self.captured_contexts
            .lock()
            .expect("lock captured_contexts")
            .len()
    }

    pub fn captured_contexts(&self) -> Vec<StrategistSessionContext> {
        self.captured_contexts
            .lock()
            .expect("lock captured_contexts")
            .clone()
    }
}

impl StrategistSessionRunner for StubStrategistRunner {
    fn run_session(&self, ctx: &StrategistSessionContext) -> Result<StrategistSessionResponse> {
        self.captured_contexts
            .lock()
            .expect("lock captured_contexts")
            .push(ctx.clone());
        let mut queue = self.responses.lock().expect("lock responses");
        if !queue.is_empty() {
            Ok(queue.remove(0))
        } else {
            Ok(self.fallback_response.clone())
        }
    }
}
