//! Shared adapter data types of the tools (`docs/spec/tools.md`).

use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::{fmt, fs};

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::error::{AdapterError, Result};
use crate::{claude, codex};

/// Official vendor tools / providers.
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
}

impl fmt::Display for ProviderKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Refusal reasons from `preflight()`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PreflightRefusalReason {
    BinaryMissing,
    VersionChanged,
    ApiKeyPresent,
    NotSignedIn,
    BareFlagForbidden,
}

impl PreflightRefusalReason {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::BinaryMissing => "binary_missing",
            Self::VersionChanged => "version_changed",
            Self::ApiKeyPresent => "api_key_present",
            Self::NotSignedIn => "not_signed_in",
            Self::BareFlagForbidden => "bare_flag_forbidden",
        }
    }
}

impl fmt::Display for PreflightRefusalReason {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Output of `Adapter::preflight()`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PreflightOutcome {
    pub ok: bool,
    pub tool: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tool_version: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<PreflightRefusalReason>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
    pub checked_at: DateTime<Utc>,
}

impl PreflightOutcome {
    /// The version of the tool, or the refusal as an error.
    pub(crate) fn into_version(self) -> Result<String> {
        match self.reason {
            None => Ok(self.tool_version.unwrap_or_default()),
            Some(reason) => Err(AdapterError::PreflightRefused {
                tool: self.tool,
                reason,
                detail: self.detail,
            }),
        }
    }

    pub fn ok(
        tool: impl Into<String>,
        tool_version: impl Into<String>,
        checked_at: DateTime<Utc>,
    ) -> Self {
        Self {
            ok: true,
            tool: tool.into(),
            tool_version: Some(tool_version.into()),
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
            reason: Some(reason),
            detail,
            checked_at,
        }
    }
}

/// The `window` of a row that says one thing only: the vendor would bill usage beyond the plan.
pub const PAID_USAGE: &str = "paid extra usage";
/// The same: the answer does not say whether it would.
pub const PAID_UNSAID: &str = "paid extra usage is not named";

/// Before the `window` of a row about the models of other vendors in `agy`: they have limits of their
/// own.
pub const OF_OTHERS: &str = "others/";

/// Before the `window` of a row about a single model of Claude, by the name that people see.
pub const OF_MODEL: &str = "model/";

/// The `window` of a row about a limit without a name: it could be any.
pub const UNNAMED: &str = "unnamed";

/// One row returned by `Adapter::probe_quota()`.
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
        Self::without_number(PAID_USAGE, provider, now)
    }

    pub(crate) fn without_number(window: &str, provider: &str, now: DateTime<Utc>) -> Self {
        Self {
            provider: provider.to_string(),
            window: window.to_string(),
            used_fraction: None,
            resets_at: None,
            window_duration_secs: None,
            source: "probe".to_string(),
            observed_at: now,
        }
    }
}

/// A session to start.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LegStartSpec {
    /// Its ID.
    pub leg: String,
    pub model: String,
    /// The folder that the session works in.
    pub clone: PathBuf,
    /// The file with the prompt, relative to `clone` or absolute.
    pub brief: PathBuf,
    /// Where what the tool prints goes.
    pub raw_dir: PathBuf,
}

impl LegStartSpec {
    /// What the tool is started with. One that is too long to be an argument is named instead.
    pub(crate) fn prompt(&self) -> Result<String> {
        let file = self.clone.join(&self.brief);
        let prompt = fs::read_to_string(&file)?;
        if cfg!(target_os = "macos") || prompt.len() <= ARGUMENT_MAX_BYTES {
            return Ok(prompt);
        }
        Ok(format!(
            "Your instructions are too long to stand here. They are in the file {}. Read all of it \
             first, in several parts if you have to, and then do what it says.",
            file.display()
        ))
    }
}

/// Linux starts no program with a longer argument, however few there are.
const ARGUMENT_MAX_BYTES: usize = 128 * 1024 - 1;

/// A session that was started.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionHandle {
    pub tool_version: String,
    pub pid: u32,
    pub pgid: u32,
    pub raw_stdout: PathBuf,
    pub raw_stderr: PathBuf,
    pub started_at: DateTime<Utc>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exit_code: Option<i32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub signal: Option<i32>,
}

impl SessionHandle {
    /// What the tool has printed so far: stdout and stderr. A byte that is no text hides nothing.
    pub(crate) fn what_it_wrote(&self) -> Result<(String, String)> {
        let read = |file: &Path| match fs::read(file) {
            Err(e) if e.kind() == ErrorKind::NotFound => Ok(String::new()),
            read => read.map(|raw| String::from_utf8_lossy(&raw).into_owned()),
        };
        Ok((read(&self.raw_stdout)?, read(&self.raw_stderr)?))
    }
}

/// Token counts by type.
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

/// The five normalised event variants.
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

/// One line in `normal.stream.jsonl`.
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

/// Which model answers in a session, as its tool says it.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Models {
    /// The one that it began with.
    pub first: Option<String>,
    /// Another one that answered after that, the last if there were several.
    pub other: Option<String>,
}

/// The most that is kept of the name of a model: it comes from a stream.
const NAME_CHARS: usize = 100;

impl Models {
    /// Takes in one line of the raw stream. Most say nothing about it.
    pub fn take(&mut self, vendor: ProviderKind, line: &Value) {
        let [named, other] = match vendor {
            ProviderKind::Claude => claude::models_in(line),
            ProviderKind::Codex => codex::models_in(line),
            // Its names for one model differ from place to place.
            ProviderKind::Agy => [None, None],
        };
        let kept = |name: &str| name.chars().take(NAME_CHARS).collect::<String>();
        match (&self.first, named) {
            (None, named) => self.first = named.map(kept),
            (Some(first), Some(named)) if !is_same_model(first, named) => {
                self.other = Some(kept(named));
            }
            _ => {}
        }
        self.other = other.map(kept).or(self.other.take());
    }
}

/// Whether both can name one model. A name without a number, such as that of a family, leaves the
/// choice to the tool. One may have a date at its end, or the size of its window in brackets.
pub fn is_same_model(a: &str, b: &str) -> bool {
    let bare = |name: &str| {
        let name = name.split('[').next().unwrap_or_default();
        name.trim().to_ascii_lowercase()
    };
    let (a, b) = (bare(a), bare(b));
    let is_open = |name: &str| !name.bytes().any(|b| b.is_ascii_digit());
    let is_dated = |long: &str, short: &str| {
        let date = long.strip_prefix(short).unwrap_or_default();
        date.starts_with("-20")
            && date.len() >= "-20260101".len()
            && date.bytes().all(|b| b.is_ascii_digit() || b == b'-')
    };
    a == b || is_open(&a) || is_open(&b) || is_dated(&a, &b) || is_dated(&b, &a)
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
    /// The tool's own words for its last error, also when no rule knows them (a wrong model name).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_error: Option<String>,
    #[serde(default)]
    pub models: Models,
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
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;

    #[test]
    fn a_prompt_that_no_program_can_be_started_with_is_named() {
        let dir = tempfile::tempdir().unwrap();
        let spec = LegStartSpec {
            leg: "w1".to_string(),
            model: String::new(),
            clone: dir.path().to_path_buf(),
            brief: "prompt.md".into(),
            raw_dir: dir.path().join("raw"),
        };
        let given = |length: usize| {
            fs::write(dir.path().join("prompt.md"), "x".repeat(length)).unwrap();
            let prompt = spec.prompt().unwrap();
            let mut program = std::process::Command::new("/bin/true");
            assert!(program.arg(&prompt).status().unwrap().success());
            prompt
        };
        assert_eq!(given(ARGUMENT_MAX_BYTES).len(), ARGUMENT_MAX_BYTES);
        let named = given(ARGUMENT_MAX_BYTES + 1);
        let file = dir.path().join("prompt.md").display().to_string();
        assert!(named.contains(&file), "{named}");
    }
}
