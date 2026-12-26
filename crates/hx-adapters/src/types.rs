//! Shared adapter data types matching `06-adapters.md`, `07-quota.md`, and `02-data-model.md`.

use std::collections::BTreeMap;
use std::fmt;
use std::path::PathBuf;

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

/// Confidentiality clearance class (`08-privacy-and-release.md`, `02-data-model.md` §2).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Clearance {
    Open,
    Private,
    Sealed,
}

impl Clearance {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Open => "open",
            Self::Private => "private",
            Self::Sealed => "sealed",
        }
    }
}

impl fmt::Display for Clearance {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Official vendor tools / providers (`02-data-model.md` §2).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProviderKind {
    Claude,
    Codex,
    Agy,
}

impl ProviderKind {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Claude => "claude",
            Self::Codex => "codex",
            Self::Agy => "agy",
        }
    }

    pub fn family(&self) -> &'static str {
        match self {
            Self::Claude => "claude",
            Self::Codex => "gpt",
            Self::Agy => "gemini",
        }
    }

    /// Documented session ceiling (`06-adapters.md` §7).
    pub fn default_session_ceiling(&self) -> u32 {
        match self {
            Self::Claude => 4,
            Self::Codex => 2,
            Self::Agy => 2,
        }
    }
}

impl fmt::Display for ProviderKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Refusal reasons from `preflight()` (`06-adapters.md` §2.1).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PreflightRefusalReason {
    BinaryMissing,
    VersionChanged,
    DoctorMissing,
    DoctorFailed,
    ApiKeyPresent,
    OverflowNotAttested,
    NotSignedIn,
    Quarantined,
    Disabled,
    BareFlagForbidden,
}

impl PreflightRefusalReason {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::BinaryMissing => "binary_missing",
            Self::VersionChanged => "version_changed",
            Self::DoctorMissing => "doctor_missing",
            Self::DoctorFailed => "doctor_failed",
            Self::ApiKeyPresent => "api_key_present",
            Self::OverflowNotAttested => "overflow_not_attested",
            Self::NotSignedIn => "not_signed_in",
            Self::Quarantined => "quarantined",
            Self::Disabled => "disabled",
            Self::BareFlagForbidden => "bare_flag_forbidden",
        }
    }

    /// Whether this refusal must raise an owner alert (`06-adapters.md` §2.1).
    pub fn should_alert(&self) -> bool {
        matches!(
            self,
            Self::ApiKeyPresent
                | Self::OverflowNotAttested
                | Self::VersionChanged
                | Self::NotSignedIn
                | Self::BareFlagForbidden
        )
    }

    /// Whether this refusal places the adapter in quarantine (`06-adapters.md` §2.1, §8).
    pub fn should_quarantine(&self) -> bool {
        matches!(self, Self::VersionChanged | Self::DoctorFailed)
    }
}

impl fmt::Display for PreflightRefusalReason {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Output of `Adapter::preflight()` (`06-adapters.md` §2.1).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PreflightOutcome {
    pub ok: bool,
    pub tool: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tool_version: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub clearance: Option<Clearance>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<PreflightRefusalReason>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
    pub checked_at: DateTime<Utc>,
}

impl PreflightOutcome {
    pub fn ok(
        tool: impl Into<String>,
        tool_version: impl Into<String>,
        clearance: Clearance,
        checked_at: DateTime<Utc>,
    ) -> Self {
        Self {
            ok: true,
            tool: tool.into(),
            tool_version: Some(tool_version.into()),
            clearance: Some(clearance),
            reason: None,
            detail: None,
            checked_at,
        }
    }

    pub fn refused(
        tool: impl Into<String>,
        reason: PreflightRefusalReason,
        detail: Option<String>,
        checked_at: DateTime<Utc>,
    ) -> Self {
        Self {
            ok: false,
            tool: tool.into(),
            tool_version: None,
            clearance: None,
            reason: Some(reason),
            detail,
            checked_at,
        }
    }
}

/// The `window` of a row that says one thing only: the vendor would bill usage beyond the plan.
pub const PAID_USAGE: &str = "paid extra usage";

/// One row returned by `Adapter::probe_quota()` (`06-adapters.md` §2.2).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct QuotaProbeRow {
    pub provider: String,
    pub window: String,
    /// Fraction of the window used in `[0.0, 1.0]`. `None` when unknown (never guessed).
    pub used_fraction: Option<f64>,
    /// Future reset timestamp, or `None` when the tool did not report one.
    pub resets_at: Option<DateTime<Utc>>,
    /// Explicit window duration in seconds if reported by the tool (e.g. Codex `windowDurationMins`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub window_duration_secs: Option<i64>,
    pub source: String,
    /// Harness-stamped observation time.
    pub observed_at: DateTime<Utc>,
}

impl QuotaProbeRow {
    pub(crate) fn paid_usage(provider: &str, now: DateTime<Utc>) -> Self {
        Self {
            provider: provider.to_string(),
            window: PAID_USAGE.to_string(),
            used_fraction: None,
            resets_at: None,
            window_duration_secs: None,
            source: "probe".to_string(),
            observed_at: now,
        }
    }
}

/// Ceilings supplied to `Adapter::start()` (`06-adapters.md` §2.3).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LegCeilings {
    /// Agent-time ceiling in seconds (default 5400 = 90 minutes, D15).
    pub agent_seconds: u64,
    #[serde(default)]
    pub input_tokens: Option<u64>,
    #[serde(default)]
    pub quota_points: Option<f64>,
}

impl Default for LegCeilings {
    fn default() -> Self {
        Self {
            agent_seconds: 5400,
            input_tokens: None,
            quota_points: None,
        }
    }
}

/// Input to `Adapter::start()` (`06-adapters.md` §2.3).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LegStartSpec {
    pub leg: String,
    pub question: String,
    pub tool: String,
    pub model: String,
    /// Root directory of the leg's local clone in zone W.
    pub clone: PathBuf,
    /// Path to `brief.md` (relative to `clone` or absolute).
    pub brief: PathBuf,
    /// Harness-owned directory for raw audit stdout/stderr capture.
    pub raw_dir: PathBuf,
    #[serde(default)]
    pub ceilings: LegCeilings,
    /// Pack-declared build environment variables (checked against the API-key guard).
    #[serde(default)]
    pub pack_env: BTreeMap<String, String>,
}

/// Why the harness itself stopped a running leg (`06-adapters.md` §2.6).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StopReason {
    Ceiling,
    Verdict,
    Hung,
    OwnerStop,
    Limit,
}

impl StopReason {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Ceiling => "ceiling",
            Self::Verdict => "verdict",
            Self::Hung => "hung",
            Self::OwnerStop => "owner_stop",
            Self::Limit => "limit",
        }
    }
}

/// Handle returned by `Adapter::start()` and `Adapter::resume()` (`06-adapters.md` §2.3).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionHandle {
    pub leg: String,
    pub tool: String,
    pub tool_version: String,
    pub pid: u32,
    pub pgid: u32,
    pub session: Option<String>,
    #[serde(default)]
    pub clone: PathBuf,
    pub raw_stdout: PathBuf,
    pub raw_stderr: PathBuf,
    pub started_at: DateTime<Utc>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stopped_by_harness: Option<StopReason>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exit_code: Option<i32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub signal: Option<i32>,
    /// Pack-declared build environment variables preserved across `resume()` calls.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub pack_env: BTreeMap<String, String>,
}

/// Token counts by type (`02-data-model.md` §5.4, §9.3).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TokenCounts {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub input: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cached_input: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cache_creation: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reasoning: Option<u64>,
}

impl TokenCounts {
    /// Total prompt/context input tokens (direct + cached + cache creation).
    pub fn total_input(&self) -> u64 {
        self.input.unwrap_or(0) + self.cached_input.unwrap_or(0) + self.cache_creation.unwrap_or(0)
    }

    pub fn is_empty(&self) -> bool {
        self.input.is_none()
            && self.cached_input.is_none()
            && self.cache_creation.is_none()
            && self.output.is_none()
            && self.reasoning.is_none()
    }

    pub fn add_assign(&mut self, other: &TokenCounts) {
        fn add_opt(a: &mut Option<u64>, b: Option<u64>) {
            if let Some(bv) = b {
                *a = Some(a.unwrap_or(0) + bv);
            }
        }
        add_opt(&mut self.input, other.input);
        add_opt(&mut self.cached_input, other.cached_input);
        add_opt(&mut self.cache_creation, other.cache_creation);
        add_opt(&mut self.output, other.output);
        add_opt(&mut self.reasoning, other.reasoning);
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ToolPhase {
    Start,
    End,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LimitWhat {
    Quota,
    Throttle,
    Unknown,
}

/// The five normalised event variants (`02-data-model.md` §9.3, `06-adapters.md` §2.4).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum NormalEventKind {
    Text {
        chars: usize,
        text: String,
    },
    Tool {
        name: String,
        phase: ToolPhase,
        ok: Option<bool>,
        denied: bool,
        summary: String,
    },
    Usage {
        tokens: TokenCounts,
        cumulative: bool,
    },
    Limit {
        what: LimitWhat,
        window: Option<String>,
        used: Option<f64>,
        resets_at: Option<DateTime<Utc>>,
        raw_text: String,
    },
    End {
        exit_code: Option<i32>,
        signal: Option<i32>,
        reported: Option<String>,
        is_error: bool,
    },
}

/// One line in `normal.stream.jsonl` (`02-data-model.md` §9.3).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct NormalEvent {
    pub v: u32,
    pub n: u64,
    pub ts: DateTime<Utc>,
    #[serde(flatten)]
    pub kind: NormalEventKind,
}

impl NormalEvent {
    pub fn new(n: u64, ts: DateTime<Utc>, kind: NormalEventKind) -> Self {
        Self { v: 1, n, ts, kind }
    }
}

/// Result of parsing a raw vendor stream into normalised events.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ParsedStream {
    pub events: Vec<NormalEvent>,
    /// Valid JSON lines that no mapping rule consumed (kept in raw stream only).
    pub unmapped_lines: usize,
    /// Lines that failed JSON parsing (counted and skipped without crashing).
    pub malformed_lines: usize,
    pub session_id: Option<String>,
    pub auth_error: Option<String>,
    pub refused_error: Option<String>,
    pub context_error: Option<String>,
    /// The tool's own words for its last error, also when no rule knows them (a wrong model name).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_error: Option<String>,
    /// Inline quota readings observed inside the stream (e.g. `rate_limit_event`, `system/api_retry`).
    pub quota_samples: Vec<QuotaProbeRow>,
}

impl ParsedStream {
    /// Returns the last `usage` event's token counts, if any.
    pub fn last_usage(&self) -> Option<(&TokenCounts, bool)> {
        self.events.iter().rev().find_map(|ev| match &ev.kind {
            NormalEventKind::Usage { tokens, cumulative } => Some((tokens, *cumulative)),
            _ => None,
        })
    }

    /// Computes total input tokens seen by the session (accounting for cumulative vs delta events).
    pub fn effective_input_tokens(&self) -> u64 {
        let mut running = 0u64;
        for ev in &self.events {
            if let NormalEventKind::Usage { tokens, cumulative } = &ev.kind {
                let inp = tokens.total_input();
                if *cumulative {
                    running = inp;
                } else {
                    running += inp;
                }
            }
        }
        running
    }

    /// Returns all `limit` events in order.
    pub fn limit_events(&self) -> Vec<&NormalEvent> {
        self.events
            .iter()
            .filter(|ev| matches!(ev.kind, NormalEventKind::Limit { .. }))
            .collect()
    }

    /// Serializes normalised events to JSONL format.
    pub fn to_jsonl(&self) -> crate::error::Result<String> {
        let mut out = String::new();
        for ev in &self.events {
            out.push_str(&serde_json::to_string(ev)?);
            out.push('\n');
        }
        Ok(out)
    }
}

/// The ten outcome classes returned by `Adapter::classify()` (`06-adapters.md` §3).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum EndClass {
    Ok,
    Quota(Option<DateTime<Utc>>),
    Throttle,
    Context,
    Auth,
    Denied,
    Refused,
    Hung,
    NoArtifact,
    Error,
}

impl EndClass {
    /// Short uppercase class name matching `06-adapters.md` and `fixtures/README.md`.
    pub fn code(&self) -> &'static str {
        match self {
            Self::Ok => "OK",
            Self::Quota(_) => "QUOTA",
            Self::Throttle => "THROTTLE",
            Self::Context => "CONTEXT",
            Self::Auth => "AUTH",
            Self::Denied => "DENIED",
            Self::Refused => "REFUSED",
            Self::Hung => "HUNG",
            Self::NoArtifact => "NO_ARTIFACT",
            Self::Error => "ERROR",
        }
    }

    pub fn resets_at(&self) -> Option<DateTime<Utc>> {
        match self {
            Self::Quota(ts) => *ts,
            _ => None,
        }
    }
}

impl fmt::Display for EndClass {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Quota(Some(ts)) => write!(f, "QUOTA({})", ts.to_rfc3339()),
            Self::Quota(None) => f.write_str("QUOTA(null)"),
            _ => f.write_str(self.code()),
        }
    }
}
