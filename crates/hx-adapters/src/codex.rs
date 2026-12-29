//! `codex` (`docs/spec/tools.md`): how a session is started and read, and what is left of
//! the plan, which its app server says after the handshake that it asks for.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::process::Command;
use std::sync::Arc;
use std::time::Duration;

use chrono::{DateTime, Datelike, NaiveTime, TimeZone, Utc, Weekday};
use serde_json::{json, Value};

use crate::adapter::{
    check_tool, talk_in_json, Adapter, Check, Sessions, DEFAULT_PROBE_TIMEOUT_MS,
};
use crate::claude::{parse_relative_duration, parse_timestamp_value, DEFAULT_STOP_GRACE_MS};
use crate::clock::{Clock, SystemClock};
use crate::env::{AllowListEnvBuilder, EnvConfig};
use crate::error::{AdapterError, Result};
use crate::types::{
    LegStartSpec, LimitWhat, NormalEvent, NormalEventKind, ParsedStream, PreflightOutcome,
    ProviderKind, QuotaProbeRow, SessionHandle, TokenCounts, ToolPhase, PAID_UNSAID,
};

/// Default pinned Codex version .
pub const DEFAULT_CODEX_VERSION: &str = "0.177.4";

/// Default subagent thread cap for Codex.
pub const DEFAULT_CODEX_MAX_SUBAGENT_THREADS: u32 = 1;

/// Configuration for `CodexAdapter`.
#[derive(Clone)]
pub struct CodexAdapterConfig {
    /// Path to the pinned `codex` binary (or `hx-stub` in tests).
    pub binary_path: PathBuf,
    /// Pinned semantic version expected from `<binary> --version` (e.g. `"0.177.4"`).
    pub pinned_version: String,
    /// Whether the worker sign-in works under the worker OS user.
    pub signed_in: bool,
    /// Subagent thread cap passed via `-c agents.max_threads=<n>`.
    pub max_subagent_threads: u32,
    /// Disables web search (`-c web_search="disabled"`).
    pub disable_web_search: bool,
    /// The agent does everything without the tool's sandbox and without a check.
    pub full_access: bool,
    /// Optional `-c model_reasoning_effort=...` value.
    pub effort: Option<String>,
    /// Also says whether credits would be spent. Goals with a pacer do not know this row.
    pub read_paid_usage: bool,
    /// Base allow-listed environment configuration.
    pub env_config: EnvConfig,
    /// Optional parent-environment override for hermetic API-key refusal tests.
    pub parent_env_override: Option<BTreeMap<String, String>>,
    /// Extra CLI arguments (e.g. `--scenario <path>` when driving `hx-stub`).
    /// Never permitted to contain `--cloud`, `--env`, `--full-auto`, `--trust`, or `--bare`.
    pub extra_args: Vec<String>,
    /// Extra environment variables (validated through the API-key guard).
    pub extra_env: BTreeMap<String, String>,
    /// Grace period in milliseconds between SIGTERM and SIGKILL in `stop()`.
    pub stop_grace_ms: u64,
    /// How long the tool may take to answer a question about itself.
    pub probe_timeout: Duration,
    /// Harness clock (never vendor-printed timestamps).
    pub clock: Arc<dyn Clock>,
}

impl Default for CodexAdapterConfig {
    fn default() -> Self {
        Self {
            binary_path: PathBuf::from("codex"),
            pinned_version: DEFAULT_CODEX_VERSION.to_string(),
            signed_in: false,
            max_subagent_threads: DEFAULT_CODEX_MAX_SUBAGENT_THREADS,
            disable_web_search: true,
            full_access: false,
            effort: None,
            read_paid_usage: false,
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

/// OpenAI Codex CLI adapter.
pub struct CodexAdapter {
    config: CodexAdapterConfig,
    sessions: Sessions,
}

impl CodexAdapter {
    pub fn new(config: CodexAdapterConfig) -> Self {
        Self {
            config,
            sessions: Sessions::default(),
        }
    }

    /// Builds the exact CLI argument vector for `codex exec --json --sandbox workspace-write ...`.
    ///
    /// Guarantees:
    /// - `--json` and `--sandbox workspace-write` are always passed explicitly; with `full_access`
    ///   the tool's sandbox is off instead
    /// - Subagent thread cap `-c agents.max_threads=<cap>`
    /// - Web search switched off when `disable_web_search` is true
    /// - Never passes `--cloud`, `--env`, `--full-auto`, `--trust`, or `--bare`
    pub fn build_start_args(
        cfg: &CodexAdapterConfig,
        prompt: &str,
        model: &str,
    ) -> Result<Vec<String>> {
        ensure_no_forbidden_codex_flags(&cfg.extra_args)?;

        let mut args = Vec::new();
        args.extend(cfg.extra_args.iter().cloned());
        args.push("exec".to_string());
        args.push("--json".to_string());
        args.extend(sandbox_args(cfg));
        args.push("-c".to_string());
        args.push(format!("agents.max_threads={}", cfg.max_subagent_threads));
        if cfg.disable_web_search {
            args.push("-c".to_string());
            args.push("web_search=\"disabled\"".to_string());
        }
        if !model.is_empty() {
            args.push("--model".to_string());
            args.push(model.to_string());
        }
        if let Some(effort) = &cfg.effort {
            args.push("-c".to_string());
            args.push(format!("model_reasoning_effort={}", json!(effort)));
        }
        // End-of-options separator ensures briefs starting with `---` or `-` never parse as flags.
        args.push("--".to_string());
        args.push(prompt.to_string());

        ensure_no_forbidden_codex_flags(&args)?;
        Ok(args)
    }

    /// Builds the strict allow-listed environment.
    pub fn build_env(cfg: &CodexAdapterConfig) -> Result<BTreeMap<String, String>> {
        let mut builder = AllowListEnvBuilder::from_config(&cfg.env_config);
        builder.extend(cfg.extra_env.iter().map(|(k, v)| (k.clone(), v.clone())));
        builder.build("codex")
    }

    /// Asks `codex app-server` for the limits: `initialize`, `initialized`, then one
    /// `account/rateLimits/read`. Never starts a thread/turn and never calls
    /// `account/rateLimitResetCredit/consume`.
    ///
    /// Drains stderr concurrently with a bounded buffer and enforces `timeout` with process-group
    /// termination so a noisy or hung `app-server` can never deadlock or hang the caller.
    fn probe_via_app_server(
        cfg: &CodexAdapterConfig,
        now: DateTime<Utc>,
        timeout: Duration,
    ) -> Result<Vec<QuotaProbeRow>> {
        ensure_no_forbidden_codex_flags(&cfg.extra_args)?;
        let env = Self::build_env(cfg)?;

        let mut cmd = Command::new(&cfg.binary_path);
        cmd.args(&cfg.extra_args)
            .arg("app-server")
            .env_clear()
            .envs(env);
        let grace = Duration::from_millis(cfg.stop_grace_ms.min(2_000));
        let request = json!({"method": "account/rateLimits/read"});
        let answer = ask_app_server(&mut cmd, request, timeout, grace)?;
        let mut rows = parse_codex_rate_limits_response(&answer.to_string(), now)?;
        // Credits are spent when the plan is used up.
        if cfg.read_paid_usage {
            let credits = &answer["result"]["rateLimits"]["credits"];
            match credits["hasCredits"].as_bool() {
                Some(true) => rows.push(QuotaProbeRow::paid_usage("codex", now)),
                Some(false) => {}
                None => rows.push(QuotaProbeRow::without_number(PAID_UNSAID, "codex", now)),
            }
        }
        Ok(rows)
    }
}

/// Sends one request to the app server that `cmd` starts. The server refuses every request before
/// the handshake.
pub(crate) fn ask_app_server(
    cmd: &mut Command,
    mut request: Value,
    timeout: Duration,
    grace: Duration,
) -> Result<Value> {
    talk_in_json(cmd, "codex app-server", timeout, grace, |talk| {
        let id = |id: i64| move |message: &Value| message["id"].as_i64() == Some(id);
        let client = json!({"name": "hx", "title": "hx", "version": env!("CARGO_PKG_VERSION")});
        talk.send(&json!({"jsonrpc": "2.0", "id": 0, "method": "initialize",
            "params": {"clientInfo": client}}))?;
        let hello = talk.hear(id(0))?;
        if let Some(error) = hello.get("error") {
            return Err(AdapterError::ProbeFailed(format!(
                "codex app-server refused initialize: {error}"
            )));
        }
        talk.send(&json!({"jsonrpc": "2.0", "method": "initialized"}))?;
        request["jsonrpc"] = json!("2.0");
        request["id"] = json!(1);
        talk.send(&request)?;
        talk.hear(id(1))
    })
}

impl Adapter for CodexAdapter {
    fn tool_name(&self) -> &str {
        "codex"
    }

    fn preflight(&self) -> PreflightOutcome {
        let cfg = &self.config;
        check_tool(Check {
            tool: "codex",
            binary: &cfg.binary_path,
            version: &cfg.pinned_version,
            flags: ensure_no_forbidden_codex_flags(&cfg.extra_args),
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

        Self::probe_via_app_server(cfg, now, timeout)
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
        Ok(parse_codex_stream(&stdout, &stderr, code, signal, clock))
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

fn sandbox_args(cfg: &CodexAdapterConfig) -> Vec<String> {
    let args = if cfg.full_access {
        [
            "--dangerously-bypass-approvals-and-sandbox",
            "--skip-git-repo-check",
        ]
    } else {
        ["--sandbox", "workspace-write"]
    };
    args.map(str::to_string).to_vec()
}

/// Rejects flags that hx never passes (`--cloud`, `--env`, `--full-auto`, `--trust`, `--bare`).
/// Stops scanning at `--` so positional prompt text after the end-of-options marker is not misread as a flag.
pub fn ensure_no_forbidden_codex_flags(args: &[String]) -> Result<()> {
    for arg in args {
        if arg == "--" {
            break;
        }
        if arg == "--bare" || arg.starts_with("--bare=") {
            return Err(AdapterError::InvalidConfig(
                "--bare is never passed".to_string(),
            ));
        }
        if arg == "--cloud" || arg.starts_with("--cloud=") {
            return Err(AdapterError::InvalidConfig(
                "codex --cloud mode is never used".to_string(),
            ));
        }
        if arg == "--env" || arg.starts_with("--env=") {
            return Err(AdapterError::InvalidConfig(
                "codex --env cloud mode is never used".to_string(),
            ));
        }
        if arg == "--full-auto" {
            return Err(AdapterError::InvalidConfig(
                "codex --full-auto is no longer supported; use --sandbox workspace-write"
                    .to_string(),
            ));
        }
        if arg == "--trust" {
            return Err(AdapterError::InvalidConfig(
                "codex --trust is not passed; sessions must not load untrusted project configs"
                    .to_string(),
            ));
        }
    }
    Ok(())
}

/// The model that a line names, and the one that took its place: `model rerouted: A -> B (WHY)`, an item of the type `error`.
pub(crate) fn models_in(line: &Value) -> [Option<&str>; 2] {
    let item = &line["item"];
    let words = item["message"].as_str().filter(|_| item["type"] == "error");
    let names = words.and_then(|w| w.strip_prefix("model rerouted:")?.split_once("->"));
    names.map_or([None, None], |(from, to)| {
        [from, to].map(|words| words.split_whitespace().next())
    })
}

/// Parses Codex's `codex exec --json` raw stdout + stderr into a normalised stream.
///
/// Key classification rules:
/// - `"exceeded retry limit, last status: 429 Too Many Requests"` -> `LimitWhat::Throttle` (NEVER `Quota`)
/// - `"You've hit your usage limit ..."` -> `LimitWhat::Quota`
/// - `codexErrorInfo: "usageLimitExceeded"` -> `LimitWhat::Quota`
/// - Normal assistant prose in `item.*` NEVER triggers limit classification (quoted text stays `Text`)
/// - Malformed JSON lines are counted and skipped without crashing.
pub fn parse_codex_stream(
    raw_stdout: &str,
    raw_stderr: &str,
    exit_code: Option<i32>,
    signal: Option<i32>,
    clock: &dyn Clock,
) -> ParsedStream {
    let mut parsed = ParsedStream::default();
    let mut seq = 0u64;
    let mut saw_end = false;
    let mut saw_error_event = false;
    let mut last_reported: Option<String> = None;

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

        parsed.models.take(ProviderKind::Codex, &val);
        let event_type = val
            .get("type")
            .or_else(|| val.get("method"))
            .and_then(Value::as_str)
            .unwrap_or("");

        match event_type {
            "thread.started" => {
                if let Some(tid) = val
                    .get("thread_id")
                    .or_else(|| val.get("session_id"))
                    .or_else(|| val.get("id"))
                    .and_then(Value::as_str)
                {
                    parsed.session_id = Some(tid.to_string());
                }
            }

            "turn.started" => {
                if let Some(tid) = val.get("thread_id").and_then(Value::as_str) {
                    if parsed.session_id.is_none() {
                        parsed.session_id = Some(tid.to_string());
                    }
                }
            }

            "turn.completed" => {
                last_reported = Some("turn.completed".to_string());
                // An `error` before it was a lost connection that the tool got over.
                saw_error_event = false;
                if let Some(usage) = val.get("usage").and_then(extract_codex_token_counts) {
                    if !usage.is_empty() {
                        push_event(NormalEventKind::Usage {
                            tokens: usage,
                            cumulative: false,
                        });
                    }
                }
            }

            "item.started" | "item.updated" | "item.completed" => {
                let phase = if event_type == "item.completed" {
                    ToolPhase::End
                } else {
                    ToolPhase::Start
                };
                if let Some(item) = val.get("item").and_then(Value::as_object) {
                    let item_type = item.get("type").and_then(Value::as_str).unwrap_or("");
                    match item_type {
                        "agent_message" | "message" | "assistant_message" | "reasoning" => {
                            if event_type == "item.completed" {
                                if let Some(text) = item
                                    .get("text")
                                    .or_else(|| item.get("content"))
                                    .and_then(Value::as_str)
                                {
                                    // Normal model prose: NEVER parse quoted limit text as a limit!
                                    push_event(NormalEventKind::Text {
                                        chars: text.chars().count(),
                                        text: text.to_string(),
                                    });
                                }
                            }
                        }
                        "command_execution" | "tool_call" | "mcp_tool_call" | "file_change" => {
                            let name = item
                                .get("tool")
                                .or_else(|| item.get("name"))
                                .and_then(Value::as_str)
                                .unwrap_or(item_type)
                                .to_string();
                            let status = item
                                .get("status")
                                .and_then(Value::as_str)
                                .unwrap_or("")
                                .to_ascii_lowercase();
                            let denied =
                                item.get("denied").and_then(Value::as_bool).unwrap_or(false)
                                    || item
                                        .get("approval_denied")
                                        .and_then(Value::as_bool)
                                        .unwrap_or(false)
                                    || status == "denied"
                                    || status == "approval_denied"
                                    || status == "declined";
                            let ok = if phase == ToolPhase::End {
                                if denied || status == "failed" || status == "error" {
                                    Some(false)
                                } else if let Some(ec) =
                                    item.get("exit_code").and_then(Value::as_i64)
                                {
                                    Some(ec == 0)
                                } else {
                                    Some(true)
                                }
                            } else {
                                None
                            };
                            let summary = item
                                .get("command")
                                .or_else(|| item.get("aggregated_output"))
                                .or_else(|| item.get("reason"))
                                .and_then(Value::as_str)
                                .unwrap_or("")
                                .chars()
                                .take(120)
                                .collect();
                            push_event(NormalEventKind::Tool {
                                name,
                                phase,
                                ok,
                                denied,
                                summary,
                            });
                        }
                        _ => {
                            parsed.unmapped_lines += 1;
                        }
                    }
                } else {
                    parsed.unmapped_lines += 1;
                }
            }

            "turn.failed" | "error" => {
                saw_error_event = true;
                last_reported = Some(event_type.to_string());
                let err_obj = val.get("error").and_then(Value::as_object);
                let codex_err_info = val
                    .get("codexErrorInfo")
                    .or_else(|| err_obj.and_then(|o| o.get("codexErrorInfo")))
                    .or_else(|| val.get("codex_error_info"))
                    .or_else(|| err_obj.and_then(|o| o.get("codex_error_info")))
                    .and_then(Value::as_str)
                    .unwrap_or("");

                let err_msg = val
                    .get("message")
                    .and_then(Value::as_str)
                    .or_else(|| {
                        val.get("error").and_then(|e| {
                            e.as_str()
                                .or_else(|| e.get("message").and_then(Value::as_str))
                        })
                    })
                    .unwrap_or("");
                if !err_msg.is_empty() {
                    parsed.last_error = Some(err_msg.to_string());
                }

                let structured_resets_at = val
                    .get("resetsAt")
                    .or_else(|| val.get("resets_at"))
                    .or_else(|| {
                        err_obj.and_then(|o| o.get("resetsAt").or_else(|| o.get("resets_at")))
                    })
                    .and_then(parse_timestamp_value);

                let rate_limit_type = val
                    .get("rateLimitReachedType")
                    .or_else(|| err_obj.and_then(|o| o.get("rateLimitReachedType")))
                    .and_then(Value::as_str)
                    .map(map_codex_window_name);

                match codex_err_info {
                    "usageLimitExceeded" => {
                        let window = rate_limit_type.or_else(|| Some("week".to_string()));
                        if let Some(ts) = structured_resets_at {
                            parsed.quota_samples.push(QuotaProbeRow {
                                provider: "codex".to_string(),
                                window: window.clone().unwrap_or_else(|| "week".to_string()),
                                used_fraction: Some(1.0),
                                resets_at: Some(ts),
                                window_duration_secs: None,
                                source: "codex/usageLimitExceeded".to_string(),
                                observed_at: clock.now(),
                            });
                        }
                        let resets_at = structured_resets_at
                            .or_else(|| parse_codex_limit_reset_text(err_msg, clock.now()));
                        let raw_text = if err_msg.is_empty() {
                            "codexErrorInfo: usageLimitExceeded".to_string()
                        } else {
                            err_msg.to_string()
                        };
                        push_event(NormalEventKind::Limit {
                            what: LimitWhat::Quota,
                            window,
                            used: Some(1.0),
                            resets_at,
                            raw_text,
                        });
                    }
                    "contextWindowExceeded" => {}
                    "unauthorized" | "authenticationFailed" => {
                        parsed.auth_error = Some(if err_msg.is_empty() {
                            format!("codexErrorInfo: {codex_err_info}")
                        } else {
                            err_msg.to_string()
                        });
                    }
                    _ => {
                        if !err_msg.is_empty() {
                            classify_codex_error_text_into(
                                err_msg,
                                clock.now(),
                                &mut parsed.auth_error,
                                &mut push_event,
                            );
                        }
                    }
                }
            }

            "account/rateLimits/updated" => {
                let payload = val.get("params").unwrap_or(&val);
                if let Ok(rows) = parse_codex_rate_limits_value(payload, clock.now()) {
                    for row in &rows {
                        if row.used_fraction.is_some_and(|u| u >= 1.0) {
                            push_event(NormalEventKind::Limit {
                                what: LimitWhat::Quota,
                                window: Some(row.window.clone()),
                                used: row.used_fraction,
                                resets_at: row.resets_at,
                                raw_text: "account/rateLimits/updated".to_string(),
                            });
                        }
                    }
                    parsed.quota_samples.extend(rows);
                } else {
                    parsed.unmapped_lines += 1;
                }
            }

            _ => {
                parsed.unmapped_lines += 1;
            }
        }
    }

    // Scan stderr for vendor diagnostics (auth loss, denials, quota, throttle, refusal).
    for err_line in raw_stderr.lines() {
        let trimmed = err_line.trim();
        // The tool renews an expired token by itself; a lost sign-in is said in other words too.
        if trimmed.is_empty() || trimmed.contains("token has expired") {
            continue;
        }
        classify_codex_error_text_into(
            trimmed,
            clock.now(),
            &mut parsed.auth_error,
            &mut push_event,
        );
    }

    if !saw_end
        && (exit_code.is_some() || signal.is_some() || saw_error_event || last_reported.is_some())
    {
        saw_end = true;
        let is_error = saw_error_event || signal.is_some() || exit_code.is_some_and(|c| c != 0);
        push_event(NormalEventKind::End {
            exit_code,
            signal,
            reported: last_reported,
            is_error,
        });
    }
    let _ = saw_end;

    parsed
}

/// Parses a `codex app-server` JSON-RPC `account/rateLimits/read` response into `QuotaProbeRow`s
///.
pub fn parse_codex_rate_limits_response(
    raw_json: &str,
    now: DateTime<Utc>,
) -> Result<Vec<QuotaProbeRow>> {
    let val: Value = serde_json::from_str(raw_json)?;
    if let Some(err) = val.get("error") {
        let msg = err
            .get("message")
            .and_then(Value::as_str)
            .unwrap_or("unknown app-server error");
        return Err(AdapterError::ProbeFailed(format!(
            "account/rateLimits/read error: {msg}"
        )));
    }
    let payload = val.get("result").unwrap_or(&val);
    parse_codex_rate_limits_value(payload, now)
}

fn parse_codex_rate_limits_value(val: &Value, now: DateTime<Utc>) -> Result<Vec<QuotaProbeRow>> {
    let mut rows = Vec::new();
    // A limit without its name and its length gets a guessed name, and one can be unreadable. Such an
    // answer does not say that a plan has no 5 hours: they are in it then, without a number.
    let mut is_unclear = false;
    let mut read = |limit: &Value, name: Option<&str>| {
        let row = extract_single_codex_rate_limit(limit, name, now);
        is_unclear |= !limit.is_null() && (row.is_none() || !says_which_limit(limit));
        row
    };
    let unread = || QuotaProbeRow::without_number("five_hour", "codex", now);

    // Case 1: Array of rate-limit buckets (`result.rateLimits` or `result.windows` or root array).
    let maybe_arr = val
        .as_array()
        .or_else(|| val.get("rateLimits").and_then(Value::as_array))
        .or_else(|| val.get("rate_limits").and_then(Value::as_array))
        .or_else(|| val.get("windows").and_then(Value::as_array));

    if let Some(arr) = maybe_arr {
        for item in arr {
            if let Some(row) = read(item, None) {
                rows.push(row);
            }
        }
        if !rows.is_empty() {
            rows.extend(is_unclear.then(unread));
            return Ok(rows);
        }
    }

    // Case 2: Nested `rateLimits` object with `primary` / `secondary` or direct object.
    let container = val
        .get("rateLimits")
        .or_else(|| val.get("rate_limits"))
        .unwrap_or(val);

    if let Some(obj) = container.as_object() {
        let mut found_named = false;
        for key in ["primary", "secondary", "weekly", "week", "five_hour"] {
            if let Some(sub) = obj.get(key) {
                if let Some(row) = read(sub, Some(key)) {
                    rows.push(row);
                    found_named = true;
                }
            }
        }
        if !found_named {
            if let Some(row) = read(container, None) {
                rows.push(row);
            }
        }
    }

    if rows.is_empty() {
        return Err(AdapterError::ProbeFailed(
            "codex rateLimits response contained no readable windows".to_string(),
        ));
    }

    rows.extend(is_unclear.then(unread));
    Ok(rows)
}

/// `primary` and `secondary` are places, not names: which limit stands there is a guess.
fn says_which_limit(limit: &Value) -> bool {
    let names = ["window", "rateLimitReachedType", "name"];
    let lengths = ["windowDurationMins", "window_duration_mins"];
    match names.iter().find_map(|name| limit[*name].as_str()) {
        Some(name) => !["primary", "secondary"].contains(&name.to_ascii_lowercase().as_str()),
        None => lengths.iter().any(|length| limit[*length].is_i64()),
    }
}

fn extract_single_codex_rate_limit(
    val: &Value,
    fallback_name: Option<&str>,
    now: DateTime<Utc>,
) -> Option<QuotaProbeRow> {
    let obj = val.as_object()?;
    let used_fraction = obj
        .get("usedPercent")
        .or_else(|| obj.get("used_percent"))
        .and_then(Value::as_f64)
        .map(|p| (p / 100.0).clamp(0.0, 1.0))
        .or_else(|| {
            obj.get("used_fraction")
                .and_then(Value::as_f64)
                .map(|u| u.clamp(0.0, 1.0))
        });

    let window_duration_mins = obj
        .get("windowDurationMins")
        .or_else(|| obj.get("window_duration_mins"))
        .and_then(Value::as_i64);
    let window_duration_secs = window_duration_mins
        .and_then(|m| m.checked_mul(60))
        .or_else(|| obj.get("window_duration_secs").and_then(Value::as_i64));

    let resets_at = obj
        .get("resetsAt")
        .or_else(|| obj.get("resets_at"))
        .and_then(parse_timestamp_value);

    // Require at least one rate-limit field so arbitrary objects aren't misread.
    if used_fraction.is_none() && window_duration_secs.is_none() && resets_at.is_none() {
        return None;
    }

    let raw_win = obj
        .get("window")
        .or_else(|| obj.get("rateLimitReachedType"))
        .or_else(|| obj.get("name"))
        .and_then(Value::as_str);

    let window = if let Some(w) = raw_win {
        map_codex_window_name(w)
    } else if let Some(mins) = window_duration_mins {
        if mins <= 360 {
            "five_hour".to_string()
        } else {
            "week".to_string()
        }
    } else if let Some(fb) = fallback_name {
        map_codex_window_name(fb)
    } else {
        "week".to_string()
    };

    Some(QuotaProbeRow {
        provider: "codex".to_string(),
        window,
        used_fraction,
        resets_at,
        window_duration_secs,
        source: "account/rateLimits/read".to_string(),
        observed_at: now,
    })
}

/// Maps Codex rate-limit window names to canonical window names.
pub fn map_codex_window_name(raw: &str) -> String {
    match raw.to_ascii_lowercase().as_str() {
        "weekly" | "week" | "seven_day" | "7d" | "primary" => "week".to_string(),
        "five_hour" | "5h" | "session" | "secondary" => "five_hour".to_string(),
        other => other.to_string(),
    }
}

fn classify_codex_error_text_into<F>(
    text: &str,
    now: DateTime<Utc>,
    auth_error: &mut Option<String>,
    push_event: &mut F,
) where
    F: FnMut(NormalEventKind),
{
    let lower = text.to_ascii_lowercase();

    // 1. Auth / sign-in / token rotation failures.
    //    Require an explicit failure indicator alongside `auth.json` or `refresh token` so
    //    benign diagnostic logs mentioning those terms never permanently disable Codex.
    let has_auth_failure_indicator = lower.contains("missing")
        || lower.contains("invalid")
        || lower.contains("corrupt")
        || lower.contains("failed")
        || lower.contains("fail")
        || lower.contains("error")
        || lower.contains("expired")
        || lower.contains("denied")
        || lower.contains("unauthorized")
        || lower.contains("401")
        || lower.contains("revoked")
        || lower.contains("rotated")
        || lower.contains("not found")
        || lower.contains("unreadable")
        || lower.contains("cannot read");

    if lower.contains("not logged in")
        || lower.contains("please run codex login")
        || lower.contains("run `codex login`")
        || lower.contains("run codex login")
        || (lower.contains("auth.json") && has_auth_failure_indicator)
        || (lower.contains("refresh token") && has_auth_failure_indicator)
        || lower.contains("token rotated")
        || lower.contains("token revoked")
        || lower.contains("token expired")
        || lower.contains("authentication failed")
        || lower.contains("authentication_error")
        || lower.contains("unauthorized")
        || lower.contains("sign-in expired")
        || lower.contains("invalid_api_key")
    {
        if auth_error.is_none() {
            *auth_error = Some(text.to_string());
        }
        return;
    }

    // 2. Command / tool approval or sandbox denial -> DENIED
    if lower.contains("command denied by approval")
        || lower.contains("tool call denied")
        || lower.contains("denied by approval policy")
        || lower.contains("approval required for tool")
        || lower.contains("approval required to run")
        || lower.contains("rejected by sandbox approval")
    {
        push_event(NormalEventKind::Tool {
            name: "codex".to_string(),
            phase: ToolPhase::End,
            ok: Some(false),
            denied: true,
            summary: text.chars().take(120).collect(),
        });
        return;
    }

    // 3. Documented Codex throttle text:
    //    "exceeded retry limit, last status: 429 Too Many Requests" -> THROTTLE, NEVER QUOTA!
    if lower.contains("exceeded retry limit") && lower.contains("429") {
        push_event(NormalEventKind::Limit {
            what: LimitWhat::Throttle,
            window: None,
            used: None,
            resets_at: None,
            raw_text: text.to_string(),
        });
        return;
    }

    // 4. Documented Codex plan-limit text:
    //    "You've hit your usage limit ... try again at ..." -> QUOTA
    if lower.contains("you've hit your usage limit")
        || lower.contains("usage limit reached")
        || lower.contains("usagelimitexceeded")
        || (lower.contains("usage limit") && lower.contains("try again"))
    {
        let resets_at = parse_codex_limit_reset_text(text, now);
        push_event(NormalEventKind::Limit {
            what: LimitWhat::Quota,
            window: Some("week".to_string()),
            used: Some(1.0),
            resets_at,
            raw_text: text.to_string(),
        });
        return;
    }

    // 5. Bare 429 / Too Many Requests without explicit retry-limit throttle phrasing -> Unknown
    if lower.contains("429 too many requests")
        || lower.contains("status: 429")
        || lower.contains("http 429")
        || lower.contains("rate_limit_exceeded")
        || lower.contains("resource_exhausted")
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

/// Parses the reset time from Codex's documented usage-limit text:
/// - `"You've hit your usage limit. Please try again at 3:45 PM."`
/// - `"You've hit your usage limit. Upgrade to Pro or try again at Mon 12:00am."`
/// - `"You've hit your usage limit. Try again at 2027-01-12T08:00:00Z."`
/// - `"You've hit your usage limit. Try again in 2h30m."`
pub fn parse_codex_limit_reset_text(text: &str, now: DateTime<Utc>) -> Option<DateTime<Utc>> {
    let lower = text.to_ascii_lowercase();

    if let Some(idx) = lower.find("try again in ") {
        let after = text[idx + "try again in ".len()..]
            .trim()
            .trim_end_matches(['.', ')', ']', ';']);
        let tok = after.split_whitespace().next()?;
        if let Some(dur) = parse_relative_duration(tok) {
            return Some(now + dur);
        }
    }

    let after_raw = if let Some(idx) = lower.find("try again at ") {
        &text[idx + "try again at ".len()..]
    } else if let Some(idx) = lower.find("resets at ") {
        &text[idx + "resets at ".len()..]
    } else {
        let idx = lower.find("resets ")?;
        &text[idx + "resets ".len()..]
    };

    let after = after_raw.trim().trim_end_matches(['.', ')', ']', ';']);
    if after.is_empty() {
        return None;
    }

    // 1. RFC 3339 timestamp
    if let Ok(dt) = DateTime::parse_from_rfc3339(after.split_whitespace().next().unwrap_or(after)) {
        return Some(dt.with_timezone(&Utc));
    }

    // 2. Optional weekday + time (supporting both "3:45pm" and "3:45 PM")
    let tokens: Vec<&str> = after.split_whitespace().collect();
    if tokens.is_empty() {
        return None;
    }

    let (target_weekday, rest_idx) = if let Some(wd) = parse_weekday(tokens[0]) {
        (Some(wd), 1)
    } else {
        (None, 0)
    };
    if rest_idx >= tokens.len() {
        return None;
    }

    let time_joined = if rest_idx + 1 < tokens.len()
        && matches!(
            tokens[rest_idx + 1]
                .to_ascii_lowercase()
                .trim_end_matches('.'),
            "am" | "pm"
        ) {
        format!(
            "{}{}",
            tokens[rest_idx],
            tokens[rest_idx + 1].trim_end_matches('.')
        )
    } else {
        tokens[rest_idx].trim_end_matches('.').to_string()
    };

    let time = parse_12h_or_24h_time(&time_joined)?;
    let today = now.date_naive();

    if let Some(wd) = target_weekday {
        for day_offset in 0..=7 {
            let candidate_date = today + chrono::Duration::days(day_offset);
            if candidate_date.weekday() == wd {
                let candidate = Utc.from_utc_datetime(&candidate_date.and_time(time));
                if candidate > now {
                    return Some(candidate);
                }
            }
        }
        None
    } else {
        let today_candidate = Utc.from_utc_datetime(&today.and_time(time));
        if today_candidate > now {
            Some(today_candidate)
        } else {
            let tomorrow = today + chrono::Duration::days(1);
            Some(Utc.from_utc_datetime(&tomorrow.and_time(time)))
        }
    }
}

fn parse_weekday(tok: &str) -> Option<Weekday> {
    match tok.to_ascii_lowercase().trim_end_matches(',') {
        "mon" | "monday" => Some(Weekday::Mon),
        "tue" | "tues" | "tuesday" => Some(Weekday::Tue),
        "wed" | "wednesday" => Some(Weekday::Wed),
        "thu" | "thur" | "thurs" | "thursday" => Some(Weekday::Thu),
        "fri" | "friday" => Some(Weekday::Fri),
        "sat" | "saturday" => Some(Weekday::Sat),
        "sun" | "sunday" => Some(Weekday::Sun),
        _ => None,
    }
}

fn parse_12h_or_24h_time(tok: &str) -> Option<NaiveTime> {
    let lower = tok.to_ascii_lowercase();
    let (core, ampm) = if let Some(c) = lower.strip_suffix("am") {
        (c, Some(false))
    } else if let Some(c) = lower.strip_suffix("pm") {
        (c, Some(true))
    } else {
        (lower.as_str(), None)
    };

    let mut parts = core.split(':');
    let hour_raw: u32 = parts.next()?.parse().ok()?;
    let min: u32 = match parts.next() {
        Some(m) => m.parse().ok()?,
        None => 0,
    };
    if min >= 60 {
        return None;
    }

    let hour = match ampm {
        Some(false) => {
            if hour_raw == 0 || hour_raw > 12 {
                return None;
            }
            if hour_raw == 12 {
                0
            } else {
                hour_raw
            }
        }
        Some(true) => {
            if hour_raw == 0 || hour_raw > 12 {
                return None;
            }
            if hour_raw == 12 {
                12
            } else {
                hour_raw + 12
            }
        }
        None => {
            if hour_raw >= 24 {
                return None;
            }
            hour_raw
        }
    };

    NaiveTime::from_hms_opt(hour, min, 0)
}

fn extract_codex_token_counts(val: &Value) -> Option<TokenCounts> {
    let obj = val.as_object()?;
    Some(TokenCounts {
        input: obj
            .get("input_tokens")
            .or_else(|| obj.get("input"))
            .and_then(Value::as_u64),
        cached_input: obj
            .get("cached_input_tokens")
            .or_else(|| obj.get("cached_input"))
            .and_then(Value::as_u64),
        cache_creation: obj.get("cache_creation_tokens").and_then(Value::as_u64),
        output: obj
            .get("output_tokens")
            .or_else(|| obj.get("output"))
            .and_then(Value::as_u64),
        reasoning: obj
            .get("reasoning_output_tokens")
            .or_else(|| obj.get("reasoning_tokens"))
            .or_else(|| obj.get("reasoning"))
            .and_then(Value::as_u64),
    })
}
