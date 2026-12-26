//! `agy` (`docs/spec/tools.md`): how a session is started and read, and what is left of the
//! plan. A tool call that it refused is told on stderr only, and the session still ends with 0.

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::process::Command;
use std::sync::Arc;
use std::time::Duration;

use chrono::{DateTime, Utc};
use serde_json::Value;

use crate::activity::{about, StepState};
use crate::adapter::{
    check_tool, run_command_with_timeout, Adapter, Check, Sessions, DEFAULT_PROBE_TIMEOUT_MS,
};
use crate::claude::{parse_relative_duration, parse_timestamp_value, DEFAULT_STOP_GRACE_MS};
use crate::clock::{Clock, SystemClock};
use crate::env::{AllowListEnvBuilder, EnvConfig};
use crate::error::{AdapterError, Result};
use crate::types::{
    LegStartSpec, LimitWhat, NormalEvent, NormalEventKind, ParsedStream, PreflightOutcome,
    QuotaProbeRow, SessionHandle, TokenCounts, ToolPhase,
};

/// Default pinned Antigravity CLI version.
pub const DEFAULT_AGY_VERSION: &str = "1.6.3";

/// Configuration for `AgyAdapter`.
#[derive(Clone)]
pub struct AgyAdapterConfig {
    /// Path to the pinned `agy` binary (or `hx-stub` in tests).
    pub binary_path: PathBuf,
    /// Pinned semantic version expected from `<binary> --version` (e.g. `"1.6.3"`).
    pub pinned_version: String,
    /// Whether the worker sign-in works under the worker OS user.
    pub signed_in: bool,
    /// Passes `--no-server`, to run with an embedded language server instead of a shared one.
    pub use_no_server: bool,
    /// Only used if worker settings allow-list cannot run builds. Default false.
    pub dangerously_skip_permissions: bool,
    /// Optional `--effort` value.
    pub effort: Option<String>,
    /// Optional `--print-timeout` value (e.g. `"15m"`).
    pub print_timeout: Option<String>,
    /// Base allow-listed environment configuration.
    pub env_config: EnvConfig,
    /// Optional parent-environment override for hermetic API-key refusal tests.
    pub parent_env_override: Option<BTreeMap<String, String>>,
    /// Extra CLI arguments (e.g. `--scenario <path>` when driving `hx-stub`).
    /// Never permitted to contain `acp`, `--bare`, or non-Gemini model overrides.
    pub extra_args: Vec<String>,
    /// Extra environment variables (validated through the API-key guard).
    pub extra_env: BTreeMap<String, String>,
    /// Grace window in milliseconds between SIGTERM and SIGKILL in `stop()`.
    pub stop_grace_ms: u64,
    /// How long the tool may take to answer a question about itself.
    pub probe_timeout: Duration,
    /// Harness clock (never vendor-printed timestamps).
    pub clock: Arc<dyn Clock>,
}

impl Default for AgyAdapterConfig {
    fn default() -> Self {
        Self {
            binary_path: PathBuf::from("agy"),
            pinned_version: DEFAULT_AGY_VERSION.to_string(),
            signed_in: false,
            use_no_server: true,
            dangerously_skip_permissions: false,
            effort: None,
            print_timeout: Some("15m".to_string()),
            env_config: EnvConfig::default(),
            parent_env_override: None,
            extra_args: Vec::new(),
            extra_env: BTreeMap::new(),
            stop_grace_ms: DEFAULT_STOP_GRACE_MS,
            probe_timeout: Duration::from_millis(DEFAULT_PROBE_TIMEOUT_MS),
            clock: Arc::new(SystemClock),
        }
    }
}

/// Antigravity (`agy`) CLI adapter.
pub struct AgyAdapter {
    config: AgyAdapterConfig,
    sessions: Sessions,
}

impl AgyAdapter {
    pub fn new(config: AgyAdapterConfig) -> Self {
        Self {
            config,
            sessions: Sessions::default(),
        }
    }

    /// Builds the exact CLI argument vector for `agy -p <prompt> --output-format stream-json ...`.
    ///
    /// Enforces:
    /// - Never `acp` or `--bare`
    /// - Optional `--no-server`, `--effort`, `--print-timeout`, `--dangerously-skip-permissions`.
    pub fn build_start_args(
        cfg: &AgyAdapterConfig,
        prompt: &str,
        model: &str,
    ) -> Result<Vec<String>> {
        ensure_no_forbidden_agy_flags(&cfg.extra_args)?;

        let mut args = Vec::new();
        args.extend(cfg.extra_args.iter().cloned());
        args.push("-p".to_string());
        args.push(prompt.to_string());
        args.push("--output-format".to_string());
        args.push("stream-json".to_string());
        if !model.is_empty() {
            args.push("--model".to_string());
            args.push(model.to_string());
        }
        if let Some(effort) = &cfg.effort {
            args.push("--effort".to_string());
            args.push(effort.clone());
        }
        if let Some(timeout) = &cfg.print_timeout {
            args.push("--print-timeout".to_string());
            args.push(timeout.clone());
        }
        if cfg.use_no_server {
            args.push("--no-server".to_string());
        }
        if cfg.dangerously_skip_permissions {
            args.push("--dangerously-skip-permissions".to_string());
        }

        ensure_no_forbidden_agy_flags(&args)?;
        Ok(args)
    }

    /// Builds the strict allow-listed environment.
    pub fn build_env(cfg: &AgyAdapterConfig) -> Result<BTreeMap<String, String>> {
        let mut builder = AllowListEnvBuilder::from_config(&cfg.env_config);
        builder.extend(cfg.extra_env.iter().map(|(k, v)| (k.clone(), v.clone())));
        builder.build("agy")
    }
}

impl Adapter for AgyAdapter {
    fn tool_name(&self) -> &str {
        "agy"
    }

    fn preflight(&self) -> PreflightOutcome {
        let cfg = &self.config;
        check_tool(Check {
            tool: "agy",
            binary: &cfg.binary_path,
            version: &cfg.pinned_version,
            flags: ensure_no_forbidden_agy_flags(&cfg.extra_args),
            extra_args: &cfg.extra_args,
            timeout: cfg.probe_timeout,
            parent_env: cfg.parent_env_override.as_ref(),
            env: Self::build_env(cfg),
            signed_in: cfg.signed_in,
            now: cfg.clock.now(),
        })
    }

    fn probe_quota(&self) -> Result<Vec<QuotaProbeRow>> {
        let cfg = &self.config;
        let now = cfg.clock.now();
        let timeout = cfg.probe_timeout;
        let grace = Duration::from_millis(cfg.stop_grace_ms.min(2_000));

        let env = Self::build_env(cfg)?;
        let mut cmd = Command::new(&cfg.binary_path);
        cmd.args(&cfg.extra_args)
            .arg("usage")
            .arg("--json")
            .env_clear()
            .envs(env);
        let output = run_command_with_timeout(&mut cmd, timeout, grace)
            .map_err(|e| AdapterError::ProbeFailed(format!("agy usage --json failed: {e}")))?;
        if !output.status.success() {
            return Err(AdapterError::ProbeFailed(format!(
                "agy usage --json exited with {:?}: {}",
                output.status.code(),
                String::from_utf8_lossy(&output.stderr).trim()
            )));
        }
        let stdout = String::from_utf8_lossy(&output.stdout);
        parse_agy_usage_json(&stdout, now)
    }

    fn start(&self, spec: &LegStartSpec) -> Result<SessionHandle> {
        let version = self.preflight().into_version()?;
        let cfg = &self.config;
        let args = Self::build_start_args(cfg, &spec.prompt()?, &spec.model)?;
        let mut tool = Command::new(&cfg.binary_path);
        tool.args(args).env_clear().envs(Self::build_env(cfg)?);
        self.sessions
            .start(&mut tool, spec, version, cfg.clock.now())
    }

    fn events(&self, handle: &SessionHandle) -> Result<ParsedStream> {
        let (stdout, stderr) = handle.what_it_wrote()?;
        let (code, signal, clock) = (handle.exit_code, handle.signal, &*self.config.clock);
        Ok(parse_agy_stream(&stdout, &stderr, code, signal, clock))
    }

    fn stop(&self, handle: &mut SessionHandle) -> Result<()> {
        let grace = Duration::from_millis(self.config.stop_grace_ms);
        self.sessions.stop(handle, grace);
        Ok(())
    }

    fn try_wait(&self, handle: &mut SessionHandle) -> Result<bool> {
        self.sessions.have_ended(handle)
    }
}

/// Rejects flags forbidden for `agy` (`acp`, `--bare`, pilot/telemetry flags).
pub fn ensure_no_forbidden_agy_flags(args: &[String]) -> Result<()> {
    for arg in args {
        if arg == "--bare" || arg.starts_with("--bare=") {
            return Err(AdapterError::InvalidConfig(
                "--bare is never passed".to_string(),
            ));
        }
        if arg == "acp" {
            return Err(AdapterError::InvalidConfig(
                "agy acp is not used by hx".to_string(),
            ));
        }
        if arg == "--enable-telemetry" || arg == "--telemetry" {
            return Err(AdapterError::InvalidConfig(
                "telemetry is never switched on".to_string(),
            ));
        }
    }
    Ok(())
}

/// Parses `agy usage --json` output (`command.data.groups[].buckets[]`) into `QuotaProbeRow`s
///.
///
/// - Reads ONLY buckets of the Gemini pool (non-Gemini vendor pools are skipped).
/// - Computes `used_fraction = (1.0 - remaining_fraction).clamp(0.0, 1.0)`.
/// - Maps five-hour and weekly buckets to `"five_hour"` and `"week"`.
pub fn parse_agy_usage_json(raw_json: &str, now: DateTime<Utc>) -> Result<Vec<QuotaProbeRow>> {
    let val: Value = serde_json::from_str(raw_json)?;
    if let Some(err) = val.get("error") {
        let msg = err
            .as_str()
            .or_else(|| err.get("message").and_then(Value::as_str))
            .unwrap_or("agy usage error");
        return Err(AdapterError::ProbeFailed(format!(
            "agy usage --json error: {msg}"
        )));
    }

    let groups = val
        .get("command")
        .and_then(|c| c.get("data"))
        .and_then(|d| d.get("groups"))
        .and_then(Value::as_array)
        .or_else(|| {
            val.get("data")
                .and_then(|d| d.get("groups"))
                .and_then(Value::as_array)
        })
        .or_else(|| val.get("groups").and_then(Value::as_array));

    let mut rows = Vec::new();
    if let Some(groups_arr) = groups {
        for group in groups_arr {
            let group_id = group
                .get("id")
                .or_else(|| group.get("name"))
                .or_else(|| group.get("pool"))
                .and_then(Value::as_str)
                .unwrap_or("");
            if !is_gemini_pool_name(group_id) && !group_id.is_empty() {
                continue;
            }
            if let Some(buckets) = group.get("buckets").and_then(Value::as_array) {
                for bucket in buckets {
                    if let Some(row) = parse_agy_bucket(bucket, group_id, now) {
                        rows.push(row);
                    }
                }
            }
        }
        return Ok(rows);
    }

    if let Some(buckets) = val.get("buckets").and_then(Value::as_array) {
        for bucket in buckets {
            if let Some(row) = parse_agy_bucket(bucket, "", now) {
                rows.push(row);
            }
        }
        return Ok(rows);
    }

    Err(AdapterError::ProbeFailed(
        "agy usage --json missing command.data.groups[].buckets[]".to_string(),
    ))
}

fn parse_agy_bucket(bucket: &Value, group_id: &str, now: DateTime<Utc>) -> Option<QuotaProbeRow> {
    let obj = bucket.as_object()?;
    let bucket_id = obj
        .get("id")
        .or_else(|| obj.get("name"))
        .or_else(|| obj.get("window"))
        .and_then(Value::as_str)?;

    // Reject non-Gemini buckets even if nested under an unnamed group.
    if !is_gemini_pool_bucket(group_id, bucket_id) {
        return None;
    }

    let used_fraction = obj
        .get("remaining_fraction")
        .or_else(|| obj.get("remainingFraction"))
        .and_then(Value::as_f64)
        .map(|rem| (1.0 - rem).clamp(0.0, 1.0))
        .or_else(|| {
            obj.get("used_fraction")
                .or_else(|| obj.get("usedFraction"))
                .and_then(Value::as_f64)
                .map(|u| u.clamp(0.0, 1.0))
        });

    let resets_at = obj
        .get("reset_time")
        .or_else(|| obj.get("resetTime"))
        .or_else(|| obj.get("resets_at"))
        .and_then(parse_timestamp_value);

    let window = map_agy_window_name(bucket_id);
    let window_duration_secs = match window.as_str() {
        "five_hour" => Some(5 * 3600),
        "week" => Some(7 * 86_400),
        _ => None,
    };

    Some(QuotaProbeRow {
        provider: "agy".to_string(),
        window,
        used_fraction,
        resets_at,
        window_duration_secs,
        source: "agy usage --json".to_string(),
        observed_at: now,
    })
}

fn contains_non_gemini_vendor(lower: &str) -> bool {
    for forbidden in [
        "claude",
        "anthropic",
        "opus",
        "sonnet",
        "haiku",
        "fable",
        "openai",
        "gpt",
        "codex",
        "partner",
        "third_party",
        "third-party",
    ] {
        if lower.contains(forbidden) {
            return true;
        }
    }
    false
}

fn is_gemini_pool_name(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    if lower.is_empty() {
        return true;
    }
    if contains_non_gemini_vendor(&lower) {
        return false;
    }
    lower.contains("gemini")
}

/// Explicit Gemini pool allow-list:
/// Either the group ID or the bucket ID MUST explicitly identify Gemini, and neither may
/// reference another vendor/model family (`claude`, `opus`, `sonnet`, `haiku`, `codex`, `gpt`, etc.).
fn is_gemini_pool_bucket(group_id: &str, bucket_id: &str) -> bool {
    let g = group_id.to_ascii_lowercase();
    let b = bucket_id.to_ascii_lowercase();
    if contains_non_gemini_vendor(&g) || contains_non_gemini_vendor(&b) {
        return false;
    }
    g.contains("gemini") || b.contains("gemini")
}

/// Maps Antigravity bucket IDs to canonical window names.
pub fn map_agy_window_name(bucket_id: &str) -> String {
    let lower = bucket_id.to_ascii_lowercase();
    if lower.contains("five_hour")
        || lower.contains("five-hour")
        || lower.contains("5h")
        || lower.contains("session")
        || lower.contains("short")
    {
        "five_hour".to_string()
    } else if lower.contains("week")
        || lower.contains("7d")
        || lower.contains("seven_day")
        || lower.contains("seven-day")
    {
        "week".to_string()
    } else {
        lower
    }
}

/// Parses Antigravity's `agy -p --output-format stream-json` raw stdout + stderr into a
/// normalised stream.
///
/// Key classification rules:
/// - Always inspects stderr for soft-denied tool notices (even with exit 0 and `status: "SUCCESS"`)
///   -> `NormalEventKind::Tool { denied: true, .. }`
/// - `"Individual quota reached. ... Resets in 81h51m32s."` -> `LimitWhat::Quota` with computed `resets_at`.
/// - Bare `"RESOURCE_EXHAUSTED (code 429)"` -> `LimitWhat::Unknown`.
/// - The real stream names its lines in `event`; the older shape with `type`,
///   which only the made-up fixtures have, is read too.
/// - `result` event reports cumulative `usage` (`cumulative: true`) and `status` (`SUCCESS`, `ERROR`,
///   `INVALID`, `CANCELED`, `INTERRUPTED`, `WAITING`, `RUNNING`).
/// - Normal assistant prose NEVER triggers limit classification.
pub fn parse_agy_stream(
    raw_stdout: &str,
    raw_stderr: &str,
    exit_code: Option<i32>,
    signal: Option<i32>,
    clock: &dyn Clock,
) -> ParsedStream {
    let mut parsed = ParsedStream::default();
    let mut seq = 0u64;
    let mut saw_end = false;
    // The words of each step that is not done, and the tools that have started.
    let mut open_texts: BTreeMap<Option<u64>, String> = BTreeMap::new();
    let mut started: BTreeSet<Option<u64>> = BTreeSet::new();
    let mut saw_text = false;

    let mut push_event = |kind: NormalEventKind| {
        seq += 1;
        parsed.events.push(NormalEvent::new(seq, clock.now(), kind));
    };

    for raw_line in raw_stdout.lines() {
        let line = raw_line.trim();
        if line.is_empty() {
            continue;
        }
        let val: Value = match serde_json::from_str(line) {
            Ok(v) => v,
            Err(_) => {
                parsed.malformed_lines += 1;
                continue;
            }
        };
        let val = agy_result(val);

        if let Some(cid) = val
            .get("conversation_id")
            .or_else(|| val.get("conversationId"))
            .or_else(|| val.get("session_id"))
            .or_else(|| val.pointer("/step_update/conversation_id"))
            .and_then(Value::as_str)
        {
            if !cid.is_empty() {
                parsed.session_id = Some(cid.to_string());
            }
        }

        let event_type = val
            .get("event")
            .or_else(|| val.get("type"))
            .and_then(Value::as_str)
            .unwrap_or("");
        match event_type {
            "init" | "system" | "session" => {
                // Metadata/init event; conversation_id already extracted above.
            }

            "step_update" => {
                let step = &val["step_update"];
                let index = step["step_index"].as_u64();
                let state = agy_step_state(step);
                match step["step_type"].as_str() {
                    Some("agent_response") => {
                        let piece = step["text_delta"].as_str().unwrap_or("");
                        open_texts.entry(index).or_default().push_str(piece);
                        if state == StepState::Running {
                            continue;
                        }
                        if let Some(text) = open_texts.remove(&index).and_then(text_event) {
                            saw_text = true;
                            push_event(text);
                        }
                    }
                    Some("tool") => {
                        let tool = &step["tool_info"];
                        let (phase, ok) = match state {
                            StepState::Running => (ToolPhase::Start, None),
                            StepState::Done => (ToolPhase::End, Some(true)),
                            StepState::Failed => (ToolPhase::End, Some(false)),
                        };
                        if phase == ToolPhase::Start && !started.insert(index) {
                            continue;
                        }
                        let name = step["tool_name"].as_str().or(tool["name"].as_str());
                        push_event(NormalEventKind::Tool {
                            name: name.unwrap_or("tool").to_string(),
                            phase,
                            ok,
                            denied: false,
                            summary: about(&tool["parameters"]).chars().take(120).collect(),
                        });
                    }
                    // It only counts.
                    Some("checkpoint") => {}
                    _ => parsed.unmapped_lines += 1,
                }
                let usage = extract_agy_token_counts(&step["usage"]);
                if let Some(tokens) = usage.filter(|u| !u.is_empty() && state != StepState::Running)
                {
                    push_event(NormalEventKind::Usage {
                        tokens,
                        cumulative: false,
                    });
                }
            }

            "assistant" | "message" | "text" | "content" => {
                if let Some(text) = val
                    .get("text")
                    .or_else(|| val.get("content"))
                    .or_else(|| val.get("delta"))
                    .and_then(Value::as_str)
                {
                    // Normal model prose: NEVER parse quoted limit text as a limit!
                    push_event(NormalEventKind::Text {
                        chars: text.chars().count(),
                        text: text.to_string(),
                    });
                } else if let Some(parts) = val
                    .get("message")
                    .and_then(|m| m.get("content"))
                    .and_then(Value::as_array)
                {
                    for part in parts {
                        if let Some(text) = part.get("text").and_then(Value::as_str) {
                            push_event(NormalEventKind::Text {
                                chars: text.chars().count(),
                                text: text.to_string(),
                            });
                        }
                    }
                }
                if let Some(usage) = val.get("usage").and_then(extract_agy_token_counts) {
                    if !usage.is_empty() {
                        push_event(NormalEventKind::Usage {
                            tokens: usage,
                            cumulative: true,
                        });
                    }
                }
            }

            "tool_use" | "tool_call" => {
                let name = val
                    .get("name")
                    .or_else(|| val.get("tool"))
                    .and_then(Value::as_str)
                    .unwrap_or("tool")
                    .to_string();
                let summary = val
                    .get("summary")
                    .or_else(|| val.get("command"))
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .chars()
                    .take(120)
                    .collect();
                push_event(NormalEventKind::Tool {
                    name,
                    phase: ToolPhase::Start,
                    ok: None,
                    denied: false,
                    summary,
                });
            }

            "tool_result" => {
                let name = val
                    .get("name")
                    .or_else(|| val.get("tool"))
                    .and_then(Value::as_str)
                    .unwrap_or("tool")
                    .to_string();
                let denied = val.get("denied").and_then(Value::as_bool).unwrap_or(false)
                    || val
                        .get("soft_denied")
                        .and_then(Value::as_bool)
                        .unwrap_or(false);
                let ok = if denied {
                    Some(false)
                } else {
                    val.get("ok").and_then(Value::as_bool).or(Some(true))
                };
                let summary = val
                    .get("summary")
                    .or_else(|| val.get("error"))
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .chars()
                    .take(120)
                    .collect();
                push_event(NormalEventKind::Tool {
                    name,
                    phase: ToolPhase::End,
                    ok,
                    denied,
                    summary,
                });
            }

            "result" => {
                saw_end = true;
                // Before the error: a limit counts as the end only after the last words.
                for text in std::mem::take(&mut open_texts).into_values() {
                    if let Some(text) = text_event(text) {
                        saw_text = true;
                        push_event(text);
                    }
                }
                let response = val.get("response").and_then(Value::as_str);
                if let Some(text) = response.filter(|_| !saw_text) {
                    text_event(text.to_string())
                        .into_iter()
                        .for_each(&mut push_event);
                }
                if let Some(usage) = val.get("usage").and_then(extract_agy_token_counts) {
                    // A total of nothing must not take the place of what the steps used.
                    if usage.total_input() + usage.output.unwrap_or(0) > 0 {
                        push_event(NormalEventKind::Usage {
                            tokens: usage,
                            cumulative: true,
                        });
                    }
                }

                let status_str = val
                    .get("status")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_ascii_uppercase();

                let is_status_error = matches!(
                    status_str.as_str(),
                    "ERROR" | "INVALID" | "CANCELED" | "INTERRUPTED"
                );
                let explicit_is_error = val
                    .get("is_error")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                let is_error = is_status_error || explicit_is_error;

                if is_error {
                    for field in ["error", "message", "detail", "result"] {
                        if let Some(txt) = val.get(field).and_then(|v| {
                            v.as_str()
                                .or_else(|| v.get("message").and_then(Value::as_str))
                        }) {
                            if !txt.is_empty() {
                                parsed.last_error = Some(txt.to_string());
                                classify_agy_error_text_into(
                                    txt,
                                    clock.now(),
                                    &mut parsed.auth_error,
                                    &mut push_event,
                                );
                            }
                        }
                    }
                }

                push_event(NormalEventKind::End {
                    exit_code,
                    signal,
                    reported: if status_str.is_empty() {
                        None
                    } else {
                        Some(status_str)
                    },
                    is_error,
                });
            }

            "error" => {
                let err_txt = val
                    .get("error")
                    .and_then(|e| {
                        e.as_str()
                            .or_else(|| e.get("message").and_then(Value::as_str))
                    })
                    .or_else(|| val.get("message").and_then(Value::as_str))
                    .unwrap_or("");
                if !err_txt.is_empty() {
                    parsed.last_error = Some(err_txt.to_string());
                    classify_agy_error_text_into(
                        err_txt,
                        clock.now(),
                        &mut parsed.auth_error,
                        &mut push_event,
                    );
                }
            }

            _ => {
                // Support bare result objects that carry `status` without a `type` field.
                if let Some(status) = val.get("status").and_then(Value::as_str) {
                    saw_end = true;
                    if let Some(usage) = val.get("usage").and_then(extract_agy_token_counts) {
                        if !usage.is_empty() {
                            push_event(NormalEventKind::Usage {
                                tokens: usage,
                                cumulative: true,
                            });
                        }
                    }
                    let upper = status.to_ascii_uppercase();
                    let is_error = matches!(
                        upper.as_str(),
                        "ERROR" | "INVALID" | "CANCELED" | "INTERRUPTED"
                    );
                    if is_error {
                        if let Some(msg) = val
                            .get("error")
                            .or_else(|| val.get("message"))
                            .and_then(Value::as_str)
                        {
                            parsed.last_error = Some(msg.to_string());
                            classify_agy_error_text_into(
                                msg,
                                clock.now(),
                                &mut parsed.auth_error,
                                &mut push_event,
                            );
                        }
                    }
                    push_event(NormalEventKind::End {
                        exit_code,
                        signal,
                        reported: Some(upper),
                        is_error,
                    });
                } else {
                    parsed.unmapped_lines += 1;
                }
            }
        }
    }

    open_texts
        .into_values()
        .filter_map(text_event)
        .for_each(&mut push_event);

    // ALWAYS scan stderr on every `agy` run (soft-denied tool calls exit 0 with notice ONLY on stderr!).
    for err_line in raw_stderr.lines() {
        let trimmed = err_line.trim();
        if trimmed.is_empty() {
            continue;
        }
        if stderr_line_is_agy_soft_denial(trimmed) {
            push_event(NormalEventKind::Tool {
                name: "agy_stderr".to_string(),
                phase: ToolPhase::End,
                ok: Some(false),
                denied: true,
                summary: trimmed.chars().take(120).collect(),
            });
            continue;
        }
        classify_agy_error_text_into(
            trimmed,
            clock.now(),
            &mut parsed.auth_error,
            &mut push_event,
        );
    }

    if !saw_end && (exit_code.is_some() || signal.is_some()) {
        let is_error = signal.is_some() || exit_code != Some(0);
        push_event(NormalEventKind::End {
            exit_code,
            signal,
            reported: None,
            is_error,
        });
    }

    parsed
}

/// The fields of a `result` beside `event`, wherever they stand: inside `result` too.
pub(crate) fn agy_result(mut line: Value) -> Value {
    if line["event"] == "result" && line["result"].is_object() {
        if let (Value::Object(inner), Some(line)) = (line["result"].take(), line.as_object_mut()) {
            for (name, value) in inner {
                line.entry(name).or_insert(value);
            }
        }
    }
    line
}

/// A tool that failed is `DONE` with an error. The other names are those of the tool's own steps.
pub(crate) fn agy_step_state(step: &Value) -> StepState {
    if !step["tool_info"]["error"].is_null() {
        return StepState::Failed;
    }
    match step["state"].as_str().unwrap_or("") {
        "DONE" => StepState::Done,
        "ERROR" | "FAILED" | "CANCELED" | "INTERRUPTED" | "INVALID" | "HALTED" => StepState::Failed,
        _ => StepState::Running,
    }
}

fn text_event(text: String) -> Option<NormalEventKind> {
    (!text.trim().is_empty()).then(|| NormalEventKind::Text {
        chars: text.chars().count(),
        text,
    })
}

/// Detects Antigravity soft-denial notices printed to stderr.
pub fn stderr_line_is_agy_soft_denial(line: &str) -> bool {
    let lower = line.to_ascii_lowercase();
    lower.contains("soft-denied")
        || lower.contains("soft denied")
        || lower.contains("tool call denied")
        || lower.contains("tool denied")
        || lower.contains("permission denied for tool")
        || lower.contains("denied: requires approval")
        || lower.contains("requires user approval")
        || lower.contains("needs approval")
        || lower.contains("denied by permission")
        || (lower.contains("tool") && lower.contains("approval") && lower.contains("denied"))
        || (lower.contains("tool") && lower.contains("skipped") && lower.contains("approval"))
}

fn classify_agy_error_text_into<F>(
    text: &str,
    now: DateTime<Utc>,
    auth_error: &mut Option<String>,
    push_event: &mut F,
) where
    F: FnMut(NormalEventKind),
{
    let lower = text.to_ascii_lowercase();

    // 1. Auth failures
    if lower.contains("not logged in")
        || lower.contains("agy login")
        || lower.contains("unauthenticated")
        || lower.contains("unauthorized")
        || lower.contains("authentication failed")
        || lower.contains("authentication_error")
        || lower.contains("oauth token expired")
        || lower.contains("sign-in expired")
        || lower.contains("session token revoked")
        || lower.contains("invalid_grant")
    {
        if auth_error.is_none() {
            *auth_error = Some(text.to_string());
        }
        return;
    }

    // 2. Documented Antigravity quota limit text:
    //    "Individual quota reached. ... Resets in 81h51m32s."
    if lower.contains("individual quota reached") {
        let resets_at = parse_agy_quota_reset_duration(text, now);
        push_event(NormalEventKind::Limit {
            what: LimitWhat::Quota,
            window: None,
            used: Some(1.0),
            resets_at,
            raw_text: text.to_string(),
        });
        return;
    }

    // 3. Bare `RESOURCE_EXHAUSTED (code 429)` -> LimitWhat::Unknown
    if lower.contains("resource_exhausted")
        || lower.contains("code 429")
        || lower.contains("http 429")
        || lower.contains("status 429")
        || lower.contains("too many requests")
    {
        push_event(NormalEventKind::Limit {
            what: LimitWhat::Unknown,
            window: None,
            used: None,
            resets_at: None,
            raw_text: text.to_string(),
        });
    }
}

/// Parses `"Resets in 81h51m32s."` from Antigravity's `"Individual quota reached."` text
/// and computes `now + duration` on the harness clock.
pub fn parse_agy_quota_reset_duration(text: &str, now: DateTime<Utc>) -> Option<DateTime<Utc>> {
    let lower = text.to_ascii_lowercase();
    let idx = lower.find("resets in ")?;
    let after = text[idx + "resets in ".len()..].trim();
    let token = after
        .split_whitespace()
        .next()?
        .trim_end_matches(['.', ')', ']', ';']);
    let dur = parse_relative_duration(token)?;
    Some(now + dur)
}

fn extract_agy_token_counts(val: &Value) -> Option<TokenCounts> {
    let obj = val.as_object()?;
    Some(TokenCounts {
        input: obj
            .get("input_tokens")
            .or_else(|| obj.get("prompt_tokens"))
            .or_else(|| obj.get("promptTokenCount"))
            .or_else(|| obj.get("input"))
            .and_then(Value::as_u64),
        cached_input: obj
            .get("cached_input_tokens")
            .or_else(|| obj.get("cached_tokens"))
            .or_else(|| obj.get("cache_read_tokens"))
            .or_else(|| obj.get("cachedContentTokenCount"))
            .or_else(|| obj.get("cached_input"))
            .and_then(Value::as_u64),
        cache_creation: obj.get("cache_creation_tokens").and_then(Value::as_u64),
        output: obj
            .get("output_tokens")
            .or_else(|| obj.get("completion_tokens"))
            .or_else(|| obj.get("candidatesTokenCount"))
            .or_else(|| obj.get("output"))
            .and_then(Value::as_u64),
        reasoning: obj
            .get("reasoning_tokens")
            .or_else(|| obj.get("thinking_tokens"))
            .or_else(|| obj.get("thoughtsTokenCount"))
            .or_else(|| obj.get("reasoning"))
            .and_then(Value::as_u64),
    })
}
