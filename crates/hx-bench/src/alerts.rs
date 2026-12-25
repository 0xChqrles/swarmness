//! Push alert dispatcher and outside heartbeat watcher (M1-10, 09-owner-controls.md §6).
//!
//! Privacy invariants (09-owner-controls.md §6.1, M1-10):
//! - Every alert carries only a fixed code, a fixed short message, and an optional opaque record ID.
//! - Alerts NEVER carry private statements, prices, patches, or local filesystem paths.
//! - One alert per `(code, record_id)` is sent until the condition is resolved.
//! - Every sent alert is logged to the ledger as `alert.sent` with delivery status.
//! - The outside heartbeat watcher (`HeartbeatWatcher` / `hx-heartbeat`) runs independently of
//!   the supervisor, reads `events.jsonl` strictly read-only, and sends one `heartbeat_missed`
//!   push alert when no `heartbeat.sent` appears within the grace window after a fixed hour.

use crate::common::{atomic_write_json, BenchError, Result};
use chrono::{DateTime, Duration, NaiveTime, TimeZone, Utc};
use hx_core::Ledger;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::BTreeSet;
use std::fs::{self, File, OpenOptions};
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Mutex;
use std::time::{Duration as StdDuration, Instant};

#[cfg(unix)]
use std::os::unix::process::CommandExt;

/// Default timeout for external webhook/command alert sinks (10 seconds).
pub const DEFAULT_COMMAND_ALERT_TIMEOUT: StdDuration = StdDuration::from_secs(10);

/// Default grace period after a fixed heartbeat hour before alerting (09-owner-controls.md §6.2).
pub const DEFAULT_HEARTBEAT_GRACE_MINUTES: u32 = 15;

/// Alert codes specified in `09-owner-controls.md` §6.1.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AlertCode {
    ProvidersAllWaiting,
    LimitWithoutReset,
    ThrottlePersists,
    QuestionFailedTwice,
    RefusedBySafeguards,
    SignInLost,
    ToolDenied,
    BillingGuard,
    ToolVersionChanged,
    RestartsRepeated,
    OfflineLong,
    EvaluatorHeld,
    AcceptancesFrozen,
    LegTampered,
    DiskLow,
    ReleaseRefused,
    ReleaseUnknown,
    HeartbeatMissed,
    ReleaseRecommended,
    ExportRefused,
    EvaluatorTaken,
    BarMoved,
    QuotaJump,
    LegOverCap,
    LeaseEnding,
}

impl AlertCode {
    /// Canonical wire string from `09-owner-controls.md` §6.1.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::ProvidersAllWaiting => "providers_all_waiting",
            Self::LimitWithoutReset => "limit_without_reset",
            Self::ThrottlePersists => "throttle_persists",
            Self::QuestionFailedTwice => "question_failed_twice",
            Self::RefusedBySafeguards => "refused_by_safeguards",
            Self::SignInLost => "sign_in_lost",
            Self::ToolDenied => "tool_denied",
            Self::BillingGuard => "billing_guard",
            Self::ToolVersionChanged => "tool_version_changed",
            Self::RestartsRepeated => "restarts_repeated",
            Self::OfflineLong => "offline_long",
            Self::EvaluatorHeld => "evaluator_held",
            Self::AcceptancesFrozen => "acceptances_frozen",
            Self::LegTampered => "leg_tampered",
            Self::DiskLow => "disk_low",
            Self::ReleaseRefused => "release_refused",
            Self::ReleaseUnknown => "release_unknown",
            Self::HeartbeatMissed => "heartbeat_missed",
            Self::ReleaseRecommended => "release_recommended",
            Self::ExportRefused => "export_refused",
            Self::EvaluatorTaken => "evaluator_taken",
            Self::BarMoved => "bar_moved",
            Self::QuotaJump => "quota_jump",
            Self::LegOverCap => "leg_over_cap",
            Self::LeaseEnding => "lease_ending",
        }
    }

    /// Parse a canonical wire string back into an `AlertCode`.
    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "providers_all_waiting" => Some(Self::ProvidersAllWaiting),
            "limit_without_reset" => Some(Self::LimitWithoutReset),
            "throttle_persists" => Some(Self::ThrottlePersists),
            "question_failed_twice" => Some(Self::QuestionFailedTwice),
            "refused_by_safeguards" => Some(Self::RefusedBySafeguards),
            "sign_in_lost" => Some(Self::SignInLost),
            "tool_denied" => Some(Self::ToolDenied),
            "billing_guard" => Some(Self::BillingGuard),
            "tool_version_changed" => Some(Self::ToolVersionChanged),
            "restarts_repeated" => Some(Self::RestartsRepeated),
            "offline_long" => Some(Self::OfflineLong),
            "evaluator_held" => Some(Self::EvaluatorHeld),
            "acceptances_frozen" => Some(Self::AcceptancesFrozen),
            "leg_tampered" => Some(Self::LegTampered),
            "disk_low" => Some(Self::DiskLow),
            "release_refused" => Some(Self::ReleaseRefused),
            "release_unknown" => Some(Self::ReleaseUnknown),
            "heartbeat_missed" => Some(Self::HeartbeatMissed),
            "release_recommended" => Some(Self::ReleaseRecommended),
            "export_refused" => Some(Self::ExportRefused),
            "evaluator_taken" => Some(Self::EvaluatorTaken),
            "bar_moved" => Some(Self::BarMoved),
            "quota_jump" => Some(Self::QuotaJump),
            "leg_over_cap" => Some(Self::LegOverCap),
            "lease_ending" => Some(Self::LeaseEnding),
            _ => None,
        }
    }

    /// Fixed, privacy-safe alert message (never contains statements, prices, patches, or paths).
    pub fn fixed_text(self) -> &'static str {
        match self {
            Self::ProvidersAllWaiting => "all providers are waiting for a limit or pace",
            Self::LimitWithoutReset => "provider limit persists without a reset time",
            Self::ThrottlePersists => "provider throttling persists after back-off",
            Self::QuestionFailedTwice => "question failed twice and stopped for owner decision",
            Self::RefusedBySafeguards => "model safeguards refused a brief; awaiting owner",
            Self::SignInLost => "provider sign-in lost; provider disabled",
            Self::ToolDenied => "vendor tool denied a call; adapter quarantined",
            Self::BillingGuard => "billing guard tripped; no leg will start",
            Self::ToolVersionChanged => "vendor tool version changed; adapter quarantined",
            Self::RestartsRepeated => "supervisor restarted repeatedly",
            Self::OfflineLong => "host was offline or asleep for an extended period",
            Self::EvaluatorHeld => "evaluator held by another user for 60 minutes",
            Self::AcceptancesFrozen => "acceptances frozen due to null history drift",
            Self::LegTampered => "leg attempted a forbidden write or tamper and was ended",
            Self::DiskLow => "disk passed watermark; new legs stopped",
            Self::ReleaseRefused => "official submission was refused",
            Self::ReleaseUnknown => "official submission reply was lost; check public list",
            Self::HeartbeatMissed => "supervisor heartbeat missed past grace window",
            Self::ReleaseRecommended => "release rule recommends a staged tree for review",
            Self::ExportRefused => "export filter refused a staged tree",
            Self::EvaluatorTaken => "evaluator unavailable while a release needs measurement",
            Self::BarMoved => "official bar or step changed",
            Self::QuotaJump => "leg used unusually high quota for its kind",
            Self::LegOverCap => "leg exceeded quota cap; kind held on provider",
            Self::LeaseEnding => "lease ends within 60 minutes while questions remain open",
        }
    }
}

/// Sanitized push alert payload (09-owner-controls.md §6.1).
///
/// By construction, carries only code, fixed text, optional opaque record ID, and UTC timestamp.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AlertPayload {
    pub code: String,
    pub text: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub record: Option<String>,
    pub at: DateTime<Utc>,
}

/// Validates that an optional record ID is a short, opaque identifier without paths or private text.
pub fn validate_record_id(record_id: Option<&str>) -> Result<Option<String>> {
    let Some(raw) = record_id else {
        return Ok(None);
    };
    if raw.is_empty() || raw.len() > 64 {
        return Err(BenchError::InvalidJob(format!(
            "alert record id must be 1..=64 chars, got length {}",
            raw.len()
        )));
    }
    if !raw
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
    {
        return Err(BenchError::InvalidJob(
            "alert record id must contain only ASCII alphanumeric, '_' or '-' (no paths or private text)"
                .to_string(),
        ));
    }
    Ok(Some(raw.to_string()))
}

/// Pluggable delivery channel for push alerts (file, webhook/command, or in-memory stub).
pub trait AlertSink: Send + Sync {
    /// Deliver one sanitized alert payload. Returns `Err(reason)` if delivery failed.
    fn send(&self, alert: &AlertPayload) -> std::result::Result<(), String>;
}

/// Push sink that appends one JSON line per alert to a file (suitable for local relays & tests).
pub struct FileAlertSink {
    path: PathBuf,
}

impl FileAlertSink {
    pub fn new(path: impl Into<PathBuf>) -> Self {
        Self { path: path.into() }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }
}

impl AlertSink for FileAlertSink {
    fn send(&self, alert: &AlertPayload) -> std::result::Result<(), String> {
        if let Some(parent) = self.path.parent() {
            fs::create_dir_all(parent).map_err(|e| format!("create alert dir failed: {e}"))?;
        }
        let mut f = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&self.path)
            .map_err(|e| format!("open alert file failed: {e}"))?;
        let line = serde_json::to_string(alert).map_err(|e| format!("serialize alert: {e}"))?;
        writeln!(f, "{line}").map_err(|e| format!("write alert failed: {e}"))?;
        f.sync_all()
            .map_err(|e| format!("sync alert failed: {e}"))?;
        Ok(())
    }
}

/// Push sink that invokes an external webhook/notification program, passing sanitized alert JSON on stdin.
pub struct CommandAlertSink {
    program: PathBuf,
    args: Vec<String>,
    timeout: StdDuration,
}

impl CommandAlertSink {
    pub fn new(program: impl Into<PathBuf>, args: Vec<String>) -> Self {
        Self {
            program: program.into(),
            args,
            timeout: DEFAULT_COMMAND_ALERT_TIMEOUT,
        }
    }

    /// Override the maximum time to wait for the external alert command before killing its process group.
    pub fn with_timeout(mut self, timeout: StdDuration) -> Self {
        self.timeout = timeout.max(StdDuration::from_millis(50));
        self
    }
}

impl AlertSink for CommandAlertSink {
    fn send(&self, alert: &AlertPayload) -> std::result::Result<(), String> {
        let payload = serde_json::to_vec(alert).map_err(|e| format!("serialize alert: {e}"))?;
        let mut cmd = Command::new(&self.program);
        cmd.args(&self.args)
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        #[cfg(unix)]
        cmd.process_group(0);

        let mut child = cmd
            .spawn()
            .map_err(|e| format!("spawn alert sink failed: {e}"))?;
        let child_pid = child.id();

        if let Some(mut stdin) = child.stdin.take() {
            if let Err(e) = stdin.write_all(&payload) {
                if e.kind() != std::io::ErrorKind::BrokenPipe {
                    #[cfg(unix)]
                    let _ = hx_adapters::adapter::stop_process_group(
                        child_pid,
                        StdDuration::from_millis(200),
                    );
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err(format!("write alert sink stdin failed: {e}"));
                }
            }
        }

        let deadline = Instant::now() + self.timeout;
        loop {
            match child.try_wait() {
                Ok(Some(status)) => {
                    return if status.success() {
                        Ok(())
                    } else {
                        Err(format!(
                            "alert sink exited with status {}",
                            status.code().unwrap_or(-1)
                        ))
                    };
                }
                Ok(None) => {
                    if Instant::now() >= deadline {
                        #[cfg(unix)]
                        let _ = hx_adapters::adapter::stop_process_group(
                            child_pid,
                            StdDuration::from_millis(200),
                        );
                        let _ = child.kill();
                        let _ = child.wait();
                        return Err(format!(
                            "alert sink timed out after {}ms",
                            self.timeout.as_millis()
                        ));
                    }
                    std::thread::sleep(StdDuration::from_millis(10));
                }
                Err(e) => {
                    #[cfg(unix)]
                    let _ = hx_adapters::adapter::stop_process_group(
                        child_pid,
                        StdDuration::from_millis(200),
                    );
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err(format!("wait alert sink failed: {e}"));
                }
            }
        }
    }
}

/// In-memory stub alert sink for automated tests.
#[derive(Default)]
pub struct MemoryAlertSink {
    sent: Mutex<Vec<AlertPayload>>,
    fail_next: Mutex<bool>,
}

impl MemoryAlertSink {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn set_failing(&self, failing: bool) {
        *self.fail_next.lock().expect("lock fail_next") = failing;
    }

    pub fn alerts(&self) -> Vec<AlertPayload> {
        self.sent.lock().expect("lock sent").clone()
    }

    pub fn count(&self) -> usize {
        self.sent.lock().expect("lock sent").len()
    }
}

impl AlertSink for MemoryAlertSink {
    fn send(&self, alert: &AlertPayload) -> std::result::Result<(), String> {
        if *self.fail_next.lock().expect("lock fail_next") {
            return Err("simulated delivery failure".to_string());
        }
        self.sent.lock().expect("lock sent").push(alert.clone());
        Ok(())
    }
}

/// Result of attempting to dispatch an alert.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AlertDispatchOutcome {
    /// Alert was dispatched (delivery may have succeeded or failed; both are logged in the ledger).
    Sent {
        delivered: bool,
        payload: AlertPayload,
    },
    /// Suppressed because an unresolved alert with the same `(code, record_id)` is already active.
    Deduplicated,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct PersistedAlertState {
    #[serde(default)]
    active: Vec<(AlertCode, Option<String>)>,
    #[serde(default)]
    undelivered: Vec<(AlertCode, Option<String>)>,
}

/// Deduplicating alert dispatcher that logs `alert.sent` to the ledger (09-owner-controls.md §6.1).
pub struct AlertDispatcher<S: AlertSink> {
    sink: S,
    active: BTreeSet<(AlertCode, Option<String>)>,
    undelivered: BTreeSet<(AlertCode, Option<String>)>,
    state_file: Option<PathBuf>,
}

impl<S: AlertSink> AlertDispatcher<S> {
    pub fn new(sink: S) -> Self {
        Self {
            sink,
            active: BTreeSet::new(),
            undelivered: BTreeSet::new(),
            state_file: None,
        }
    }

    /// Construct a dispatcher whose active and undelivered alert sets persist across restarts.
    pub fn with_state_file(sink: S, state_file: impl Into<PathBuf>) -> Self {
        let path = state_file.into();
        let persisted = fs::read_to_string(&path)
            .ok()
            .and_then(|raw| serde_json::from_str::<PersistedAlertState>(&raw).ok())
            .unwrap_or_default();
        Self {
            sink,
            active: persisted.active.into_iter().collect(),
            undelivered: persisted.undelivered.into_iter().collect(),
            state_file: Some(path),
        }
    }

    pub fn sink(&self) -> &S {
        &self.sink
    }

    /// Returns whether `(code, record_id)` is currently active (already delivered and unresolved).
    pub fn is_active(&self, code: AlertCode, record_id: Option<&str>) -> bool {
        let key = (code, record_id.map(ToOwned::to_owned));
        self.active.contains(&key)
    }

    /// Returns the number of unresolved alerts whose delivery failed and has not yet succeeded.
    pub fn undelivered_count(&self) -> usize {
        self.undelivered.len()
    }

    fn persist_state(&self) {
        if let Some(ref path) = self.state_file {
            let state = PersistedAlertState {
                active: self.active.iter().cloned().collect(),
                undelivered: self.undelivered.iter().cloned().collect(),
            };
            let _ = atomic_write_json(path, &state);
        }
    }

    /// Emit an alert if `(code, record_id)` is not already active (delivered).
    ///
    /// Always records `alert.sent` in `ledger` (when provided) with `delivered: true|false`.
    /// Only marks `(code, record_id)` as active/deduped when `delivered == true`, so failed
    /// deliveries can be retried until actually delivered.
    pub fn emit(
        &mut self,
        code: AlertCode,
        record_id: Option<&str>,
        now: DateTime<Utc>,
        ledger: Option<&mut Ledger>,
    ) -> Result<AlertDispatchOutcome> {
        let clean_record = validate_record_id(record_id)?;
        let key = (code, clean_record.clone());
        if self.active.contains(&key) {
            return Ok(AlertDispatchOutcome::Deduplicated);
        }

        let payload = AlertPayload {
            code: code.as_str().to_string(),
            text: code.fixed_text().to_string(),
            record: clean_record.clone(),
            at: now,
        };
        let delivered = self.sink.send(&payload).is_ok();
        if delivered {
            self.undelivered.remove(&key);
            self.active.insert(key);
        } else {
            self.undelivered.insert(key);
        }
        self.persist_state();

        if let Some(ledger) = ledger {
            let mut data = json!({
                "code": payload.code,
                "text": payload.text,
                "delivered": delivered,
            });
            if let Some(ref rec) = payload.record {
                data["record"] = Value::String(rec.clone());
            }
            ledger.append("alert.sent", "supervisor", data)?;
        }

        Ok(AlertDispatchOutcome::Sent { delivered, payload })
    }

    /// Mark `(code, record_id)` as resolved so a future occurrence will alert again.
    pub fn resolve(&mut self, code: AlertCode, record_id: Option<&str>) -> bool {
        let key = (code, record_id.map(ToOwned::to_owned));
        let removed_active = self.active.remove(&key);
        let removed_undeliv = self.undelivered.remove(&key);
        if removed_active || removed_undeliv {
            self.persist_state();
        }
        removed_active
    }
}

/// Counts carried in a supervisor heartbeat (09-owner-controls.md §6.2: counts only, no private data).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct HeartbeatCounts {
    pub legs_running: usize,
    pub jobs_queued: usize,
    pub alerts_undelivered: usize,
}

/// Supervisor-side heartbeat emitter: writes `heartbeat.sent` to the ledger.
pub fn emit_heartbeat(
    ledger: &mut Ledger,
    run_id: &str,
    counts: HeartbeatCounts,
    delivered: bool,
) -> Result<()> {
    let clean_run = validate_record_id(Some(run_id))?.unwrap_or_else(|| "run".to_string());
    ledger.append(
        "heartbeat.sent",
        "supervisor",
        json!({
            "delivered": delivered,
            "run": clean_run,
            "legs_running": counts.legs_running,
            "jobs_queued": counts.jobs_queued,
            "alerts_undelivered": counts.alerts_undelivered,
        }),
    )?;
    Ok(())
}

/// Configuration for the independent outside heartbeat watcher (09-owner-controls.md §6.2).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HeartbeatWatcherConfig {
    /// Fixed UTC hours (0..=23) when a heartbeat is expected each day.
    pub fixed_hours_utc: Vec<u32>,
    /// Grace period in minutes after each fixed hour (default 15).
    pub grace_minutes: u32,
}

impl Default for HeartbeatWatcherConfig {
    fn default() -> Self {
        Self {
            fixed_hours_utc: vec![8],
            grace_minutes: DEFAULT_HEARTBEAT_GRACE_MINUTES,
        }
    }
}

impl HeartbeatWatcherConfig {
    pub fn validate(&self) -> Result<()> {
        if self.fixed_hours_utc.is_empty() {
            return Err(BenchError::InvalidJob(
                "heartbeat watcher requires at least one fixed UTC hour".to_string(),
            ));
        }
        for &h in &self.fixed_hours_utc {
            if h >= 24 {
                return Err(BenchError::InvalidJob(format!(
                    "heartbeat fixed hour must be in 0..=23, got {h}"
                )));
            }
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct HeartbeatWatcherState {
    /// Timestamp of the last scheduled window for which a `heartbeat_missed` alert was sent.
    last_alerted_scheduled: Option<DateTime<Utc>>,
    /// Whether the supervisor is currently considered dead/missed (prevents repeated alerts across windows).
    missed_alert_active: bool,
}

/// Result of one outside heartbeat check.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum HeartbeatCheckResult {
    /// Current time is before `scheduled + grace_minutes`.
    WithinGrace {
        scheduled: DateTime<Utc>,
        deadline: DateTime<Utc>,
    },
    /// A `heartbeat.sent` event was observed for the most recent scheduled window.
    Ok {
        scheduled: DateTime<Utc>,
        last_heartbeat: DateTime<Utc>,
    },
    /// Heartbeat was missed past grace and one `heartbeat_missed` alert was dispatched.
    MissedAlertSent {
        scheduled: DateTime<Utc>,
        last_heartbeat: Option<DateTime<Utc>>,
        delivered: bool,
    },
    /// Heartbeat is still missed, but one alert was already sent for this outage.
    AlreadyAlerted {
        scheduled: DateTime<Utc>,
        last_heartbeat: Option<DateTime<Utc>>,
    },
}

/// Independent outside heartbeat watcher (M1-T01u, 09-owner-controls.md §6.2).
///
/// Opens `events.jsonl` strictly read-only and never writes to the ledger (D1).
pub struct HeartbeatWatcher {
    config: HeartbeatWatcherConfig,
    state_file: Option<PathBuf>,
    state: HeartbeatWatcherState,
}

impl HeartbeatWatcher {
    pub fn new(config: HeartbeatWatcherConfig, state_file: Option<PathBuf>) -> Result<Self> {
        config.validate()?;
        let state = match &state_file {
            Some(path) if path.exists() => {
                let raw = fs::read_to_string(path)?;
                serde_json::from_str(&raw).unwrap_or_default()
            }
            _ => HeartbeatWatcherState::default(),
        };
        Ok(Self {
            config,
            state_file,
            state,
        })
    }

    /// Compute the most recent scheduled heartbeat instant `<= now`.
    pub fn most_recent_scheduled(&self, now: DateTime<Utc>) -> DateTime<Utc> {
        let today = now.date_naive();
        let yesterday = today - Duration::days(1);
        let mut best: Option<DateTime<Utc>> = None;
        for date in [yesterday, today] {
            for &hour in &self.config.fixed_hours_utc {
                if let Some(time) = NaiveTime::from_hms_opt(hour, 0, 0) {
                    let dt = Utc.from_utc_datetime(&date.and_time(time));
                    if dt <= now && best.is_none_or(|b| dt > b) {
                        best = Some(dt);
                    }
                }
            }
        }
        best.unwrap_or(now)
    }

    /// Check `events_path` (read-only) at `now`, emitting at most one `heartbeat_missed` push alert
    /// if the supervisor missed its heartbeat past the grace window.
    pub fn check_at(
        &mut self,
        now: DateTime<Utc>,
        events_path: &Path,
        sink: &dyn AlertSink,
    ) -> Result<HeartbeatCheckResult> {
        let scheduled = self.most_recent_scheduled(now);
        let deadline = scheduled + Duration::minutes(i64::from(self.config.grace_minutes));
        let last_heartbeat = read_latest_heartbeat_timestamp(events_path)?;

        if let Some(hb) = last_heartbeat {
            if hb >= scheduled {
                if self.state.missed_alert_active || self.state.last_alerted_scheduled.is_some() {
                    self.state.missed_alert_active = false;
                    self.state.last_alerted_scheduled = None;
                    self.persist_state()?;
                }
                return Ok(HeartbeatCheckResult::Ok {
                    scheduled,
                    last_heartbeat: hb,
                });
            }
        }

        if now < deadline {
            return Ok(HeartbeatCheckResult::WithinGrace {
                scheduled,
                deadline,
            });
        }

        // Past deadline with no heartbeat since `scheduled`.
        if self.state.missed_alert_active {
            return Ok(HeartbeatCheckResult::AlreadyAlerted {
                scheduled,
                last_heartbeat,
            });
        }

        let payload = AlertPayload {
            code: AlertCode::HeartbeatMissed.as_str().to_string(),
            text: AlertCode::HeartbeatMissed.fixed_text().to_string(),
            record: None,
            at: now,
        };
        let delivered = sink.send(&payload).is_ok();
        if delivered {
            self.state.missed_alert_active = true;
            self.state.last_alerted_scheduled = Some(scheduled);
            self.persist_state()?;
        }

        Ok(HeartbeatCheckResult::MissedAlertSent {
            scheduled,
            last_heartbeat,
            delivered,
        })
    }

    fn persist_state(&self) -> Result<()> {
        if let Some(ref path) = self.state_file {
            atomic_write_json(path, &self.state)?;
        }
        Ok(())
    }
}

/// Strictly read-only scan of `events.jsonl` for the latest `heartbeat.sent` timestamp.
pub fn read_latest_heartbeat_timestamp(events_path: &Path) -> Result<Option<DateTime<Utc>>> {
    if !events_path.exists() {
        return Ok(None);
    }
    let file = File::open(events_path)?;
    let mut reader = BufReader::new(file);
    let mut latest: Option<DateTime<Utc>> = None;
    let mut buf = Vec::new();

    loop {
        buf.clear();
        let n = match reader.read_until(b'\n', &mut buf) {
            Ok(n) => n,
            Err(_) => break,
        };
        if n == 0 {
            break;
        }
        let Ok(line) = std::str::from_utf8(&buf) else {
            // Skip invalid UTF-8 lines without aborting the scan of subsequent lines.
            continue;
        };
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let Ok(val) = serde_json::from_str::<Value>(trimmed) else {
            // Tolerate a torn last line without modifying the ledger.
            continue;
        };
        if val.get("type").and_then(Value::as_str) == Some("heartbeat.sent") {
            if let Some(ts_str) = val.get("ts").and_then(Value::as_str) {
                if let Ok(dt) = DateTime::parse_from_rfc3339(ts_str) {
                    let utc = dt.with_timezone(&Utc);
                    if latest.is_none_or(|prev| utc > prev) {
                        latest = Some(utc);
                    }
                }
            }
        }
    }
    Ok(latest)
}
